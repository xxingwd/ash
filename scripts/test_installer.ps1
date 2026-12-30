# Only run on a fresh, disposable Windows runner. Never start the application.
$ErrorActionPreference = 'Stop'
if ($env:RUNNER_ENVIRONMENT -ne 'github-hosted') { throw 'Requires a GitHub-hosted runner' }

$install = Join-Path $env:LOCALAPPDATA 'Ash Desktop'
$profileDir = Join-Path $env:LOCALAPPDATA 'com.xxingwd.ash'
$menu = Join-Path ([Environment]::GetFolderPath('Programs')) 'Ash Desktop.lnk'
$shortcut = Join-Path ([Environment]::GetFolderPath('DesktopDirectory')) 'Ash Desktop.lnk'
$location = 'HKCU:\Software\xxingwd\Ash Desktop'
$uninstall = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\Ash Desktop'
$entries = @($install, $menu, $shortcut, $location, $uninstall)
foreach ($entry in $entries + $profileDir) {
    if (Test-Path -LiteralPath $entry) { throw "Unexpected pre-existing entry $entry" }
}

function Invoke-Installer([string]$File, [string]$Flags) {
    $process = Start-Process -FilePath $File -ArgumentList $Flags -WindowStyle Hidden -Wait -PassThru
    if ($process.ExitCode -ne 0) { throw "$File exited with $($process.ExitCode)" }
}

$setup = (Resolve-Path 'release/ash-desktop-setup.exe').Path
Invoke-Installer $setup '/S'
if (!(Test-Path -LiteralPath $menu) -or (Test-Path -LiteralPath $shortcut)) {
    throw 'Expected only the Start menu shortcut'
}
$cache = Join-Path $profileDir 'EBWebView/Default/Cache'
New-Item -ItemType Directory -Path $cache -Force | Out-Null
$marker = Join-Path $cache 'test'
Set-Content -LiteralPath $marker -Value 'fixture'

Invoke-Installer $setup '/P /UPDATE'
$version = (& "$install/ash-desktop.exe" --version | Out-String).Trim()
if ($version -cne "ash-desktop $env:GITHUB_SHA" -or !(Test-Path -LiteralPath $marker)) {
    throw 'Update failed to preserve the build identity or browser profile'
}

Invoke-Installer "$install/uninstall.exe" '/S'
foreach ($entry in $entries + $cache) {
    if (Test-Path -LiteralPath $entry) { throw "Uninstall left $entry" }
}
