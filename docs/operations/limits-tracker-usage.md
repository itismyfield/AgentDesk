# AI Limits Tracker usage rows

The dashboard keeps direct subscription and API quota separate from the AI Limits Tracker observation source. Collection is off by default. This implementation validates the versioned snapshot interchange format using synthetic XML and binary property lists. It does not identify a supported version of the application's raw sandbox file. Do not point it at that file.

## Opt in for a verified snapshot producer

On the designated macOS node, set `AGENTDESK_LIMITS_TRACKER_CONFIG_FILE` to the absolute path of a private JSON configuration. Unsetting it and restarting the daemon removes the collector from the node's maintenance schedule. The configuration and source paths must have no symlink components, live in owner-only directories (0700), and be regular single-link 0600 files owned by the daemon user. Each is read-only and limited to 64 KiB.

Set the JSON configuration keys `instance_id` (the exact registered cluster instance), `installation` (an opaque, generated UUID for the approved producer), `app_version` (the validated build tag supplied by the producer), `source_file` (an absolute local path), and `aliases`. Each alias has `provider` (`claude` or `codex`), `slot` (the producer's exact local lookup key), `account_number` (a display number from 1 to 9999), and a positive `binding_version`. Never copy credentials or provider identities into the mapping. Increase the version when reassigning a number to another slot or installation. Setting an alias alone cannot connect it to an execution profile.

The snapshot must explicitly declare `snapshotFormat` of `agentdesk.tracker.snapshot.v1`, `bundleId` of `com.jocoding.aiLimitsTracker`, and the configured `appVersion` and `installationId`. The approved producer supplies the normalized `menubar.lastKnownSnapshot` array. Each entry provides provider, its local `accountId` alias key, `capturedAtMillis`, and a list of `windows` with `windowKey` (`five_hour`, `weekly`, or Claude's `weekly_opus`), optional `remainingPct`, and optional `resetsAtMillis`. Missing utilization is not zero. Duplicate windows, future measurements, unsupported formats, and out-of-range percentages are not used. Other valid accounts remain visible.

The existing worker-local scheduler checks the source every 120 seconds on that instance, even when it is not the database leader. Missing, inaccessible, invalid, or unsupported sources report only a fixed failure code in maintenance status and never replicate a local path, plist, account ID, credential, or raw error. The adapter does not look for other files, consult the Keychain, or connect to CloudKit.

`GET /api/rate-limits` has two separate lists:

- `providers` contains AgentDesk profiles and their quota observations. The dashboard can use these rows for the existing automation meter. Use `source` to distinguish `direct_subscription`, `direct_api`, and a verified `ai_limits_tracker` observation; older direct observations may have no recorded source.
- `tracker_accounts` contains display-only rows. The provider and numerical account alias identify the display row, not a launch profile or a provider identity. These rows cannot enable switching, fallback selection, or quota deferrals. Antigravity still uses its own direct collector and remains display-only.

A usable, matched Tracker reading takes precedence through 1,800 seconds. A valid direct reading for the same binding is next, with the existing configurable stale duration (600 seconds by default). If neither is fresh, the newest accepted measurement can still appear as stale. Source failures and out-of-order measurements cannot extend a previous measurement. Timestamps on the API are Unix seconds. An absent reading is not zero usage, and a reset timestamp is not evidence of zero usage.

A deployment must not associate an app alias with an execution account based on list position, matching filenames, email guesses, or similar usage readings. Matching requires independent proof of the same provider subject and a current binding version; no such proof is gathered by this change. A Claude `7d Opus` window remains display-only unless corroborated by that same binding's direct `7d Fable` measurement at the same instant, reset, and value.
