<#
.SYNOPSIS
    T70 Windows Authenticode signing & RFC 3161 trusted timestamp hook.
    NEVER embeds or generates production private keys. When signing credentials are absent,
    exits non-zero with explicit UNSIGNED_CANDIDATE status so unsigned packages can never be
    misrepresented as signed releases.
#>
param(
    [Parameter(Mandatory = $true)]
    [string[]]$TargetFiles,
    [string]$TimestampServer = 'http://timestamp.digicert.com',
    [string]$PfxPath = $env:BROWSORY_SIGNING_PFX_PATH,
    [string]$PfxPassword = $env:BROWSORY_SIGNING_PFX_PASSWORD
)

$ErrorActionPreference = 'Stop'

if ([string]::IsNullOrWhiteSpace($PfxPath) -or [string]::IsNullOrWhiteSpace($PfxPassword)) {
    Write-Output 'UNSIGNED_CANDIDATE: BROWSORY_SIGNING_PFX_PATH or BROWSORY_SIGNING_PFX_PASSWORD not configured.'
    exit 2
}

if (-not (Test-Path -LiteralPath $PfxPath -PathType Leaf)) {
    throw "Signing certificate file not found: $PfxPath"
}

$signtool = Get-Command signtool.exe -ErrorAction SilentlyContinue
if (-not $signtool) {
    throw 'signtool.exe not found in PATH; install Windows SDK Signing Tools.'
}

foreach ($file in $TargetFiles) {
    if (-not (Test-Path -LiteralPath $file -PathType Leaf)) {
        throw "Target file does not exist: $file"
    }
    & $signtool.Source sign /fd SHA256 /tr $TimestampServer /td SHA256 /f $PfxPath /p $PfxPassword $file
    if ($LASTEXITCODE -ne 0) {
        throw "Authenticode signing failed for $file (exit $LASTEXITCODE)"
    }
    & $signtool.Source verify /pa /tw $file
    if ($LASTEXITCODE -ne 0) {
        throw "Authenticode verification failed for $file (exit $LASTEXITCODE)"
    }
}

Write-Output ('SIGNED_AND_TIMESTAMPED: ' + ($TargetFiles -join ', '))
