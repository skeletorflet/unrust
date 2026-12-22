<#
.SYNOPSIS
  Removes every trace the install-dummy.ps1 script created, including the
  simulated leftovers. Used to reset state after an end-to-end test.
#>
$ErrorActionPreference = "SilentlyContinue"

Remove-Item -Recurse -Force (Join-Path $env:LOCALAPPDATA "UnrustTestDummy")
Remove-Item -Recurse -Force (Join-Path $env:LOCALAPPDATA "UnrustTestDummyLeftover")
Remove-Item -Recurse -Force "HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\UnrustTestDummy"
Remove-Item -Recurse -Force "HKCU:\Software\UnrustTestDummy"

Write-Output "Unrust Test Dummy fully removed."
