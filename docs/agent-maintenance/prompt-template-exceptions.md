# Prompt text that stays in Rust

System prompt wording belongs in `prompts/*.md`; Rust supplies bindings and the
`<adk:...>` frames (`PromptSection` in
`src/services/response_sanitizer.rs`). The entries below stay in Rust
because code depends on their exact text (#8690).

| Text | Where | Why it stays |
| --- | --- | --- |
| Conversation restore: previous-session reference, restored-pairs heading, `RESTORE_END` | `src/services/chat/prompt/channel_recent_context.rs`, `src/adk_chat_lib.rs` | The restored block has an 8,000-character limit. `render_bounded_context` subtracts the length of `RESTORE_END` from the budget for the previous-session reference and drops the oldest pairs until the rendered text fits. The marker also ends the restored text before the user's request. |
| Memento anchors: `ANCHOR_CONTEXT_START`, `ANCHOR_CONTEXT_POLICY`, `ANCHOR_CONTEXT_END`, `[ANCHOR MEMORY]` | `src/domain/memory.rs`, `src/services/memory/memento_anchor.rs` | `memento_anchor.rs` renders `[ANCHOR MEMORY]` from `anchors.permanent[]`. `src/server/routes/prompt_audit/projection.rs`, `src/server/routes/prompt_audit/anchors.rs`, and `src/services/agy_acp/wire.rs` match these exact strings in saved prompts and system-prompt sections, so an edited template would break audit projection and section diffing. Keep global write guidance (`workspace=""`, `agentId=default`) in `prompts/proactive-memory-guidance.md` per the [memory scope policy](../memory-scope.md). |
| Runtime guide header: `RUNTIME_GUIDE_HEADER` (`[AgentDesk Runtime Guide]`) | `src/services/response_sanitizer.rs`, inserted by `src/services/chat/prompt/runtime_guide.rs` | `src/server/routes/prompt_audit/projection.rs` finds the guide in saved prompts by its frame and this line, because the manifest does not store the guide text. The header also counts toward the guide's 2,000-character limit in `runtime_guide/templates.rs`, and `scripts/prompt_eval/assembler.py` rebuilds the section with the same line. |
| Codex authority sentence: `These instructions are authoritative for this turn. ...` | `src/services/codex.rs` (`compose_codex_developer_instructions`) | It is appended after the whole prompt is assembled, outside every section frame, so it must not depend on an installed template. No code matches its text any more. |
| Shared knowledge header: `[Shared Agent Knowledge]` | `src/services/chat/prompt/shared_memory.rs` (`load_shared_knowledge`) | `src/services/tui_prompt_dedupe/synthetic_prompt.rs` and `scripts/e2e/tui_relay/clear_fresh_session.py` recognize an injected prompt by this exact first line. The body is the operator's file. |

When you add an entry, name the code that depends on the exact text. If nothing
does, move the wording to `prompts/`.
