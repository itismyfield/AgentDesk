if run_check contracts "Path integrity check"; then
FAIL=0
if grep -n '/Users/\|/home/' Cargo.toml 2>/dev/null; then
  echo "ERROR: Absolute paths found in Cargo.toml"
  FAIL=1
fi

if [ "$FAIL" -ne 0 ]; then
  exit "$FAIL"
fi
fi
