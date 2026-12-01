fn main() {
    let member = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let root = member.parent().unwrap().parent().unwrap();
    println!("cargo:rustc-env=CARGO_MANIFEST_DIR={}", root.display());
}
