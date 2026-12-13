if run_check contracts2 "Maintainability audit"; then
mkdir -p target
# The default stdout format is the YAML artifact; --check findings go to stderr.
"$PYTHON" scripts/audit_maintainability.py --check > target/maintainability-audit.yaml
echo "Wrote target/maintainability-audit.yaml"
fi
