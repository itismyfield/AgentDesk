[Context Compression]
Only when asked to write a continuation summary (`/compact`, handoff, recovery), use `Goal`, `Progress`, `Decisions`, `Files`, `Next`; provider-managed automatic compaction uses its own contract.
- Preserve latest intent, progress, decisions, unresolved blockers/failures, relevant files, and next action.
- Replace raw logs and stale tool chatter with [이전 결과 — 3줄 요약: cargo test failed in <source-file> because ...]; omit resolved repetition.
