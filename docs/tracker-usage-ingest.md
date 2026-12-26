# AI Limits Tracker → AgentDesk

Run the adapter on the Mac that runs AI Limits Tracker. It needs Python 3.9+ and read access to that user's Tracker sandbox preferences. AgentDesk itself does not read the plist or receive any Tracker account identifiers or history.

1. Locate the app's preferences plist under its macOS sandbox (`~/Library/Containers/com.jocoding.aiLimitsTracker/Data/Library/Preferences/com.jocoding.aiLimitsTracker.plist` for the bundle ID recorded in #8584). It must contain the data key `menubar.lastKnownSnapshot`. If the file is not readable by the LaunchAgent, leave direct collection enabled; the adapter does not grant access or edit app preferences.
2. In a private directory outside the repository, create a JSON account map. Each key must be a real Tracker account ID from the snapshot's `providers` dictionary, not an email address or a provider ID. Each value is `[provider, profile_id]` with the matching AgentDesk profile ID. On a Mac whose Claude logins are managed by `cswap`, write every Claude row as `["claude", profile_id, number]`, where `number` is that account's `cswap list` number, and do not add a Claude `default` row (see [Claude default account](#claude-default-account)). Examples below are placeholders. Do not share the snapshot to configure this mapping.
3. If AgentDesk is on this Mac, use `--server http://127.0.0.1:8791` without a token file. The adapter also accepts `localhost` and `[::1]` for same-device collection. For a remote server (including another tailnet device), use its HTTPS origin and add `--token-file /absolute/private/path/to/agentdesk-api-token`. Put the configured `server.auth_token` in that separate user-owned file with permissions `0600`; never put the token itself in the plist or on the command line. An explicitly supplied local token file is also used.
4. Copy [the LaunchAgent template](../scripts/launchd/com.agentdesk.tracker-usage-ingest.plist) to `~/Library/LaunchAgents/com.agentdesk.tracker-usage-ingest.plist`. Replace the absolute Python, repository, app plist, and map paths. The template defaults to the same-device URL. Run the configured command once manually to verify it can read and send the snapshot, then load it with `launchctl bootstrap "gui/$(id -u)" "$HOME/Library/LaunchAgents/com.agentdesk.tracker-usage-ingest.plist"`. To disable it, use `launchctl bootout "gui/$(id -u)/com.agentdesk.tracker-usage-ingest"`.
   - On macOS, launchd blocks direct `python3` reads of the sandboxed Tracker plist (TCC): build a dedicated fixed-argument runner binary, grant Full Disk Access to that runner only (never to `python3` itself), and point `ProgramArguments` to that runner.

```json
{
  "TRACKER-ACCOUNT-A": ["claude", "account-1", 1],
  "TRACKER-ACCOUNT-B": ["claude", "account-2", 2],
  "TRACKER-ACCOUNT-C": ["claude", "account-3", 3],
  "TRACKER-ACCOUNT-D": ["codex", "default"]
}
```

## Claude default account

When any Claude row has a number, each run reads the active account number from `cswap status --json`, which checks at most that one account's usage, and reports that account's measurement twice: under its own profile ID and under `default`. Switching accounts with `cswap` therefore moves `default` on the next run without a map edit. Every numbered account keeps its own profile ID, so a reader that needs one particular account must use that ID and not `default`. If `cswap swap` or `cswap move` renumbers accounts, update the numbers in the map.

The `default` report names the account it came from in `source_profile_id`. When that name changes, the server replaces the previous account's usage in one write, even if the new account was sampled earlier. `default` is reported as unavailable only when `cswap` fails, the active account is not in the map, or that account has no valid sample.

The adapter runs `~/.local/bin/cswap`; pass `--cswap /absolute/path/to/cswap` if it is installed elsewhere. A map with both a numbered row and a fixed Claude `default` row is rejected, as are duplicate numbers. Without numbered rows `cswap` is not run, and a host with a single Claude login can keep `["claude", "default"]`. Codex rows never take a number.

The agent attempts collection at load and every 120 seconds. Claude Code and Codex snapshots keep the original account capture time, supported window names, remaining percentages, and reset times. Unsupported windows are not sent. If a mapped account's sample is missing, invalid, or at least 1,800 seconds old, the adapter reports it as unavailable; the server can immediately select direct collection for that profile without discarding the previous external measurement. This also works if the preferences file is unreadable or its format is unsupported. If the map, a required token, or the API is unavailable, no status can be reported and the server falls back once its last external sample expires. Reposts do not make old measurements newer. Antigravity is not collected by this adapter.

## Generic ingest API

Other collectors can send one account observation per `POST /api/rate-limits/ingest` to an AgentDesk instance with the admin API enabled. No Tracker fields or local paths are required. A local collector can POST without credentials when both the socket peer and the HTTP request authority are loopback. Browser and forwarded requests do not qualify: a dashboard session, `Origin`, or a tailnet peer is not proof of a direct local collector. Otherwise send the configured server bearer token over HTTPS (401 without it). A same-host reverse proxy must not forward this path after stripping forwarding metadata and rewriting the host to loopback; exclude the path or preserve forwarding metadata and require the server bearer token. Send JSON (maximum 4 KiB) with these fields:

| Field | Meaning |
| --- | --- |
| `provider`, `profile_id` | `claude` or `codex`, and the exact AgentDesk execution profile (including `default`). |
| `source_profile_id` | Optional, only with a measurement: the profile whose account was measured, when `profile_id` (such as `default`) can point to different accounts over time. A later observation with a different source replaces the stored measurement regardless of capture time. |
| `observed_at_millis` | UTC epoch milliseconds for this read attempt. Keep the collector and server clocks synchronized. |
| `captured_at_millis` | Original UTC timestamp of the actual measurement; do not advance it when retrying. |
| `windows` | An array of `{key, remaining_pct, resets_at_millis}`. Percentages range from 0 to 100. Use null for unknown readings or resets. At least one window must be measured. |
| `available: false` | For a confirmed source failure, omit both `captured_at_millis` and `windows`. The last measurement remains intact. |

The session and weekly window keys are `session` (5h) and `weekly` (7d); Claude accepts `weekly_opus` and `weekly_fable` as aliases for one `weekly_fable` (7d Fable) window. If both arrive, a measured window wins; if equally measured or both unknown, `weekly_fable` wins. Repeated identical keys are rejected. A remaining percentage of zero is measured exhaustion, not missing data. A valid write or harmless replay returns 204; an unauthorized request returns 401. The API rejects malformed or expired observations and timestamps more than 30 seconds ahead of the server. Capture time must never exceed observation time. Only a later observation can update availability. A newer read of the same measurement can restore availability but not extend its 30-minute lifetime. The existing direct poller keeps its 120-second cadence and its Claude 429 backoff, so a direct sample is available at fallback if the provider login works. Claude turn summaries use the newest available direct or external sample within 15 minutes. External reports win ties within the same second. Codex turn summaries and retry decisions still use direct collection only. The direct source retains its 600-second base freshness and existing policy overrides. Check `source`, `stale` and `captured_at_millis` on `GET /api/rate-limits` to see which account measurement was selected.
