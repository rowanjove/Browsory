#requires -Version 7.0

param(
    [Parameter(Mandatory)][string]$SourceArchive,
    [Parameter(Mandatory)][string]$OutputDirectory
)
$ErrorActionPreference = 'Stop'

$sourcePin = Get-Content -LiteralPath (Join-Path $PSScriptRoot 'openssl-source.json') -Raw | ConvertFrom-Json
$version = $sourcePin.version
$expectedHash = $sourcePin.source_sha256
$archive = (Resolve-Path -LiteralPath $SourceArchive).Path
if ((Get-FileHash -LiteralPath $archive -Algorithm SHA256).Hash -ne $expectedHash) {
    throw "OpenSSL $version release archive SHA-256 mismatch"
}

if ($env:VSCMD_ARG_TGT_ARCH -ne 'x64') {
    throw 'Run this script from a Visual Studio developer PowerShell configured for x64.'
}
foreach ($tool in 'perl.exe', 'nasm.exe', 'cl.exe', 'lib.exe', 'nmake.exe', 'tar.exe') {
    $null = Get-Command $tool -CommandType Application
}
$perlVersion = & perl.exe -e 'die "Native Windows Perl required" unless $^O eq "MSWin32"; print $^V;'
if ($LASTEXITCODE -ne 0) { throw 'A native Windows Perl distribution is required.' }
$nasmVersion = & nasm.exe -v
if ($LASTEXITCODE -ne 0) { throw 'Could not read NASM version.' }

$output = [IO.Path]::GetFullPath($OutputDirectory)
if (Test-Path -LiteralPath $output) { throw 'Choose a new output directory.' }
New-Item -ItemType Directory -Path $output | Out-Null
& tar.exe -xf $archive -C $output
if ($LASTEXITCODE -ne 0) { throw 'Could not extract verified OpenSSL source.' }

$source = Join-Path $output "openssl-$version"
$configureArgs = @(
    'VC-WIN64A', 'no-shared', 'no-tests', 'no-docs', 'no-apps', 'no-autoload-config',
    'no-dso', 'no-engine', 'no-module', 'no-makedepend', 'no-filenames',
    '--prefix=/OpenSSL', '--openssldir=/OpenSSL/ssl'
)
$oldCl = $env:CL
$oldTailCl = $env:_CL_
Push-Location -LiteralPath $source
try {
    $env:CL = $null
    $env:_CL_ = $null
    & perl.exe Configure @configureArgs
    if ($LASTEXITCODE -ne 0) { throw 'OpenSSL Configure failed.' }

    # Keep release optimization and static CRT, and omit absolute debug source paths.
    # Edit the generated makefile so recursive NMake jobs use the same flags.
    $makefile = Join-Path $source 'Makefile'
    $encoding = [Text.Encoding]::Latin1
    $text = [IO.File]::ReadAllText($makefile, $encoding)
    $cFlagsPattern = '(?m)^LIB_CFLAGS=/Zi /Fdossl_static\.pdb /MT /Zl \$\(CNF_CFLAGS\) \$\(CFLAGS\)(?=\r?$)'
    $asmFlagsPattern = '(?m)^ASFLAGS=-g(?=\r?$)'
    $archiveFlagsPattern = '(?m)^ARFLAGS= /nologo(?=\r?$)'
    if ([regex]::Matches($text, $cFlagsPattern).Count -ne 1 -or
        [regex]::Matches($text, $asmFlagsPattern).Count -ne 1 -or
        [regex]::Matches($text, $archiveFlagsPattern).Count -ne 1) {
        throw 'Unexpected OpenSSL Windows makefile. Review upstream build flags.'
    }
    $text = [regex]::Replace($text, $cFlagsPattern, {
        'LIB_CFLAGS=/MT /Zl $(CNF_CFLAGS) $(CFLAGS) /utf-8 /Brepro'
    })
    $text = [regex]::Replace($text, $asmFlagsPattern, 'ASFLAGS=--reproducible')
    $text = [regex]::Replace($text, $archiveFlagsPattern, 'ARFLAGS= /nologo /Brepro')
    [IO.File]::WriteAllText($makefile, $text, $encoding)

    # MSVC records an object path in CodeView even without /Zi. Map it at
    # compile time so the libraries can be distributed byte-for-byte as linked.
    $env:_CL_ = '/experimental:deterministic /pathmap:"' + $source + '"=.'
    $log = Join-Path $output 'build.log'
    & nmake.exe /nologo build_libs 2>&1 | Set-Content -Encoding utf8NoBOM -LiteralPath $log
    if ($LASTEXITCODE -ne 0) { throw "OpenSSL static build failed. See $log" }
}
finally {
    $env:CL = $oldCl
    $env:_CL_ = $oldTailCl
    Pop-Location
}

$assetRoot = Join-Path $output 'openssl'
$include = Join-Path $assetRoot 'include/openssl'
$libs = Join-Path $assetRoot 'lib'
$cmake = Join-Path $libs 'cmake/OpenSSL'
New-Item -ItemType Directory -Path $include, $cmake | Out-Null
foreach ($header in (Get-ChildItem -LiteralPath (Join-Path $source 'include/openssl') -Filter '*.h' -File)) {
    Copy-Item -LiteralPath $header.FullName -Destination $include
}
foreach ($name in 'libcrypto.lib', 'libssl.lib') {
    Copy-Item -LiteralPath (Join-Path $source $name) -Destination $libs
}
Copy-Item -LiteralPath (Join-Path $source 'LICENSE.txt') -Destination $assetRoot
foreach ($name in 'OpenSSLConfig.cmake', 'OpenSSLConfigVersion.cmake') {
    # The installed exports resolve the library root relative to this directory.
    $config = [IO.File]::ReadAllText((Join-Path $source "exporters/$name"))
    $config = [regex]::Replace($config, '(?m)^# +(?=\r?$)', '#')
    [IO.File]::WriteAllText((Join-Path $cmake $name), $config, [Text.UTF8Encoding]::new($false))
}

$libraryHashes = @{}
foreach ($name in 'libcrypto.lib', 'libssl.lib') {
    $libraryHashes[$name] = (Get-FileHash -LiteralPath (Join-Path $libs $name) -Algorithm SHA256).Hash.ToLowerInvariant()
}
[ordered]@{
    version = $version
    upstream_release = $sourcePin.upstream_release
    source_sha256 = $expectedHash
    configure = $configureArgs
    msvc = $env:VCToolsVersion
    windows_sdk = $env:WindowsSDKVersion
    perl = $perlVersion
    nasm = $nasmVersion
    msvc_source_path_mapping = '/experimental:deterministic /pathmap:<source>=.'
    reproducible_flags = @('cl /Brepro', 'nasm --reproducible', 'lib /Brepro')
    libraries = $libraryHashes
} | ConvertTo-Json -Depth 4 | Set-Content -Encoding utf8NoBOM -LiteralPath (Join-Path $assetRoot 'provenance.json')
& (Join-Path $PSScriptRoot 'verify-openssl-paths.ps1') -OpenSslDirectory $assetRoot

# A successful link alone cannot detect failures in provider init or teardown.
Push-Location -LiteralPath $output
try {
    @'
#include <openssl/crypto.h>
#include <openssl/evp.h>
#include <openssl/ssl.h>

int main(void) {
    if (OpenSSL_version_num() != OPENSSL_VERSION_NUMBER) return 1;
    if (OPENSSL_init_ssl(0, NULL) != 1) return 2;
    EVP_MD *digest = EVP_MD_fetch(NULL, "SHA256", NULL);
    if (digest == NULL || EVP_MD_get_size(digest) != 32) return 3;
    EVP_MD_free(digest);
    OPENSSL_cleanup();
    return 0;
}
'@ | Set-Content -LiteralPath 'openssl-smoke.c' -Encoding ascii
    $probeArgs = @(
        '/nologo', '/MT', '/O2', "/I$assetRoot/include", '/Feopenssl-smoke.exe', 'openssl-smoke.c',
        (Join-Path $libs 'libssl.lib'), (Join-Path $libs 'libcrypto.lib'),
        'ws2_32.lib', 'gdi32.lib', 'advapi32.lib', 'crypt32.lib', 'user32.lib'
    )
    & cl.exe @probeArgs
    if ($LASTEXITCODE -ne 0) { throw 'OpenSSL smoke test failed to link.' }
    & .\openssl-smoke.exe
    if ($LASTEXITCODE -ne 0) { throw "OpenSSL smoke test failed to run ($LASTEXITCODE)." }
}
finally {
    Pop-Location
}
