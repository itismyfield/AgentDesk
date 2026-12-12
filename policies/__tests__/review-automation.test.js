const test = require("node:test");
const assert = require("node:assert/strict");

const { createExecRouter, createSqlRouter, loadPolicy } = require("./support/harness");

function runReviewEntry(outcome) {
  const calls = [];
  const { policy, state } = loadPolicy("policies/review-automation.js", {
    cards: { card: { id: "card", status: "review", assigned_agent_id: "agent" } },
    reviewEnter(cardId) {
      calls.push(cardId);
      return outcome;
    }
  });

  policy.onReviewEnter({ card_id: "card" });

  assert.deepEqual(calls, ["card"]);
  assert.deepEqual(state.dispatchCreates, []);
  assert.deepEqual(state.reviewStateSyncs, []);
  assert.deepEqual(state.queries, []);
  return state;
}

test("review-automation requires the native review entry bridge", () => {
  const { policy, agentdesk } = loadPolicy("policies/review-automation.js", {
    cards: { card: { id: "card", status: "review" } }
  });
  agentdesk.review.entryContext = () => null;
  assert.throws(() => policy.onReviewEnter({ card_id: "card" }), { name: "TypeError" });
});

test("review-automation completes the card and clears review status on complete", () => {
  const state = runReviewEntry({ kind: "complete" });
  assert.deepEqual(state.statusCalls, [{ cardId: "card", status: "done", force: true }]);
  assert.deepEqual(state.reviewStatusCalls, [
    { cardId: "card", reviewStatus: null, options: { blocked_reason: null } }
  ]);
});

test("review-automation forwards the native escalation reason and retained round", () => {
  const reason = "Max review rounds (3) exceeded";
  const state = runReviewEntry({ kind: "escalate", reason, review_round: 3 });
  assert.deepEqual(state.manualInterventions, [{
    cardId: "card",
    reason,
    options: { review: true, reviewStateSync: { review_round: 3 } }
  }]);
  assert.deepEqual(state.statusCalls, []);
});

test("review-automation reports dispatch failure without completing or retrying", () => {
  const state = runReviewEntry({ kind: "dispatch_failed", reason: "queue unavailable" });
  assert.match(state.logs.warn[0], /queue unavailable/);
  assert.deepEqual(state.statusCalls, []);
  assert.deepEqual(state.reviewStatusCalls, []);
});

test("review-automation leaves native dispatch and skipped entry state intact", () => {
  for (const outcome of [{ kind: "dispatched", dispatch_id: "review-1" }, { kind: "skipped" }]) {
    const state = runReviewEntry(outcome);
    assert.deepEqual(state.statusCalls, []);
    assert.deepEqual(state.reviewStatusCalls, []);
    assert.deepEqual(state.manualInterventions, []);
  }
});

test("review-automation noop verification passes go terminal without creating a PR dispatch", () => {
  const { module, state } = loadPolicy("policies/review-automation.js", {
    cards: {
      "card-5": {
        id: "card-5",
        status: "review",
        pipeline_stage_id: null,
        repo_id: null
      }
    },
    dbQuery: createSqlRouter([
      {
        match: "WHERE id = ? AND kanban_card_id = ? AND dispatch_type = 'review' LIMIT 1",
        result: [{ context: JSON.stringify({ review_mode: "noop_verification" }) }]
      },
      {
        match: "AND dispatch_type IN ('implementation', 'rework')",
        result: []
      }
    ])
  });

  module.__test.processVerdict(
    "card-5",
    "pass",
    { verdict: "pass" },
    { review_dispatch_id: "review-dispatch-5" }
  );

  assert.deepEqual(state.reviewStatusCalls, [
    {
      cardId: "card-5",
      reviewStatus: null,
      options: { suggestion_pending_at: null }
    }
  ]);
  assert.deepEqual(state.reviewStateSyncs, [
    {
      cardId: "card-5",
      status: "idle",
      options: { last_verdict: "pass" }
    }
  ]);
  assert.deepEqual(state.statusCalls, [{ cardId: "card-5", status: "done", force: true }]);
  assert.equal(state.dispatchCreates.length, 0);
});

test("review-automation clears a completed pipeline stage after cards.get migration", () => {
  const { module, state } = loadPolicy("policies/review-automation.js", {
    cards: {
      "card-completed-stage": {
        id: "card-completed-stage",
        status: "review",
        pipeline_stage_id: "stage-complete",
        repo_id: null
      }
    },
    dbQuery: createSqlRouter([
      {
        match: "SELECT status FROM kanban_cards WHERE id = ?",
        result: [{ status: "review" }]
      },
      {
        match: "WHERE id = ? AND kanban_card_id = ? AND dispatch_type = 'review' LIMIT 1",
        result: [{ context: JSON.stringify({ review_mode: "normal" }) }]
      },
      {
        match: "AND dispatch_type IN ('implementation', 'rework')",
        result: []
      }
    ])
  });

  module.__test.processVerdict(
    "card-completed-stage",
    "pass",
    { verdict: "pass" },
    { review_dispatch_id: "review-dispatch-completed-stage" }
  );

  assert.equal(
    state.executions.some(
      ({ sql, params }) =>
        sql.includes("SET pipeline_stage_id = NULL") &&
        params[0] === "card-completed-stage"
    ),
    true
  );
});

test("review-automation holds a card whose pipeline stage row is gone", () => {
  const { module, state } = loadPolicy("policies/review-automation.js", {
    cards: {
      "card-missing-stage": {
        id: "card-missing-stage",
        status: "review",
        pipeline_stage_id: "101",
        repo_id: "itismyfield/AgentDesk"
      }
    },
    dbQuery: createSqlRouter([
      {
        match: "WHERE id = ? AND kanban_card_id = ? AND dispatch_type = 'review' LIMIT 1",
        result: [{ context: JSON.stringify({ review_mode: "normal" }) }]
      },
      {
        match: "AND dispatch_type IN ('implementation', 'rework')",
        result: []
      }
    ]),
    stageMove: () => ({ status: "missing", stage: null })
  });

  module.__test.processVerdict(
    "card-missing-stage",
    "pass",
    { verdict: "pass" },
    { review_dispatch_id: "review-missing-stage" }
  );

  assert.equal(state.manualInterventions.length, 1);
  assert.match(state.manualInterventions[0].reason, /Pipeline stage 101 no longer exists/);
  assert.deepEqual(state.statusCalls, []);
  assert.equal(state.dispatchCreates.length, 0);
  assert.equal(state.executions.some(({ sql }) => sql.includes("SET pipeline_stage_id = NULL")), false);
});

test("review-automation walks stages itself on a binary without advanceStage", () => {
  const stageOrders = { "101": [{ stage_order: 1 }], "404": [] };
  const { module, state, agentdesk } = loadPolicy("policies/review-automation.js", {
    cards: {
      "card-last-stage": {
        id: "card-last-stage",
        status: "review",
        pipeline_stage_id: "101",
        repo_id: "itismyfield/AgentDesk"
      },
      "card-gone-stage": {
        id: "card-gone-stage",
        status: "review",
        pipeline_stage_id: "404",
        repo_id: "itismyfield/AgentDesk"
      }
    },
    dbQuery: createSqlRouter([
      {
        match: "SELECT stage_order FROM pipeline_stages WHERE id::text = ?",
        result: (_sql, params) => stageOrders[params[0]]
      },
      { match: "AND stage_order > ?", result: [] },
      { match: "SELECT status FROM kanban_cards WHERE id = ?", result: [{ status: "review" }] },
      {
        match: "WHERE id = ? AND kanban_card_id = ? AND dispatch_type = 'review' LIMIT 1",
        result: [{ context: JSON.stringify({ review_mode: "normal" }) }]
      },
      {
        match: "AND dispatch_type IN ('implementation', 'rework')",
        result: []
      }
    ])
  });
  delete agentdesk.pipeline.advanceStage;

  module.__test.processVerdict("card-last-stage", "pass", { verdict: "pass" }, { review_dispatch_id: "review-last" });
  module.__test.processVerdict("card-gone-stage", "pass", { verdict: "pass" }, { review_dispatch_id: "review-gone" });

  assert.deepEqual(state.stageMoves, []);
  assert.equal(
    state.executions.some(
      ({ sql, params }) => sql.includes("SET pipeline_stage_id = NULL") && params[0] === "card-last-stage"
    ),
    true
  );
  assert.equal(state.manualInterventions.length, 1);
  assert.equal(state.manualInterventions[0].cardId, "card-gone-stage");
});

test("loadLatestReviewDispatchContext returns the context matching card.review_round, not the newest", () => {
  const { module, state } = loadPolicy("policies/review-automation.js", {
    dbQuery: createSqlRouter([
      {
        match: "SELECT review_round FROM kanban_cards WHERE id = ?",
        result: [{ review_round: 2 }]
      },
      {
        // Newest-first order: a fresher R3 dispatch is listed before the
        // matching R2 dispatch. The loader must skip R3 and pick R2.
        match: "FROM task_dispatches WHERE kanban_card_id = ? AND dispatch_type = 'review'",
        result: [
          { context: JSON.stringify({ review_mode: "noop_verification", review_round_at_dispatch: 3 }), status: "completed" },
          { context: JSON.stringify({ review_mode: "normal", review_round_at_dispatch: 2 }), status: "completed" }
        ]
      }
    ])
  });

  const ctx = module.__test.loadLatestReviewDispatchContext("card-6", null);
  assert.equal(ctx.review_mode, "normal");
  assert.equal(ctx.review_round_at_dispatch, 2);
  // No warning expected when a matching round is found.
  assert.equal(state.logs.warn.length, 0);
});

test("loadLatestReviewDispatchContext falls back to newest and warns when no round matches", () => {
  const { module, state } = loadPolicy("policies/review-automation.js", {
    dbQuery: createSqlRouter([
      {
        match: "SELECT review_round FROM kanban_cards WHERE id = ?",
        result: [{ review_round: 5 }]
      },
      {
        match: "FROM task_dispatches WHERE kanban_card_id = ? AND dispatch_type = 'review'",
        result: [
          { context: JSON.stringify({ review_round_at_dispatch: 1 }), status: "completed" }
        ]
      }
    ])
  });

  const ctx = module.__test.loadLatestReviewDispatchContext("card-7", null);
  assert.equal(ctx.review_round_at_dispatch, 1);
  assert.equal(state.logs.warn.length, 1);
  assert.ok(/no review dispatch context matched/.test(state.logs.warn[0]));
});

// #5716 slice B: processTrackedMergeQueue was the only consumer of terminal
// state='create-pr' rows, so retry_count can no longer reach >= 3 on its own.
function runEmptyNotesImprove(priorResult) {
  const { policy, state } = loadPolicy("policies/review-automation.js", {
    cards: {
      "card-118": {
        id: "card-118",
        status: "review",
        review_status: "reviewing",
        assigned_agent_id: "agent-1",
        github_issue_number: 118,
        title: "Empty notes"
      }
    },
    dbQuery(sql) {
      if (sql.includes("SELECT c.review_notes, c.review_round")) {
        return [{
          review_notes: "older findings",
          review_round: 2,
          assigned_agent_id: "agent-1",
          title: "Empty notes",
          github_issue_number: 118
        }];
      }
      if (sql.includes("AND dispatch_type = 'review' AND status = 'completed' AND id <> ?")) {
        return priorResult === undefined ? [] : [{ result: JSON.stringify(priorResult) }];
      }
      return [];
    }
  });
  policy.onReviewVerdict({ card_id: "card-118", dispatch_id: "review-r2", verdict: "improve" });
  const priorQuery = state.queries.find((q) => q.sql.includes("AND id <> ?"));
  return { state, priorQuery };
}

test("review-automation escalates when the previous review verdict also had no notes", () => {
  const { state, priorQuery } = runEmptyNotesImprove({ verdict: "improve" });
  assert.deepEqual([...priorQuery.params], ["card-118", "review-r2"]);
  assert.equal(priorQuery.sql.includes("kanban_reviews"), false);
  assert.equal(state.manualInterventions.length, 1);
  assert.match(state.manualInterventions[0].reason, /리뷰 피드백 없이 2회 이상 연속 improve/);
  assert.equal(state.escalations.length, 1);
});

test("review-automation keeps reworking when the previous review verdict carried notes", () => {
  const { state } = runEmptyNotesImprove({ verdict: "improve", notes: "fix the retry loop" });
  assert.equal(
    state.manualInterventions.some((m) => /리뷰 피드백 없이/.test(m.reason)),
    false
  );
});

test("review-automation treats previous feedback as notes for the empty-notes guard", () => {
  const { state } = runEmptyNotesImprove({ verdict: "reject", feedback: "missing tests" });
  assert.equal(
    state.manualInterventions.some((m) => /리뷰 피드백 없이/.test(m.reason)),
    false
  );
});

test("review-automation does not count a previous pass verdict as an empty improve round", () => {
  const { state } = runEmptyNotesImprove({ verdict: "pass" });
  assert.equal(
    state.manualInterventions.some((m) => /리뷰 피드백 없이/.test(m.reason)),
    false
  );
});


test("pr-tracking forwards handoff bookkeeping to the native owner", () => {
  const calls = [];
  const native = {
    markHandedOff: (...args) => calls.push(["mark", ...args]),
    touchGeneration: (...args) => calls.push(["touch", ...args])
  };
  const agentdesk = { prTrackingStore: { create: () => native }, registerPolicy() {} };
  const source = require("node:fs").readFileSync(__dirname + "/../00-pr-tracking.js", "utf8");
  require("node:vm").runInNewContext(source, { agentdesk });
  agentdesk.prTracking.markHandedOff("card", "failed");
  agentdesk.prTracking.markHandedOff("card", null);
  agentdesk.prTracking.touchGeneration("card", "g1");
  agentdesk.prTracking.touchGeneration("card", null);
  assert.deepEqual(calls, [["mark", "card", "failed"], ["mark", "card", "null"],
    ["touch", "card", "g1"], ["touch", "card", ""]]);
});
