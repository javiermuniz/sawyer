#Requires -Version 7.2
[CmdletBinding()]
param(
    [Parameter(Mandatory, Position=0)]
    [ValidateSet('install', 'update', 'rollback', 'remove')]
    [string] $Action,
    [ValidatePattern('^(stable|v[0-9]+\.[0-9]+\.[0-9]+)$')]
    [string] $Version,
    [ValidatePattern('^[0-9a-fA-F]{64}$')]
    [string] $PublisherSHA256
)
$ErrorActionPreference = 'Stop'
if (!$IsWindows -or [Runtime.InteropServices.RuntimeInformation]::OSArchitecture -ne 'X64') {
    throw 'Sawyer requires Windows x64.'
}
$params = @($Action.ToLowerInvariant())
if ($Version) { $params += @('--version', $Version) }
if ($Action -ne 'remove') {
    if (!$PublisherSHA256) { throw 'Supply the reviewed signer certificate SHA-256.' }
    $params += @('--publisher-sha256', $PublisherSHA256)
}
& python -I -B (Join-Path $PSScriptRoot 'install.py') @params
if ($LASTEXITCODE) { throw "Sawyer installer exited with code $LASTEXITCODE" }
