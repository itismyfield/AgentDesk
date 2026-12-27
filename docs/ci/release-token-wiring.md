# Release Cargo wiring

Set one short hostname in `$ADK_REL/config/deploy-builder.txt` to restrict release source builds. Blank lines and comments are ignored. `AGENTDESK_DEPLOY_BUILD_ANYWHERE=1` bypasses the check.

The existing scanner in `tests/test_build_token_serialization_5663.py`
(`cargo_sites`, `release_cargo_sites`, `WiringTests`) remains a supplementary
repository inventory, including Makefile/install.sh's declared exceptions and
diagnostic-FD wiring. It runs in the contracts shard of `scripts/ci-script-checks.sh`.
