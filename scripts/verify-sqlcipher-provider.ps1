param([Parameter(Mandatory)][string]$Report)
$ErrorActionPreference = 'Stop'

$pin = Get-Content -LiteralPath (Join-Path $PSScriptRoot 'openssl-source.json') -Raw | ConvertFrom-Json
$workload = Get-Content -LiteralPath $Report -Raw | ConvertFrom-Json
$encrypted = @($workload.workloads | Where-Object { $_.mode -eq 'encrypted' })
if ($workload.status -ne 'passed' -or $encrypted.Count -ne 1 -or
    $encrypted[0].cipher_provider_version -cnotlike "OpenSSL $($pin.version) *") {
    throw "The encrypted SQLCipher workload must pass and report the pinned OpenSSL $($pin.version)"
}
Write-Output ('Verified SQLCipher runtime provider: ' + $encrypted[0].cipher_provider_version)
