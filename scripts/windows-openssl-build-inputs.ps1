param([string]$GitHubEnvironmentFile)
$ErrorActionPreference = 'Stop'

$openssl = Join-Path (Split-Path -Parent $PSScriptRoot) 'src-tauri/openssl'
& (Join-Path $PSScriptRoot 'verify-openssl-paths.ps1') -OpenSslDirectory $openssl | Out-Host
$fingerprint = (Get-FileHash -LiteralPath (Join-Path $openssl 'provenance.json') -Algorithm SHA256).Hash
$flags = @($env:LIBSQLITE3_FLAGS -split '\s+' | Where-Object { $_ -and $_ -notlike '-DBROWSORY_OPENSSL_INPUT_*' })
$inputs = [ordered]@{
    X86_64_PC_WINDOWS_MSVC_OPENSSL_LIB_DIR = Join-Path $openssl 'lib'
    X86_64_PC_WINDOWS_MSVC_OPENSSL_INCLUDE_DIR = Join-Path $openssl 'include'
    # libsqlite3-sys watches these flags, including when a library at the same path changes.
    LIBSQLITE3_FLAGS = ($flags + "-DBROWSORY_OPENSSL_INPUT_$fingerprint") -join ' '
}
if ($GitHubEnvironmentFile) {
    $lines = $inputs.GetEnumerator() | ForEach-Object { "$($_.Key)=$($_.Value)" }
    [IO.File]::AppendAllLines($GitHubEnvironmentFile, [string[]]$lines, [Text.UTF8Encoding]::new($false))
} else {
    $inputs
}
