const test = require("node:test");
const assert = require("node:assert/strict");

const { createSqlRouter, loadPolicy, toPlain } = require("./support/harness");

function timestampMinutesAgo(minutes) {
  const d = new Date(Date.now() - minutes * 60 * 1000);
  const pad = (value) => String(value).padStart(2, "0");
  return [
    d.getFullYear(),
    pad(d.getMonth() + 1),
    pad(d.getDate())
  ].join("-") + " " + [
    pad(d.getHours()),
    pad(d.getMinutes()),
    pad(d.getSeconds())
  ].join(":");
}

test("timeouts helper module parses session channel names", () => {
  const { module } = loadPolicy("policies/timeouts.js");

  assert.equal(
    module.helpers.parseSessionChannelName("provider:AgentDesk-codex-project-agentdesk-dev", "codex"),
    "project-agentdesk"
  );
});

test("timeouts helper module identifies synthetic missing-inflight reattach placeholders", () => {
  const { module } = loadPolicy("policies/timeouts.js");

  const synthetic = {
    session_id: null,
    request_owner_user_id: 0,
    user_msg_id: 0,
    any_tool_used: false,
    has_post_tool_text: false,
    rebind_origin: true
  };

  assert.equal(module.helpers.isSyntheticMissingInflightReattachPlaceholder(synthetic), true);
  assert.equal(
    module.helpers.isSyntheticMissingInflightReattachPlaceholder({
      ...synthetic,
      request_owner_user_id: 123
    }),
    false
  );
  assert.equal(
    module.helpers.isSyntheticMissingInflightReattachPlaceholder({
      ...synthetic,
      any_tool_used: true
    }),
    false
  );
});

test("S7T1 helper recognizes external-input TUI-direct synthetic owners", () => {
  const { module } = loadPolicy("policies/timeouts.js");
  for (const owner of [1, "1"]) {
    assert.equal(module.helpers.isExternalInputTuiDirectSyntheticTurn({
      turn_source: "external_input", request_owner_user_id: owner
    }), true);
  }
});

test("S7T2 helper rejects rebind, ordinary, other-owner and missing inflights", () => {
  const { module } = loadPolicy("policies/timeouts.js");
  const synthetic = { turn_source: "external_input", request_owner_user_id: 1 };
  for (const inf of [null, { ...synthetic, rebind_origin: true },
    { ...synthetic, turn_source: "managed" }, { ...synthetic, request_owner_user_id: 2 }]) {
    assert.equal(module.helpers.isExternalInputTuiDirectSyntheticTurn(inf), false);
  }
});

test("timeouts helper module ignores synthetic reattach placeholders for inflight progress", () => {
  const { module } = loadPolicy("policies/timeouts.js", {
    inflights: [
      {
        provider: "codex",
        channel_id: "channel-1",
        channel_name: "project-agentdesk",
        session_key: "provider:AgentDesk-codex-project-agentdesk",
        tmux_session_name: "AgentDesk-codex-project-agentdesk",
        session_id: null,
        request_owner_user_id: 0,
        user_msg_id: 0,
        any_tool_used: false,
        has_post_tool_text: false,
        rebind_origin: true,
        started_at: timestampMinutesAgo(95),
        updated_at: timestampMinutesAgo(95)
      }
    ]
  });

  const progress = module.helpers.findRecentInflightForSession(
    "provider:AgentDesk-codex-project-agentdesk",
    "AgentDesk-codex-project-agentdesk",
  );

  assert.equal(progress, null);
});

test("timeouts card timeout module marks requested dispatches failed before retry", () => {
  const { policy, state } = loadPolicy("policies/timeouts.js", {
    config: { requested_timeout_min: 30 },
    dbQuery: createSqlRouter([
      {
        match: "FROM kanban_cards kc LEFT JOIN task_dispatches td ON td.id = kc.latest_dispatch_id",
        result: [
          {
            id: "card-requested-1",
            assigned_agent_id: "agent-1",
            latest_dispatch_id: "dispatch-requested-1",
            retry_count: 2,
            dispatch_type: "implementation"
          }
        ]
      }
    ])
  });

  policy._section_A();

  assert.deepEqual(state.dispatchMarkFailedCalls, [
    { dispatchId: "dispatch-requested-1", reason: "Timed out waiting for agent" }
  ]);
  assert.match(state.executions[0].sql, /UPDATE kanban_cards SET requested_at/);
  assert.deepEqual(toPlain(state.executions[0].params), ["card-requested-1"]);
});

test("timeouts requested sweep skips consultation side-path dispatches (#256)", () => {
  const { policy, state } = loadPolicy("policies/timeouts.js", {
    config: { requested_timeout_min: 30 },
    dbQuery: createSqlRouter([
      {
        match: "FROM kanban_cards kc LEFT JOIN task_dispatches td ON td.id = kc.latest_dispatch_id",
        result: [
          {
            id: "card-consult-1",
            assigned_agent_id: "agent-1",
            latest_dispatch_id: "dispatch-consult-1",
            retry_count: 0,
            dispatch_type: "consultation"
          }
        ]
      }
    ])
  });

  policy._section_A();

  // Consultation side-path: never marked failed, never retried/escalated.
  assert.deepEqual(state.dispatchMarkFailedCalls, []);
  assert.deepEqual(state.manualInterventions, []);
  assert.equal(
    state.executions.filter((e) => /UPDATE kanban_cards SET requested_at/.test(e.sql)).length,
    0
  );
});

test("timeouts dispatch maintenance retries failed dispatches with an incremented retry count", () => {
  const { policy, state } = loadPolicy("policies/timeouts.js", {
    dbQuery: createSqlRouter([
      {
        match: "FROM task_dispatches td JOIN kanban_cards kc ON kc.id = td.kanban_card_id",
        result: [
          {
            id: "dispatch-failed-1",
            kanban_card_id: "card-retry-1",
            to_agent_id: "agent-1",
            dispatch_type: "implementation",
            title: "Retry implementation",
            retry_count: 3,
            github_issue_url: null,
            github_issue_number: null
          }
        ]
      }
    ])
  });

  policy._section_J();

  assert.deepEqual(state.dispatchCreates, [
    {
      cardId: "card-retry-1",
      agentId: "agent-1",
      dispatchType: "implementation",
      title: "Retry implementation",
      context: null
    }
  ]);
  assert.deepEqual(state.dispatchRetryCountCalls, [
    { dispatchId: "dispatch-1", count: 4 }
  ]);
});

// Pins the requested-timeout retry budget: retry_count 9 still retries, 10 escalates.
test("timeouts requested sweep retries below the dispatch budget and escalates at it", () => {
  const { policy, state } = loadPolicy("policies/timeouts.js", {
    config: { requested_timeout_min: 30 },
    dbQuery: createSqlRouter([
      {
        match: "FROM kanban_cards kc LEFT JOIN task_dispatches td ON td.id = kc.latest_dispatch_id",
        result: [
          {
            id: "card-last-retry",
            assigned_agent_id: "agent-1",
            latest_dispatch_id: "dispatch-last-retry",
            retry_count: 9,
            dispatch_type: "implementation"
          },
          {
            id: "card-exhausted",
            assigned_agent_id: "agent-1",
            latest_dispatch_id: "dispatch-exhausted",
            retry_count: 10,
            dispatch_type: "implementation"
          }
        ]
      }
    ])
  });

  policy._section_A();

  assert.deepEqual(state.dispatchMarkFailedCalls, [
    { dispatchId: "dispatch-last-retry", reason: "Timed out waiting for agent" },
    { dispatchId: "dispatch-exhausted", reason: "Timed out waiting for agent" }
  ]);
  const requestedResets = state.executions.filter((e) => /UPDATE kanban_cards SET requested_at/.test(e.sql));
  assert.deepEqual(requestedResets.map((e) => toPlain(e.params)), [["card-last-retry"]]);
  assert.deepEqual(state.manualInterventions, [
    {
      cardId: "card-exhausted",
      reason: "Timed out waiting for agent (10 retries exhausted)",
      options: null
    }
  ]);
});

test("timeouts requested sweep leaves already-terminal dispatches alone", () => {
  const { policy, state } = loadPolicy("policies/timeouts.js", {
    config: { requested_timeout_min: 30 },
    markFailed() {
      return { rows_affected: 0 };
    },
    dbQuery: createSqlRouter([
      {
        match: "FROM kanban_cards kc LEFT JOIN task_dispatches td ON td.id = kc.latest_dispatch_id",
        result: [
          {
            id: "card-terminal",
            assigned_agent_id: "agent-1",
            latest_dispatch_id: "dispatch-terminal",
            retry_count: 10,
            dispatch_type: "implementation"
          }
        ]
      }
    ])
  });

  policy._section_A();

  assert.equal(state.dispatchMarkFailedCalls.length, 1);
  assert.deepEqual(state.executions, []);
  assert.deepEqual(state.manualInterventions, []);
});

// Pins the failed-dispatch auto-retry budget (SQL filter) and the last-retry increment.
test("timeouts failed-dispatch retry keeps the budget filter and retries the last attempt", () => {
  const { policy, state } = loadPolicy("policies/timeouts.js", {
    dbQuery: createSqlRouter([
      {
        match: "FROM task_dispatches td JOIN kanban_cards kc ON kc.id = td.kanban_card_id",
        result: [
          {
            id: "dispatch-failed-9",
            kanban_card_id: "card-retry-9",
            to_agent_id: "agent-1",
            dispatch_type: null,
            title: "Last retry",
            retry_count: 9,
            github_issue_url: null,
            github_issue_number: null
          }
        ]
      }
    ])
  });

  policy._section_J();

  const retryQuery = state.queries.find((q) => /WHERE td.status = 'failed'/.test(q.sql));
  assert.ok(retryQuery);
  assert.match(retryQuery.sql, /AND COALESCE\(td\.retry_count, 0\) < 10 /);
  assert.deepEqual(toPlain(retryQuery.params), ["requested", "in_progress"]);
  assert.deepEqual(state.dispatchCreates, [
    {
      cardId: "card-retry-9",
      agentId: "agent-1",
      dispatchType: "implementation",
      title: "Last retry",
      context: null
    }
  ]);
  assert.deepEqual(state.dispatchRetryCountCalls, [
    { dispatchId: "dispatch-1", count: 10 }
  ]);
  assert.deepEqual(state.manualInterventions, []);
});

test("timeouts failed-dispatch retry tolerates a dispatch create failure", () => {
  const { policy, state } = loadPolicy("policies/timeouts.js", {
    dispatchCreate() {
      throw new Error("create refused");
    },
    dbQuery: createSqlRouter([
      {
        match: "FROM task_dispatches td JOIN kanban_cards kc ON kc.id = td.kanban_card_id",
        result: [
          {
            id: "dispatch-failed-2",
            kanban_card_id: "card-retry-2",
            to_agent_id: "agent-1",
            dispatch_type: "implementation",
            title: "Retry refused",
            retry_count: 2,
            github_issue_url: null,
            github_issue_number: null
          }
        ]
      }
    ])
  });

  assert.doesNotThrow(() => policy._section_J());

  assert.deepEqual(state.dispatchRetryCountCalls, []);
  assert.deepEqual(state.executions, []);
  assert.deepEqual(state.manualInterventions, []);
  assert.equal(state.logs.error.length, 1);
  assert.match(state.logs.error[0], /Failed to create retry dispatch for card card-retry-2/);
});

test("timeouts dispatch maintenance delegates unsent notification recovery", () => {
  const calls = [];
  const { policy, state } = loadPolicy("policies/timeouts.js", {
    timeouts: {
      maintainUnsentNotifications(...args) {
        calls.push(args);
        return { ok: true };
      }
    }
  });

  policy._section_I0();

  assert.deepEqual(calls, [[]]);
  assert.equal(state.queries.length, 0);
  assert.equal(state.executions.length, 0);
});

test("timeouts orphan dispatch delegates from the real scheduler to its Rust owner", () => {
  let queries = 0;
  const { policy, state } = loadPolicy("policies/timeouts.js", {
    dbQuery() { queries++; return []; }
  });
  for (const section of ["I0", "J", "I"]) policy["_section_" + section] = () => {};
  policy.onTick30s({});
  assert.equal(state.orphanMaintenanceCalls, 1);
  assert.equal(queries, 0);
  assert.deepEqual(state.runtimeSignals, []);
});

test("long turns do not register monitoring", () => {
  const { policy, state } = loadPolicy("policies/timeouts.js", {
    inflights: [{
      provider: "codex",
      channel_id: "long-running-channel",
      started_at: timestampMinutesAgo(24 * 60)
    }]
  });
  assert.equal(policy._section_L, undefined);
  // Isolate the minute scheduler: an old inflight must not add any hidden
  // watchdog extension, alert, or elapsed-time intervention.
  for (const section of ["A", "C", "D", "E", "N"]) policy["_section_" + section] = () => {};
  policy.onTick1min({});
  assert.equal(state.executions.length, 0);
});

test("workspace branch guard stays out of the 5min tick (startup guard owns it)", () => {
  const { policy, state } = loadPolicy("policies/timeouts.js", {
    exec(cmd) {
      assert.fail("5min tick must not shell out to " + cmd);
    }
  });
  assert.equal(policy._section_M, undefined);
  for (const section of ["B", "G"]) policy["_section_" + section] = () => {};
  policy.onTick5min({});
  assert.equal(state.execCalls.length, 0);
});

test("onTick5min settles a slow G query before session agent backfill", () => {
  let expired = false;
  const { policy, state } = loadPolicy("policies/timeouts.js", {
    withWorkDeadline(reserveMs, work) {
      assert.equal(reserveMs, 200);
      return work() || expired;
    },
    dbQuery(sql) {
      assert.doesNotMatch(sql, /FROM agents/);
      if (sql.includes("FROM task_dispatches WHERE status IN")) {
        expired = true;
        throw Object.assign(new Error("PG deadline"), { deadline_exceeded: true });
      }
      return [];
    },
  });

  policy.onTick5min({});

  assert.equal(expired, true);
  assert.deepEqual(state.logs.warn, []);
  assert.ok(state.logs.debug.some((line) => line.startsWith("[tick5min][G] ")));
});

// Host, inflight and recovery decisions are exercised against the Rust owner and real PG.
test("timeouts active monitor only invokes the Rust owner facade", () => {
  const { agentdesk, policy, state } = loadPolicy("policies/timeouts.js", {
    timeouts: {
      maintainStaleSessions() { return { ok: true }; }
    }
  });
  policy._section_I();
  assert.deepEqual(state.timeoutMaintenanceCalls, [[]]);
  assert.equal(policy._sessionHost, undefined);
  assert.equal(state.queries.length, 0);
  assert.equal(state.executions.length, 0);
  assert.equal(state.timeoutHostObservations.length, 0);
  assert.deepEqual(Object.keys(agentdesk.timeouts).sort(), [
    "maintainStaleSessions", "maintainUnsentNotifications", "observeSessionHost"
  ]);
});

test("timeouts active monitor leaves owner failure to the policy tick boundary", () => {
  const { policy } = loadPolicy("policies/timeouts.js", {
    timeouts: { maintainStaleSessions() { throw new Error("owner unavailable"); } }
  });
  assert.throws(() => policy._section_I(), /owner unavailable/);
});
