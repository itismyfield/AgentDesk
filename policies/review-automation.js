/**
 * review-automation.js — ADK Policy: Review Lifecycle
 * priority: 50
 *
 * Hooks:
 *   onReviewEnter       — 카운터모델 리뷰 디스패치 생성
 *   onDispatchCompleted — review/decision dispatch 완료 → verdict 처리
 *   onReviewVerdict     — 외부 API verdict 수신 처리
 */

function sendDiscordReview(target, content, bot) {
  agentdesk.message.queue(target, content, bot || "announce", "system");
}

function notifyPmdPendingDecision(cardId, reason) {
  escalate(cardId, reason);
}

var reviewAutomation = {
  name: "review-automation",
  priority: 50,

  // typed-facade-slice:start review-entry
  // ── Review Enter — counter-model review trigger ───────────
  onReviewEnter: function(payload) {
    var card = agentdesk.cards.get(payload.card_id);
    if (!card) return;
    var cfg = agentdesk.pipeline.resolveForCard(card.id);
    if (agentdesk.pipeline.isTerminal(card.status, cfg)) {
      agentdesk.reviewState.sync(card.id, "idle");
      agentdesk.kanban.setReviewStatus(card.id, null, { blocked_reason: null });
      agentdesk.log.info("[review] Card " + card.id + " already terminal — skipping OnReviewEnter");
      return;
    }
    var outcome = agentdesk.review.enter(card.id);
    if (outcome.kind === "complete") {
      agentdesk.kanban.setStatus(card.id, agentdesk.pipeline.terminalState(cfg), true);
      agentdesk.kanban.setReviewStatus(card.id, null, { blocked_reason: null });
    } else if (outcome.kind === "escalate") {
      escalateToManualIntervention(card.id, outcome.reason, {
        review: true, reviewStateSync: { review_round: outcome.review_round }
      });
    } else if (outcome.kind === "dispatch_failed") {
      agentdesk.log.warn("[review] Review dispatch failed: " + outcome.reason);
    } else if (outcome.kind === "dispatched") {
      agentdesk.log.info("[review] Counter-model review dispatched: " + outcome.dispatch_id + " to " + card.assigned_agent_id);
    }
  },
  // typed-facade-slice:end review-entry

  // ── Dispatch Completed — review/decision verdict ──────────
  onDispatchCompleted: function(payload) {
    var dispatches = agentdesk.db.query(
      "SELECT id, kanban_card_id, dispatch_type, result, context FROM task_dispatches WHERE id = ?",
      [payload.dispatch_id]
    );
    if (dispatches.length === 0) return;
    var dispatch = dispatches[0];

    // Only handle review-type dispatches
    if (dispatch.dispatch_type !== "review" && dispatch.dispatch_type !== "review-decision") return;
    if (!dispatch.kanban_card_id) return;
    var cfg = agentdesk.pipeline.resolveForCard(dispatch.kanban_card_id);

    var result = null;
    try { result = JSON.parse(dispatch.result || "{}"); } catch(e) { result = {}; }
    var verdict = result.verdict || result.decision;

    agentdesk.log.info("[review-debug] onDispatchCompleted: dispatch=" + dispatch.id + " type=" + dispatch.dispatch_type + " verdict=" + verdict + " auto_completed=" + result.auto_completed + " result=" + JSON.stringify(result).substring(0, 200));

    // review-decision dispatches must never spawn another review-decision followup.
    // If they finish without an explicit verdict, leave resolution to manual/API paths.
    if (dispatch.dispatch_type === "review-decision" && !verdict) {
      agentdesk.log.info("[review] review-decision completed without explicit verdict — skipping follow-up dispatch. dispatch=" + dispatch.id);
      return;
    }

    if (!verdict) {
      agentdesk.log.info("[review] No verdict in dispatch " + dispatch.id + " result, waiting for API verdict");
      return;
    }

    agentdesk.log.info("[review-debug] CALLING processVerdict: card=" + dispatch.kanban_card_id + " verdict=" + verdict);
    processVerdict(dispatch.kanban_card_id, verdict, result, {
      review_dispatch_id: dispatch.dispatch_type === "review" ? dispatch.id : null
    });
  },

  // ── Review Verdict — from /api/reviews/verdict ─────────────
  onReviewVerdict: function(payload) {
    if (!payload.card_id || !payload.verdict) return;
    processVerdict(payload.card_id, payload.verdict, payload, {
      review_dispatch_id: payload.dispatch_id || null
    });
  }
};

// #197: Check if PR has .rs file changes (skip condition for e2e-test)
function hasRsChanges(cardId) {
  var card = agentdesk.db.query(
    "SELECT github_issue_number, repo_id FROM kanban_cards WHERE id = ?",
    [cardId]
  );
  if (card.length === 0) return true;
  if (!card[0].github_issue_number || !card[0].repo_id) return true;

  try {
    var prOutput = agentdesk.exec("gh", [
      "pr", "list", "--repo", card[0].repo_id,
      "--state", "all", "--limit", "3",
      "--search", "#" + card[0].github_issue_number,
      "--json", "number"
    ]);
    var prs = JSON.parse(prOutput || "[]");
    if (prs.length === 0) return true;

    var filesOutput = agentdesk.exec("gh", [
      "api", "repos/" + card[0].repo_id + "/pulls/" + prs[0].number + "/files",
      "--jq", ".[].filename"
    ]);
    if (!filesOutput || filesOutput.indexOf("ERROR") === 0) return true;

    var files = filesOutput.split("\n");
    for (var i = 0; i < files.length; i++) {
      if (files[i].trim().endsWith(".rs")) return true;
    }
    return false;
  } catch (e) {
    agentdesk.log.warn("[review] #197 Failed to check .rs changes: " + e);
    return true;
  }
}

// #118: Tokenize text into normalized words for similarity comparison
function tokenize(text) {
  if (!text) return [];
  return text.toLowerCase().replace(/[^a-z0-9가-힣\s]/g, " ").split(/\s+/).filter(function(w) { return w.length > 1; });
}

// #118: Jaccard similarity between two texts (word-level)
function findingsSimilar(textA, textB) {
  var tokensA = tokenize(textA);
  var tokensB = tokenize(textB);
  if (tokensA.length === 0 || tokensB.length === 0) return false;

  var setA = {};
  for (var i = 0; i < tokensA.length; i++) setA[tokensA[i]] = true;
  var setB = {};
  for (var j = 0; j < tokensB.length; j++) setB[tokensB[j]] = true;

  var intersection = 0;
  var unionKeys = {};
  for (var k in setA) { unionKeys[k] = true; if (setB[k]) intersection++; }
  for (var k2 in setB) { unionKeys[k2] = true; }

  var unionSize = 0;
  for (var k3 in unionKeys) unionSize++;

  var similarity = unionSize > 0 ? intersection / unionSize : 0;
  agentdesk.log.info("[review] #118 Finding similarity: " + similarity.toFixed(3) + " (threshold: 0.5)");
  return similarity >= 0.5;
}

function summarizeFindingForPrompt(text) {
  var clean = (text || "").replace(/\s+/g, " ").trim();
  if (!clean) return "(없음)";
  if (clean.length > 280) return clean.slice(0, 277) + "...";
  return clean;
}

function buildSessionResetPrompt(issueNum, cardTitle, approachChangeRound, currentRound, prevNotes, newNotes) {
  return "[Session Reset R" + currentRound + "] #" + issueNum + " " + cardTitle +
    "\n\n접근 전환 후에도 동일 finding이 반복되었습니다. 이번 rework는 반드시 새 세션에서 시작합니다." +
    "\n이전에 기존 수정 접근과 R" + approachChangeRound + "의 접근 전환을 시도했지만 같은 문제를 해결하지 못했습니다." +
    "\n\n이전 실패 이력 요약:" +
    "\n- 기존 접근: 기존 구현/수정 흐름으로 대응했으나 동일 finding 반복" +
    "\n- 접근 전환 시도: R" + approachChangeRound + "에서 다른 접근을 요청했지만 R" + currentRound + "에서 같은 finding 재발" +
    "\n- 직전 리뷰 피드백: " + summarizeFindingForPrompt(prevNotes) +
    "\n- 현재 리뷰 피드백: " + summarizeFindingForPrompt(newNotes) +
    "\n\n세션이 새로 시작되므로 기존 해법을 답습하지 말고, 필요한 맥락을 다시 재구성한 뒤 완전히 다른 방향으로 접근하세요." +
    "\n반복된 finding:\n" + newNotes;
}

// #118: Normal suggestion_pending flow — extracted to avoid duplication
function setNormalSuggestionPending(cardId, verdict) {
  var spCfg = agentdesk.pipeline.resolveForCard(cardId);
  var spTerminal = agentdesk.pipeline.terminalState(spCfg);
  agentdesk.kanban.setReviewStatus(cardId, "suggestion_pending", {suggestion_pending_at: "now", exclude_status: spTerminal});
  agentdesk.log.info("[review] Card " + cardId + " needs review decision → suggestion_pending");

  agentdesk.reviewState.sync(cardId, "suggestion_pending", { last_verdict: verdict });
}

function parseJsonObject(raw) {
  if (!raw) return {};
  if (typeof raw === "object") return raw;
  if (typeof raw !== "string") return {};
  try {
    return JSON.parse(raw) || {};
  } catch (e) {
    return {};
  }
}

function loadLatestReviewDispatchContext(cardId, dispatchId) {
  if (dispatchId) {
    var exactRows = agentdesk.db.query(
      "SELECT context FROM task_dispatches " +
      "WHERE id = ? AND kanban_card_id = ? AND dispatch_type = 'review' LIMIT 1",
      [dispatchId, cardId]
    );
    if (exactRows.length > 0) {
      return parseJsonObject(exactRows[0].context);
    }
  }

  // #2051 Finding 6 (P1): when no explicit dispatch_id is provided we used to
  // return the single newest review dispatch (pending/dispatched preferred,
  // otherwise the newest completed). That could pull a STALE round's context
  // (e.g. an R1 noop_verification record after R2 had moved on), making the
  // caller mis-classify the current verdict as `noop_verification` and skip
  // PR creation. Constrain candidates to the card's current `review_round`
  // by parsing the `review_round_at_dispatch` field that
  // `review_automation_ops` stamps into the dispatch context.
  var roundRows = agentdesk.db.query(
    "SELECT review_round FROM kanban_cards WHERE id = ? LIMIT 1",
    [cardId]
  );
  var currentRound = (roundRows.length > 0 && roundRows[0].review_round != null)
    ? Number(roundRows[0].review_round)
    : null;

  var rows = agentdesk.db.query(
    "SELECT context, status FROM task_dispatches " +
    "WHERE kanban_card_id = ? AND dispatch_type = 'review' " +
    "ORDER BY CASE WHEN status IN ('pending', 'dispatched') THEN 0 ELSE 1 END ASC, " +
    "COALESCE(completed_at, updated_at, created_at) DESC, created_at DESC, id DESC LIMIT 10",
    [cardId]
  );
  if (rows.length === 0) return {};

  if (currentRound != null && isFinite(currentRound)) {
    for (var i = 0; i < rows.length; i++) {
      var ctxCandidate = parseJsonObject(rows[i].context);
      var ctxRound = (ctxCandidate && ctxCandidate.review_round_at_dispatch != null)
        ? Number(ctxCandidate.review_round_at_dispatch)
        : null;
      if (ctxRound != null && isFinite(ctxRound) && ctxRound === currentRound) {
        return ctxCandidate;
      }
    }
    // No round-matched dispatch found; fall through to legacy behaviour but
    // log so operators can spot stale-context misroutes during multi-round
    // flows.
    agentdesk.log.warn(
      "[review] loadLatestReviewDispatchContext: no review dispatch context matched card " +
      cardId + " review_round=" + currentRound + " — falling back to newest"
    );
  }

  return parseJsonObject(rows[0].context);
}

// Binaries without advanceStage (a rollback before #6355) keep stage saves closed,
// so the old unlocked walk is safe there.
function advanceReviewStage(cardId, cardInfo) {
  if (typeof agentdesk.pipeline.advanceStage === "function") {
    return agentdesk.pipeline.advanceStage(cardId, "review_pass");
  }
  var stages;
  if (cardInfo.pipeline_stage_id) {
    var current = agentdesk.db.query(
      "SELECT stage_order FROM pipeline_stages WHERE id::text = ?",
      [String(cardInfo.pipeline_stage_id)]
    );
    if (current.length === 0) return { status: "missing", stage: null };
    stages = agentdesk.db.query(
      "SELECT id, stage_name, agent_override_id, provider, skip_condition FROM pipeline_stages WHERE repo_id = ? AND stage_order > ? ORDER BY stage_order ASC LIMIT 1",
      [cardInfo.repo_id, current[0].stage_order]
    );
    if (stages.length === 0) {
      agentdesk.db.execute(
        "UPDATE kanban_cards SET pipeline_stage_id = NULL, updated_at = datetime('now') WHERE id = ?",
        [cardId]
      );
      return { status: "completed", stage: null };
    }
  } else {
    stages = agentdesk.db.query(
      "SELECT id, stage_name, agent_override_id, provider, skip_condition FROM pipeline_stages WHERE repo_id = ? AND trigger_after = 'review_pass' ORDER BY stage_order ASC LIMIT 1",
      [cardInfo.repo_id]
    );
    if (stages.length === 0) return { status: "unchanged", stage: null };
  }
  agentdesk.db.execute(
    "UPDATE kanban_cards SET pipeline_stage_id = ?, updated_at = datetime('now') WHERE id = ?",
    [stages[0].id, cardId]
  );
  return { status: cardInfo.pipeline_stage_id ? "advanced" : "entered", stage: stages[0] };
}

function processVerdict(cardId, verdict, result, options) {
  var opts = options || {};
  // Guard: skip processing for terminal cards — prevents stale dispatches from
  // re-triggering review state changes after dismiss.
  var cfg = agentdesk.pipeline.resolveForCard(cardId);
  var terminalState = agentdesk.pipeline.terminalState(cfg);
  var initialState = agentdesk.pipeline.kickoffState(cfg);
  var inProgressState = agentdesk.pipeline.nextGatedTarget(initialState, cfg);

  var card = agentdesk.cards.get(cardId);
  if (card && agentdesk.pipeline.isTerminal(card.status, cfg)) {
    agentdesk.log.info("[review] processVerdict skipped — card " + cardId + " already terminal");
    return;
  }

  var fallbackReviewState = agentdesk.pipeline.nextGatedTarget(inProgressState, cfg);
  var currentState = card ? card.status : null;
  var currentReviewPassTarget = currentState
    ? agentdesk.pipeline.nextGatedTargetWithGate(currentState, "review_passed", cfg)
    : null;
  var currentReviewReworkTarget = currentState
    ? agentdesk.pipeline.nextGatedTargetWithGate(currentState, "review_rework", cfg)
    : null;
  var reviewState = (currentReviewPassTarget || currentReviewReworkTarget)
    ? currentState
    : fallbackReviewState;
  var reviewPassTarget = agentdesk.pipeline.nextGatedTargetWithGate(reviewState, "review_passed", cfg) || terminalState;
  var reviewReworkTarget = agentdesk.pipeline.nextGatedTargetWithGate(reviewState, "review_rework", cfg) || inProgressState;

  var latestReviewContext = loadLatestReviewDispatchContext(cardId, opts.review_dispatch_id);
  var noopVerification = latestReviewContext.review_mode === "noop_verification";

  // #116: accept is NOT a counter-model verdict — it's an agent's review-decision action
  // (rework continuation). Only pass/approved route to done/next-stage.
  if (verdict === "pass" || verdict === "approved") {
    // #2051 Finding 12 (P2): the two state-syncs below execute in separate
    // bridge calls (each commits its own SQL transaction). A throw from one
    // used to leave the card with `review_status = NULL` but
    // `card_review_state = reviewing`, which confused the timeouts.js
    // review auto-accept paths. Wrap each call so we (1) emit a structured
    // warning when only one half succeeds, and (2) attempt a best-effort
    // re-sync so subsequent ticks see a consistent state. A true 2-table
    // transaction would need a dedicated Rust op (`review.commitVerdict`);
    // until then this best-effort guard at least surfaces the inconsistency.
    var reviewStatusOk = false;
    try {
      agentdesk.kanban.setReviewStatus(cardId, null, {suggestion_pending_at: null});
      reviewStatusOk = true;
    } catch (e) {
      agentdesk.log.error(
        "[review] Finding12: setReviewStatus(null) failed for " + cardId +
        " (verdict=" + verdict + "): " + e
      );
    }

    // #117: Update canonical card_review_state — review passed
    var reviewStateOk = false;
    try {
      agentdesk.reviewState.sync(cardId, "idle", { last_verdict: verdict });
      reviewStateOk = true;
    } catch (e) {
      agentdesk.log.error(
        "[review] Finding12: reviewState.sync(idle) failed for " + cardId +
        " (verdict=" + verdict + "): " + e
      );
      // Best-effort: if setReviewStatus succeeded but the canonical state
      // sync failed, leave a warning marker on the card so operators / the
      // next sweep can spot the drift instead of silently moving forward.
      if (reviewStatusOk) {
        try {
          agentdesk.db.execute(
            "UPDATE kanban_cards SET blocked_reason = COALESCE(blocked_reason, 'review:state_sync_failed'), " +
            "updated_at = datetime('now') WHERE id = ? AND blocked_reason IS NULL",
            [cardId]
          );
        } catch (markErr) {
          agentdesk.log.warn(
            "[review] Finding12: could not stamp state_sync_failed marker for " +
            cardId + ": " + markErr
          );
        }
      }
    }
    // If review_status update failed but reviewState.sync succeeded, the
    // canonical state is now `idle` but `review_status` may still read the
    // old value. A subsequent tick / reviewState.sync('idle') call will
    // converge; log it so the discrepancy is observable.
    if (!reviewStatusOk && reviewStateOk) {
      agentdesk.log.warn(
        "[review] Finding12: review_status NOT cleared for " + cardId +
        " — reviewState=idle but review_status update threw. " +
        "Subsequent tick should reconverge."
      );
    }

    if (noopVerification) {
      agentdesk.log.info("[review] Card " + cardId + " noop_verification pass — skipping pipeline, going terminal directly");
      agentdesk.kanban.setStatus(cardId, reviewPassTarget, true);
      return;
    }

    // Review passed: advanceStage moves the card to the next stage under the repo
    // stage lock, or reports that none is left and the card goes terminal (#110).
    var cardInfo = agentdesk.cards.get(cardId);
    var stageMove = null;
    var nextStage = null;
    if (cardInfo && cardInfo.repo_id) {
      stageMove = advanceReviewStage(cardId, cardInfo);
      if (stageMove.status === "missing") {
        // The card's stage row is gone, so which stages remain is unknown.
        escalateToManualIntervention(
          cardId,
          "Pipeline stage " + cardInfo.pipeline_stage_id + " no longer exists; the next stage is unknown",
          { review: true }
        );
        return;
      }
      nextStage = stageMove.stage;
    }

    if (nextStage) {
      // #197: Check skip condition — no .rs changes → skip all pipeline stages
      if (nextStage.skip_condition === "no_rs_changes" && !hasRsChanges(cardId)) {
        // #701 DoD: always clear pipeline_stage_id on skip (including when the
        // card had no prior stage binding — still safe since NULL → NULL).
        agentdesk.db.execute(
          "UPDATE kanban_cards SET pipeline_stage_id = NULL, updated_at = datetime('now') WHERE id = ?",
          [cardId]
        );
        agentdesk.kanban.setStatus(cardId, reviewPassTarget, true);
        agentdesk.log.info("[review] Card " + cardId + " skipping pipeline stages (no .rs changes) → " + reviewPassTarget);
      } else {
        agentdesk.log.info("[review] Card " + cardId + " passed review, entering pipeline stage: " + nextStage.stage_name);

        // #197: Counter-model stage (e2e-test) — dispatch only if DoD contains e2e item
        if (nextStage.provider === "counter") {
          // Skip e2e if DoD doesn't mention it — review pass goes straight to done
          var dodCheck = agentdesk.db.query(
            "SELECT description FROM kanban_cards WHERE id = ?", [cardId]
          );
          var dodText = (dodCheck.length > 0 && dodCheck[0].description) ? dodCheck[0].description.toLowerCase() : "";
          if (dodText.indexOf("e2e") === -1 && dodText.indexOf("end-to-end") === -1 && dodText.indexOf("end to end") === -1) {
            agentdesk.log.info("[review] Skipping e2e-test for card " + cardId + " — DoD has no e2e item");
            // Skip remaining pipeline stages and clear stage binding per #701 DoD.
            agentdesk.db.execute(
              "UPDATE kanban_cards SET pipeline_stage_id = NULL, blocked_reason = NULL, updated_at = datetime('now') WHERE id = ?",
              [cardId]
            );
            agentdesk.kanban.setStatus(cardId, terminalState, true);
            return;
          }
          var counterCardInfo = agentdesk.db.query(
            "SELECT assigned_agent_id, title, github_issue_number FROM kanban_cards WHERE id = ?", [cardId]
          );
          if (counterCardInfo.length > 0 && counterCardInfo[0].assigned_agent_id) {
            var issueNum = counterCardInfo[0].github_issue_number || "?";
            try {
              agentdesk.dispatch.create(
                cardId, counterCardInfo[0].assigned_agent_id, "e2e-test",
                "[E2E Test] #" + issueNum + " " + counterCardInfo[0].title
              );
              agentdesk.log.info("[review] E2E test dispatch created for stage " + nextStage.stage_name);
            } catch (e) {
              agentdesk.log.warn("[review] E2E test dispatch failed: " + e);
            }
          }
        }
        // Normal agent dispatch
        else {
          var stageAgent = nextStage.agent_override_id;
          if (!stageAgent) {
            var cardAgent = agentdesk.db.query("SELECT assigned_agent_id FROM kanban_cards WHERE id = ?", [cardId]);
            stageAgent = (cardAgent.length > 0 && cardAgent[0].assigned_agent_id) ? cardAgent[0].assigned_agent_id : null;
          }
          if (stageAgent) {
            try {
              agentdesk.dispatch.create(
                cardId, stageAgent, "implementation",
                "[Pipeline: " + nextStage.stage_name + "] " + cardId
              );
              agentdesk.log.info("[review] Pipeline dispatch created for stage " + nextStage.stage_name);
            } catch (e) {
              agentdesk.log.warn("[review] Pipeline dispatch failed: " + e);
            }
          } else {
            escalateToManualIntervention(
              cardId,
              "Pipeline stage '" + nextStage.stage_name + "' has no assigned agent",
              { review: true }
            );
          }
        }
      }
    } else {
      // No more stages — advanceStage already cleared the binding; a card with
      // no repo has no stages to walk, so clear it here.
      if (!stageMove && cardInfo && cardInfo.pipeline_stage_id) {
        agentdesk.db.execute(
          "UPDATE kanban_cards SET pipeline_stage_id = NULL, updated_at = datetime('now') WHERE id = ?",
          [cardId]
        );
      }
      if (cardInfo && cardInfo.pipeline_stage_id) {
        agentdesk.log.info("[review] Card " + cardId + " completed all pipeline stages");
      }

      agentdesk.kanban.setStatus(cardId, reviewPassTarget, true);
      agentdesk.log.info("[review] Card " + cardId + " passed review → " + reviewPassTarget);
    }

  } else if (verdict === "improve" || verdict === "reject" || verdict === "rework") {
    var newNotes = result.notes || result.feedback || "";

    // #118: Detect repeated findings — if same issues recur across rounds,
    // switch approach instead of repeating the same rework.
    var cardInfo118 = agentdesk.db.query(
      "SELECT c.review_notes, c.review_round, c.assigned_agent_id, c.title, c.github_issue_number, " +
      "rs.approach_change_round, rs.session_reset_round FROM kanban_cards c " +
      "LEFT JOIN card_review_state rs ON rs.card_id = c.id WHERE c.id = ?",
      [cardId]
    );
    var prevNotes = (cardInfo118.length > 0) ? (cardInfo118[0].review_notes || "") : "";
    var currentRound = (cardInfo118.length > 0) ? (cardInfo118[0].review_round || 0) : 0;
    var approachChangeRound = (cardInfo118.length > 0) ? cardInfo118[0].approach_change_round : null;
    var sessionResetRound = (cardInfo118.length > 0) ? cardInfo118[0].session_reset_round : null;
    var assignedAgent = (cardInfo118.length > 0) ? cardInfo118[0].assigned_agent_id : null;
    var cardTitle = (cardInfo118.length > 0) ? cardInfo118[0].title : "";
    var issueNum = (cardInfo118.length > 0) ? (cardInfo118[0].github_issue_number || "?") : "?";

    var repeatedFindings = false;
    if (currentRound >= 2 && prevNotes && newNotes) {
      repeatedFindings = findingsSimilar(prevNotes, newNotes);
    }

    // Empty notes blind the similarity check: escalate when the previous review dispatch's
    // result also had no notes/feedback (review_notes keeps stale values).
    if (!newNotes && currentRound >= 2 && (verdict === "improve" || verdict === "reject")) {
      var priorReviewRows = agentdesk.db.query(
        "SELECT result FROM task_dispatches " +
        "WHERE kanban_card_id = ? AND dispatch_type = 'review' AND status = 'completed' AND id <> ? " +
        "ORDER BY COALESCE(completed_at, updated_at, created_at) DESC, created_at DESC, id DESC LIMIT 1",
        [cardId, opts.review_dispatch_id || ""]
      );
      var priorResult = priorReviewRows.length > 0 ? parseJsonObject(priorReviewRows[0].result) : null;
      var priorVerdict = priorResult ? (priorResult.verdict || priorResult.decision || null) : null;
      var priorEmpty = !priorResult ||
        (priorVerdict !== "pass" && priorVerdict !== "approved" &&
          !(priorResult.notes || priorResult.feedback));
      if (priorEmpty) {
        agentdesk.log.warn("[review] #118 Empty notes for 2+ consecutive improve/reject rounds on " + cardId + " — escalating to PM");
        escalateToManualIntervention(cardId, "리뷰 피드백 없이 2회 이상 연속 " + verdict + " — 유사성 검사 불가, PM 판단 필요", {
          review: true,
          reviewStateSync: { last_verdict: verdict }
        });
        notifyPmdPendingDecision(cardId,
          "리뷰 피드백(notes) 없이 2회 이상 연속 " + verdict + " — " +
          "카운터모델이 notes 없이 verdict를 제출하여 반복 finding 검출 불가");
        return;
      }
      agentdesk.log.warn("[review] #118 Empty notes on " + verdict +
        " verdict at R" + currentRound + " for " + cardId +
        " — similarity check skipped (no new findings to compare)");
    }

    // Store review notes (overwrite previous)
    if (newNotes) {
      agentdesk.db.execute(
        "UPDATE kanban_cards SET review_notes = ? WHERE id = ?",
        [newNotes, cardId]
      );
    }

    if (noopVerification) {
      var noopCardInfo = agentdesk.db.query(
        "SELECT assigned_agent_id, title, github_issue_number FROM kanban_cards WHERE id = ?",
        [cardId]
      );
      var noopAssignedAgent = noopCardInfo.length > 0 ? noopCardInfo[0].assigned_agent_id : null;
      var noopTitle = noopCardInfo.length > 0 ? (noopCardInfo[0].title || cardId) : cardId;
      var noopIssueNum = noopCardInfo.length > 0 ? (noopCardInfo[0].github_issue_number || "?") : "?";
      var noopReason = latestReviewContext.noop_reason || "(noop 사유 없음)";
      var noopReworkPrompt = "[Noop Rework] #" + noopIssueNum + " " + noopTitle +
        "\n\n기존 noop 판단이 리뷰에서 반려되었습니다. 실제 구현이 필요합니다." +
        "\n- 리뷰 verdict: " + verdict +
        "\n- noop 사유: " + summarizeFindingForPrompt(noopReason) +
        "\n- 리뷰 피드백: " + summarizeFindingForPrompt(newNotes || "(없음)") +
        "\n\nGitHub 이슈 본문과 리뷰 피드백을 기준으로 필요한 코드를 구현하세요.";

      if (noopAssignedAgent) {
        try {
          var noopReworkDispatchId = agentdesk.dispatch.create(
            cardId,
            noopAssignedAgent,
            "rework",
            noopReworkPrompt,
            {
              review_mode: "noop_verification",
              noop_reason: noopReason
            }
          );
          agentdesk.log.info("[review] noop_verification " + verdict + " → rework dispatch " + noopReworkDispatchId + " for " + cardId);
          agentdesk.reviewState.sync(cardId, "rework_pending", { last_verdict: verdict });
          agentdesk.kanban.setReviewStatus(cardId, "rework_pending", {exclude_status: terminalState});
          agentdesk.kanban.setStatus(cardId, reviewReworkTarget);
          return;
        } catch (e) {
          agentdesk.log.warn("[review] noop_verification rework dispatch failed for " + cardId + ": " + e + " — falling back to suggestion_pending");
        }
      } else {
        agentdesk.log.warn("[review] noop_verification " + verdict + " on " + cardId + " has no assigned agent — falling back to suggestion_pending");
      }
    }

    if (repeatedFindings && assignedAgent) {
      // Already tried session reset after approach change → escalate to PM
      if (sessionResetRound) {
        agentdesk.log.warn("[review] #420 Session reset already attempted at R" + sessionResetRound +
          ", findings still repeat at R" + currentRound + " → dilemma_pending");
        escalateToManualIntervention(cardId, "세션 리셋 후에도 동일 finding 반복 (R" + sessionResetRound + "→R" + currentRound + ") — PM 판단 필요", {
          review: true,
          reviewStateSync: { last_verdict: verdict }
        });
        notifyPmdPendingDecision(cardId, "세션 리셋 후에도 동일 finding 반복 — R" + sessionResetRound + "에서 세션 리셋을 시도했으나 R" + currentRound + "에서 같은 문제 재발");
        return;
      }

      // Repeated again after approach change → force a fresh provider session
      if (approachChangeRound) {
        agentdesk.log.info("[review] #420 Approach change at R" + approachChangeRound +
          " still repeated at R" + currentRound + " — triggering session reset rework");

        var resetPrompt = buildSessionResetPrompt(
          issueNum,
          cardTitle,
          approachChangeRound,
          currentRound,
          prevNotes,
          newNotes
        );

        try {
          var resetDispatchId = agentdesk.dispatch.create(
            cardId,
            assignedAgent,
            "rework",
            resetPrompt,
            {
              reset_provider_state: true,
              recreate_tmux: false,
              force_new_session: true
            }
          );
          agentdesk.log.info("[review] #420 Session-reset rework dispatch created: " + resetDispatchId);

          agentdesk.reviewState.sync(cardId, "rework_pending", {
            last_verdict: verdict,
            session_reset_round: currentRound
          });

          agentdesk.kanban.setReviewStatus(cardId, "rework_pending", {exclude_status: terminalState});
          agentdesk.kanban.setStatus(cardId, reviewReworkTarget);
        } catch (e) {
          agentdesk.log.warn("[review] #420 Session-reset dispatch failed: " + e + " — falling back to suggestion_pending");
          setNormalSuggestionPending(cardId, verdict);
        }
        return;
      }

      // First repeated finding → trigger approach change dispatch
      agentdesk.log.info("[review] #118 Repeated findings detected at R" + currentRound + " — triggering approach change");

      var approachPrompt = "[Approach Change R" + currentRound + "] #" + issueNum + " " + cardTitle +
        "\n\n이전 접근이 " + currentRound + "회 연속 같은 리뷰 지적을 받았습니다." +
        "\n기존 방식과 다른 접근으로 해결하세요." +
        "\n\n반복된 finding:\n" + newNotes;

      try {
        var dispatchId = agentdesk.dispatch.create(
          cardId,
          assignedAgent,
          "rework",
          approachPrompt
        );
        agentdesk.log.info("[review] #118 Approach-change rework dispatch created: " + dispatchId);

        // Record approach change round
        agentdesk.reviewState.sync(cardId, "rework_pending", { last_verdict: verdict, approach_change_round: currentRound });

        // Transition card to rework target for rework
        agentdesk.kanban.setReviewStatus(cardId, "rework_pending", {exclude_status: terminalState});
        agentdesk.kanban.setStatus(cardId, reviewReworkTarget);
      } catch (e) {
        agentdesk.log.warn("[review] #118 Approach-change dispatch failed: " + e + " — falling back to suggestion_pending");
        // Fall through to normal suggestion_pending below
        setNormalSuggestionPending(cardId, verdict);
      }
      return;
    }

    // Normal path: suggestion_pending — agent must decide: accept/dispute/dismiss
    setNormalSuggestionPending(cardId, verdict);

    // Notification to original agent's primary channel is handled by Rust
    // (dispatched_sessions.rs / dispatches.rs sends async Discord message after OnDispatchCompleted)
    // Rework dispatch is NOT auto-created — agent decides after reading review comments.

  } else {
    agentdesk.log.warn("[review] Unknown verdict '" + verdict + "' for card " + cardId);
  }
}

if (typeof agentdesk !== "undefined" && agentdesk && typeof agentdesk.registerPolicy === "function") {
  agentdesk.registerPolicy(reviewAutomation);
}

// hand cards back into the PR/CI flow after non-skip pipeline stages
if (typeof module !== "undefined" && module.exports) {
  module.exports = {
    policy: reviewAutomation,
    __test: {
      processVerdict: processVerdict,
      setNormalSuggestionPending: setNormalSuggestionPending,
      loadLatestReviewDispatchContext: loadLatestReviewDispatchContext
    }
  };
}
