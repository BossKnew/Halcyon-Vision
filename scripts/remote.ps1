# Stage the LAN helper and, for a portable release, its matching sources.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Destination,
    [switch]$Package
)
$ErrorActionPreference = 'Stop'
$project = Split-Path $PSScriptRoot -Parent
$SdkRoot = $env:HALCYON_SDK_ROOT
$deps = Join-Path $SdkRoot 'Veyra-Build\deps'
$dest = Join-Path $Destination 'runtime\remote'
$notices = Join-Path $Destination 'licenses\remote'

# The prebuilt helper is optional. Never mix it with the current source tree.
if (!(Test-Path -LiteralPath $deps -PathType Container)) {
    $cache = Join-Path $env:HALCYON_VENDOR_ROOT 'remote-0.9.13'
    $manifest = Join-Path $cache 'manifest.json'
    if (!(Test-Path -LiteralPath $manifest)) {
        if ($Package) { throw 'Missing Remote Play dependencies or helper bundle. See docs/build.md.' }
        Write-Warning 'Skipping PS streaming. See docs/build.md for the Remote Play dependencies.'
        return
    }
    if ((Get-FileHash -LiteralPath $manifest).Hash -ne '20AD40B05F46A2591EAEF24B02D0318EA796D15A499D39208020631C46DEEA44') {
        throw 'Unexpected Remote Play manifest'
    }
    New-Item -ItemType Directory -Path $dest -Force | Out-Null
    if ($Package) { New-Item -ItemType Directory -Path $notices -Force | Out-Null }
    foreach ($item in (Get-Content -Raw -LiteralPath $manifest | ConvertFrom-Json)) {
        if (!$Package -and $item.path -ne 'runtime/remote/halcyon-remote.exe') { continue }
        $file = Join-Path $cache $item.path
        if ((Get-FileHash -LiteralPath $file).Hash -ne $item.sha256) { throw "Mismatched helper file $($item.path)" }
        Copy-Item -LiteralPath $file -Destination (Join-Path $Destination $item.path) -Force
    }
    return
}

$src = Join-Path $SdkRoot 'chiaki-ng\chiaki-ng-1.10.1'
$extra = Join-Path $deps 'chiaki-patched\third-party'
$proto = Join-Path $SdkRoot 'Veyra-Build\build\chiaki\lib\protobuf'
$source = Join-Path $project 'target\remote-source'
$out = Join-Path $project 'target\remote-build'
$cmake = (Get-ChildItem "$deps\downloads\tools\cmake-*-windows\*\bin\cmake.exe" -ErrorAction SilentlyContinue |
    Sort-Object FullName -Descending | Select-Object -First 1).FullName
if (!$cmake) { $cmake = (Get-Command cmake.exe).Source }

# The GitHub source ZIP lacks submodules. Only use cached FEC / nanopb sources
# and generated bindings for the identical schema, never a cached chiaki.lib.
if ((Get-FileHash "$src\lib\protobuf\takion.proto").Hash -ne
    (Get-FileHash "$deps\chiaki\lib\protobuf\takion.proto").Hash) { throw 'Re-generate takion.pb for this schema' }
New-Item -ItemType Directory -Force -Path $source,"$source\third-party" | Out-Null
Copy-Item "$src\lib","$src\LICENSES","$src\COPYING" -Destination $source -Recurse -Force
# Replace the preflight header dependency with the direct-only initializer.
$common = "$source\lib\src\common.c"
[IO.File]::WriteAllText($common, [IO.File]::ReadAllText($common).Replace('#include "aia.h"','ChiakiErrorCode chiaki_aia_init(void);'))
Copy-Item "$project\native\remote\*" -Destination $source -Force
Copy-Item "$project\licenses\remote\Veyra-*.txt" -Destination "$source\LICENSES" -Force
Copy-Item "$proto\takion.pb.c","$proto\takion.pb.h" -Destination "$source\lib\protobuf" -Force
foreach ($name in 'gf-complete','jerasure','nanopb') {
    Copy-Item "$extra\$name" -Destination "$source\third-party" -Recurse -Force
}
# Git otherwise finds the parent checkout and silently skips these relative patch paths.
$previousCeiling = $env:GIT_CEILING_DIRECTORIES
try {
    $env:GIT_CEILING_DIRECTORIES = Split-Path $source -Parent
    git -C $source apply --whitespace=nowarn msvc.patch congestion.patch
    if ($LASTEXITCODE) { throw 'chiaki-ng MSVC compatibility patch failed' }
} finally { $env:GIT_CEILING_DIRECTORIES = $previousCeiling }
& $cmake -S $source -B $out -A x64 "-DDEPS=$deps\installed\x64-veyra"
if ($LASTEXITCODE) { throw 'chiaki-ng configure failed' }
& $cmake --build $out --config Release --parallel
if ($LASTEXITCODE) { throw 'chiaki-ng build failed' }
New-Item -ItemType Directory -Path $dest -Force | Out-Null
Copy-Item -LiteralPath "$out\Release\halcyon-remote.exe" -Destination $dest -Force
if (!$Package) { return }

New-Item -ItemType Directory -Path $notices -Force | Out-Null
Copy-Item "$source\LICENSES\AGPL-3.0-only-OpenSSL.txt" -Destination $notices
Copy-Item "$source\third-party\nanopb\LICENSE.txt" -Destination "$notices\nanopb.txt"
foreach ($lib in 'jerasure','gf-complete') {
    Copy-Item "$source\third-party\$lib\License.txt" -Destination "$notices\$lib.txt"
}
foreach ($lib in 'openssl','opus','sdl3') {
    Copy-Item "$deps\installed\x64-veyra\share\$lib\copyright" -Destination "$notices\$lib.txt"
}

# Package the actual patched sources, CMake project, generated nanopb bindings
# and the upstream sources for all three statically linked libraries.
$archive = [IO.Compression.ZipFile]::Open("$dest\source.zip", [IO.Compression.ZipArchiveMode]::Create)
try {
    foreach ($file in Get-ChildItem -LiteralPath $source -File -Recurse) {
        $path = [IO.Path]::GetRelativePath($source, $file.FullName).Replace('\','/')
        if ($path -match '(^|/)(\.git|__pycache__)(/|$)|\.pyc$|^lib/src/(remote/(holepunch.*|stun.h)|aia.*|ffmpegdecoder.c|pidecoder.c|opusencoder.c)$') { continue }
        [IO.Compression.ZipFileExtensions]::CreateEntryFromFile($archive, $file.FullName, $path) | Out-Null
    }
    foreach ($archiveName in 'libsdl-org-SDL-release-3.4.14.tar.gz','xiph-opus-v1.6.1.tar.gz','openssl-openssl-openssl-3.6.4.tar.gz') {
        [IO.Compression.ZipFileExtensions]::CreateEntryFromFile($archive, "$deps\downloads\$archiveName",
            "dependencies/$archiveName", [IO.Compression.CompressionLevel]::NoCompression) | Out-Null
    }
} finally { $archive.Dispose() }
