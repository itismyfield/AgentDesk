#[cfg(unix)]
#[path = "queue_dispatch/canary_workspace_tests.rs"]
mod canary_workspace_tests;

#[path = "mailbox_finish/closed_actor_tests.rs"]
mod mailbox_closed_actor_tests;

#[cfg(unix)]
#[path = "../claude/herdr_turn/first_input/clear_held_tests.rs"]
mod claude_herdr_first_input_clear_held;

#[cfg(unix)]
#[path = "../claude/herdr_turn/first_input/hold_tests.rs"]
mod claude_herdr_first_input_hold;

#[cfg(unix)]
#[path = "../claude/herdr_turn/first_input/unproven_tests.rs"]
mod claude_herdr_first_input_unproven;

#[cfg(unix)]
#[path = "krx_claude_tests/herdr_first_input_tests.rs"]
mod herdr_first_input_tests;
