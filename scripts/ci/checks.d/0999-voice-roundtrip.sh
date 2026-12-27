if run_check cargo "Voice gateway roundtrip"; then
# self-test-inputs: sidecars/voice/**
  npm exec --yes --package=node@24.17.0 --call 'npm --prefix sidecars/voice ci --ignore-scripts --no-audit --no-fund && npm --prefix sidecars/voice test'
fi
