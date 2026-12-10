$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$config = Get-Content -Raw -LiteralPath (Join-Path $root 'src-tauri/tauri.conf.json') | ConvertFrom-Json
$release = Join-Path $root 'src-tauri/target/release'
$exe = Join-Path $release 'ente-auth-sidebar.exe'
$setup = Join-Path $release ('bundle/msi/{0}_{1}_x64_{2}.msi' -f $config.productName, $config.version, $config.bundle.windows.wix.language)
$output = Join-Path $release 'artifacts'
$prefix = "EnteAuthSidebar-$($config.version)-windows-x64"

$program = Get-Item -LiteralPath $exe
if ($program.VersionInfo.ProductVersion -ne $config.version) {
    throw 'Release executable version does not match tauri.conf.json.'
}
$header = [IO.File]::OpenRead($exe)
try {
    $reader = [IO.BinaryReader]::new($header)
    $header.Position = 0x3c
    $header.Position = $reader.ReadUInt32()
    if ($reader.ReadUInt32() -ne 0x4550 -or $reader.ReadUInt16() -ne 0x8664) {
        throw 'Packaging requires a Windows x64 executable.'
    }
} finally {
    $header.Dispose()
}

New-Item -ItemType Directory -Path $output -Force | Out-Null
$installer = Join-Path $output "$prefix-setup.msi"
$archive = Join-Path $output "$prefix-portable.zip"
Copy-Item -LiteralPath $setup -Destination $installer -Force

Add-Type -AssemblyName System.IO.Compression
Add-Type -AssemblyName System.IO.Compression.FileSystem
$tempArchive = "$archive.$PID.tmp"
try {
    $zip = [IO.Compression.ZipFile]::Open($tempArchive, [IO.Compression.ZipArchiveMode]::Create)
    try {
        $include = @{
            'ente-auth-sidebar.exe' = $exe
            'LICENSE' = Join-Path $root 'LICENSE'
            'README.md' = Join-Path $root 'docs/PORTABLE.md'
        }
        foreach ($name in $include.Keys | Sort-Object) {
            [IO.Compression.ZipFileExtensions]::CreateEntryFromFile(
                $zip, $include[$name], "$prefix-portable/$name",
                [IO.Compression.CompressionLevel]::Optimal
            ) | Out-Null
        }
        $zip.CreateEntry("$prefix-portable/portable.mode") | Out-Null
    } finally {
        $zip.Dispose()
    }
    Move-Item -LiteralPath $tempArchive -Destination $archive -Force
} finally {
    if (Test-Path -LiteralPath $tempArchive) {
        Remove-Item -LiteralPath $tempArchive
    }
}

$sha256 = [Security.Cryptography.SHA256]::Create()
try {
    $hashes = foreach ($file in $installer, $archive) {
        $stream = [IO.File]::OpenRead($file)
        try {
            $digest = [BitConverter]::ToString($sha256.ComputeHash($stream)).Replace('-', '').ToLowerInvariant()
            '{0}  {1}' -f $digest, (Split-Path -Leaf $file)
        } finally {
            $stream.Dispose()
        }
    }
} finally {
    $sha256.Dispose()
}
[IO.File]::WriteAllLines((Join-Path $output 'SHA256SUMS.txt'), [string[]]$hashes, [Text.UTF8Encoding]::new($false))
Get-Item -LiteralPath $installer, $archive, (Join-Path $output 'SHA256SUMS.txt') |
    Select-Object Name, Length, FullName
