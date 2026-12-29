#Requires -Version 5.1
param(
    [Parameter(Mandatory)][ValidatePattern('^[a-f0-9]{40}$')][string]$Commit,
    [Parameter(Mandatory)][long]$Generation,
    [switch]$Activate
)
$ErrorActionPreference = 'Stop'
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
            $health = Invoke-RestMethod "$origin/api/health/detail" -Headers @{ Origin = $origin } -TimeoutSec 3
            if ($health.status -eq 'healthy') { break }
        } catch {}
    }
    [pscustomobject]@{ Process = $p; Listening = [bool]$ports; Health = $health }
}
function Start-Runtime {
    Enable-ScheduledTask -TaskName $task | Out-Null
    Start-ScheduledTask -TaskName $task
}
function Install {
    $digest = (Get-FileHash $built).Hash
    $source = Get-Content "$built.source.json" -Raw | ConvertFrom-Json
    if ($source.source_sha -ne $Commit -or $source.sha256 -ne $digest) { throw 'build mismatch' }
    $running = (Runtime).Health
    if ($running.status -eq 'healthy' -and $running.running_binary.source_sha -eq $Commit -and $running.running_binary.binary_digest -eq $digest) { return }
    $adapters = "$root\acp-agents"
    $set = "$adapters\sets\$((Get-FileHash sidecars\acp-agents\package-lock.json).Hash)"
    if (!(Test-Path $set)) {
        $stage = "$set.$Generation"
        New-Item -ItemType Directory -Path $stage -Force | Out-Null
        'package.json','package-lock.json','.npmrc' | ForEach-Object { Copy-Item "sidecars\acp-agents\$_" $stage }
        Push-Location $stage
        Check npm.cmd @('ci','--omit=dev','--omit=optional','--ignore-scripts','--no-audit','--no-fund')
        Pop-Location
        Check node @('sidecars\acp-agents\verify.mjs', $stage)
        Move-Item $stage $set
    }
    $old = "$binary.$Generation.old"
    $meta = "$binary.source.json"
    Copy-Item $built "$binary.new" -Force
    if (Test-Path $meta) { Copy-Item $meta "$old.source.json" }
    Assert-Current
    $wasRunning = (Get-ScheduledTask -TaskName $task).State -eq 'Running'
    Disable-ScheduledTask -TaskName $task | Out-Null
    try {
        $current = Runtime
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
        $link = "$adapters\node_modules"
        if (Test-Path $link) {
            if ((Get-Item $link).Attributes -band [IO.FileAttributes]::ReparsePoint) { [IO.Directory]::Delete($link) }
            else { Move-Item $link "$link.$Generation.old" }
        }
        New-Item -ItemType Junction -Path $link -Target "$set\node_modules" | Out-Null
        Check python @('scripts\install_runtime_assets.py', $repo, $root)
        Start-Runtime
        $deadline = (Get-Date).AddSeconds(120)
        do {
            $health = (Runtime).Health
            if ($health.status -eq 'healthy' -and $health.running_binary.binary_digest -eq $digest -and (Get-Date) -lt $deadline) {
                Remove-Item $old,"$old.source.json" -ErrorAction SilentlyContinue
                return
            }
            Start-Sleep 1
        } while ((Get-Date) -lt $deadline)
        throw 'health timeout'
    } catch {
        try {
            if (Test-Path $old) {
                Disable-ScheduledTask -TaskName $task | Out-Null
                Stop-ScheduledTask -TaskName $task
                $failed = Runtime
                if ($failed -and !$failed.Process.HasExited) { $null = $failed.Process.WaitForExit(30000) }
                [IO.File]::Replace($old, $binary, "$binary.failed.$Generation")
                if (Test-Path "$old.source.json") { Copy-Item "$old.source.json" $meta -Force }
                else { Remove-Item $meta -ErrorAction SilentlyContinue }
            }
        } finally { Start-Runtime }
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
} catch { Write-Output $_.Exception.Message; exit 1 }
