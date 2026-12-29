# Run after build.ps1 -Action Package. Verify the ZIP without extracting it.
[CmdletBinding()]
param([string]$Archive)
$ErrorActionPreference = 'Stop'
$project = Split-Path $PSScriptRoot -Parent
$product = 'Halcyon-Vision'
$match = Select-String -LiteralPath (Join-Path $project 'Cargo.toml') -Pattern '^version\s*=\s*"([^"]+)"' | Select-Object -First 1
$version = $match.Matches[0].Groups[1].Value -creplace '-([a-z])$', '$1'
if (!$Archive) { $Archive = Join-Path $project "dist\$product-$version-win-x64.zip" }
$zip = Get-Item -LiteralPath $Archive
$expected = (Get-Content -Raw -LiteralPath "$($zip.FullName).sha256").Split(' ')[0]
if ((Get-FileHash -LiteralPath $zip.FullName -Algorithm SHA256).Hash -ne $expected) { throw 'ZIP checksum mismatch' }

$archiveFile = [IO.Compression.ZipFile]::OpenRead($zip.FullName)
try {
    $reader = [IO.StreamReader]::new($archiveFile.GetEntry('manifest.json').Open())
    try { $manifest = $reader.ReadToEnd() | ConvertFrom-Json } finally { $reader.Dispose() }
    if ($manifest.product -cne $product -or $manifest.release -ne $version) { throw 'Wrong product or version' }
    $paths = [Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
    foreach ($entry in $archiveFile.Entries) {
        if ($entry.Name -and !$paths.Add($entry.FullName)) { throw "Duplicate entry $($entry.FullName)" }
    }
    foreach ($name in @(
        "$product.exe", 'runtime/ffmpeg/halcyon_decoder.dll', 'runtime/recording/ffmpeg.exe',
        'runtime/remote/halcyon-remote.exe', 'runtime/remote/source.zip', 'licenses/remote/AGPL-3.0-only-OpenSSL.txt',
        'LICENSE', 'THIRD_PARTY_NOTICES.md', 'README.md', 'docs/build.md', 'docs/icon.png',
        'docs/readme/README_zh-Hans.md', 'docs/readme/README_zh-Hant.md'
    )) {
        if (!$paths.Contains($name)) { throw "Missing $name" }
    }
    foreach ($name in $paths) {
        if ($name -match '^(data|recordings|weights|vendor|target|sdk|\.git)/') { throw "Unexpected file $name" }
    }
    [void]$paths.Remove('manifest.json')
    foreach ($item in $manifest.files) {
        $entry = $archiveFile.GetEntry($item.path)
        if (!$paths.Remove($item.path) -or !$entry -or $entry.Length -ne $item.bytes) { throw "Bad entry $($item.path)" }
        $stream = $entry.Open()
        try { $actual = [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($stream)) }
        finally { $stream.Dispose() }
        if ($actual -ne $item.sha256) { throw "Checksum mismatch for $($item.path)" }
    }
    if ($paths.Count) { throw "Files missing from manifest $($paths -join ', ')" }
    "Verified $product $version with $($manifest.files.Count) files and ZIP SHA-256 $expected"
} finally {
    $archiveFile.Dispose()
}
