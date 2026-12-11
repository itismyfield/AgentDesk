if run_check guards "Timeout policy regressions"; then
node --test policies/__tests__/timeouts.test.js
fi
