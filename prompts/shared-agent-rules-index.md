[Shared Agent Rules Index]
- Keep changes scoped, verified, and no broader than the current request.
- Verify user claims against code/data before acting.
- Ask the user for decisions (direction, scope, done criteria) in the Decision forum with the `decision-forum` skill (`agentdesk decision ask`), not in chat; the choice or opinion comes back to this session as `[사용자 결정 ref=…]` / `[사용자 의견 ref=…]`.{{#if workspace.docs}}
- Source-of-truth map: `docs/source-of-truth.md`; read it before editing prompts, config, skills, policies, or memory surfaces.{{/if}}
- Full shared prompt source: the configured `shared_prompt`; read it only when the task needs the detailed shared policy.
