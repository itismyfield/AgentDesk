#Requires -Version 5.1
param(
    [Parameter(Mandatory)][ValidatePattern('^[a-f0-9]{40}$')][string]$Commit,
    [Parameter(Mandatory)][long]$Generation,
    [switch]$Activate
)
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$root = Join-Path $env:USERPROFILE '.adk\release'
$repo = "$root\workspaces\agentdesk"
$binary = "$root\bin\agentdesk.exe"
$task = 'AgentDeskWorker'
$target = 'x86_64-pc-windows-msvc'
$built = "$repo\target\$target\release-fast\agentdesk.exe"
$latest = "$root\runtime\windows-generation"

function Check($program, [string[]]$arguments) {
    & $program @arguments
    if ($LASTEXITCODE) { throw "$program failed ($LASTEXITCODE)" }
}
function Enter-Lock($name) {
    $mutex = [Threading.Mutex]::new($false, "Global\AgentDeskUpdate$name")
    try { $null = $mutex.WaitOne() } catch [Threading.AbandonedMutexException] {}
    $mutex
}
function Assert-Current {
    if ([long][IO.File]::ReadAllText($latest) -ne $Generation) { throw 'build superseded' }
}
function Build {
    Check python scripts\check_postgres_migration_checksums.py
    Assert-Current
    (Get-Process -Id $PID).PriorityClass = 'Idle'
    $info = [Diagnostics.ProcessStartInfo]::new('cargo.exe', "+1.94.1-$target build --locked --target-dir target --target $target --profile release-fast --bin agentdesk -j 8")
    $info.UseShellExecute = $false
    $info.WorkingDirectory = $repo
    $cargo = [Diagnostics.Process]::Start($info)
    try {
        while (!$cargo.WaitForExit(500)) { Assert-Current }
        if ($cargo.ExitCode) { throw "cargo failed ($($cargo.ExitCode))" }
    } finally {
        if (!$cargo.HasExited) { taskkill.exe /F /T /PID $cargo.Id; $cargo.WaitForExit() }
    }
    Assert-Current
    Check python @('scripts\release_source.py', 'seal', $built, $Commit, $target)
    Assert-Current
}
function Runtime {
    $id = Get-Content "$root\runtime\dcserver.pid" -ErrorAction SilentlyContinue
    if (!$id) { return }
    $p = Get-Process -Id $id -ErrorAction SilentlyContinue
    if ($p.Path -ne $binary) { return }
    $ports = Get-NetTCPConnection -OwningProcess $p.Id -State Listen -ErrorAction SilentlyContinue
    $health = $null
    foreach ($port in $ports.LocalPort) {
        $origin = "http://127.0.0.1:$port"
        try {
            $reply = Invoke-RestMethod "$origin/api/health/detail" -Headers @{ Origin = $origin } -TimeoutSec 3
        } catch {
            if ($_.Exception.Response.StatusCode -ne 503) { continue }
            try { $reply = $_.ErrorDetails.Message | ConvertFrom-Json } catch { continue }
            if ($reply.status -ne 'unhealthy') { continue }
        }
        if ([object]::Equals($reply.db, $true) -and [object]::Equals($reply.server_up, $true)) {
            $health = $reply
            break
        }
    }
    [pscustomobject]@{ Process = $p; Listening = [bool]$ports; Health = $health; Origin = $origin }
}
function Test-RunningBuild($health, $digest) {
    $build = $health.running_binary
    $build.source_sha -eq $Commit -and $build.binary_digest -eq $digest
}
function Test-Ready($health, $before = $health) {
    if (![object]::Equals($health.dashboard_required, $false) -and ![object]::Equals($health.dashboard, $true)) {
        return $false
    }
    if ($health.status -eq 'healthy') { return $true }
    $reasons = $health.degraded_reasons
    if ($health.status -ne 'degraded' -or $reasons -isnot [array] -or !$reasons.Count) { return $false }
    if ($before.status -ne 'degraded' -or $before.degraded_reasons -isnot [array]) { return $false }
    foreach ($reason in $reasons) {
        if ($reason -isnot [string] -or [string]::IsNullOrWhiteSpace($reason) -or $reason -cnotin $before.degraded_reasons) {
            return $false
        }
    }
    return $true
}
function Show-Intake($runtime) {
    if ($runtime.Health.status -eq 'degraded') { "Windows degraded reasons=$($runtime.Health.degraded_reasons -join ',')" }
    $origin = $runtime.Origin
    try {
        $cluster = Invoke-RestMethod "$origin/api/cluster/nodes" -Headers @{ Origin = $origin } -TimeoutSec 3
        $node = $cluster.nodes | Where-Object instance_id -CEQ $cluster.cluster.local_instance_id
        $caps = $node.capabilities
        $boot = $runtime.Health.boot_incarnation
        if (!$boot -or !$node.instance_id -or $node.status -ne 'online' -or $caps.running_build.boot_id -cne $boot) {
            return 'Windows intake claude/codex/agy unknown (current boot not online)'
        }
        $summary = foreach ($id in 'claude','codex','antigravity') {
            $name = $id -replace '^antigravity$', 'agy'
            if ($caps.intake_worker.enabled -and $caps.intake_worker.providers -contains $id) {
                "$name=ready"
            } else {
                $reason = $node.provider_readiness.providers.$id.failure
                if (!$reason) { $reason = if ($caps.intake_poller.$id) { 'not advertised' } else { 'no intake poll' } }
                "$name=missing($reason)"
            }
        }
        "Windows intake $summary"
    } catch { 'Windows intake claude/codex/agy unknown (cluster query failed)' }
}
function Start-Runtime {
    Enable-ScheduledTask -TaskName $task | Out-Null
    Start-ScheduledTask -TaskName $task
}
function Install-Assets {
    Check python @('scripts\install_runtime_assets.py', $repo, $root)
}
function Install {
    $digest = (Get-FileHash $built).Hash
    $source = Get-Content "$built.source.json" -Raw | ConvertFrom-Json
    if ($source.source_sha -ne $Commit -or $source.sha256 -ne $digest) { throw 'build mismatch' }
    $adapters = Join-Path $root 'acp-agents'
    $files = 'package.json','package-lock.json','.npmrc','verify.mjs'
    $current = Runtime
    $running = $current.Health
    if ((Test-RunningBuild $running $digest) -and (Test-Ready $running)) {
        $stale = $files | Where-Object {
            !(Test-Path "$adapters\$_") -or (Get-FileHash "$adapters\$_").Hash -ne (Get-FileHash "sidecars\acp-agents\$_").Hash
        }
        if (!$stale -and (Test-Path "$adapters\node_modules")) {
            Install-Assets
            return Show-Intake $current
        }
    }
    $cache = "$adapters.cache"
    $store = if (Test-Path $cache) { $cache } else { $adapters }
    $previous = if ($store -eq $cache) { Join-Path $cache "$Generation.old" } else { $cache }
    $hash = (Get-FileHash sidecars\acp-agents\package-lock.json).Hash
    $set = "$store\sets\$hash"
    $next = "$adapters.$Generation.new"
    New-Item -ItemType Directory -Path $next | Out-Null
    $files | ForEach-Object { Copy-Item "sidecars\acp-agents\$_" $next }
    if (Test-Path "$set\node_modules") {
        Check node @("$next\verify.mjs", $set)
    } else {
        Push-Location $next
        try { Check npm.cmd @('ci','--omit=dev','--omit=optional','--ignore-scripts','--no-audit','--no-fund') }
        finally { Pop-Location }
        Check node @("$next\verify.mjs", $next)
        New-Item -ItemType Directory -Path $set -Force | Out-Null
        Move-Item "$next\node_modules" $set
    }
    $saved = $null
    $old = "$binary.$Generation.old"
    $meta = "$binary.source.json"
    Copy-Item $built "$binary.new" -Force
    if (Test-Path $meta) { Copy-Item $meta "$old.source.json" }
    Assert-Current
    $wasRunning = (Get-ScheduledTask -TaskName $task).State -eq 'Running'
    $serving = $null
    Disable-ScheduledTask -TaskName $task | Out-Null
    try {
        $current = Runtime
        $before = $current.Health
        if ($current.Listening) {
            Check $binary restart-dcserver
        } elseif ($current) {
            $report = & $binary doctor --json | Out-String | ConvertFrom-Json
            $db = $report.checks | Where-Object id -eq postgres_connection
            if (!$db.evidence.missing_from_resolved -or (Runtime).Listening) { throw 'runtime still starting' }
            Stop-ScheduledTask -TaskName $task
        } elseif ($wasRunning) { throw 'runtime PID unavailable' }
        if ($current -and !$current.Process.HasExited -and !$current.Process.WaitForExit(30000)) { throw 'runtime still running' }
        [IO.File]::Replace("$binary.new", $binary, $old)
        Copy-Item "$built.source.json" $meta -Force
        if (Test-Path $adapters) {
            [IO.Directory]::Move($adapters, $previous)
            $saved = $previous
        }
        New-Item -ItemType Junction -Path "$next\node_modules" -Target "$cache\sets\$hash\node_modules" | Out-Null
        [IO.Directory]::Move($next, $adapters)
        Install-Assets
        Start-Runtime
        $deadline = (Get-Date).AddSeconds(120)
        do {
            $current = Runtime
            if (Test-RunningBuild $current.Health $digest) {
                $serving = $current.Health
                if ((Test-Ready $serving $before) -and (Get-Date) -lt $deadline) {
                    Remove-Item $old,"$old.source.json" -ErrorAction SilentlyContinue
                    return Show-Intake $current
                }
            }
            Start-Sleep 1
        } while ((Get-Date) -lt $deadline)
        if ($serving) {
            $dashboard = "dashboard_required=$($serving.dashboard_required) dashboard=$($serving.dashboard)"
            throw "health timeout (kept new runtime) status=$($serving.status) $dashboard reasons=$($serving.degraded_reasons -join ',')"
        }
        throw 'health timeout (no matching build with server and DB up)'
    } catch {
        if ($serving) { throw }
        if (Test-Path $old) {
            Disable-ScheduledTask -TaskName $task | Out-Null
            Stop-ScheduledTask -TaskName $task
            $failed = Runtime
            if ($failed -and !$failed.Process.HasExited) { $null = $failed.Process.WaitForExit(30000) }
            if (!(Test-Path $next)) { [IO.Directory]::Move($adapters, $next) }
            if ($saved) { [IO.Directory]::Move($saved, $adapters) }
            [IO.File]::Replace($old, $binary, "$binary.failed.$Generation")
            if (Test-Path "$old.source.json") { Copy-Item "$old.source.json" $meta -Force }
            else { Remove-Item $meta -ErrorAction SilentlyContinue }
        }
        Start-Runtime
        throw
    }
}
try {
    $gate = Enter-Lock Request
    try {
        if (!$Activate -and (!(Test-Path $latest) -or [long][IO.File]::ReadAllText($latest) -lt $Generation)) {
            [IO.File]::WriteAllText($latest, "$Generation")
        }
        Assert-Current
    } finally { $gate.ReleaseMutex() }
    $lock = Enter-Lock Runtime
    try {
        Assert-Current
        Set-Location $repo
        if ((git status --porcelain) -or $LASTEXITCODE) { throw 'dirty checkout' }
        if (!$Activate) {
            Check git @('fetch','--quiet','--no-tags','origin','main')
            Check git @('checkout','--quiet','--detach',$Commit)
        }
        if ((git rev-parse HEAD) -ne $Commit -or (git status --porcelain) -or $LASTEXITCODE) { throw 'dirty or wrong checkout' }
        $encoding = [Console]::OutputEncoding
        [Console]::OutputEncoding = [Text.Encoding]::UTF8
        try { $python = uv python find 3.12 --system --no-python-downloads 2>$null } catch { $python = $null }
        finally { [Console]::OutputEncoding = $encoding }
        if ($python -and !$LASTEXITCODE) { $env:PATH = "$(Split-Path -LiteralPath $python);$env:PATH" }
        if ($Activate) { Install } else { Build }
    } finally { $lock.ReleaseMutex() }
} catch { Write-Output ($_.Exception.Message -replace '[\r\n]+', ' '); exit 1 }
