param([Parameter(Mandatory)][string]$Work)
$ErrorActionPreference = 'Stop'
$script = (Resolve-Path "$PSScriptRoot/../scripts/update-windows-runtime.ps1").Path
$program = [Management.Automation.Language.Parser]::ParseFile($script, [ref]$null, [ref]$null)
foreach ($statement in $program.EndBlock.Statements) {
    if ($statement -is [Management.Automation.Language.FunctionDefinitionAst]) {
        . ([scriptblock]::Create($statement.Extent.Text))
    }
}
function Get-ScheduledTask { @{ State = 'Ready' } }
function Disable-ScheduledTask {}
function Enable-ScheduledTask {}
function Start-ScheduledTask {
    $script:bootId = $script:incarnation = [guid]::NewGuid().ToString()
    Set-Content "$root/runtime/dcserver.pid" 7
}
function Stop-ScheduledTask {}
function Get-Process { @{ Path = $binary; Id = 7; HasExited = $true } }
function Get-Date { $script:now }
function Start-Sleep { $script:now = $script:now.AddSeconds(60) }
function Get-NetTCPConnection { @{ LocalPort = 9000 }, @{ LocalPort = 9001 } }
function Invoke-RestMethod($url) {
    if ($url -eq 'http://127.0.0.1:9001/api/health/detail') { return @{} }
    if ($url -eq 'http://127.0.0.1:9000/api/health/detail') {
        if ($case -eq 'offline' -or ($case -eq 'regression' -and $now -gt $start)) { throw 'connection refused' }
        $reasons = @()
        if ($case -in 'halted','regression') { $reasons += 'tui_o:halted:123' }
        if ($case -eq 'regression' -and (Get-Content $binary) -eq 'new') { $reasons += 'db_slow' }
        $source = if (Test-Path "$binary.source.json") { Get-Content "$binary.source.json" -Raw | ConvertFrom-Json }
        $build = @{source_sha = $source.source_sha; binary_digest = (Get-FileHash $binary).Hash}
        if ($case -eq 'wrongDigest') { $build.binary_digest = '0' * 64 }
        if ($case -eq 'wrongCommit') { $build.source_sha = '0' * 40 }
        return @{
            status = if ($reasons) { 'degraded' } else { 'healthy' }
            degraded_reasons = $reasons; server_up = $true; db = $true; dashboard_required = $false
            running_binary = $build; boot_incarnation = $incarnation
        }
    }
    if ($url -ne 'http://127.0.0.1:9000/api/cluster/nodes') { throw 'unexpected endpoint' }
    if ($case -eq 'install') { throw 'cluster offline' }
    @{ cluster = @{local_instance_id = 'self'}; nodes = @(
        @{ instance_id = 'peer'; status = 'online'; capabilities = @{intake_worker = @{providers = 'claude','codex','antigravity'}} }
        @{ instance_id = 'self'; status = 'online'; capabilities = @{running_build = @{boot_id = $bootId}
            intake_worker = @{enabled = $true; providers = $providers}}
            provider_readiness = @{providers = @{claude = @{failure = 'cli_missing'}}} }
    ) }
}
if ($IsLinux) {
    function New-Item($ItemType, $Path, $Target, [switch]$Force) {
        if ($ItemType -eq 'Junction') {
            return Microsoft.PowerShell.Management\New-Item -ItemType SymbolicLink -Path $Path -Target ($Target -replace '\\','/')
        }
        Microsoft.PowerShell.Management\New-Item @PSBoundParameters
    }
}
function npm.cmd {
    if ($case -eq 'download') { throw 'download failed' }
    if ($case -ne 'install') { throw 'cache miss' }
    New-Item -ItemType Directory -Path node_modules | Out-Null
    Copy-Item package.json node_modules/version
}
function node($verify, $dir) {
    if ((Get-Content "$(Split-Path $verify)/package.json") -ne (Get-Content "$dir/node_modules/version")) { throw 'not pinned' }
}
function python { if ($case -eq 'rollback') { throw 'asset failure' } }

$Generation = 2
$files = 'package.json','package-lock.json','.npmrc','verify.mjs'
$failures = @{rollback = 'asset failure'; download = 'download failed'; verify = 'not pinned'
    offline = 'health timeout*'; wrongDigest = 'health timeout*'; wrongCommit = 'health timeout*'
    regression = 'health timeout*db_slow*'}
foreach ($case in 'upgrade','rollback','install','download','verify','offline','halted','regression','wrongDigest','wrongCommit') {
    $Commit = 'a' * 40
    $start = $now = [datetime]::UtcNow
    $root = (New-Item -ItemType Directory -Path "$Work/$case").FullName
    $binary = "$root/agentdesk.exe"
    Set-Alias -Name $binary -Value Stop-ScheduledTask
    $built = "$root/build"
    $latest = "$root/runtime/windows-generation"
    $active = "$root/acp-agents"
    New-Item -ItemType Directory -Path "$root/runtime","$active","$root/sidecars/acp-agents" | Out-Null
    Set-Content $latest $Generation
    Set-Content $binary old
    Set-Content $built new
    $digest = (Get-FileHash $built).Hash
    @{source_sha=$Commit; sha256=$digest} | ConvertTo-Json | Set-Content "$built.source.json"
    Push-Location $root
    try {
        foreach ($file in $files) {
            Set-Content "$active/$file" old
            Set-Content "sidecars/acp-agents/$file" new
        }
        if ($case -eq 'rollback') {
            New-Item -ItemType Directory -Path "$active/sets/old/node_modules" | Out-Null
            New-Item -ItemType Junction -Path "$active/node_modules" -Target "$active/sets/old/node_modules" | Out-Null
        } else { New-Item -ItemType Directory -Path "$active/node_modules" | Out-Null }
        Set-Content "$active/node_modules/version" old
        if ($case -notin 'install','download') {
            $set = "$active/sets/$((Get-FileHash sidecars/acp-agents/package-lock.json).Hash)"
            New-Item -ItemType Directory -Path "$set/node_modules" | Out-Null
            Set-Content "$set/node_modules/version" $(if ($case -eq 'verify') { 'wrong' } else { 'new' })
        }
        $providers = 'antigravity'
        if ($case -in 'halted','regression') { Start-Runtime }
        try {
            $output = Install
            if ($failures[$case]) { throw "accepted $case failure" }
        } catch { if (!$failures[$case] -or $_.Exception.Message -notlike $failures[$case]) { throw } }
        $expected = if ($failures[$case] -and $case -ne 'regression') { 'old' } else { 'new' }
        foreach ($file in @($binary, "$active/node_modules/version") + ($files | ForEach-Object { "$active/$_" })) {
            if ((Get-Content $file) -ne $expected) { throw "$file did not switch to $expected" }
        }
        if ($case -eq 'upgrade') {
            if ("$output" -notmatch 'claude=missing\(cli_missing\).*codex=missing.*agy=ready') { throw "wrong node report: $output" }
            $providers = 'claude','codex','antigravity'
            if ("$(Install)" -notmatch 'claude=ready codex=ready agy=ready') { throw 'missing unchanged report' }
            $bootId = 'previous'
            if ("$(Install)" -notmatch 'unknown') { throw 'accepted previous boot' }
            $Commit = 'b' * 40
            @{source_sha=$Commit; sha256=$digest} | ConvertTo-Json | Set-Content "$built.source.json"
            $null = Install
            if ((Get-Content "$binary.source.json" -Raw | ConvertFrom-Json).source_sha -ne $Commit) { throw 'skipped different commit' }
        }
        if ($case -eq 'halted') {
            $original = (Runtime).Health.boot_incarnation
            if ("$output" -notmatch 'tui_o:halted:123' -or "$(Install)" -notmatch 'agy=ready') { throw 'missing degraded report' }
            if ((Runtime).Health.boot_incarnation -ne $original) { throw 'restarted unchanged runtime' }
        }
        if ($case -eq 'install' -and "$output" -notmatch 'cluster query failed') { throw 'missing query failure' }
        "PASS $case"
    } finally { Pop-Location }
}
