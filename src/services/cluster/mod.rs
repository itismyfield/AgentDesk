//! Cluster-level coordination primitives for the AgentDesk multi-node
//! Discord control plane. Phase 2 of intake-node-routing
//! (docs/design/intake-node-routing.md).
//!
//! Today this module hosts only `intake_routing` — pure decision logic
//! that picks a `target_instance_id` (or "stay local") for a given
//! Discord intake message based on the agent's
//! `preferred_intake_node_labels` and the live `worker_nodes` snapshot.
//! Phase 3 will add the worker-side polling loop in a sibling submodule.

pub mod agent_execution_node;
pub mod attachment_transfer;
pub mod capability_routing;
pub mod dispatch_hooks;
pub mod execution_capacity;
pub mod execution_requirements;
#[cfg(test)]
pub(crate) mod input_fallback;
pub mod input_fallback_config;
#[cfg(test)]
pub(crate) mod intake_preflight;
pub mod intake_router_hook;
pub(crate) mod intake_routing;
pub mod intake_routing_config;
pub mod intake_routing_telemetry;
pub mod intake_turn;
pub mod intake_worker;
pub mod intake_worker_capabilities;
pub mod machine_resources;
/// Runner-node registry and leader coordination.
pub mod node_registry;
pub(crate) mod pre_accept_sweep;
pub mod readiness;
pub mod registry_adapter_sink;
pub mod relay_producer_registry;
pub mod routing_constraint;
pub mod session_discovery;
pub mod session_matcher;
pub mod session_registry;
/// Session owner routing helpers.
pub mod session_routing;
pub mod stream_relay;
pub mod task_claims;
pub mod watcher_supervisor;

#[cfg(test)]
mod snapshot_tests;
