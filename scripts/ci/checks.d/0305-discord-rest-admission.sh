if run_check guards "Discord REST admission (#10742)"; then
"$PYTHON" scripts/check_discord_rest_admission.py --self-test
"$PYTHON" scripts/check_discord_rest_admission.py
fi
