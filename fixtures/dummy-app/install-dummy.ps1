<#
.SYNOPSIS
  Installs the synthetic "Unrust Test Dummy" application used for safe
  end-to-end tests. NEVER uninstalls or modifies real software.

.DESCRIPTION
  Creates:
    %LOCALAPPDATA%\UnrustTestDummy\app.exe        (payload file)
    %LOCALAPPDATA%\UnrustTestDummy\uninstall.ps1  (its uninstaller)
    %LOCALAPPDATA%\UnrustTestDummyLeftover\keep.txt (simulated sloppy leftover:
                                                     the uninstaller does NOT remove it)
    HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\UnrustTestDummy
    HKCU\Software\UnrustTestDummy                 (simulated leftover key:
                                                     the uninstaller does NOT remove it)
#>
$ErrorActionPreference = "Stop"

$appDir = Join-Path $env:LOCALAPPDATA "UnrustTestDummy"
$leftoverDir = Join-Path $env:LOCALAPPDATA "UnrustTestDummyLeftover"
New-Item -ItemType Directory -Force -Path $appDir, $leftoverDir | Out-Null

"dummy payload" | Set-Content (Join-Path $appDir "app.exe")
"leftover data a sloppy uninstaller would leave behind" | Set-Content (Join-Path $leftoverDir "keep.txt")

$uninstaller = @'
$ErrorActionPreference = "SilentlyContinue"
# Sloppy uninstaller: removes the payload but leaves the leftover dir and
# the HKCU\Software\UnrustTestDummy key behind, on purpose.
Remove-Item -Recurse -Force (Join-Path $env:LOCALAPPDATA "UnrustTestDummy")
Remove-Item -Recurse -Force "HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\UnrustTestDummy"
'@
$uninstallPath = Join-Path $appDir "uninstall.ps1"
$uninstaller | Set-Content $uninstallPath

$key = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\UnrustTestDummy"
New-Item -Force -Path $key | Out-Null
New-Item -Force -Path "HKCU:\Software\UnrustTestDummy" | Out-Null
Set-ItemProperty $key -Name DisplayName -Value "Unrust Test Dummy"
Set-ItemProperty $key -Name DisplayVersion -Value "1.0.0-test"
Set-ItemProperty $key -Name Publisher -Value "unrust contributors"
Set-ItemProperty $key -Name InstallLocation -Value $appDir
Set-ItemProperty $key -Name UninstallString -Value "powershell.exe -NoProfile -ExecutionPolicy Bypass -File `"$uninstallPath`""
Set-ItemProperty $key -Name QuietUninstallString -Value "powershell.exe -NoProfile -ExecutionPolicy Bypass -File `"$uninstallPath`""
Set-ItemProperty $key -Name EstimatedSize -Value 1024 -Type DWord
Set-ItemProperty $key -Name InstallDate -Value (Get-Date -Format "yyyyMMdd")

Write-Output "Unrust Test Dummy installed (HKCU). Leftover dir: $leftoverDir"
