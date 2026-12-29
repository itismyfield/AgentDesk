#[cfg(unix)]
#[path = "watch/activity/unbound/dormancy_tests.rs"]
mod dormancy_tests;

#[cfg(unix)]
#[path = "watch/activity/unbound/live_owner_tests.rs"]
mod owner_tests;

#[cfg(unix)]
#[path = "watch/activity/unbound/stale_binding_tests.rs"]
mod stale_binding_tests;

#[cfg(unix)]
#[path = "watch/activity/unbound/legacy_divergence_tests.rs"]
mod legacy_divergence_tests;

#[cfg(unix)]
#[path = "watch/activity/unbound/superseded_measurement_tests.rs"]
mod superseded_measurement_tests;

#[cfg(unix)]
#[path = "watch/supervisor_tests.rs"]
mod supervisor_tests;

#[cfg(unix)]
#[path = "watch/activity/unbound/live_review_tests.rs"]
mod live_review_tests;

#[cfg(unix)]
#[path = "watch/activity/unbound/hosted_bound_tests.rs"]
mod hosted_bound_tests;
