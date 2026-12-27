if run_check contracts "D4-B acceptance manifest (#5340)"; then
"$PYTHON" scripts/check_hosted_s3_d4b_manifest.py --structure-only
"$PYTHON" -m unittest tests.test_hosted_s3_d4b_manifest
fi
