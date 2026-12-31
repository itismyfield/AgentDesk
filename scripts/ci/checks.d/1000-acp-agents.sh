if run_check cargo "Pinned ACP adapters"; then
# self-test-inputs: sidecars/acp-agents/** .nvmrc scripts/lib/deploy_assets.sh scripts/lib/deploy_source.sh scripts/wsl-follow-release.sh scripts/package_release.py tests/test_package_release.py
  npm exec --yes --package="node@$(cat .nvmrc)" --call 'bash sidecars/acp-agents/tests/install.sh'
fi
