#Requires -Version 7.2
param(
    [ValidatePattern('\A(?:0\.2\.0-beta\.1|[0-9]+\.[0-9]+\.[0-9]+)\z')]
    [string] $Version = '0.2.0-beta.1'
)
$ErrorActionPreference = 'Stop'
if ($env:RUNNER_ENVIRONMENT -ne 'github-hosted') { throw 'Requires a disposable hosted runner.' }
$work = Join-Path $env:PUBLIC ('Sawyer-' + [guid]::NewGuid().ToString('N'))
$account = 'Sawyer' + [guid]::NewGuid().ToString('N').Substring(0, 10)
$password = ConvertTo-SecureString ('Aa1!' + [guid]::NewGuid().ToString('N')) -AsPlainText -Force
$user = New-LocalUser -Name $account -Password $password -AccountExpires (Get-Date).AddHours(1)
try {
    Add-LocalGroupMember -SID 'S-1-5-32-545' -Member $user
    New-Item -ItemType Directory -Path $work | Out-Null
    Copy-Item -LiteralPath (Join-Path $PSScriptRoot '../../website/public/setup.ps1') -Destination $work
    $test = Join-Path $work 'check.ps1'
    @'
param([string] $Version)
$ErrorActionPreference = 'Stop'
# Start-Process can inherit the administrator's profile variables. Use the loaded user hive instead.
$sid = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
$profile = (Get-ItemProperty -LiteralPath "HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion\ProfileList\$sid").ProfileImagePath
$env:USERPROFILE = $profile
$env:LOCALAPPDATA = Join-Path $profile 'AppData/Local'
$env:APPDATA = Join-Path $profile 'AppData/Roaming'
$env:TEMP = $env:TMP = Join-Path $env:LOCALAPPDATA 'Temp'
[IO.Directory]::CreateDirectory($env:TEMP) | Out-Null
if ([Environment]::GetFolderPath('LocalApplicationData') -ne $env:LOCALAPPDATA) { throw 'Unexpected test profile.' }
$setup = Join-Path $PSScriptRoot 'setup.ps1'
$bin = Join-Path $env:LOCALAPPDATA 'Sawyer/bin'
$name = if ($Version -eq '0.2.0-beta.1') { 'sawyer-beta.exe' } else { 'sawyer.exe' }
$installed = Join-Path $bin $name
& $setup
if ((& $installed --version) -ne "sawyer $Version") { throw 'Unexpected version.' }
$digest = (Get-FileHash -LiteralPath $installed).Hash
try {
    & $setup
    throw 'Overwrote the existing installation.'
} catch {
    if (!$_.Exception.Message.StartsWith('Will not replace')) { throw }
}
if ((Get-FileHash -LiteralPath $installed).Hash -ne $digest) { throw 'Executable changed.' }
if (Test-Path -LiteralPath (Join-Path $bin '.sawyer-install.lock')) { throw 'Installer lock remains.' }
'@ | Set-Content -LiteralPath $test
    $credentials = [pscredential]::new("$env:COMPUTERNAME\$account", $password)
    $process = Start-Process -FilePath (Get-Command pwsh).Source -Credential $credentials -LoadUserProfile `
        -WorkingDirectory $work -ArgumentList "-NoProfile -NonInteractive -File `"$test`" -Version $Version" `
        -Wait -PassThru -RedirectStandardError (Join-Path $work 'errors.txt')
    if ($process.ExitCode -ne 0) {
        Get-Content -LiteralPath (Join-Path $work 'errors.txt')
        throw 'Standard-user install test failed.'
    }
} finally {
    Remove-LocalUser -SID $user.SID
    $password.Dispose()
    if (Test-Path -LiteralPath $work) { Remove-Item -LiteralPath $work -Recurse -Force }
}
