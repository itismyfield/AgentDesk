use std::{env, fs, path::Path};

fn main() {
    // The source checkout root (two levels above this manifest) for `runtime_layout::REPO_ROOT`.
    let manifest_dir = env::var("CARGO_MANIFEST_DIR").expect("cargo sets CARGO_MANIFEST_DIR");
    let repo_root = Path::new(&manifest_dir)
        .parent()
        .and_then(Path::parent)
        .expect("crates/adk-runtime sits two levels below the checkout root");
    println!("cargo:rustc-env=ADK_REPO_ROOT={}", repo_root.display());
    let migrations = repo_root.join("migrations/postgres");
    println!("cargo:rerun-if-changed={}", migrations.display());
    for entry in fs::read_dir(&migrations).into_iter().flatten().flatten() {
        println!("cargo:rerun-if-changed={}", entry.path().display());
    }
}
