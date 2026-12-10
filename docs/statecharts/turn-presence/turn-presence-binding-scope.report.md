# Presence scope of config bindings that do not run

The retired-provider gate judged a binding by its slot key as well as by the provider it names, so a `qwen` slot that names `claude` was stopped. At the same time the presence supervisor watched every confirmed turn-mode channel. The channel of a stopped binding resolved no session and stayed Unknown, with a periodic notice and a degraded health reason. One predicate now decides whether a binding runs: its provider must be a catalog provider. The supervised set and the health projection are filtered once by that predicate, and a channel worker ends once its channel leaves that set.

## TLC 1.7.4 results

| Configuration | Result | Observation |
|---|---|---|
| [Before](TurnPresenceBindingScopeBefore.cfg) | FAIL as expected | A retired slot key stops a binding whose provider runs (`ProviderDecidesRetirement`). A confirmed channel of a stopped binding is observed Unknown and reported (`NoStoppedBindingInHealth`), and its worker keeps logging and typing (`NoStoppedBindingHeartbeat`). |
| [Fixed](TurnPresenceBindingScopeFixed.cfg) | PASS | Only the provider decides retirement. Health and worker heartbeats name only running bindings, and a running confirmed binding stays watched. |

`Reconfigure` covers a config reload and a provider server brought back. In both, the next read of the supervised set follows the current config. `Leave` is the supervision check at the top of both worker loops.

Turn mode confirms only channels the writer policy owns. Those are numeric-id bindings and their threads (`services/tui_o/channel_policy.rs:186`, `services/tui_o/turn_mode.rs:82`), so a name-only binding never enters the supervised set.

## Model transitions and code

Paths are relative to `src/`.

| Transition or predicate | Code location |
|---|---|
| `Runs` | `config/retired_providers.rs:16` `binding_runs` judges the binding's own `provider`, else its slot key, against the provider catalog. `:25` `channel_binding_stopped` holds when every binding of a channel is stopped. |
| `Runs` consumers | Boot warning `config/retired_providers.rs:46` from `bootstrap.rs:104`. Registered bindings `services/channel_roles.rs:43`. Presence binding fallback `services/discord/turn_presence/activity/unbound/live.rs:123`. DM default agent `services/discord/agentdesk_config.rs:230`. |
| `Confirm` | `services/discord/runtime_bootstrap.rs:343` at boot and `services/discord/runtime_bootstrap/o_writer_host.rs:472` at pane adoption. Single-channel registration at `services/discord/router/intake_dispatch.rs:578` and `:607`, `services/discord/turn_finalizer/completion_admission.rs:150`, `services/discord/recovery_engine/herdr_before_start_restart.rs:40`, and `services/discord/tui_direct_pending_start/turn_retirement/claude.rs:262`. |
| `Supervised` | `services/discord/turn_presence/supervisor.rs:117` combines turn mode with `channel_binding_stopped` over the live config. `:109` `registered` feeds the worker spawn loop at `:357` and each tick at `:466`. `:406` `still_supervised` ends the observe (`:413`) and typing (`:424`) loops of a worker whose channel left the set. |
| `HealthUnknown` | `services/discord/turn_presence/unknown_notice.rs:431` filters snapshots by the same predicate. `services/discord/health/presence_unknown.rs:14` projects them into the health reasons. |
