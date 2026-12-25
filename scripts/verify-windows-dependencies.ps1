param(
    [Parameter(Mandatory)][string]$AuditJson,
    [Parameter(Mandatory)][string]$OutputJson
)
$ErrorActionPreference = 'Stop'
$audit = Get-Content -LiteralPath $AuditJson -Raw -Encoding UTF8 | ConvertFrom-Json
if ($null -eq $audit.warnings -or $null -eq $audit.vulnerabilities.count) {
    throw 'Invalid cargo-audit report'
}
$target = 'x86_64-pc-windows-msvc'
$tree = @(cargo tree --locked --manifest-path "$PSScriptRoot/../src-tauri/Cargo.toml" --target $target --features tauri/custom-protocol --edges normal,build,dev --prefix none --format '{p}')
if ($LASTEXITCODE -ne 0) { throw 'Failed to resolve Windows dependencies' }
$packages = @{}
foreach ($line in $tree) {
    if ($line -notmatch '^([a-zA-Z0-9_-]+) v([^ ]+)') { throw "Unexpected cargo tree row: $line" }
    $packages["$($Matches[1])@$($Matches[2])"] = $true
}
if (-not ($packages.Keys -like 'browsory@*')) { throw 'Missing Windows application root' }
$warnings = @(foreach ($group in $audit.warnings.PSObject.Properties) {
    foreach ($item in $group.Value) {
        if (-not $item.package.name -or -not $item.package.version) { throw 'Missing warning package' }
        $key = "$($item.package.name)@$($item.package.version)"
        [pscustomobject]@{
            package = $key
            category = $group.Name
            advisory = $item.advisory.id
            in_windows_tree = $packages.ContainsKey($key)
        }
    }
})
$active = @($warnings | Where-Object { $_.in_windows_tree })
[pscustomobject]@{
    target = $target
    features = 'tauri/custom-protocol'
    edges = 'normal,build,dev'
    packages = $packages.Count
    vulnerabilities = $audit.vulnerabilities.count
    windows_warnings = $active.Count
    lock_warnings = $warnings
} | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $OutputJson -Encoding UTF8
if ($audit.vulnerabilities.count -ne 0 -or $active.Count -or ($warnings.category -contains 'yanked')) {
    throw "Dependency audit failed for $target. See $OutputJson"
}
