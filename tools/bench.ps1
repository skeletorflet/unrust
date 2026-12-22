<#
.SYNOPSIS
  Reproducible benchmark harness: unrust vs geek.exe reference.

.DESCRIPTION
  Measures, on this machine:
    1. Binary size (unrust release exe vs geek.exe)
    2. Program enumeration time (median of N runs of `unrust list --json`)
    3. Cold startup time (process spawn -> main window handle) for both binaries
    4. Working-set RAM after startup for both binaries
  Writes raw results as JSON to docs/bench-results.json and a summary line
  per metric. Methodology notes live in docs/BENCHMARKS.md.

.PARAMETER Runs
  Number of repetitions per timed metric (default 20, startup uses 5).

.EXAMPLE
  powershell -File tools\bench.ps1
#>
[CmdletBinding()]
param(
  [int]$Runs = 20,
  [int]$StartupRuns = 5,
  [string]$UnrustExe = "target\release\unrust.exe",
  [string]$GeekExe = "geek.exe"
)

$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

function Median([double[]]$values) {
  $s = $values | Sort-Object
  $mid = [int][math]::Floor($s.Count / 2)
  if ($s.Count % 2 -eq 1) { return [double]$s[$mid] }
  return ([double]$s[$mid - 1] + [double]$s[$mid]) / 2.0
}

function Measure-Startup([string]$Path, [int]$N) {
  # Some binaries (geek.exe) are a launcher that exits immediately and
  # spawns the real UI in a child (elevated) process with a different PID
  # and even a different image name (geek.exe -> geek64.exe). So: snapshot
  # process ids before launch, then poll for any NEW process whose image
  # name starts with the exe stem and that owns a main window.
  $procName = [System.IO.Path]::GetFileNameWithoutExtension($Path) + "*"
  $times = @(); $rams = @()
  for ($i = 0; $i -lt $N; $i++) {
    $beforeIds = @(Get-Process -Name $procName -ErrorAction SilentlyContinue | Select-Object -ExpandProperty Id)
    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    $launcher = Start-Process -FilePath $Path -PassThru
    $deadline = [DateTime]::UtcNow.AddSeconds(30)
    $found = $false
    while ([DateTime]::UtcNow -lt $deadline) {
      $ui = Get-Process -Name $procName -ErrorAction SilentlyContinue |
        Where-Object { $beforeIds -notcontains $_.Id -and $_.MainWindowHandle -ne 0 }
      if ($ui) { $found = $true; break }
      Start-Sleep -Milliseconds 10
    }
    $sw.Stop()
    $newProcs = @(Get-Process -Name $procName -ErrorAction SilentlyContinue |
      Where-Object { $beforeIds -notcontains $_.Id })
    if ($found) {
      $times += $sw.Elapsed.TotalMilliseconds
      Start-Sleep -Milliseconds 300
      $ram = 0.0
      foreach ($np in $newProcs) {
        $np.Refresh()
        if (-not $np.HasExited) { $ram += $np.WorkingSet64 / 1MB }
      }
      $rams += $ram
    } else {
      Write-Warning "no window detected for $Path within 30s (run skipped)"
    }
    foreach ($np in $newProcs) { Stop-Process -Id $np.Id -Force -ErrorAction SilentlyContinue }
    Stop-Process -Id $launcher.Id -Force -ErrorAction SilentlyContinue
    Start-Sleep -Milliseconds 500
  }
  return @{ times_ms = $times; ram_mb = $rams }
}

if (-not (Test-Path $UnrustExe)) { throw "unrust exe not found at $UnrustExe - build release first: cargo build --release -p unrust-app" }
if (-not (Test-Path $GeekExe)) { throw "geek.exe reference not found at $GeekExe" }

$unrustSize = (Get-Item $UnrustExe).Length
$geekSize = (Get-Item $GeekExe).Length

# Enumeration timing via the headless CLI (unrust only; geek has no CLI).
$enumTimes = @(); $enumCount = 0
for ($i = 0; $i -lt $Runs; $i++) {
  $sw = [System.Diagnostics.Stopwatch]::StartNew()
  $out = & $UnrustExe list --json 2>$null
  $sw.Stop()
  $enumTimes += $sw.Elapsed.TotalMilliseconds
  if ($i -eq 0) {
    $parsed = $out | ConvertFrom-Json
    $enumCount = @($parsed).Count
  }
}

$unrustStartup = Measure-Startup $UnrustExe $StartupRuns
$geekStartup = Measure-Startup $GeekExe $StartupRuns

$os = Get-CimInstance Win32_OperatingSystem
$cpu = (Get-CimInstance Win32_Processor | Select-Object -First 1).Name.Trim()

$result = [ordered]@{
  machine = @{
    cpu = $cpu
    os = $os.Caption
    measured_at = (Get-Date).ToString("o")
  }
  sizes = @{
    unrust_bytes = $unrustSize
    geek_bytes = $geekSize
    ratio = [math]::Round($unrustSize / $geekSize, 3)
  }
  enumeration = @{
    runs = $Runs
    median_ms = [math]::Round((Median $enumTimes), 2)
    min_ms = [math]::Round(($enumTimes | Measure-Object -Minimum).Minimum, 2)
    max_ms = [math]::Round(($enumTimes | Measure-Object -Maximum).Maximum, 2)
    programs_found = $enumCount
  }
  startup = @{
    unrust_median_ms = [math]::Round((Median $unrustStartup.times_ms), 1)
    geek_median_ms = [math]::Round((Median $geekStartup.times_ms), 1)
    unrust_ram_mb_median = [math]::Round((Median $unrustStartup.ram_mb), 1)
    geek_ram_mb_median = [math]::Round((Median $geekStartup.ram_mb), 1)
    runs = $StartupRuns
  }
}

$outPath = Join-Path $root "docs\bench-results.json"
$result | ConvertTo-Json -Depth 5 | Set-Content -Encoding utf8 $outPath

Write-Output "=== unrust vs geek.exe ==="
Write-Output ("size:      unrust {0} B ({1:N2} MB) | geek {2} B ({3:N2} MB) | ratio {4}" -f $unrustSize, ($unrustSize/1MB), $geekSize, ($geekSize/1MB), $result.sizes.ratio)
Write-Output ("enum:      median {0} ms over {1} runs, {2} programs (CLI)" -f $result.enumeration.median_ms, $Runs, $enumCount)
Write-Output ("startup:   unrust {0} ms | geek {1} ms (median of {2})" -f $result.startup.unrust_median_ms, $result.startup.geek_median_ms, $StartupRuns)
Write-Output ("RAM:       unrust {0} MB | geek {1} MB (working set after startup)" -f $result.startup.unrust_ram_mb_median, $result.startup.geek_ram_mb_median)
Write-Output "raw results: $outPath"
