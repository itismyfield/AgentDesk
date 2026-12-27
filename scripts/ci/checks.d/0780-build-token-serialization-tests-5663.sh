if run_check contracts "Build token serialization tests (#5663)"; then
# The pinned toolchain is installed on first cargo use; on this shard that would be inside the build-token
# test and its "syncing channel updates" stderr would replace the token message it asserts on.
cargo --version >/dev/null
"$PYTHON" -m unittest tests.test_package_release
"$PYTHON" -m unittest tests.test_build_token_serialization_5663
fi
