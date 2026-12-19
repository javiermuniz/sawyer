#Requires -Version 7.2
[CmdletBinding()]
param([switch] $Limited)
$ErrorActionPreference = 'Stop'
$script = Join-Path $PSScriptRoot '../../website/public/setup.ps1'
$root = [Environment]::GetFolderPath('LocalApplicationData')
$bin = Join-Path $root 'Sawyer/bin'
$installed = Join-Path $bin 'sawyer-beta.exe'
$report = Join-Path $PSScriptRoot 'windows-quick-error.txt'
if (!$Limited) {
    # Hosted Windows jobs start elevated. Exercise the unmodified installer with a limited token.
    $name = 'SawyerQuick-' + [guid]::NewGuid().ToString('N')
    $user = [Security.Principal.WindowsIdentity]::GetCurrent().Name
    $principal = New-ScheduledTaskPrincipal -UserId $user -LogonType Interactive -RunLevel Limited
    $action = New-ScheduledTaskAction -Execute (Get-Command pwsh).Source -Argument "-NoProfile -NonInteractive -File `"$PSCommandPath`" -Limited"
    Register-ScheduledTask -TaskName $name -Action $action -Principal $principal | Out-Null
    try {
        Start-ScheduledTask -TaskName $name
        $deadline = (Get-Date).AddMinutes(5)
        do {
            Start-Sleep -Seconds 2
            $task = Get-ScheduledTask -TaskName $name
            $info = Get-ScheduledTaskInfo -TaskName $name
            if ((Get-Date) -gt $deadline) { throw 'Timed out testing Windows installation.' }
        } while ($task.State -in 'Running','Queued' -or $info.LastTaskResult -eq 267011)
        if ($info.LastTaskResult -ne 0 -or !(Test-Path -LiteralPath $installed)) {
            if (Test-Path -LiteralPath $report) { Get-Content -LiteralPath $report }
            throw "Standard-user install test failed: $($info.LastTaskResult)"
        }
    } finally {
        Unregister-ScheduledTask -TaskName $name -Confirm:$false
    }
    exit 0
}
try {
    & $script
    if ((& $installed --version) -ne 'sawyer 0.2.0-beta.1') { throw 'Unexpected version.' }
    $digest = (Get-FileHash -LiteralPath $installed).Hash
    try {
        & $script
        throw 'Overwrote the existing installation.'
    } catch {
        if (!$_.Exception.Message.StartsWith('Will not replace')) { throw }
    }
    if ((Get-FileHash -LiteralPath $installed).Hash -ne $digest) { throw 'Executable changed.' }
    if (Test-Path -LiteralPath (Join-Path $bin '.sawyer-install.lock')) { throw 'Installer lock remains.' }
} catch {
    Set-Content -LiteralPath $report -Value $_.Exception.Message
    exit 1
}
