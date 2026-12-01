#![recursion_limit = "256"]

#[cfg(test)]
include!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../target/mem-upper-router/upper.rs"
));
