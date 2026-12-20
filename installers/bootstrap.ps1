#Requires -Version 7.2
[CmdletBinding()]
param()
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$version = '@VERSION@'
$expected = '@ARCHIVE@'
$publisher = '@PUBLISHER@'
if (!$IsWindows -or [Runtime.InteropServices.RuntimeInformation]::OSArchitecture -ne 'X64') {
    throw 'Use this installer on Windows x64.'
}
if ($version.StartsWith('@')) { throw 'Download the reviewed script from sawyer.build.' }
$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
$principal = [Security.Principal.WindowsPrincipal]::new($identity)
if ($principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    throw 'Open PowerShell as a standard user, not as administrator.'
}
$root = [Environment]::GetFolderPath('LocalApplicationData')
if (!$root -or ![IO.Path]::IsPathFullyQualified($root) -or $root -notmatch '^[a-z]:\\') {
    throw 'Local application data must be on a local drive.'
}
$bin = [IO.Path]::Combine($root, 'Sawyer', 'bin')
$dest = Join-Path $bin '@EXECUTABLE@'
$lock = Join-Path $bin '.sawyer-install.lock'
function Test-Parents([string] $path) {
    for ($item = [IO.DirectoryInfo]::new($path); $null -ne $item; $item = $item.Parent) {
        if (!$item.Exists) { throw "Cannot access directory: $($item.FullName)" }
        if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) {
            throw "The destination contains a link or junction: $($item.FullName)"
        }
    }
}
function Test-Destination {
    Test-Parents $bin
    foreach ($file in @($dest, (Join-Path $bin '.sawyer-install.json'))) {
        if ([IO.Directory]::GetFileSystemEntries($bin, [IO.Path]::GetFileName($file)).Length) {
            throw 'Will not replace an existing executable or managed installation.'
        }
    }
}
Test-Parents $root
foreach ($dir in @((Join-Path $root 'Sawyer'), $bin)) {
    if (![IO.Directory]::Exists($dir)) { New-Item -ItemType Directory -Path $dir | Out-Null }
    Test-Parents $dir
    $owner = (Get-Acl -LiteralPath $dir).GetOwner([Security.Principal.SecurityIdentifier])
    if (!$owner.Equals($identity.User)) { throw 'The destination must belong to the current user.' }
}
Test-Destination
# Create a new lock without -Force. Never remove a lock owned by another process.
New-Item -ItemType Directory -Path $lock | Out-Null
try {
    $archive = Join-Path $lock 'package.zip'
    $staged = Join-Path $lock 'sawyer.exe'
    $url = "https://github.com/javiermuniz/sawyer/releases/download/v$version/sawyer-x86_64-pc-windows-msvc.zip"
    Invoke-WebRequest -Uri $url -OutFile $archive -TimeoutSec 180
    if ((Get-FileHash -LiteralPath $archive -Algorithm SHA256).Hash -ne $expected) {
        throw 'Archive checksum mismatch.'
    }
    $zip = [IO.Compression.ZipFile]::OpenRead($archive)
    try {
        if ($zip.Entries.Count -ne 1 -or $zip.Entries[0].FullName -cne 'sawyer.exe') {
            throw 'Unexpected ZIP layout.'
        }
        [IO.Compression.ZipFileExtensions]::ExtractToFile($zip.Entries[0], $staged, $false)
    } finally { $zip.Dispose() }
    $signature = Get-AuthenticodeSignature -LiteralPath $staged
    if ($signature.Status -ne 'Valid' -or !$signature.TimeStamperCertificate) {
        throw 'Invalid Windows signature or timestamp.'
    }
    $actual = [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($signature.SignerCertificate.RawData))
    if ($actual -ne $publisher) { throw 'Wrong signing certificate.' }
    $reported = & $staged --version
    if ($LASTEXITCODE -ne 0 -or $reported -isnot [string] -or $reported -cne "sawyer $version") {
        throw 'Unexpected executable version.'
    }
    Test-Destination
    [IO.File]::Move($staged, $dest, $false)
    Write-Host "Installed $reported at $dest. PATH and settings are unchanged."
} finally {
    [IO.File]::Delete($archive)
    [IO.File]::Delete($staged)
    [IO.Directory]::Delete($lock)
}
