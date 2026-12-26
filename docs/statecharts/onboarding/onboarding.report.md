# Onboarding

Based on 8217105c6345026fd8f1cae9bbc9a571dfe7c9a8 and the changes for Refs #11514.

[State chart](onboarding.chart.mmd) · [Model](Onboarding.tla) · [Setup guide](../../onboarding.md)

The model tracks a single plan. A save represents committing the plan and reaching the follow-up steps. Interrupted work keeps its draft and channel checkpoint. Rechecking a saved plan leaves its write count unchanged. An edit starts another plan and invalidates the checks. The checks cover PostgreSQL, the selected provider login, engine availability and Discord permissions. The model abstracts partial filesystem writes, service startup and memory selection into these steps.

Only reading the matching reply advances to Observed. This is an external observation. The CLI reports the read command and keeps no receipt. A restart drops the observation. The model checks safety without assuming eventual availability of any external service. The expected result for Onboarding.cfg is no violations. The landing check supplies the TLC result.

## Deployment verification

Use separate clean macOS and Linux homes with no dashboard tab. For each provider, start with an empty runtime and a dedicated database. Read the CLI status, submit the private JSON, interrupt after saving the draft and resume. Choose memory, approve registration, check startup and send a unique question in the mapped test channel after deployment. Read messages after the question ID. Verify the provider bot identity, answer content and channel. Repeat the check on the second solo channel. Record only host, provider and message IDs.

| Provider | Login | Engine and first reply |
|---|---|---|
| Claude | claude auth login | Check the selected engine, reload the configuration and verify the Claude bot reply. |
| Codex | codex login | Recheck expired authentication, keep existing channel hosts and verify the Codex bot reply. |
| agy | agy login | Check Antigravity ACP registration and verify the bot reply in the dedicated agy test thread. |
| Thread | Inherits the parent | Verify that the parent and existing thread keep their host and role. |
