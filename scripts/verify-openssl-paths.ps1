param(
    [string]$Executable,
    [string]$Installer,
    [string]$OpenSslDirectory
)
$ErrorActionPreference = 'Stop'
$workspace = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..'))
if (-not $OpenSslDirectory) { $OpenSslDirectory = Join-Path $workspace 'src-tauri/openssl' }
$provenancePath = Join-Path $OpenSslDirectory 'provenance.json'
$provenance = Get-Content -LiteralPath $provenancePath -Raw | ConvertFrom-Json
$sourcePin = Get-Content -LiteralPath (Join-Path $PSScriptRoot 'openssl-source.json') -Raw | ConvertFrom-Json
if ($provenance.version -cne $sourcePin.version -or
    $provenance.source_sha256 -cne $sourcePin.source_sha256 -or
    $provenance.upstream_release -cne $sourcePin.upstream_release) {
    throw 'Bundled OpenSSL provenance differs from the pinned upstream release'
}
foreach ($library in 'libcrypto.lib', 'libssl.lib') {
    $actual = (Get-FileHash -LiteralPath (Join-Path $OpenSslDirectory "lib/$library") -Algorithm SHA256).Hash
    if ($actual -ne $provenance.libraries.$library) {
        throw "Bundled OpenSSL $library differs from its recorded build hash"
    }
}
$versionHeader = Get-Content -LiteralPath (Join-Path $OpenSslDirectory 'include/openssl/opensslv.h') -Raw
$version = [regex]::Match($versionHeader, '(?m)^\s*#\s*define\s+OPENSSL_VERSION_STR\s+"([^"]+)"')
if (-not $version.Success -or $version.Groups[1].Value -ne $provenance.version) {
    throw 'Bundled OpenSSL header version differs from its provenance record'
}
$files = @(
    (Join-Path $OpenSslDirectory 'lib/libcrypto.lib'),
    (Join-Path $OpenSslDirectory 'lib/libssl.lib')
)
if ($Executable) { $files += [IO.Path]::GetFullPath($Executable) }

$pathPattern = '(?i)(?<![A-Z0-9])[A-Z]:\\[A-Z0-9._ ()-]{1,100}(?:\\[A-Z0-9._ ()-]{1,100})+'
$encodedPathPattern = '(?i)[A-Z]\?3\?2[A-Z][A-Z0-9_]*\?2'
function Assert-NoAbsoluteWindowsPath([byte[]]$Bytes, [string]$Label) {
    $ascii = [Text.Encoding]::ASCII.GetString($bytes)
    $utf16 = [Text.Encoding]::Unicode.GetString($bytes)
    $matches = [regex]::Matches($ascii, $pathPattern).Count + [regex]::Matches($utf16, $pathPattern).Count
    $matches += [regex]::Matches($ascii, $encodedPathPattern).Count + [regex]::Matches($utf16, $encodedPathPattern).Count
    if ($matches -gt 0) { throw "Binary contains $matches absolute Windows or MSVC-encoded path string(s): $Label" }
    Write-Output ("No absolute Windows paths found: " + $Label)
}

foreach ($path in $files) {
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { throw "Binary path check input is missing: $path" }
    Assert-NoAbsoluteWindowsPath ([IO.File]::ReadAllBytes($path)) ([IO.Path]::GetFileName($path))
}

if ($Installer) {
    $archive = (Resolve-Path -LiteralPath $Installer).Path
    $sevenZip = Get-Command 7z.exe -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1 -ExpandProperty Source
    if (-not $sevenZip) { $sevenZip = Join-Path $env:ProgramFiles '7-Zip/7z.exe' }
    if (-not (Test-Path -LiteralPath $sevenZip -PathType Leaf)) {
        throw '7-Zip is required to scan the NSIS stub and decompressed installer contents'
    }
    $entries = & $sevenZip l -slt $archive
    if ($LASTEXITCODE -ne 0 -or $entries -cnotcontains 'Type = Nsis') { throw 'Could not list the NSIS installer' }
    $stubEntry = @($entries | Where-Object { $_ -match '^Embedded Stub Size = [0-9]+$' })
    if ($stubEntry.Count -ne 1) { throw 'Could not locate the uncompressed NSIS stub' }
    $stubSize = [int]($stubEntry[0] -replace '^Embedded Stub Size = ', '')
    if ($stubSize -lt 256 -or $stubSize -ge (Get-Item -LiteralPath $archive).Length) {
        throw 'Unexpected NSIS stub size'
    }
    $reader = [IO.BinaryReader]::new([IO.File]::OpenRead($archive))
    try { $stub = $reader.ReadBytes($stubSize) } finally { $reader.Dispose() }
    if ($stub.Length -ne $stubSize) { throw 'NSIS stub is truncated' }
    Assert-NoAbsoluteWindowsPath $stub 'NSIS stub'

    $separator = [Array]::IndexOf($entries, '----------')
    if ($separator -lt 0) { throw 'Could not locate the NSIS entry list' }
    $names = $entries | Select-Object -Skip ($separator + 1) | Where-Object { $_ -like 'Path = *' }
    Assert-NoAbsoluteWindowsPath ([Text.Encoding]::ASCII.GetBytes($names -join [Environment]::NewLine)) 'NSIS entry names'

    $scratch = Join-Path ([IO.Path]::GetTempPath()) ('browsory-nsis-paths-' + [guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $scratch | Out-Null
    try {
        # Flatten names and preserve colliding leaf names so every payload is scanned.
        & $sevenZip e -aou -y "-o$scratch" $archive | Out-Null
        if ($LASTEXITCODE -ne 0) { throw 'Could not extract NSIS installer contents' }
        $payloads = @(Get-ChildItem -LiteralPath $scratch -File -Force)
        if ($payloads.Count -eq 0) { throw 'NSIS installer contains no extractable files' }
        foreach ($payload in $payloads) {
            if ($payload.Attributes -band [IO.FileAttributes]::ReparsePoint) {
                throw 'NSIS path check refuses to follow an extracted filesystem link'
            }
            Assert-NoAbsoluteWindowsPath ([IO.File]::ReadAllBytes($payload.FullName)) $payload.Name | Out-Null
        }
        Write-Output "No absolute Windows paths found in the $($payloads.Count) extracted NSIS files"
    } finally {
        foreach ($payload in Get-ChildItem -LiteralPath $scratch -File -Force) {
            Remove-Item -LiteralPath $payload.FullName -Force
        }
        Remove-Item -LiteralPath $scratch -ErrorAction SilentlyContinue
    }
}
