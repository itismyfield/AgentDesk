# Health Port Unification Checklist

AgentDesk prompt/skill/memory assets should follow these rules after the `/api/discord/send` route was folded into the main axum API:

- [x] Do not hardcode port `8798` in prompts, skills, docs, or memory notes.
- [x] Use the active `server.port` value for local API calls such as `http://127.0.0.1:<port>/api/discord/send`.
- [x] Do not reference `AGENTDESK_HEALTH_PORT`; the separate health listener no longer exists.
- [x] Use `credential/command_bot_token` and `credential/notify_bot_token` as the bot-token source for agent-to-agent routing.
- [x] Treat every bot token as restart-scoped: utility clients, provider runtime tokens and gateway sessions all read it at dcserver startup.
- [x] Treat `/api/health` and `/api/discord/send` as endpoints on the same axum server.

## Bot Token Rotation Procedure

1. Write the new token to its source: `credential/command_bot_token` or `credential/notify_bot_token` for the utility bots, `discord.bots.<name>.token` in `config/agentdesk.yaml` or `credential/<name>_bot_token` for a provider bot. Startup moves a legacy `credential/announce_bot_token` to `credential/command_bot_token`; a different file already at the new name wins and the old file stays. Do not paste token values into logs or issue comments.
2. Restart dcserver after active turns have drained:

   ```bash
   agentdesk restart-dcserver
   ```

## Verification (2026-03-23)

- `/api/health` on 8791: 200 OK, healthy
- `/api/discord/send` on 8791: `{"ok": true}` (channel:example-channel)
- `/api/discord/send-dm` on 8791: responded with a Discord-level restriction at the time. This endpoint was later removed in #8813.
- `AGENTDESK_HEALTH_PORT` removed from both LaunchAgent plists
- Bot tokens: all code paths use `credential::read_bot_token()`, no yaml token dependency
