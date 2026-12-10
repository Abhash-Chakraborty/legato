<#
.SYNOPSIS
  Baseline timings and memory for the installed Legato build, for comparing a
  later build (such as the GPUI preview) on the same machine.

.DESCRIPTION
  Runs in the signed-in user's session (not over SSH: UI Automation can't see
  that desktop from a network logon). Measures:

    cold   Legato not running -> launched -> Home's search field reachable
           through UI Automation. "Cold" here means a fresh process; Windows'
           file cache stays warm, which the results say.
    warm   Legato running in the tray with its window closed -> launched again
           (single instance brings the window back) -> search field reachable.
    idle   After the window is closed to the tray and left alone, working set
           and private bytes for the whole process tree (legato.exe, its
           WebView2 processes and the transcription worker), plus CPU time
           used over the sample window.

  Every run writes one CSV row per trial and a JSON summary (median, p95, raw
  samples, build version, hardware) to -OutDir.

  It stops and restarts Legato many times, so run it only while nobody is
  using the PC. It refuses to start while a call app holds the microphone or
  the user was active in the last -IdleMinutes minutes.

.EXAMPLE
  powershell -ExecutionPolicy Bypass -File windows-baseline.ps1 -Trials 20
#>
param(
  [string]$Exe = "$env:ProgramFiles\Legato\legato.exe",
  [int]$Trials = 20,
  [int]$IdleSeconds = 120,
  [int]$IdleMinutes = 15,
  [int]$TimeoutSeconds = 60,
  [string]$OutDir = "$env:USERPROFILE\Legato-baseline",
  [string[]]$Modes = @('cold', 'warm', 'idle')
)

$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
Add-Type @'
using System;
using System.Runtime.InteropServices;
public static class Idle {
  [StructLayout(LayoutKind.Sequential)] struct LASTINPUTINFO { public uint cbSize; public uint dwTime; }
  [DllImport("user32.dll")] static extern bool GetLastInputInfo(ref LASTINPUTINFO plii);
  public static double Minutes() {
    var info = new LASTINPUTINFO(); info.cbSize = (uint)Marshal.SizeOf(info);
    GetLastInputInfo(ref info);
    return ((uint)Environment.TickCount - info.dwTime) / 60000.0;
  }
}
'@

$SearchName = 'Search transcripts or apps'   # home.search.placeholder

function Assert-Quiet {
  $idle = [Idle]::Minutes()
  if ($idle -lt $IdleMinutes) {
    throw "The PC was used $([math]::Round($idle, 1)) min ago; wait until it has been idle $IdleMinutes min."
  }
  $mic = Get-ChildItem 'HKCU:\Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\microphone' -Recurse -ErrorAction SilentlyContinue |
    Where-Object { (Get-ItemProperty $_.PSPath -ErrorAction SilentlyContinue).LastUsedTimeStop -eq 0 }
  if ($mic) { throw "An app is using the microphone; not measuring during a call." }
}

function Get-Tree([int]$RootId) {
  $all = Get-CimInstance Win32_Process | Select-Object ProcessId, ParentProcessId
  $ids = [System.Collections.Generic.List[int]]::new(); $ids.Add($RootId)
  for ($i = 0; $i -lt $ids.Count; $i++) {
    foreach ($p in $all) { if ($p.ParentProcessId -eq $ids[$i] -and -not $ids.Contains([int]$p.ProcessId)) { $ids.Add([int]$p.ProcessId) } }
  }
  $ids | ForEach-Object { Get-Process -Id $_ -ErrorAction SilentlyContinue }
}

function Get-Legato {
  Get-Process legato -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $Exe } |
    Sort-Object StartTime | Select-Object -First 1
}

function Stop-Legato {
  # The elevated copy started by the scheduled task can't be stopped from a
  # limited session; run this script elevated when that task is on.
  Get-Process legato -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction Continue
  $deadline = (Get-Date).AddSeconds(15)
  while ((Get-Process legato -ErrorAction SilentlyContinue) -and (Get-Date) -lt $deadline) {
    Start-Sleep -Milliseconds 200
  }
  if (Get-Process legato -ErrorAction SilentlyContinue) {
    throw "Legato is still running and couldn't be stopped (is it elevated while this script isn't?). Stopping here so no second copy starts."
  }
  Start-Sleep -Seconds 2
}

function Wait-Interactive([int]$ProcessId, [System.Diagnostics.Stopwatch]$Clock) {
  $root = [System.Windows.Automation.AutomationElement]::RootElement
  $byPid = New-Object System.Windows.Automation.PropertyCondition(
    [System.Windows.Automation.AutomationElement]::ProcessIdProperty, $ProcessId)
  $byName = New-Object System.Windows.Automation.PropertyCondition(
    [System.Windows.Automation.AutomationElement]::NameProperty, $SearchName)
  while ($Clock.Elapsed.TotalSeconds -lt $TimeoutSeconds) {
    $window = $root.FindFirst([System.Windows.Automation.TreeScope]::Children, $byPid)
    if ($window -and -not $window.Current.IsOffscreen) {
      $field = $window.FindFirst([System.Windows.Automation.TreeScope]::Descendants, $byName)
      if ($field) { return $Clock.Elapsed.TotalMilliseconds }
    }
    Start-Sleep -Milliseconds 25
  }
  return $null
}

function Close-Window([int]$ProcessId) {
  $root = [System.Windows.Automation.AutomationElement]::RootElement
  $byPid = New-Object System.Windows.Automation.PropertyCondition(
    [System.Windows.Automation.AutomationElement]::ProcessIdProperty, $ProcessId)
  $window = $root.FindFirst([System.Windows.Automation.TreeScope]::Children, $byPid)
  if ($window) {
    $pattern = $window.GetCurrentPattern([System.Windows.Automation.WindowPattern]::Pattern)
    $pattern.Close()   # closes to the tray; the process keeps running
  }
  Start-Sleep -Seconds 2
}

function Summary($Values) {
  $sorted = @($Values | Where-Object { $_ -ne $null } | Sort-Object)
  if ($sorted.Count -eq 0) { return @{ n = 0 } }
  $p95 = $sorted[[math]::Min($sorted.Count - 1, [math]::Ceiling(0.95 * $sorted.Count) - 1)]
  $mid = [math]::Floor(($sorted.Count - 1) / 2)
  $median = if ($sorted.Count % 2) { $sorted[$mid] } else { ($sorted[$mid] + $sorted[$mid + 1]) / 2 }
  @{ n = $sorted.Count; median = $median; p95 = $p95; samples = $sorted }
}

if (-not (Test-Path $Exe)) { throw "No Legato at $Exe" }
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
Start-Transcript -Path (Join-Path $OutDir "baseline-$(Get-Date -Format 'yyyyMMdd-HHmmss').log") | Out-Null
Assert-Quiet

$stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
$version = (Get-Item $Exe).VersionInfo.ProductVersion
$cpu = (Get-CimInstance Win32_Processor | Select-Object -First 1).Name
$ram = [math]::Round((Get-CimInstance Win32_ComputerSystem).TotalPhysicalMemory / 1GB, 1)
$os = (Get-CimInstance Win32_OperatingSystem)
$power = (powercfg /getactivescheme) -replace '.*\((.*)\).*', '$1'
$rows = [System.Collections.Generic.List[object]]::new()
$results = [ordered]@{
  build = $version; exe = $Exe; started = $stamp; cpu = $cpu; ram_gb = $ram
  os = "$($os.Caption) $($os.Version)"; power_plan = $power
  note = 'cold = new process with a warm file cache'
}

if ($Modes -contains 'cold') {
  $times = @()
  for ($i = 1; $i -le $Trials; $i++) {
    Assert-Quiet
    Stop-Legato
    $clock = [System.Diagnostics.Stopwatch]::StartNew()
    $proc = Start-Process -FilePath $Exe -PassThru
    $ms = Wait-Interactive $proc.Id $clock
    $times += $ms
    $rows.Add([pscustomobject]@{ mode = 'cold'; trial = $i; ms = $ms })
    Write-Host "cold $i/$Trials : $ms ms"
  }
  $results.cold_ms = Summary $times
}

if ($Modes -contains 'warm') {
  if (-not (Get-Legato)) { Start-Process -FilePath $Exe | Out-Null; Start-Sleep -Seconds 10 }
  $times = @()
  for ($i = 1; $i -le $Trials; $i++) {
    Assert-Quiet
    $app = Get-Legato
    Close-Window $app.Id
    $clock = [System.Diagnostics.Stopwatch]::StartNew()
    Start-Process -FilePath $Exe | Out-Null   # second instance hands over and exits
    $ms = Wait-Interactive $app.Id $clock
    $times += $ms
    $rows.Add([pscustomobject]@{ mode = 'warm'; trial = $i; ms = $ms })
    Write-Host "warm $i/$Trials : $ms ms"
  }
  $results.warm_ms = Summary $times
}

if ($Modes -contains 'idle') {
  Assert-Quiet
  $app = Get-Legato
  if (-not $app) { Start-Process -FilePath $Exe | Out-Null; Start-Sleep -Seconds 10; $app = Get-Legato }
  Close-Window $app.Id
  Start-Sleep -Seconds 30
  $before = Get-Tree $app.Id
  $cpuBefore = ($before | ForEach-Object { $_.TotalProcessorTime.TotalMilliseconds } | Measure-Object -Sum).Sum
  Start-Sleep -Seconds $IdleSeconds
  $after = Get-Tree $app.Id
  $cpuAfter = ($after | ForEach-Object { $_.TotalProcessorTime.TotalMilliseconds } | Measure-Object -Sum).Sum
  $results.idle = [ordered]@{
    seconds = $IdleSeconds
    processes = @($after | ForEach-Object { $_.ProcessName })
    working_set_mb = [math]::Round((($after | Measure-Object WorkingSet64 -Sum).Sum) / 1MB, 1)
    private_mb = [math]::Round((($after | Measure-Object PrivateMemorySize64 -Sum).Sum) / 1MB, 1)
    cpu_percent_of_one_core = [math]::Round(100 * ($cpuAfter - $cpuBefore) / ($IdleSeconds * 1000), 3)
  }
  $rows.Add([pscustomobject]@{ mode = 'idle'; trial = 1; ms = $null })
  Write-Host "idle: $($results.idle.working_set_mb) MB working set, $($results.idle.private_mb) MB private"
}

$rows | Export-Csv -NoTypeInformation -Path (Join-Path $OutDir "baseline-$stamp.csv")
$results | ConvertTo-Json -Depth 5 | Set-Content -Encoding UTF8 (Join-Path $OutDir "baseline-$stamp.json")
Write-Host "Wrote $OutDir\baseline-$stamp.json"
Stop-Transcript | Out-Null
