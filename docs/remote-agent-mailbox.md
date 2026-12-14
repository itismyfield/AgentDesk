# Remote mailbox pilot

The mailbox is off when `remote_agents` is absent or empty. Enable it only after the Dot owner has installed the private plugin, authorized a mailbox, and verified that event-triggered tool writes are available to the account. This feature does not supply an identity provider, open a listener, publish a plugin, or send historic Discord messages.

Use one new guild text channel without an existing local role, alias, Herdr/tmux binding, O writer, session, or queued input. Configure the Discord bot to permit this channel and explicitly authorize the humans using it. All-users mode does not grant mailbox access. Threads, DMs, bots, webhooks, quoted replies, and attachments are not accepted.

```yaml
remote_agents:
  bindings:
    - channel_id: 100000000000000001
      ingress_bot_user_id: 100000000000000002
      service: dot
      peer: pilot
  peers:
    pilot:
      subject: example-identity-provider-subject
      mailbox_id: dot-pilot
      home_node: example-leader-node
      callback_host: callbacks.example.org
  oauth:
    resource: https://mailbox.example.org/api/integrations/remote-agent/mcp
    issuer: https://identity.example.org
    introspection_url: https://identity.example.org/oauth/introspect
    client_id: agentdesk-mailbox-introspection
    client_secret_env: REMOTE_AGENT_INTROSPECTION_SECRET
```

Apply configuration by restarting. The named home node must be the leader to send wakeups. A standalone server uses `single-node`. Publish only the MCP resource and its protected-resource metadata through your HTTPS reverse proxy, without weakening AgentDesk's existing peer controls. The identity provider must support OAuth authorization code with PKCE, bind access tokens to the exact resource, and report active status, issuer, audience, subject, expiration and granted scopes on authenticated token introspection. Use a dedicated introspection credential from the named protected environment, not a value in YAML. The private subscription file stores the short-lived subscriber token alongside the signing key so the worker can recheck authorization before each wakeup, including after restart. Neither secret belongs in YAML or the request table. Do not log OAuth bodies or callback URLs.

The plugin subscribes to `request.created` for the configured mailbox using `remote_mailbox:subscribe`. The event carries an opaque request ID. The owner can authorize `remote_mailbox:read` and `remote_mailbox:reply` for the read and reply tools. Tell the Dot to read that one request and return reply text only. A callback must pass a fresh signed challenge at an approved public HTTPS destination. Moving the home node requires a new verified subscription.

Discord ingress commits before wakeup. After a channel is restored to local use, a confirmed remote delivery stays excluded from local input and catch-up. The first reply or deadline owns one outbox notice for the original channel and bot. A removed peer cannot accept a reply; its pending request times out. A removed channel or bot is never replaced with another target. The deadline is ten minutes; durable request bodies are pruned after seven days, independently of normal outbox retention. If Discord acceptance stays uncertain beyond the nonce retry window, the worker preserves the unresolved outcome and generic redrive will not send it again.

Official contracts: [MCP Events](https://developers.openai.com/plugins/build/mcp-events) and [plugin OAuth](https://developers.openai.com/plugins/build/auth).
