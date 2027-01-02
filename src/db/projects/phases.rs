use sqlx::PgConnection;
use sqlx::types::Json;
use uuid::Uuid;

macro_rules! person_wait_pattern {
    () => {
        "('((사용자|사람|소유자|담당자|운영자|관리자)(님)?(의|가|에게|로부터)?[[:space:]]*'
         || '(답변|답장|답|응답|회신|승인|동의|확인|입력|선택|결정|버튼|단추|기기[[:space:]]*연결)'
         || '|(답변|답장|승인|동의|버튼|단추|기기[[:space:]]*연결)(?![[:space:][:punct:]]*$))'
         || '([[:space:][:punct:]]*$|(을|를|이|이 올 때까지|할 때까지)?[[:space:]]*(대기|기다|필요(?![[:space:]]*(없|하지[[:space:]]*않))|부탁|요청[[:space:]]*$))'
         || '|(waiting for|awaiting) (the )?(user|owner|operator|human)(''s)? (answer|reply|response|input|confirmation|approval|device|button)'
         || '|(waiting for|awaiting) (a )?(reply|response|input|approval) from (the )?(user|owner|operator|human)')"
    };
}
pub(super) use person_wait_pattern;

macro_rules! open_choice {
    () => {
        $crate::db::projects::phases::open_choice!("s.channel_id = r.evidence->>'thread_id'")
    };
    ($scope:literal) => {
        concat!("SELECT k.value::jsonb AS card
         FROM sessions s JOIN kv_meta k ON k.setting_name = 'session_choice' AND k.scope_key = s.hosted_execution->>'execution_nonce'
         WHERE ", $scope, " AND s.closed_at IS NULL
           AND s.hosted_execution->>'state' IN ('pending','bound')
           AND CASE WHEN k.setting_name = 'session_choice' THEN
               k.value::jsonb->>'state' = 'open' AND k.value::jsonb->>'channel' = s.channel_id
               AND k.value::jsonb->>'message' ~ '^[1-9][0-9]*$' END
         LIMIT 1")
    };
}
pub(super) use open_choice;

macro_rules! latest_stop {
    () => {
        "LEFT JOIN LATERAL (
                     SELECT NULLIF(r.stage_id, '$budget') AS stage_id,
                         r.verdict->>'choice' IS NOT NULL AS user_stopped,
                         COALESCE(r.evidence->>'error', r.verdict->>'comment') AS text
                     FROM stage_runs r
                     WHERE i.status = 'failed' AND r.item_uid = i.uid AND r.outcome = 'stopped'
                       AND r.revoked_at IS NULL
                     ORDER BY r.settled_at DESC LIMIT 1) f ON true"
    };
}
pub(super) use latest_stop;

macro_rules! tool_missing {
    () => {
        "(SELECT string_agg(value, ' · ' ORDER BY key) FROM jsonb_each_text(r.evidence->'tool_missing'))"
    };
}
pub(crate) use tool_missing;

macro_rules! overdue_stop {
    ($project:literal) => {
        concat!("EXISTS (SELECT FROM project_events e WHERE e.project_id=", $project, " AND e.kind='project_stopping'
             AND e.created_at < now() - interval '10 minutes'
             AND NOT EXISTS (SELECT FROM project_events closer WHERE closer.project_id=e.project_id
                 AND closer.seq>e.seq AND closer.kind IN ('project_stopped','project_resumed')))")
    };
}
pub(super) use overdue_stop;

macro_rules! stop_line {
    () => {
        "CASE WHEN r.evidence->'node_offline'='true' THEN
                COALESCE(NULLIF(node.hostname,''),node.instance_id,r.node_id,r.evidence->>'waiting_node','담당 컴퓨터') ||
                ' 꺼져 있음 · ' || stage.name || ' 단계의 응답을 기다려요'
              WHEN r.state='unknown' THEN stage.name || ' 단계의 실행이 끝났는지 확인하지 못했어요'
              ELSE stage.name || ' 단계가 끝나기를 기다려요' END"
    };
}
pub(super) use stop_line;

macro_rules! moved_at {
    () => {
        "GREATEST(r.started_at, (r.evidence->>'called_at')::timestamptz, (SELECT max(s.last_progress_at) FROM sessions s
             WHERE COALESCE(NULLIF(s.thread_channel_id, ''), s.channel_id) = r.evidence->>'thread_id'))"
    };
}
pub(super) use moved_at;

macro_rules! progress {
    () => {
        concat!(
            "LEFT JOIN LATERAL (
             SELECT jsonb_build_object('started_at', r.started_at, 'last_moved_at', ",
            $crate::db::projects::phases::moved_at!(),
            ",
                 'reason', CASE WHEN r.verdict->'report'->>'status' = 'pending'
                     THEN NULLIF(r.verdict->'report'->>'reason', '') END,
                 'next_check_at', r.check_after) AS progress
             FROM stage_runs r
             WHERE r.item_uid = i.uid AND r.state <> 'settled' AND r.revoked_at IS NULL
               AND r.executor->>'type' <> 'decision'
             ORDER BY r.started_at NULLS LAST, r.reserved_at, r.id LIMIT 1) work ON true"
        )
    };
}
pub(super) use progress;

macro_rules! listed {
    ($labels:literal, $rest:expr) => {
        concat!(
            "WITH approvals AS (
                 SELECT DISTINCT ON (r.item_uid) r.item_uid, d.request_id, d.created_at, r.stage_id,
                     COALESCE(r.input->'ask'->>'question', d.title) AS text
                 FROM decision_requests d JOIN stage_runs r ON r.id = d.stage_run_id
                 WHERE d.closed_at IS NULL AND r.state <> 'settled'
                   AND NOT EXISTS (SELECT 1 FROM decision_input_events s
                                   WHERE s.request_id = d.request_id AND s.kind = 'selection')
                 ORDER BY r.item_uid, d.created_at, d.request_id),
             placed AS (
                 SELECT i.*, w.waiting,
                     CASE WHEN i.status = 'failed' THEN COALESCE(f.stage_id, '$todo')
                          WHEN i.status IN ('running','needs_decision')
                              THEN COALESCE(NULLIF(a.stage_id, '$budget'), run.stage_id, i.board_stage)
                          ELSE i.board_stage END AS place,
                     GREATEST(i.stage_entered_at, a.created_at,
                         CASE WHEN i.status IN ('running','needs_decision') AND i.board_stage <> run.stage_id
                              THEN run.since END) AS since,
                     run.phases AS active, run.choice_url, run.id AS pending_run, c.stage AS pending_stage,
                     CASE
                         WHEN f.user_stopped THEN 'user_stopped'
                         WHEN i.status IN ('draft','done','cancelled','failed') THEN i.status
                         WHEN a.request_id IS NOT NULL THEN 'approval'
                         WHEN i.hold_reason IS NOT NULL THEN CASE i.hold_condition->>'kind'
                             WHEN 'item_released' THEN 'needs' WHEN 'issue_closed' THEN 'needs' WHEN 'deployment' THEN 'deploy'
                             WHEN 'decision' THEN 'approval' ELSE 'hold' END
                         WHEN w.waiting->>'reason' = 'agent_question' THEN 'review'
                         WHEN c.reason = 'agent_runs_full' THEN 'seat'
                         ELSE c.reason
                     END AS pause,
                     CASE WHEN run.stop_wait IS NOT NULL THEN jsonb_build_object(
                         'reason',COALESCE(c.reason,'stopped'),'stage',run.stage_id,'text',run.stop_wait)
                         WHEN c.reason IS NOT NULL THEN jsonb_build_object(
                         'reason', c.reason, 'stage', c.stage, 'text', CASE c.reason
                             WHEN 'user_reply' THEN COALESCE(run.prompt, '사용자의 답변을 기다려요')
                             WHEN 'result' THEN CASE run.tool WHEN 'ci_status' THEN '시험' ELSE COALESCE((
                                 SELECT s->>'name' FROM project_pipeline_revisions v,
                                     jsonb_array_elements(v.definition->'stages') s
                                 WHERE v.id = i.pipeline_revision_id AND s->>'id' = c.stage), '이 단계') END
                                 || COALESCE(run.delay, ' 결과를 기다려요')
                             WHEN 'deploy' THEN '배포를 기다려요'
                             WHEN 'planned' THEN '프로젝트를 켜면 시작해요'
                             WHEN 'stopped' THEN '프로젝트를 다시 켜면 이어서 해요'
                             WHEN 'review' THEN '담당 에이전트의 판단을 기다려요'
                             WHEN 'needs' THEN (c.labels->>c.reason) || COALESCE(' · ' || needs.names, '')
                             WHEN 'resource' THEN COALESCE(run.resource_wait, c.labels->>c.reason)
                             WHEN 'repo_unmapped' THEN COALESCE(run.repo_error, c.labels->>c.reason)
                             WHEN 'retry_after' THEN COALESCE(run.start_refused, c.labels->>c.reason)
                             WHEN 'no_node' THEN COALESCE(run.offline_wait, concat_ws(' · ', run.tool_missing, c.labels->>c.reason))
                             WHEN 'unknown' THEN COALESCE(run.offline_wait, '실행이 살아 있는지 확인하지 못했어요')
                             ELSE COALESCE(c.labels->>c.reason, '이어서 할 차례를 기다려요') END) END AS pending
                 FROM project_items i JOIN projects p ON p.id = i.project_id
                 LEFT JOIN approvals a ON a.item_uid = i.uid
                 ", $crate::db::projects::phases::latest_stop!(), "
                 LEFT JOIN LATERAL (
                     SELECT r.id, r.stage_id, r.executor->>'tool' AS tool, y.why, q.prompt, q.choice_url, r.evidence->>'error' AS repo_error,
                         ", $crate::db::projects::phases::tool_missing!(), " AS tool_missing,
                         CASE WHEN p.control='stopping' AND ", $crate::db::projects::phases::overdue_stop!("p.id"), "
                             THEN ", $crate::db::projects::phases::stop_line!(), " END AS stop_wait,
                         CASE WHEN r.evidence->'node_offline' = 'true' THEN
                             COALESCE(NULLIF(node.hostname, ''), node.instance_id, r.node_id, r.evidence->>'waiting_node', '담당 컴퓨터') || ' 꺼져 있음 · ' ||
                             stage.name || ' 단계'
                         END AS offline_wait,
                         ' 재확인이 ' || to_char(COALESCE(r.check_after, (r.evidence->>'recheck_at')::timestamptz)
                             AT TIME ZONE 'Asia/Seoul', 'YYYY-MM-DD HH24:MI \"KST\"') || '부터 멈췄어요 · ' || d.why AS delay,
                         '‘' || (r.evidence->>'waiting_resource') || '’ 자원을 쓰는 ' || COALESCE(
                             ", $crate::db::projects::session_seat::seat_holders!("r.evidence->>'waiting_resource'"), " || '의 작업',
                             '다른 일감') || '이 끝나기를 기다려요' AS resource_wait,
                         CASE WHEN y.why = 'retry_after' THEN
                             stage.name || ' 단계를 시작하지 못했어요 · ' || (r.evidence->>'error') END AS start_refused,
                         max(COALESCE(r.started_at, r.reserved_at))
                             FILTER (WHERE y.why IS DISTINCT FROM 'seat') OVER () AS since,
                         jsonb_agg(jsonb_build_object(
                             'stage', r.stage_id, 'round', n.round,
                             'kind', COALESCE(y.why, CASE
                                 WHEN r.stage_id IN ('implement','make') THEN
                                     CASE WHEN n.round > 1 THEN 'fixing' ELSE 'making' END
                                 WHEN stage.is_review THEN 'reviewing'
                                 WHEN r.stage_id IN ('ci','check','precheck','pre_devverify','devverify')
                                      OR r.executor->>'tool' = 'ci_status' THEN 'checking'
                                 WHEN r.stage_id = 'merge' THEN 'merging'
                                 WHEN r.stage_id = 'deploy' THEN 'deploy'
                                 WHEN r.stage_id = 'verify' THEN 'verifying'
                                 WHEN r.stage_id = 'land' THEN 'landing'
                                 WHEN r.stage_id = 'design' THEN 'designing'
                                 WHEN r.stage_id = 'close' THEN 'closing'
                                 ELSE 'running' END))) FILTER (WHERE y.why IS DISTINCT FROM 'seat') OVER (
                             ORDER BY stage.is_review DESC, r.reserved_at, r.stage_id, r.instance_key
                             ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING) AS phases
                     FROM stage_runs r
                     LEFT JOIN worker_nodes node ON r.evidence->'node_offline' = 'true'
                         AND node.instance_id=COALESCE(r.node_id,r.evidence->>'waiting_node')
                     LEFT JOIN LATERAL (
                         SELECT card->'prompt'->>'waiting' AS prompt,
                             CASE WHEN card->>'guild' ~ '^[1-9][0-9]*$' AND card->>'channel' ~ '^[1-9][0-9]*$'
                                  THEN 'https://discord.com/channels/' || (card->>'guild') || '/' ||
                                       (card->>'channel') || '/' || (card->>'message') END AS choice_url
                         FROM (", $crate::db::projects::phases::open_choice!(), ") choice) q ON true
                     CROSS JOIN LATERAL (SELECT r.stage_id IN ('review','design_review') AS is_review,
                         COALESCE((SELECT s->>'name' FROM project_pipeline_revisions v,
                             jsonb_array_elements(v.definition->'stages') s
                             WHERE v.id=r.pipeline_revision_id AND s->>'id'=r.stage_id),r.stage_id) AS name) stage
                     CROSS JOIN LATERAL (SELECT COALESCE(r.evidence->>'recheck_block', CASE
                         WHEN r.check_after IS NULL AND r.evidence->>'recheck_at' IS NOT NULL AND r.evidence->>'error_at' IS NOT NULL
                         THEN '에이전트를 다시 부르지 못했어요' END) AS why) d
                     CROSS JOIN LATERAL (SELECT CASE
                         WHEN r.state = 'unknown' THEN 'unknown'
                         WHEN q.prompt IS NOT NULL THEN 'user_reply'
                         WHEN r.evidence->'node_offline' = 'true' THEN 'no_node'
                         WHEN d.why IS NOT NULL THEN 'result'
                         WHEN r.verdict->'report'->>'status' = 'pending'
                              AND r.verdict->'report'->>'reason' ~* ", $crate::db::projects::phases::person_wait_pattern!(), "
                             THEN 'user_reply'
                         WHEN r.state = 'reserved' AND r.evidence->'paused_build' = 'true' THEN 'paused_build_nodes'
                         WHEN r.state IN ('reserved','consumed') AND r.executor->>'type' = 'agent'
                              AND r.evidence->>'error' IS NOT NULL AND r.evidence->>'error_at' IS NULL
                             THEN 'repo_unmapped'
                         WHEN r.state IN ('reserved','consumed') AND r.evidence->>'worktree_dir_missing' IS NOT NULL
                             THEN 'work_disk'
                         WHEN r.started_at IS NULL AND r.evidence->>'error_at' IS NOT NULL THEN 'retry_after'
                         WHEN r.state = 'reserved' AND r.evidence->>'waiting_resource' IS NOT NULL THEN 'resource'
                         WHEN r.state IN ('consumed','started') AND (r.evidence->>'waiting_until')::timestamptz > clock_timestamp()
                              THEN CASE WHEN r.evidence->'node_strained' = 'true' THEN 'node_strained' ELSE 'resource' END
                         WHEN r.state = 'reserved' AND r.evidence->'node_strained' = 'true' THEN 'node_strained'
                         WHEN r.state = 'reserved' AND r.evidence->'idle' = 'true' THEN 'no_node'
                         WHEN stage.is_review
                              AND (r.state = 'reserved' OR r.state = 'consumed' AND r.started_at IS NULL)
                             THEN 'seat'
                         WHEN r.state = 'reserved' THEN CASE
                             WHEN r.stage_id = 'deploy' THEN 'deploy'
                             ELSE 'seat' END
                         WHEN r.state = 'started' AND (r.stage_id = 'ci' OR r.executor->>'tool' = 'ci_status')
                              AND r.verdict->'report'->'started' IS DISTINCT FROM 'false'::jsonb THEN NULL
                         WHEN r.verdict->'report'->>'status' = 'pending'
                              AND (r.verdict->'report'->>'reason' <> ''
                                   OR r.verdict->'report'->'started' = 'false')
                              AND (r.executor->>'type' = 'tool' OR r.check_after IS NOT NULL)
                             THEN CASE WHEN r.stage_id = 'deploy' THEN 'deploy' ELSE 'result' END END AS why) y
                     CROSS JOIN LATERAL (
                         SELECT count(*) AS round FROM stage_runs t
                         WHERE t.item_uid = r.item_uid AND t.stage_id = r.stage_id
                           AND t.instance_key = r.instance_key AND t.attempt <= r.attempt AND t.kind = 'work'
                           AND (t.outcome IS NULL OR t.outcome NOT IN ('cancelled','not_started','superseded'))) n
                     WHERE r.item_uid = i.uid AND r.state <> 'settled' AND r.revoked_at IS NULL
                       AND r.executor->>'type' IS DISTINCT FROM 'decision'
                     ORDER BY y.why IS NOT DISTINCT FROM 'unknown' DESC, (q.prompt IS NOT NULL) DESC,
                         (d.why IS NOT NULL) DESC, y.why IS NULL DESC, y.why IS DISTINCT FROM 'seat' DESC,
                         stage.is_review DESC, r.reserved_at, r.stage_id LIMIT 1) run ON true
                 LEFT JOIN LATERAL (
                     SELECT string_agg('#' || d.issue_number, ', ' ORDER BY d.issue_number) AS names
                     FROM project_item_deps e JOIN project_items d ON d.uid = e.depends_on_uid
                     WHERE i.status = 'waiting' AND e.item_uid = i.uid
                       AND d.released_at IS NULL) needs ON true
                 CROSS JOIN LATERAL (SELECT CASE
                     WHEN f.user_stopped THEN NULL
                     WHEN i.status = 'failed' THEN jsonb_build_object(
                         'reason', 'failed', 'text', COALESCE(f.text, '멈추기로 골랐어요.'))
                     WHEN i.board_stage = '$done' THEN NULL
                     WHEN a.request_id IS NOT NULL THEN jsonb_build_object(
                         'reason', 'approval', 'text', a.text, 'decision_request_id', a.request_id)
                     WHEN i.hold_reason IS NOT NULL THEN jsonb_build_object(
                         'reason', i.hold_reason, 'text', concat_ws(' · ',
                            CASE WHEN i.hold_condition->>'kind'='issue_closed' THEN (i.hold_condition->>'repo') || '#' || (i.hold_condition->>'issue_number') END,
                            CASE WHEN i.hold_condition->>'pending'='true' THEN '승인 대기' END, i.hold_text,
                            i.hold_condition->>'why', to_char((i.hold_condition->>'at')::timestamptz
                              AT TIME ZONE 'Asia/Seoul', 'YYYY-MM-DD HH24:MI \"KST\"')), 'condition', i.hold_condition)
                     ELSE (SELECT jsonb_build_object('reason', 'agent_question',
                         'text', concat('담당 에이전트: ', r.evidence->'limit_review'->'recipient'->>0,
                           E'\n질문: ', r.evidence->'limit_review'->>'topic',
                           E'\n물은 시각: ', r.evidence->'limit_review'->>'sent_at'),
                         'decision_request_id', NULL)
                         FROM stage_runs r WHERE r.item_uid = i.uid AND r.state <> 'settled'
                           AND r.revoked_at IS NULL AND (r.kind = 'limit' OR r.evidence->>'hold_review' IS NOT NULL)
                           AND r.evidence->'limit_review'->'sent' = 'true'::jsonb
                           AND r.evidence->'limit_review'->>'escalation' IS NULL
                           AND jsonb_typeof(r.evidence->'limit_review'->'recipient'->0) = 'string'
                           AND jsonb_typeof(r.evidence->'limit_review'->'topic') = 'string'
                           AND jsonb_typeof(r.evidence->'limit_review'->'sent_at') = 'string'
                         ORDER BY r.reserved_at DESC, r.id LIMIT 1) END AS waiting) w
                 CROSS JOIN LATERAL (SELECT ", $labels, "::jsonb AS labels, CASE
                     WHEN w.waiting->>'reason' <> 'agent_question'
                          OR i.status NOT IN ('waiting', 'ready', 'running', 'needs_decision') THEN NULL
                     WHEN run.why = 'unknown' OR run.stage_id IS NOT NULL AND run.why IS NULL THEN run.why
                     WHEN i.status = 'waiting' THEN 'needs'
                     WHEN p.status = 'planned' THEN 'planned'
                     WHEN p.control <> 'running' THEN 'stopped'
                     ELSE COALESCE(run.why, i.status_reason->'waiting'->0->>'reason', CASE
                         WHEN i.status = 'ready' THEN 'seat'
                         WHEN EXISTS (SELECT 1 FROM stage_runs r
                                      WHERE r.item_uid = i.uid AND r.state <> 'settled'
                                        AND r.evidence->'limit_review' ? 'origin'
                                        AND r.evidence->'limit_review'->>'escalation' IS NULL)
                             THEN 'review'
                         WHEN i.status = 'needs_decision' THEN 'asking' END) END AS reason,
                     COALESCE(run.stage_id, i.status_reason->'waiting'->0->>'stage') AS stage) c),
             listed AS (
                 SELECT placed.*, CASE WHEN pause IS NULL AND active IS NOT NULL THEN active
                     ELSE jsonb_build_array(jsonb_build_object(
                         'stage', CASE WHEN pause = 'approval' THEN place ELSE COALESCE(pending_stage, place) END,
                         'round', 0,
                         'kind', COALESCE(pause, 'running'))) END AS phases
                 FROM placed) ",
            $rest
        )
    };
}

pub(super) use listed;

pub(super) struct PhaseClock {
    ids: Vec<Uuid>,
    before: Json<serde_json::Value>,
}

impl PhaseClock {
    pub(super) async fn read(conn: &mut PgConnection, ids: Vec<Uuid>) -> Result<Self, sqlx::Error> {
        let before = sqlx::query_scalar(listed!(
            "NULL",
            "SELECT COALESCE(jsonb_object_agg(uid, phases), '{}') FROM listed WHERE uid = ANY($1)"
        ))
        .bind(&ids)
        .fetch_one(conn)
        .await?;
        Ok(Self { ids, before })
    }

    pub(super) async fn sync(self, conn: &mut PgConnection) -> Result<(), sqlx::Error> {
        sqlx::query(listed!("NULL",
            "UPDATE project_items i SET stage_entered_at = NOW(), revision = i.revision + 1
             FROM listed l WHERE l.uid = ANY($1) AND i.uid = l.uid
               AND i.stage_entered_at < NOW() AND l.phases IS DISTINCT FROM $2::jsonb->(l.uid::text)"
        ))
        .bind(self.ids)
        .bind(self.before)
        .execute(conn)
        .await?;
        Ok(())
    }
}
