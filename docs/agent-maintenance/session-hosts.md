# Session hosts

## Choose an engine

On Linux and macOS, onboarding checks hc and rex. With one usable engine, onboarding selects it. With two, it asks which to use, showing the saved choice or hc first. With neither installed, review the installation command before approving it. hc uses its installer on both systems. rex uses a per-user server installer on Linux and its desktop app on macOS.

Use `agentdesk doctor` to check availability on the execution node. Configure hc under `session_hosts.herdr_core` and rex under `session_hosts.rex`. Each endpoint needs an execution node and an absolute socket path. See the [example configuration](../../agentdesk.example.yaml).

Only one engine can have a `default_endpoint`. Explicit channel assignments take priority. A new thread inherits its parent’s choice. Use `/terminal` on an idle channel to change engines. Restart the server after changing the host assignments.

Finish active sessions before changing a socket, renaming an endpoint or removing an engine. If a channel reports a host mismatch, its undelivered input is retained. End the old session on the original host and keep its socket reachable so the server can verify the exit. Restart with the new assignment, then resend the message once. If the old socket is unreachable, restore access to it first.

The same check applies if startup stopped after AgentDesk recorded the terminal and its process. For an ACP session, let pending deliveries finish and wait for its tools to exit. If startup stopped before the terminal was recorded, restore the previous assignment on the original node and restart there so AgentDesk can check the launch before you change hosts again.

## Roll back across the Herdr removal

The current server ignores the retired `session_hosts.herdr` section. An older server counts its `default_endpoint` alongside the hc and rex defaults and rejects multiple defaults.

1. Finish active sessions and stop the server before switching versions.
2. Restore the configuration saved for the older version. If restoring the Herdr default by hand, remove the hc and rex defaults first. If keeping hc or rex as the default, remove the Herdr default before starting any older node. Check that the remaining default names an endpoint in its own section.
3. Start the older version and open fresh sessions. Keep a single default across all three sections while versions are mixed.

## Check a stalled session

1. Verify that the recorded node owns the channel and can reach its configured socket. A lost connection leaves the process state unknown.
2. Check the session identity and execution nonce before stopping a process. AgentDesk checks the owner, endpoint and process evidence before reattaching or terminating a session. Externally owned sessions retain their own termination authority.
3. Check writer readiness and pending input before resending a message. Claude and Codex publish from their recorded sources. agy uses ACP. A delivery with an uncertain outcome needs reconciliation before another attempt.

An old terminal record can remain in storage. A new message uses the current host assignment. Leave the original evidence in place.

## Control admission and termination

The server reads `ADK_HOSTED_ADMISSION` at startup. Setting it to `off` stops admission. When the server sees `hosted/admission-off` under the runtime root, admission stays stopped until the file is removed and the server restarts. A failed check of that file blocks the current operation.

To disable cancellation or termination explicitly, set `runtime.session_cancel_enabled` or `runtime.session_terminate_enabled` to `false`. Missing settings leave the operation available subject to its normal authorization checks. A termination veto also blocks automatic expiry.

## Investigate repeated launches

The server reuses the login shell search path for its lifetime. If a credential helper still runs each time a shell starts, check the launcher and the shell startup scripts for that account. Where the credential manager supports it, load the value once into the private parent process and pass it only to authorized children. Restart that parent after rotation. Keep credentials out of command arguments, files and logs.

Claude writes its latest settings and quota when it updates the status line. A quiet window can leave an older record. Check its timestamp before using it to diagnose a settings change.
