if run_check guards "Rust dependency advisories"; then
bash scripts/ci/check-rust-advisories.sh --pr
fi
