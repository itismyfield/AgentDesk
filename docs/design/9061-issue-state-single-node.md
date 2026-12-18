# #9061 설계 — 이슈 상태를 캠페인 노드 한 곳으로

상위 요구: [#9061](https://github.com/itismyfield/AgentDesk/issues/9061), 사용자 결정 issue-state-single-1211=A.
조사 기준: `4dd23338b4e6ad6e7528af32c609b944129dca3c` (origin/main, 2026-12-11).
이 문서는 설계다. 제품 코드는 이 설계의 리뷰가 통과한 뒤 다음 조각에서 바꾼다.

정본 캠페인 `open-issues-dag-20261025`의 노드(`i<n>`, `issue_url` 연결)가 이슈 상태의 유일한
정본이 된다. 노드에 기계가 판정할 수 있는 대기 조건(`wait`)·기한(`due_at`)·배포 뒤 확인
명령(`checks`)을 typed 칸으로 두고, `GET /api/campaigns`가 그 칸과 github-sync가 본 열린 이슈로
`stale` 맵을 매 요청 계산한다. 자유문 `blocker`·`stage`로 조건을 표현하지 않는다.

## 0. 현재 코드 좌표

| 책임 | 좌표 | 비고 |
|---|---|---|
| 캠페인 저장 테이블 | `migrations/postgres/0121_campaigns.sql:4` (`campaigns`), `:14` (`campaign_revisions`) | 노드는 행이 아니라 `campaigns.document` JSONB 안의 `nodes` 배열 |
| 이력 보존 10개 | `migrations/postgres/0122_campaign_revision_retention.sql:9` | 쓰기마다 최신 10개만 남김 |
| 노드 상태 enum | `src/db/campaigns.rs:25` (`NodeStatus`) | pending·running·blocked·completed·failed·skipped |
| 노드 단계 enum | `src/db/campaigns.rs:37` (`NodePhase`) | design … `deploy_check` |
| 노드 입력 칸 정의 | `src/db/campaigns.rs:59` (`NodeInput`) | `phase` `:66`, `dependencies` `:74`, `head_sha` `:77`, `next_action` `:80`, `blocker` `:81`, `post_merge_hold` `:89`, `evidence_records` `:97` |
| 서버 소유 칸 | `src/db/campaigns.rs:117` (`Node`), `:157` (`IssueDrift`) | `attempts`·`auto_closed_from`·`issue_drift` |
| 구조 검증 | `src/db/campaigns.rs:208` (`validate`) | 노드 1000개 상한, DAG 검증 |
| 저장 전 정규화·서버 칸 이월 | `src/db/campaigns.rs:297` (`carry_server_fields`), `:316` (`checkpoint`) | 이전 노드와 비교하는 유일한 곳 |
| 목록·단건 읽기 | `src/db/campaigns.rs:396` (`list`), `:405` (`get`) | JSONB 문서 통째 읽기 |
| `live` 투영 | `src/db/campaigns.rs:455` (`live_status`) | 매 요청 UNNEST 한 번 |
| CAS 저장 | `src/db/campaigns.rs:599` (`replace`) | `FOR UPDATE` + revision 펜스 |
| 노드 PATCH(#7730) | `src/server/routes/campaigns.rs:55` (`PatchCampaignNode`), `:249` (`patch_node`) | 저장 노드를 JSON으로 펴서 병합 → `NodeInput` 역직렬화 → `replace` |
| 라우트 등록 | `src/server/routes/domains/admin.rs:20` | `/campaigns`, `/campaigns/{id}/nodes/{node_id}` |
| GET 응답 조립 | `src/server/routes/campaigns.rs:120` (`list`), `:141` (`list_with_live`), `:165` (`get`), `:182` (`revalidated_json`) | `live`·`issue_drift`를 붙이고 본문 전체로 ETag |
| 이슈 상태 맞춤(#7465) | `src/db/campaigns/issue_sync.rs:163` (`apply_issue_facts`), `:271` (`on_closed`), `:329` (`on_open`) | `post_merge_hold` 노드는 자동 완료 제외(`:148`, `:289`) |
| `issue_drift` 계산 | `src/db/campaigns/issue_sync.rs:81` (`drift_entries`) | 저장된 서버 칸을 읽어 목록화, 매 요청 |
| 활성 캠페인 읽기 | `src/db/campaigns/issue_sync.rs:99` (`active_campaigns`) | |
| github-sync 주기 | `src/server/github_sync.rs:79` (`fetch_issues`), `:99` (`sync_github_issues_for_repo_pg`) | |
| 열린 이슈 읽기 | `src/github/sync.rs:58` (`fetch_issues`), `:69` (`fetch_issues_with_cutoff`) | `--state all --limit 100`(`PRIMARY_FETCH_LIMIT`, `:18`) + 최근 30일 닫힘; 결과를 저장하지 않음 |
| 카드·노드 동기 진입 | `src/github/sync.rs:193` (`sync_github_issues_for_repo_pg_with_adapter`) | 카드 다음 캠페인 노드 |
| 노드 쪽 동기 | `src/github/sync/campaign_nodes.rs:17` (`sync_campaign_nodes`) | 연결된 이슈만 번호로 읽음 |

조사에서 확인한 공백:

- github-sync는 열린 이슈 목록을 어디에도 남기지 않는다. 카드가 있는 이슈만 `kanban_cards`에 남고,
  `--state all --limit 100`이라 오래된 열린 이슈는 목록에 아예 나오지 않는다.
  "github-sync가 본 열린 이슈"를 GET에서 쓰려면 스냅숏이 필요하다(§1.2).
- Decision 요청(`migrations/postgres/0202_decision_requests.sql:3`)은 결과(선택)를 요청에 묶어
  저장하지 않는다. 선택 이벤트(`migrations/postgres/0200_decision_input_events.sql:3`)에 `request_id`가 없다.
- 레거시 캠페인 원장 쪽에는 "어느 head가 배포됐다"는 기록이 없다. 서버도 자기 빌드 SHA를 내지 않는다.
  `deployed_sha`는 서버 캠페인 도메인([설계 당시 배포 도메인](https://github.com/itismyfield/AgentDesk/blob/7e624e755b5598d0bd655e7cf900d57435e2d70a/src/domain/campaign/deployment.rs#L125))에만 있고 이 원장과 무관하다.

## 1. 스키마

### 1.1 노드 칸 (JSONB 문서 — 마이그레이션 없음)

노드는 `campaigns.document` JSONB 안에 있으므로 새 칸은 `NodeInput`의 serde 칸으로 더한다.
`#[serde(default)]`로 옛 문서는 그대로 읽히고, 다음 쓰기에서 기본값이 문서에 들어간다.
PATCH 병합(`patch_node`)이 "저장 노드를 JSON으로 편 결과에 있는 키"만 받으므로, 새 칸은
`skip_serializing_if` 없이 늘 직렬화한다(없으면 `null`/`[]`).

| 칸 | 타입 | 기본값 | 뜻 |
|---|---|---|---|
| `wait` | `{kind, ref}` 또는 null | null | 보류 중인 노드가 기다리는 기계 조건 하나 |
| `wait.kind` | `node` \| `issue` \| `deploy` \| `decision` \| `time` \| `human` | — | §3 |
| `wait.ref` | 문자열 1..512바이트 | — | kind별 형식(§2.1) |
| `due_at` | RFC3339 또는 null | null | 다음 상태로 옮겨야 하는 기한 |
| `checks` | `[{kind, cmd, due_h}]` | `[]` | 배포 뒤 확인 명령 |
| `checks[].kind` | `ci` \| `log` \| `api` \| `e2e` \| `human` | — | |
| `checks[].cmd` | 문자열 1..2000바이트 | — | 레그가 DoD마다 낼 명령(사람 확인은 무엇을 볼지) |
| `checks[].due_h` | 정수 1..720 | — | 배포 뒤 몇 시간 안에 확인 |

기존 typed 칸(`status`·`phase`·`dependencies`·`blocker`·`post_merge_hold`·`next_action`·
`head_sha`·`evidence_records`)은 그대로 둔다. `blocker`는 사람이 읽는 설명으로만 남고
판정에 쓰지 않는다. `post_merge_hold`는 `phase=deploy_check`와 뜻이 겹치지만(§2.3) 이번
조각에서 지우지 않는다(요구 "기존 칸 그대로").

### 1.2 열린 이슈 스냅숏 (PG 마이그레이션 한 개)

`migrations/postgres/0227_github_open_issues.sql` (제안):

```sql
CREATE TABLE github_open_issues (
    repo_id TEXT NOT NULL,
    issue_number BIGINT NOT NULL,
    title TEXT NOT NULL,
    url TEXT NOT NULL,
    observed_at TIMESTAMPTZ NOT NULL,
    PRIMARY KEY (repo_id, issue_number)
);
```

- github-sync 한 주기마다 저장소별로 `gh issue list --state open --limit 1000`을 한 번 더 읽고,
  한 트랜잭션에서 그 저장소의 행을 이 목록으로 바꾼다(없어진 번호 삭제, 나머지 upsert).
  돌려받은 수가 상한(1000)과 같으면 잘린 목록이므로 삭제는 하지 않고 upsert만 한다.
- 같은 트랜잭션에서 `kv_meta`의 `github_sync.open_issues_refreshed_at:<repo>`에 시각을 쓴다
  (stale cursor가 이미 쓰는 표, `src/github/sync.rs`). 잘린 주기는 시각을 쓰지 않는다 —
  이 시각은 "이때 본 열린 목록이 완전했다"는 뜻이다.
- 읽기 실패한 주기는 표를 건드리지 않는다. 표는 "github-sync가 마지막으로 본 열린 이슈"이고
  권위가 아니다 — 이슈 상태의 정본은 GitHub이고, 이 표는 보고용 투영이다.
- 기존 행 영향 없음(새 테이블). `campaigns` 테이블은 바뀌지 않는다.
- 쓰는 코드는 1,000줄 넘는 `src/github/sync.rs`가 아니라 새 child
  `src/github/sync/open_issues.rs` (제안)에 두고, `sync.rs`에는 호출 한 줄만 더한다.

## 2. API

### 2.1 PUT·POST·PATCH가 받는 새 칸과 검증

세 경로 모두 `validate`/`checkpoint`를 지나므로 검증은 한 곳(`src/db/campaigns.rs`)에 둔다.
PATCH는 새 칸을 다른 칸과 똑같이 받는다(명시적 `null`은 비움, 배열은 통째 교체).

형식 검증(위반 시 PATCH 400, POST/PUT 400 — 기존 `CampaignError::Validation`과 같은 경로):

| kind | `ref` 형식 |
|---|---|
| `node` | 같은 캠페인의 다른 노드 id. 없는 id·자기 자신은 거부 |
| `issue` | GitHub 이슈 URL. `normalize_github_issue_url`로 정규화해 저장 |
| `deploy` | 커밋 SHA 7..40 hex |
| `decision` | Decision 요청 UUID |
| `time` | RFC3339 시각 |
| `human` | 누가 무엇을 하면 풀리는지 한 줄 |

전이 규칙(이전 노드와 비교하므로 `checkpoint`에서 검사한다 — `validate`는 이전 문서를 모른다):

- 이번 쓰기로 `blocked`가 되는 노드(새 노드 포함, 이전이 blocked가 아니던 노드)는 `wait`와 `due_at`이
  둘 다 있어야 한다. 없으면 400 `node <id> blocked requires wait and due_at`. 기한 없는 보류 금지.
- 이미 저장된 옛 `blocked` 노드(칸이 없던 시절 문서)는 다시 쓸 때 거부하지 않는다. 그래야 PUT 하나가
  다른 노드의 옛 보류 때문에 막히지 않는다. 대신 stale에 `blocked_without_wait`로 나온다(§2.2).
- `status`가 `blocked`가 아닌 노드에 남은 `wait`는 저장 때 null로 지운다(`group` trim과 같은 정규화).
  보류를 푸는 쓰기가 `wait:null`을 따로 보내지 않아도 된다.
- 이번 쓰기로 `phase=deploy_check`가 되는 노드는 `head_sha`와 `checks` 하나 이상이 있어야 한다.
  `due_at`이 없으면 서버가 `now + max(checks[].due_h)`로 채운다.
- `due_at`은 종결(completed·skipped)이 아닌 어느 노드에나 둘 수 있다.

### 2.2 GET `stale` 맵

`GET /api/campaigns`(view `full`·`summary`)와 `GET /api/campaigns/{id}`가 `stale`을 낸다.
`view=digest`는 내지 않는다. 저장하지 않고 매 요청 계산한다(보고만 — `issue_drift`처럼 서버가 아무것도
고치지 않는다). 본문 전체로 ETag를 만드는 기존 규칙(`revalidated_json`) 그대로라 stale이 바뀌면 ETag도 바뀐다.

목록 형식:

```json
"stale": {
  "nodes": {
    "<campaign_id>": [
      {"node_id": "i9061", "issue_url": "https://github.com/o/r/issues/9061",
       "status": "blocked", "phase": "review", "due_at": "2026-12-12T00:00:00Z",
       "wait": {"kind": "node", "ref": "i9050"},
       "reasons": ["wait_satisfied", "overdue"]}
    ]
  },
  "open_issues_without_node": [
    {"repo": "o/r", "number": 9070, "url": "https://github.com/o/r/issues/9070",
     "title": "…", "observed_at": "2026-12-11T13:00:00Z", "finished_nodes": ["i9070"]}
  ],
  "open_issues_refreshed_at": {"o/r": "2026-12-11T13:00:00Z"}
}
```

단건 GET은 `"stale": [ …그 캠페인의 노드 항목… ]`만 낸다(열린 이슈 대조는 목록에서만).

계산 규칙:

- 대상 노드: `active` 캠페인의 노드 중 `status`가 completed·skipped가 아닌 것.
- `overdue`: `due_at < now`.
- `wait_satisfied`: `status = blocked`이고 `wait`가 §3 규칙으로 충족.
- `blocked_without_wait`: `status = blocked`인데 `wait` 또는 `due_at`이 없음(옛 문서).
- 한 노드에 이유가 여럿이면 `reasons`에 모두 담는다. 이유가 없으면 항목이 없다.
- `open_issues_without_node`: `github_open_issues`의 열린 이슈 중, 모든 `active` 캠페인을 통틀어 그 이슈에
  연결된 종결 아닌 노드가 없는 것. 대상 저장소는 `active` 캠페인 노드가 한 번이라도 연결한 저장소로 한정한다
  (캠페인과 무관한 저장소를 쏟아내지 않는다). 종결 노드만 있으면 그 id를 `finished_nodes`에 담는다
  (completed 노드면 `issue_drift`에도 이미 나온다).
- 목록은 페이지(`limit`/`offset`)와 무관하게 모든 active 캠페인을 대조한다. 노드 stale(`nodes`)은 그
  페이지에 실린 캠페인만 계산한다.

성능(노드 수천 개):

- 노드 stale은 이미 읽은 문서 위의 메모리 순회 O(노드 수)다. `node` wait를 위해 캠페인마다 id→노드
  HashMap 하나를 만든다. 캠페인당 노드 상한 1000(`validate`), 페이지 상한 500.
- DB 추가 왕복은 요청당 최대 3회이고 노드 수에 비례해 늘지 않는다:
  ① `issue` wait 대상 번호들을 UNNEST로 한 번에 `github_open_issues`와 대조,
  ② 열린 이슈 대조용으로 active 캠페인 노드의 `(issue_url, status)`만
  `jsonb_array_elements(document->'nodes')`로 뽑는 쿼리(문서 통째가 아니라 짧은 두 칸),
  ③ 그 저장소들의 `github_open_issues` 행과 `kv_meta` 갱신 시각.
- 열린 이슈 수백~천 개, 노드 수천 개면 ②③ 결과는 수만 바이트 수준이고 대조는 HashSet 한 번이다.
  `live_status`가 이미 매 요청 UNNEST 조인을 하는 것과 같은 규모다.

### 2.3 이슈 상태 맞춤(#7465)과의 관계

`phase = deploy_check` 노드는 `post_merge_hold`가 있는 노드처럼 이슈가 닫혀도 자동 완료하지 않는다
(`src/db/campaigns/issue_sync.rs:148`, `:289`의 조건에 `phase == DeployCheck`를 더한다).
묶음 PR 머지로 이슈가 닫혀도 배포 뒤 확인이 끝나기 전에는 노드가 completed로 가지 않는다.

## 3. wait 충족 판정

| kind | 충족 | 판정 출처 |
|---|---|---|
| `node` | 대상 노드 `status = completed` | 같은 캠페인 문서(메모리) |
| `issue` | 그 저장소의 완전한 열린 목록 갱신 시각(`kv_meta`)이 노드 `updated_at`보다 뒤이고, 그 번호가 열린 목록에 없음 | `github_open_issues` + `kv_meta` |
| `deploy` | 이번 조각에서는 판정하지 않음 | 원장 쪽 배포 기록 없음(§0). `due_at` 경과로만 stale |
| `decision` | 이번 조각에서는 판정하지 않음 | 요청↔선택 연결 없음(§0). `due_at` 경과로만 stale |
| `time` | `now >= ref` | 서버 시각 |
| `human` | 판정하지 않음 | 사람. `due_at` 경과로만 stale |

- 판정하지 않는 kind도 `due_at`이 필수(§2.1)라 기한이 지나면 `overdue`로 반드시 드러난다. "조용히 잊힌 보류"는
  어느 kind에서도 생기지 않는다.
- `deploy`·`decision` 판정은 출처가 생기면 이 표에 한 줄씩 더한다(예: 배포 주체가 배포한 head를 원장에
  typed로 남기는 조각, Decision 선택에 `request_id`를 싣는 조각). 이번 조각에서 출처를 새로 만들지 않는다.
- `issue`에서 "목록에 없음"을 닫힘으로 읽으려면 그 목록이 완전하고 `wait`를 쓴 뒤의 것이어야 한다. 잘린 주기는
  갱신 시각을 남기지 않고(§1.2), 노드 `updated_at` 뒤의 갱신만 인정하므로 방금 연 이슈를 기다리는 노드가
  다음 주기 전에 "닫힘"으로 잘못 판정되지 않는다. 오타 URL처럼 없는 이슈를 가리키면 충족으로 보고된다 —
  보고만 하므로 사람이 보고 고친다.

## 4. 노드 상태 전이 (쓰기 주체 × 전이)

모든 쓰기는 `PATCH /api/campaigns/{id}/nodes/{node_id}`(또는 같은 검증을 지나는 PUT)로 노드만 옮긴다.
"서버 검증" 열이 비어 있으면 쓰기 주체 약속이고 서버는 강제하지 않는다(옛 쓰기 주체와 auto-queue handoff를
깨지 않기 위해서). 강제하는 것은 기한 없는 보류와 확인 없는 배포 확인, 두 가지뿐이다.

| 쓰기 주체 | status | phase | 함께 쓰는 칸 | 서버 검증 |
|---|---|---|---|---|
| 발사 | `running` | `design`·`implement` | `assignee`, `session_id`, `provider` | — |
| 리뷰 | `running` | `review` | `evidence_records` | — |
| 수리 | `running` | `repair` | `findings` | `attempts` +1(기존) |
| 착지 준비 | `running` | `landing_prep` | `pr_url` | — |
| 착지 CI | `running` | `ci` | `evidence_records` | — |
| 머지 | `running` | `deploy_check` | `head_sha`, `checks`, (`due_at`) | `head_sha`·`checks` 필수, `due_at` 없으면 서버가 채움 |
| 확인 통과 | `completed` | `deploy_check` 유지 | `evidence_records`(check마다 결과) | — |
| 확인 실패 | `running` | `repair` | `findings` | `attempts` +1(기존) |
| 보류 | `blocked` | 유지 | `wait`, `due_at`, (`blocker` 설명) | `wait`·`due_at` 필수 |
| 보류 해제 | 보류 전 status | 유지 | — | `wait` 자동 비움 |
| github-sync 닫힘 | `completed`·`skipped` | 유지 | `auto_closed_from` | `deploy_check`·`post_merge_hold`면 하지 않음 |
| github-sync 재열림 | 이전 status | 유지 | — | 기존 #7465 규칙 |

## 5. 시험 계획 (RED → GREEN)

모두 PG 시험이고 첫 실행부터 `-- --test-threads=1`. RED는 시험만 있는 커밋에서 새 칸이 400(`unknown or read-only
node field`)이나 `stale` 없음으로 실패하는 것을 확인한다. 범주는 `docs/agent-maintenance/test-policy.md`의 6범주.

| 시험(제안 이름) | 위치 | 확인 | 범주 |
|---|---|---|---|
| `postgres_campaign_stale_reports_satisfied_waits_and_overdue_nodes_pg` | `src/server/routes/campaigns/tests/` | A completed, B blocked `wait{node:A}` → `wait_satisfied`; C running `due_at` 과거 → `overdue`; D blocked `wait{time:과거}` → `wait_satisfied`; E blocked `wait{human}` 기한 전 → 없음 | ① #9061 회귀, ⑤ HTTP |
| `postgres_campaign_stale_lists_open_issues_without_open_node_pg` | 같은 곳 | 가짜 GitHub 어댑터로 github-sync 한 주기(열린 #1·#2·#3) → 노드: #1 running, #2 completed → `open_issues_without_node` = #2(`finished_nodes`)·#3 | ① |
| `postgres_campaign_patch_refuses_blocked_without_wait_or_due_pg` | `src/server/routes/campaigns/tests/patch_tests.rs` | blocked만 보내면 400, `wait`+`due_at`이면 200, 이후 running으로 바꾸면 `wait` null, `deploy_check`에 `checks` 없으면 400 | ⑤ |
| `postgres_campaign_stale_reports_legacy_blocked_node_pg` | 같은 곳 | 칸이 없던 시절 문서(마이그레이션 시험처럼 JSONB로 넣은 옛 문서)가 PUT에서 거부되지 않고 `blocked_without_wait`로 나옴 | ③ 하위 호환 |
| 기존 `campaign_nodes_tests.rs`에 한 사례 | `src/github/sync/campaign_nodes_tests.rs` | `deploy_check` 노드는 이슈가 닫혀도 completed로 가지 않음 | ① |

`time` 판정 시험은 과거·미래 고정 시각으로 쓰고 sleep하지 않는다. 시험이 원장을 직접 고쳐 통과시키지 않는다 —
옛 문서 한 건(③)만 마이그레이션 시험처럼 미리 넣는다.

## 6. 구현 조각 크기 추정

| 파일 | 변경 | 순증(추정) |
|---|---|---|
| `src/db/campaigns.rs` (688줄) | `NodeWait`·`WaitKind`·`DeployCheck`·`CheckKind` 타입, 칸 3개, 형식 검증, `checkpoint` 전이 검증·`wait` 비움·`due_at` 채움 | +120 |
| `src/db/campaigns/stale.rs` (제안) | 노드 stale·열린 이슈 대조·`issue` wait 조회 | +170 |
| `src/db/campaigns/issue_sync.rs` | `deploy_check` 자동 완료 제외 두 곳 | +2 |
| `src/github/sync/open_issues.rs` (제안) | 열린 이슈 읽기·스냅숏 교체·`kv_meta` 시각 | +90 |
| `src/github/sync.rs` (giant) | 호출 한 줄과 `mod` 한 줄만 | +3 |
| `src/server/routes/campaigns.rs` | `list_with_live`·`get`에 `stale` 붙이기 | +25 |
| `migrations/postgres/0227_github_open_issues.sql` (제안) + `migrations/postgres/immutable-checksums.json`(생성) | 새 테이블 | +12 |

추정: prod 7파일, 순증 약 +420(상한 30파일·+1,500 안). 시험은 별도로 약 +350.
더 작게 가려면 열린 이슈 대조(`github_open_issues` 테이블·새 child·마이그레이션)를 뒤 조각으로 미루고
노드 stale만 먼저 낸다: 약 +300, 마이그레이션 0.

## 7. 지울 코디 도구와 대체 (목록만)

코디 도구는 이 저장소 밖에 있다. 제품 조각이 착지하고 47건이 노드 상태로 옮겨진 뒤, 별도 조각으로 지운다.
47건 이전은 저장소에 넣지 않는 일회성 PATCH 명령으로 한다(no-oneoff-migration-bloat).

| 지울 것 | 대체 |
|---|---|
| `verify.md` (확인 대기 목록) | `phase=deploy_check` 노드 + `checks` |
| `close-or-verify.txt` (닫을지 확인할지 목록) | `stale.nodes`의 `overdue`(deploy_check 기한 경과) |
| `issue_orphans` 소유 추론 휴리스틱 | `stale.open_issues_without_node` |
| HOLD/LAND_HOLD 자유문 조건 파싱(`hold_conditions`) | 노드 `wait` + `due_at`, 충족은 `stale.nodes`의 `wait_satisfied` |
| `verify-queue.tsv`·`verify_runner` 자체 큐 | 남긴다면 `deploy_check` 노드만 읽고 쓴다 |
| 착지 장부의 이슈 상태 칸 | 착지 장부는 조각 단위 기록으로만 남는다 |
