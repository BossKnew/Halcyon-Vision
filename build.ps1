#Requires -Version 7.2
[CmdletBinding()]
param(
    [ValidateSet('Build', 'Test', 'Package')]
    [string]$Action = 'Build',
    [string]$SdkRoot = $env:HALCYON_SDK_ROOT,
    [string]$VendorRoot = $env:HALCYON_VENDOR_ROOT,
    [ValidatePattern('^[A-Za-z0-9-]*$')][string]$PackageLabel = ''
)

$ErrorActionPreference = 'Stop'
$project = $PSScriptRoot
if (!$SdkRoot) { $SdkRoot = Join-Path $project 'sdk' }
if (!$VendorRoot) { $VendorRoot = Join-Path $project 'vendor' }
$SdkRoot = [IO.Path]::GetFullPath($SdkRoot, $PWD.Path)
$env:HALCYON_SDK_ROOT = $SdkRoot
$env:HALCYON_VENDOR_ROOT = [IO.Path]::GetFullPath($VendorRoot, $PWD.Path)
$package = $Action -eq 'Package'

$workspaceTools = Join-Path $project '.toolchain'
if (!(Test-Path -LiteralPath $workspaceTools -PathType Container)) {
    $workspaceTools = Join-Path $SdkRoot 'Halcyon-Toolchain'
}
$workspaceCargo = Join-Path $workspaceTools 'cargo\bin\cargo.exe'
if (Test-Path -LiteralPath $workspaceCargo) {
    $env:RUSTUP_HOME = Join-Path $workspaceTools 'rustup'
    $env:CARGO_HOME = Join-Path $workspaceTools 'cargo'
    $env:Path = "$workspaceTools\cargo\bin;$env:Path"
    $cargo = $workspaceCargo
} else {
    $cargo = (Get-Command cargo.exe).Source
}

# A developer build can run without the optional features. A portable ZIP must be complete.
function Copy-Feature {
    param([string]$Name, [string]$Source, [string[]]$Files, [string]$Hash)
    $paths = foreach ($file in $Files) { Join-Path $Source $file }
    foreach ($path in $paths) {
        if (!(Test-Path -LiteralPath $path -PathType Leaf)) {
            if ($package) { throw "Missing runtime file $path" }
            Write-Warning "Skipping $Name. Missing $path"
            return
        }
        if ($Hash -and (Get-FileHash -LiteralPath $path).Hash -ne $Hash) {
            throw "Unexpected runtime file $path"
        }
    }
    $folder = New-Item -ItemType Directory -Force -Path (Join-Path $destination "runtime\$Name")
    Copy-Item -LiteralPath $paths -Destination $folder.FullName -Force
}

function Copy-Runtimes {
    $ffmpeg = Join-Path $project 'target\ffmpeg-runtime'
    Copy-Feature 'ffmpeg' $ffmpeg (Get-ChildItem -LiteralPath $ffmpeg -File -Name)
    Copy-Feature 'rtx-video' "$rtxSdk\bin\Windows\x64\rel" @('nvngx_vsr.dll', 'nvngx_truehdr.dll')
    Copy-Feature 'recording' "$SdkRoot\video2dlssnr\video2dlssnr_release\out" 'ffmpeg.exe' '2E1B00EB8FE56AE789A4CA888A66E328B4301ADD661F8846BF90D2B3A46C1BCF'
    Copy-Feature 'nvidia-vfg' "$SdkRoot\CapturePlay\CapturePlay-0.1.0-win64-portable\runtime\nvidia-vfx" @(
        'cudart64_12.dll', 'NVCVImage.dll', 'nvngxruntime.dll', 'NVVideoEffects.dll', 'nvVFXVideoFrameGeneration.dll'
    )
    Copy-Feature 'dlss-nr' "$release\build" 'nvngx.dll_halcyon_nr.dll'
    Copy-Feature 'dlss-nr\official' "$SdkRoot\rhi-repo" 'nvngx_dlssnr.dll' '2BC19BC09A7B89DD44F73E2AC0108FCC586E2154BDD0830F242F4F040E28789F'
    if ($veyra) {
        Copy-Feature 'dlss-nr\community' "$veyra\runtime\experimental\nr-ampere" 'nvngx_dlssnr.dll' 'CDFA6C1EC784867182164C7836F324F087B5C9F374D0C9FE46F54999FEABF3ED'
        Copy-Feature 'intel' "$veyra\runtime_local\intel\experimental" @('libxell.dll', 'libxess_fg.dll')
        Copy-Feature 'nvidia-vfg' "$veyra\runtime\nvidia-vfg" @('nvVFXVideoSuperRes.dll', 'nvngx_vsr.dll')
    } elseif ($package) {
        throw 'Packaging requires the Veyra portable runtime. See docs/build.md.'
    } else {
        Write-Warning 'Skipping XeSS-FG, community NR, and High-Bitrate VSR. See docs/build.md.'
    }
    & "$project\scripts\remote.ps1" -Destination $destination -Package:$package
}

function Copy-Notices {
    $licenses = Join-Path $destination 'licenses'
    Copy-Item -LiteralPath "$project\licenses" -Destination $destination -Recurse -Force
    Copy-Item -LiteralPath "$project\licenses\video2dlssnr.txt" -Destination "$destination\runtime\dlss-nr\video2dlssnr-LICENSE.txt"
    foreach ($name in 'COPYING.LGPLv2.1', 'COPYING.LGPLv3', 'COPYING.GPLv3') {
        Copy-Item -LiteralPath "$SdkRoot\FFmpeg\FFmpeg-n9.1\$name" -Destination "$destination\runtime\recording"
    }
    foreach ($license in 'NVIDIA_RTX_SDK_LICENSE.txt', 'NVIDIA-DLSS-SDK-310.9.16-LICENSE.txt', 'NVIDIA_OPTICAL_FLOW_SDK_LICENSE.pdf', 'INTEL_XESS_LICENSE.txt', 'INTEL_THIRD_PARTY_PROGRAMS.txt', 'AMD-FIDELITYFX-LICENSE.txt') {
        Copy-Item -LiteralPath (Join-Path $veyra ('licenses\' + $license)) -Destination $licenses
    }
    Copy-Item -LiteralPath (Join-Path $SdkRoot 'VFX-SDK-Samples\VFX-SDK-Samples-1.3.0.1\LICENSE') -Destination (Join-Path $licenses 'NVIDIA-VFX-SAMPLES.txt')
    Copy-Item -LiteralPath (Join-Path $veyra 'licenses\nvidia-vfg') -Destination (Join-Path $licenses 'nvidia-vfx') -Recurse
    Copy-Item -LiteralPath (Join-Path $rtxSdk 'NVIDIA_RTX_Video_SDK_License.pdf') -Destination $licenses
    Copy-Item -LiteralPath (Join-Path $SdkRoot 'FidelityFX FSR v1.0.2\FidelityFX-FSR-1.0.2\license.txt') -Destination (Join-Path $licenses 'AMD-FSR1-MIT.txt')
    Copy-Item -LiteralPath (Join-Path $SdkRoot 'NVIDIA Image Scaling\NVIDIAImageScaling-1.0.3\licence.txt') -Destination (Join-Path $licenses 'NVIDIA-IMAGE-SCALING-MIT.txt')
    $nvapiSdk = if ($env:HALCYON_NVAPI_SDK) { $env:HALCYON_NVAPI_SDK } else { Join-Path $SdkRoot 'NVIDIA NVAPI SDK\R590' }
    if ((Test-Path -LiteralPath (Join-Path $nvapiSdk 'nvapi.h')) -and (Test-Path -LiteralPath (Join-Path $nvapiSdk 'amd64\nvapi64.lib'))) {
        Copy-Item -LiteralPath (Join-Path $nvapiSdk 'License.txt') -Destination (Join-Path $licenses 'NVIDIA-NVAPI-MIT.txt')
    }
    $amdSource = Join-Path $SdkRoot 'AMD FSR SDK\FidelityFX-SDK-2.4.0\Kits\FidelityFX\framegeneration\fsr3\internal\ffx_opticalflow.cpp'
    Get-Content -LiteralPath $amdSource -TotalCount 22 | ForEach-Object { $_ -replace '^// ?', '' } |
        Set-Content -LiteralPath (Join-Path $licenses 'AMD-FidelityFX-Optical-Flow-MIT.txt') -Encoding UTF8
    # Only ship notices for the exact crate versions selected by Cargo.lock.
    foreach ($crate in $metadata.packages) {
        if (!$crate.source) { continue }
        $dir = Split-Path $crate.manifest_path -Parent
        Get-ChildItem -LiteralPath $dir -File -Filter 'license*' | ForEach-Object {
            Copy-Item -LiteralPath $_.FullName -Destination "$licenses\$($crate.name)-$($crate.version)-$($_.Name)"
        }
    }
}

function Copy-VisualCppRuntime {
    $vswhere = Join-Path ([Environment]::GetEnvironmentVariable('ProgramFiles(x86)')) 'Microsoft Visual Studio\Installer\vswhere.exe'
    $visualStudio = & $vswhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
    $redist = Get-ChildItem -LiteralPath (Join-Path $visualStudio 'VC\Redist\MSVC') -Directory |
        Where-Object Name -Match '^[0-9]+(\.[0-9]+){1,3}$' |
        Sort-Object { [version]$_.Name } -Descending |
        Select-Object -First 1
    $crt = Get-ChildItem -LiteralPath (Join-Path $redist.FullName 'x64') -Directory |
        Where-Object Name -Like 'Microsoft.VC*.CRT' | Select-Object -First 1
    foreach ($library in 'msvcp140.dll', 'vcruntime140.dll', 'vcruntime140_1.dll', 'concrt140.dll') {
        Copy-Item -LiteralPath (Join-Path $crt.FullName $library) -Destination $destination
    }
}

function New-PortableZip {
    $version = (Get-Item -LiteralPath "$destination\Halcyon-Vision.exe").VersionInfo.ProductVersion
    $crate = $metadata.packages | Where-Object Name -eq 'halcyon-vision'
    if (!$version -or $version -ne ($crate.version -creplace '-([a-z])$', '$1')) { throw 'Executable version mismatch' }
    $dist = Join-Path $project 'dist'
    New-Item -ItemType Directory -Path $dist -Force | Out-Null
    $manifest = Get-ChildItem -LiteralPath $destination -File -Recurse | Sort-Object FullName | ForEach-Object {
        $path = [IO.Path]::GetRelativePath($destination, $_.FullName).Replace('\', '/')
        [ordered]@{
            path = $path
            bytes = $_.Length
            version = if ($_.Extension -in '.dll', '.exe') { $_.VersionInfo.FileVersion } else { $null }
            sha256 = (Get-FileHash -LiteralPath $_.FullName -Algorithm SHA256).Hash
        }
    }
    [ordered]@{ product = 'Halcyon-Vision'; release = $version; files = @($manifest) } |
        ConvertTo-Json -Depth 4 |
        Set-Content -LiteralPath (Join-Path $destination 'manifest.json') -Encoding UTF8
    $suffix = if ($PackageLabel) { "-$PackageLabel" } else { '' }
    $archive = Join-Path $dist "Halcyon-Vision-$version$suffix-win-x64.zip"
    $temporary = Join-Path $project ('target\archive-' + [guid]::NewGuid().ToString('N') + '.zip')
    [System.IO.Compression.ZipFile]::CreateFromDirectory($destination, $temporary, [System.IO.Compression.CompressionLevel]::Optimal, $false)
    [IO.File]::Move($temporary, $archive, $true)
    ((Get-FileHash -LiteralPath $archive -Algorithm SHA256).Hash.ToLowerInvariant() + '  ' + [IO.Path]::GetFileName($archive)) |
        Set-Content -LiteralPath "$archive.sha256" -Encoding ascii
    & "$project\scripts\verify-package.ps1" -Archive $archive
    Get-Item -LiteralPath $archive
}

Push-Location -LiteralPath $project
try {
    if ($Action -eq 'Test') {
        & $cargo test --locked --release
        exit $LASTEXITCODE
    }

    & $cargo build --locked --release
    if ($LASTEXITCODE) { exit $LASTEXITCODE }
    $metadata = & $cargo metadata --locked --format-version 1 | ConvertFrom-Json -Depth 64
    if ($LASTEXITCODE) { exit $LASTEXITCODE }
    $release = Join-Path $metadata.target_directory 'release'
    $destination = $release
    if ($package) {
        $destination = Join-Path $project ('target\package-' + [guid]::NewGuid().ToString('N'))
        New-Item -ItemType Directory -Path $destination | Out-Null
        Copy-Item -LiteralPath "$release\halcyon-vision.exe" -Destination "$destination\Halcyon-Vision.exe"
    }

    $bash = @($env:HALCYON_FFMPEG_BASH, "$workspaceTools\ffmpeg-tools\msys64\usr\bin\bash.exe",
        'C:\msys64\usr\bin\bash.exe') | Where-Object { $_ -and (Test-Path -LiteralPath $_) } | Select-Object -First 1
    if (!$bash) { throw 'Set HALCYON_FFMPEG_BASH to the MSYS2 bash.exe path. See docs/build.md.' }
    $env:MSYSTEM = 'UCRT64'
    $env:CHERE_INVOKING = '1'
    & $bash -lc 'bash scripts/build-ffmpeg.sh'
    if ($LASTEXITCODE) { exit $LASTEXITCODE }

    $rtxSdk = Join-Path $SdkRoot 'RTX Video SDK\RTX_Video_SDK_v1.1.0'
    $veyra = @('2.2.5', '2.2.4') | ForEach-Object {
        Join-Path $SdkRoot "Veyra-NRVideo\Veyra-$_-NVIDIA-win64-portable\app"
    } | Where-Object { Test-Path -LiteralPath "$_\runtime\nvidia-vfg\nvVFXVideoSuperRes.dll" } | Select-Object -First 1
    Copy-Runtimes
    if ($package) {
        Copy-Item -LiteralPath 'README.md', 'THIRD_PARTY_NOTICES.md', 'LICENSE', 'docs' -Destination $destination -Recurse
        Copy-Notices
        Copy-VisualCppRuntime
        New-PortableZip
    } else {
        Get-Item -LiteralPath "$release\halcyon-vision.exe"
    }
} finally {
    Pop-Location
}
