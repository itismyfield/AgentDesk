if run_check contracts "Legacy restart replay activation validator (#5925)"; then
"$PYTHON" -m unittest tests.test_check_p5925_activation
fi
