# Dashboard response types

Rust response DTOs own the wire contract. Keep requests, WebSocket events and turn statistics outside these bindings. When adding a same-server response, return the serializable DTO directly, derive `ts_rs::TS` under `cfg(test)`, and register the endpoint in its owning crate's `dashboard_contract` module. The derivation is a dev-dependency; nested types and optional/nullable fields follow the serialized wire shape. JavaScript represents JSON integers as numbers.

Regenerate from any checkout with `bash scripts/generate-dashboard-types.sh`. Commit the changed files under `dashboard/src/api/generated/`. The workspace's Rust test compares the checked-in declarations against ts-rs without writing them, including when a Rust change does not touch the dashboard.

Pass `generatedResponse("ResponseName")` to the HTTP client for local typed responses. Keep runtime parsers when aggregating external data or converting and validating values. A schema for a validated projection does not define the underlying server type. Remaining unconverted calls use `requestUnchecked` and are counted by the existing ratchet. The checked-in bindings alone cannot validate responses from a different server version.
