#Requires -Version 5.1
[CmdletBinding(SupportsShouldProcess = $true)]
param(
    [ValidatePattern('^[A-Za-z0-9_.-]+$')]
    [string]$TaskName = 'AgentDeskWorker',
    [ValidatePattern('^[A-Za-z0-9][A-Za-z0-9_.-]*$')]
    [string]$DatabaseSshAlias,
    [ValidateRange(1024, 65535)]
    [int]$DatabaseLocalPort = 15433,
    [switch]$FindDatabaseLocalPort,
    [ValidateRange(1, 65535)]
    [int]$DatabaseRemotePort = 5432,
    [ValidatePattern('^(\[[0-9A-Fa-f:.]+\]|[A-Za-z0-9][A-Za-z0-9.-]*)$')]
    [string]$DatabaseRemoteHost = '127.0.0.1',
    [switch]$Start
)

$ErrorActionPreference = 'Stop'
if ($FindDatabaseLocalPort) {
    for ($port = $DatabaseLocalPort; $port -le 65535; $port++) {
        $probe = [Net.Sockets.TcpListener]::new([Net.IPAddress]::Loopback, $port)
        try {
            $probe.ExclusiveAddressUse = $true
            $probe.Start()
            return $port
        } catch [Net.Sockets.SocketException] {
            if ($_.Exception.SocketErrorCode -notin 'AddressAlreadyInUse', 'AccessDenied') { throw }
        } finally { $probe.Stop() }
    }
    throw 'No available database tunnel port.'
}
if ($env:OS -ne 'Windows_NT') { throw 'This installer requires Windows Task Scheduler.' }
# Direct execution avoids a launcher process and preserves Task Scheduler's
# process lifetime/exit status. The runtime uses its existing per-user layout.
$runtimeRoot = Join-Path $env:USERPROFILE '.adk\release'
$binary = Join-Path $runtimeRoot 'bin\agentdesk.exe'
$configuration = Join-Path $runtimeRoot 'config\agentdesk.yaml'
foreach ($file in @($binary, $configuration)) {
    if (-not (Test-Path -LiteralPath $file -PathType Leaf)) { throw "Required runtime file is missing: $file" }
}
foreach ($scope in @('User', 'Machine')) {
    $override = [Environment]::GetEnvironmentVariable('AGENTDESK_ROOT_DIR', $scope)
    if ($override -and [IO.Path]::GetFullPath($override) -ne [IO.Path]::GetFullPath($runtimeRoot)) {
        throw 'AGENTDESK_ROOT_DIR overrides the standard per-user runtime. Resolve that conflict before installing this task.'
    }
    if ([Environment]::GetEnvironmentVariable('AGENTDESK_CONFIG', $scope)) {
        throw 'AGENTDESK_CONFIG overrides config discovery. Resolve that conflict before installing this task.'
    }
}
function Resolve-AccountSid([string]$Name) {
    [Security.Principal.NTAccount]::new($Name).Translate([Security.Principal.SecurityIdentifier]).Value
}
$user = [Security.Principal.WindowsIdentity]::GetCurrent()
$principal = New-ScheduledTaskPrincipal -UserId $user.User.Value -LogonType Interactive -RunLevel Limited
$trigger = @(
    New-ScheduledTaskTrigger -AtLogOn -User $user.Name
    New-ScheduledTaskTrigger -Once -At (Get-Date) -RepetitionInterval (New-TimeSpan -Minutes 5)
)
# Cap consecutive failures at roughly sixteen hours of one-minute retries.
$restartAttemptLimit = 999
$restartInterval = New-TimeSpan -Minutes 1
$settings = New-ScheduledTaskSettingsSet -StartWhenAvailable -RestartCount $restartAttemptLimit `
    -RestartInterval $restartInterval -ExecutionTimeLimit ([TimeSpan]::Zero) `
    -MultipleInstances IgnoreNew -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries

function Install-OwnedTask {
    param([string]$Name, $Action, [string]$Description, $LegacyAction)
    $existing = Get-ScheduledTask -TaskName $Name -TaskPath '\' -ErrorAction SilentlyContinue
    if ($existing) {
        $storedOwner = $existing.Principal.UserId
        if ($storedOwner -notmatch '^S-1-|[\\@]') {
            $definition = [xml](Export-ScheduledTask -TaskName $Name -TaskPath '\')
            $storedOwner = $definition.Task.Principals.Principal.UserId
        }
        if ($storedOwner -match '[\\@]') { $storedOwner = Resolve-AccountSid $storedOwner }
        if ($storedOwner -ne $user.User.Value) {
            throw "Task $Name belongs to another principal."
        }
        $current = $existing.Actions[0]
        $matchesAction = $current.Execute -eq $Action.Execute
        if ($LegacyAction) {
            $previous = [string]$current.Arguments
            if ($matchesAction -and $previous.StartsWith($encodedPrefix, [StringComparison]::Ordinal)) {
                try {
                    $bytes = [Convert]::FromBase64String($previous.Substring($encodedPrefix.Length))
                    $previous = [Text.Encoding]::Unicode.GetString($bytes)
                } catch [FormatException] { $matchesAction = $false }
                $expected = $command
            } else {
                $matchesAction = $current.Execute -eq $LegacyAction.Execute
                $expected = $LegacyAction.Arguments
            }
            $matchesAction = $matchesAction -and $previous -cmatch ' -L 127\.0\.0\.1:([1-9][0-9]{3,4}):' -and
                [int]$Matches[1] -ge 1024 -and [int]$Matches[1] -le 65535 -and
                [string]::Equals($previous.Replace($Matches[0], " -L 127.0.0.1:${DatabaseLocalPort}:"), $expected)
        }
        if ($existing.Actions.Count -ne 1 -or !$matchesAction) {
            throw "Task $Name already runs a different command."
        }
        if ($LegacyAction -and [int]$Matches[1] -ne $DatabaseLocalPort) {
            $worker = Get-ScheduledTask -TaskName $TaskName -TaskPath '\' -ErrorAction SilentlyContinue
            if ($existing.State -in 'Running','Queued' -or $worker.State -in 'Running','Queued') {
                throw "Stop the runner and tunnel first, set database.port to $DatabaseLocalPort in agentdesk.yaml, then register again with -Start."
            }
            Write-Warning "Set database.port to $DatabaseLocalPort in agentdesk.yaml before starting the runner. Registration does not change it."
        }
    }
    if ($PSCmdlet.ShouldProcess($Name, 'Register current-user runtime task')) {
        Register-ScheduledTask -TaskName $Name -Action $Action -Principal $principal `
            -Trigger $trigger -Settings $settings -Description $Description -Force | Out-Null
    }
}

if ($DatabaseSshAlias) {
    $ssh = (Get-Command ssh.exe -CommandType Application -ErrorAction Stop).Source
    $tailscale = (Get-Command tailscale.exe -CommandType Application -ErrorAction Stop).Source
    $powershell = (Get-Command powershell.exe -CommandType Application -ErrorAction Stop).Source
    $tunnelName = "$TaskName-DatabaseTunnel"
    # Three unanswered probes detect a dead tunnel within about 45 seconds.
    $keepAliveIntervalSeconds = 15
    $keepAliveMissLimit = 3
    $arguments = "-N -T -o BatchMode=yes -o StrictHostKeyChecking=yes -o ExitOnForwardFailure=yes -o ServerAliveInterval=$keepAliveIntervalSeconds -o ServerAliveCountMax=$keepAliveMissLimit -L 127.0.0.1:${DatabaseLocalPort}:${DatabaseRemoteHost}:${DatabaseRemotePort} $DatabaseSshAlias"
    $legacy = New-ScheduledTaskAction -Execute $ssh -Argument $arguments -WorkingDirectory $env:USERPROFILE
    $tunnel = {
        param($tailscale, $ssh, $options)
        $env:TAILSCALE_BE_CLI = '1'
        $sshArgs = $options.Split(' ')
        while ($true) {
            try {
                $state = & $tailscale status --json 2>$null | ConvertFrom-Json -ErrorAction Stop
                if ($LASTEXITCODE -eq 0 -and $state.BackendState -eq 'Running' -and [object]::Equals($state.Self.Online, $true)) {
                    & $ssh -o ConnectTimeout=15 @sshArgs
                }
            } catch { Write-Warning 'Database tunnel unavailable. Retrying.' }
            Start-Sleep -Seconds 5
        }
    }
    $command = "& { $tunnel } '$($tailscale.Replace("'", "''"))' '$($ssh.Replace("'", "''"))' '$arguments'"
    $encoded = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($command))
    $encodedPrefix = '-NoProfile -NonInteractive -WindowStyle Hidden -EncodedCommand '
    $action = New-ScheduledTaskAction -Execute $powershell -WorkingDirectory $env:USERPROFILE `
        -Argument "$encodedPrefix$encoded"
    Install-OwnedTask $tunnelName $action 'AgentDesk PostgreSQL tunnel; waits for Tailscale and reconnects using the pinned SSH host.' $legacy
    if ($Start -and $PSCmdlet.ShouldProcess($tunnelName, 'Start database tunnel')) { Start-ScheduledTask -TaskName $tunnelName }
}
$action = New-ScheduledTaskAction -Execute $binary -Argument 'dcserver' -WorkingDirectory $runtimeRoot
Install-OwnedTask $TaskName $action 'AgentDesk runtime under the signed-in user. Requires an interactive logon; credentials remain in the user profile.'
if ($Start -and $PSCmdlet.ShouldProcess($TaskName, 'Start AgentDesk runtime')) { Start-ScheduledTask -TaskName $TaskName }
Write-Output "Runtime task: $TaskName; user: $($user.Name); root: $runtimeRoot"
