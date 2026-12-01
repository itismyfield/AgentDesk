//! DL `turn_presence` 시험 중 `all(test, unix)` 사슬인 것을 ROOT binary에서 돌리는 host. `#[path]` 선언만 둔다.

#[path = "turn_presence/activity_tests.rs"]
mod activity_tests;

#[path = "turn_presence/activity/tail_switch_unbound_tests.rs"]
mod tail_switch_unbound_tests;
