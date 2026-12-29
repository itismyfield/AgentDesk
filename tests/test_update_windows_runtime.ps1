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
function Start-ScheduledTask { Set-Content "$root/runtime/dcserver.pid" 7 }
function Stop-ScheduledTask {}
function Get-Process { @{ Path = $binary; Id = 7; HasExited = $true } }
function Get-NetTCPConnection { @{ LocalPort = 9000 } }
function Invoke-RestMethod($url) {
    if ($url -eq 'http://127.0.0.1:9000/api/health/detail') {
        return @{ status = 'healthy'; running_binary = @{source_sha = $Commit; binary_digest = $digest}; boot_incarnation = 'now' }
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

$Commit = 'a' * 40
$Generation = 2
$files = 'package.json','package-lock.json','.npmrc','verify.mjs'
$failures = @{rollback = 'asset failure'; download = 'download failed'; verify = 'not pinned'}
foreach ($case in 'upgrade','rollback','install','download','verify') {
    $root = (New-Item -ItemType Directory -Path "$Work/$case").FullName
    $binary = "$root/agentdesk.exe"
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
        $bootId = 'now'
        try {
            $output = Install
            if ($failures[$case]) { throw "accepted $case failure" }
        } catch { if ($_.Exception.Message -ne $failures[$case]) { throw } }
        $expected = if ($failures[$case]) { 'old' } else { 'new' }
        foreach ($file in @($binary, "$active/node_modules/version") + ($files | ForEach-Object { "$active/$_" })) {
            if ((Get-Content $file) -ne $expected) { throw "$file did not switch to $expected" }
        }
        if ($case -eq 'upgrade') {
            if ("$output" -notmatch 'claude=missing\(cli_missing\).*codex=missing.*agy=ready') { throw "wrong node report: $output" }
            $providers = 'claude','codex','antigravity'
            if ("$(Install)" -notmatch 'claude=ready codex=ready agy=ready') { throw 'missing unchanged report' }
            $bootId = 'previous'
            if ("$(Install)" -notmatch 'unknown') { throw 'accepted previous boot' }
        }
        if ($case -eq 'install' -and "$output" -notmatch 'cluster query failed') { throw 'missing query failure' }
        "PASS $case"
    } finally { Pop-Location }
}
