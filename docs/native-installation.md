# Native installation reference

Use the [Quick Start](../README.md#quick-start) for a first install. This page
covers manual downloads, starting a dashboard from an archive, and optional
operator tasks. The archive contains the binary, dashboard, and runtime assets;
keep them together.

## Release archives

| System | Archive |
| --- | --- |
| macOS (Apple Silicon) | `agentdesk-darwin-aarch64.tar.gz` |
| Windows (x86_64) | `agentdesk-windows-x86_64.zip` |
| Linux (x86_64) | `agentdesk-linux-x86_64.tar.gz` |

Download the archive and `checksums.txt` from the **same** stable
[GitHub release](https://github.com/itismyfield/AgentDesk/releases). Do not
extract or run the download until verification succeeds.

On Apple Silicon, the macOS installer requires the matching archive from a stable release.
Intel Macs build from source at the stable tag; if there is no stable release,
the macOS installer builds from the repository’s main branch. A release lookup
error, a missing expected asset, or a checksum mismatch stops installation
instead of switching to a source build.

The Linux x86_64 installer needs Bash, Python 3.9 or later, curl, tar, GNU mv,
and either sha256sum or shasum. It verifies the archive before extracting it
into a new or empty directory and prints the next commands. It does not build
from source automatically.

### Verify a Windows archive

In PowerShell, open the directory containing both downloads:

```powershell
$archive = 'agentdesk-windows-x86_64.zip'
$name = [regex]::Escape($archive)
$rows = @(Get-Content -LiteralPath 'checksums.txt' -ErrorAction Stop | Where-Object { $_ -cmatch "\s+${name}$" })
if ($rows.Count -ne 1 -or $rows[0] -cnotmatch "^[0-9a-fA-F]{64}  ${name}$") {
    throw "Missing, duplicate, or invalid checksum for $archive"
}
if ((Get-FileHash -LiteralPath $archive -Algorithm SHA256 -ErrorAction Stop).Hash -ine $rows[0].Substring(0, 64)) {
    throw "Archive checksum verification failed"
}
```

If it returns without error, continue with
[Windows extraction](../README.md#windows-and-linux-native-runtime).
When **joining an existing cluster** rather than starting a new installation,
use [Windows runner setup](onboarding.md#windows-acp-and-runner-join).

### Verify a Linux archive manually

The Linux installer already does this. For a manual download, run the
following in Bash from the directory with the archive and checksum file:

```bash
archive=agentdesk-linux-x86_64.tar.gz
if ! checksum=$(awk -v archive="$archive" '$2 == archive { row = $0; count++ } END { if (count != 1) exit 1; print row }' checksums.txt) ||
   ! printf '%s\n' "$checksum" | sha256sum --strict --check -; then
  echo "Archive checksum verification failed" >&2
  exit 1
fi
```

Only after it passes, extract into a new directory. Change to the directory
with `agentdesk` and `dashboard`, then set `AGENTDESK_ROOT_DIR` to that
directory with `export AGENTDESK_ROOT_DIR="$PWD"`.

## Start the dashboard from an archive

1. On Linux or Windows, use the directory and runtime-root setting from
   [Quick Start](../README.md#windows-and-linux-native-runtime). Run the commands
   below from that directory. Set the same root in every new shell.
2. For the dashboard-first path on a fresh install, create
   `config/agentdesk.yaml` under that root. Copy only the `database` section
   from the [example configuration](../agentdesk.example.yaml); enable it and
   set the host, port, database name, user and authentication for your dedicated
   database. Keep the server on loopback. Restrict the config file to your OS
   account (mode 0600 on Unix, a private ACL on Windows) before saving any
   password. Do not replace an existing config. Unset an unrelated
   `DATABASE_URL` so it cannot select another database.
3. Start the server in the foreground. Use `./agentdesk dcserver` on Linux or
   `.\agentdesk.exe dcserver` in PowerShell. Leave this terminal open.
4. In a second shell, set the same runtime root and run `./agentdesk dashboard`
   or `.\agentdesk.exe dashboard`. This prints the local URL and opens it when
   the session has a supported graphical display. If you are connecting from
   another machine, use [authenticated remote access](operations/remote-dashboard-auth.md)
   rather than exposing the local setup page.
5. Continue at [Connect your bot](../README.md#connect-your-bot). If setup asks
   for a restart after saving the bot settings, stop the foreground server and
   start it again with the same root. For service registration or setup without
   a browser, use the [onboarding guide](onboarding.md).

## Source builds

If no archive is published for your target, use the repository’s Rust
toolchain and Node version in [.nvmrc](../.nvmrc). A source build for the web
wizard needs the dashboard as well as the binary. Follow
[Build and inspect](ci/release-packaging.md#build-and-inspect) on the target
platform. On Windows, use Git Bash for the shell script. For the extracted
package, `.\agentdesk.exe onboarding` in PowerShell reports setup progress.

The macOS installer also needs Python 3 and curl. For a binary install it
needs tar and a SHA-256 tool; for a source build it needs Git, the Rust
toolchain, Xcode Command Line Tools, and the project’s Node.js version with
npm. The [compiler cache](ci/sccache-setup.md) is optional.

## Optional macOS Dawn jobs

Dawn LaunchDaemons schedule separately installed observability skills. They
are not the per-user AgentDesk service and are not needed for the first reply.
From a trusted repository checkout, inspect prerequisites and current status
without installing anything:

```sh
python3 scripts/manage_dawn_launchdaemons.py preflight
python3 scripts/manage_dawn_launchdaemons.py status
```

Use `--skills-root` if the skills are outside the default search roots.
The [manager](../scripts/manage_dawn_launchdaemons.py) supports `sudoers` to
preview its privilege rule. Have an administrator review the proposed rule,
job files and chosen account before `bootstrap`: it installs a sudoers drop-in
and registers the selected jobs. `install` refreshes the jobs; `uninstall`
removes the selected jobs. Neither is part of installing the chat service.
