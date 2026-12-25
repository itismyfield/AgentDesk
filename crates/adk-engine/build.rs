use std::{env, fs, path::Path};

fn main() {
    // `sqlx::migrate!` in the engine's tests embeds the migrations two levels above this manifest.
    let manifest_dir = env::var("CARGO_MANIFEST_DIR").expect("cargo sets CARGO_MANIFEST_DIR");
    let migrations = Path::new(&manifest_dir).join("../../migrations/postgres");
    println!("cargo:rerun-if-changed={}", migrations.display());
    for entry in fs::read_dir(&migrations).into_iter().flatten().flatten() {
        println!("cargo:rerun-if-changed={}", entry.path().display());
    }
}
