if run_check contracts "Landing regeneration contracts"; then
"$PYTHON" -m unittest -v tests.test_landing_regeneration
fi
