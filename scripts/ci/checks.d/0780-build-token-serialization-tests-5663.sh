if run_check contracts2 "Build token serialization tests (#5663)"; then
# The pinned toolchain is installed on first cargo use; on this shard that would be inside the build-token
# test and its "syncing channel updates" stderr would replace the token message it asserts on.
cargo --version >/dev/null
"$PYTHON" -m unittest tests.test_package_release
# Observe executed Cargo calls; the older scanner remains a repository inventory.
"$PYTHON" scripts/check_release_token_wiring.py
"$PYTHON" -m unittest tests.test_release_token_wiring
"$PYTHON" -m unittest tests.test_build_token_serialization_5663
fi
