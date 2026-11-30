<#
Paired startup comparison of two Bowser executables.

Each pair launches both executables, alternating which goes first (AB, BA, AB, ...). Each launch
uses a fresh, disposable data directory, or a per-executable warm one primed by one untimed launch.
The script sends no keystrokes. It waits a fixed settle time, closes the window with WM_CLOSE,
waits for the whole process group to exit, and only then reads Bowser's benchmark event log,
because Bowser writes that log at shutdown. It never kills a process.

powershell -NoProfile -ExecutionPolicy Bypass -File tools\measure\paired-startup.ps1 `
    -BaselineExe A.exe -CandidateExe B.exe -Pairs 10 -OutputDirectory out
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)] [string] $BaselineExe,
    [Parameter(Mandatory)] [string] $CandidateExe,
    [ValidateRange(1,50)] [int] $Pairs = 10,
    [ValidateRange(3,60)] [int] $SettleSeconds = 12,
    [Parameter(Mandatory)] [string] $OutputDirectory
)
$ErrorActionPreference = 'Stop'
if (-not ('BowserPairedStartup.Native' -as [type])) {
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
using System.Text;
namespace BowserPairedStartup {
public static class Native {
  public delegate bool EnumProc(IntPtr h, IntPtr l);
  [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc cb, IntPtr l);
  [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
  [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern int GetClassName(IntPtr h, StringBuilder s, int n);
  [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr h, uint m, IntPtr w, IntPtr l);
  public static IntPtr FindMain(uint pid) {
    IntPtr found = IntPtr.Zero;
    EnumWindows((h, l) => { uint p; GetWindowThreadProcessId(h, out p);
      if (p == pid && IsWindowVisible(h)) { var sb = new StringBuilder(64); GetClassName(h, sb, 64);
        if (sb.ToString() == "BowserNativeWindow") { found = h; return false; } }
      return true; }, IntPtr.Zero);
    return found;
  }
}
}
'@
}

$Events = 'window_visible','chrome_painted','engine_ready','html_toolbar_ready','html_chrome_shown','html_popup_ready'
$out = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($OutputDirectory)
$out = Join-Path $out ([guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $out | Out-Null
$work = Join-Path $env:TEMP ('bowser-paired-startup-' + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Force $work | Out-Null
$exes = [ordered]@{ baseline = (Resolve-Path $BaselineExe).Path; candidate = (Resolve-Path $CandidateExe).Path }

function Get-Group([int] $RootPid, [string] $ProfileDir) {
    $all = @(Get-CimInstance Win32_Process)
    $ids = New-Object 'System.Collections.Generic.HashSet[int]'; [void]$ids.Add($RootPid)
    foreach ($p in $all) { if ($p.CommandLine -and $p.CommandLine.IndexOf($ProfileDir, [StringComparison]::OrdinalIgnoreCase) -ge 0) { [void]$ids.Add([int]$p.ProcessId) } }
    $changed = $true
    while ($changed) { $changed = $false; foreach ($p in $all) { if ($ids.Contains([int]$p.ParentProcessId) -and -not $ids.Contains([int]$p.ProcessId)) { [void]$ids.Add([int]$p.ProcessId); $changed = $true } } }
    @($all | Where-Object { $ids.Contains([int]$_.ProcessId) })
}

function Remove-RunProfile([string] $ProfileDir) {
    $root = [IO.Path]::GetFullPath($work)
    foreach ($path in $ProfileDir, "$ProfileDir.appdata", "$ProfileDir-appdata") {
        $full = [IO.Path]::GetFullPath($path)
        if ([IO.Path]::GetDirectoryName($full) -ne $root) { throw "Unexpected profile path $full" }
        if (Test-Path -LiteralPath $full) { Remove-Item -LiteralPath $full -Recurse -Force }
    }
}

function Invoke-Launch([string] $Label, [string] $ProfileDir, [string] $LogPath) {
    New-Item -ItemType Directory -Force "$ProfileDir.appdata" | Out-Null
    $args_ = @('--benchmark-log', "`"$LogPath`"", '--benchmark-user-data-dir', "`"$ProfileDir`"", '--data-dir', "`"$ProfileDir-appdata`"")
    $saved = $env:LOCALAPPDATA
    $env:LOCALAPPDATA = "$ProfileDir.appdata"
    $sw = [Diagnostics.Stopwatch]::StartNew()
    try { $p = Start-Process -FilePath $exes[$Label] -ArgumentList $args_ -PassThru } finally { $env:LOCALAPPDATA = $saved }
    $main = [IntPtr]::Zero
    while ($main.ToInt64() -eq 0 -and $sw.ElapsedMilliseconds -lt 15000) { $main = [BowserPairedStartup.Native]::FindMain([uint32]$p.Id); if ($main.ToInt64() -eq 0) { Start-Sleep -Milliseconds 2 } }
    $outer = if ($main.ToInt64() -ne 0) { $sw.Elapsed.TotalMilliseconds } else { $null }
    Start-Sleep -Seconds $SettleSeconds
    $root = @(Get-CimInstance Win32_Process -Filter "ProcessId=$($p.Id)")
    $priv = if ($root.Count) { [math]::Round($root[0].PrivatePageCount / 1MB, 2) } else { $null }
    if ($main.ToInt64() -ne 0) { [void][BowserPairedStartup.Native]::PostMessage($main, 0x0010, [IntPtr]::Zero, [IntPtr]::Zero) }
    $deadline = (Get-Date).AddSeconds(90)
    $clean = $false
    while ((Get-Date) -lt $deadline) { if (@(Get-Group $p.Id $ProfileDir).Count -eq 0) { $clean = $true; break }; Start-Sleep -Milliseconds 250 }
    $e = @{}
    if (Test-Path -LiteralPath $LogPath) {
        foreach ($line in @(Get-Content -LiteralPath $LogPath | Select-Object -Skip 1)) {
            $f = $line.Split(','); $ms = 0.0
            if ($f.Count -ge 2 -and -not $e.ContainsKey($f[0]) -and [double]::TryParse($f[1], [Globalization.NumberStyles]::Float, [Globalization.CultureInfo]::InvariantCulture, [ref]$ms)) { $e[$f[0]] = $ms }
        }
    }
    $row = [ordered]@{ exe = $Label; outer_visible_ms = if ($null -ne $outer) { [math]::Round($outer, 1) } else { $null }; host_private_mb = $priv; clean_exit = $clean }
    foreach ($name in $Events) { $row["${name}_ms"] = $e[$name] }
    [pscustomobject]$row
}

foreach ($label in $exes.Keys) {
    $prime = Invoke-Launch $label (Join-Path $work "warm-$label") (Join-Path $out "prime-$label.csv")
    $prime | Export-Csv -LiteralPath (Join-Path $out "prime-$label-status.csv") -NoTypeInformation
    if (!$prime.clean_exit -or $null -eq $prime.html_chrome_shown_ms) {
        throw "Failed warm-up for $label. Results saved in $out."
    }
}

$rows = @()
for ($i = 0; $i -lt $Pairs; $i++) {
    $order = if ($i % 2 -eq 0) { @('baseline','candidate') } else { @('candidate','baseline') }
    foreach ($kind in 'fresh','warm') {
        foreach ($label in $order) {
            $profile = if ($kind -eq 'fresh') { Join-Path $work "fresh-$label-$i" } else { Join-Path $work "warm-$label" }
            $row = Invoke-Launch $label $profile (Join-Path $out "$kind-$label-$i.csv")
            $row | Add-Member pair $i; $row | Add-Member kind $kind; $row | Add-Member first $order[0]
            $rows += $row
            $rows | Export-Csv -LiteralPath (Join-Path $out 'paired-startup.csv') -NoTypeInformation
            if (!$row.clean_exit) { throw "Process group still alive. Stopped after $kind $label $i. Results saved in $out." }
            Write-Host ("pair {0} {1} {2}: visible {3} ms, html_chrome_shown {4} ms, clean {5}" -f $i, $kind, $label, $row.outer_visible_ms, $row.html_chrome_shown_ms, $row.clean_exit)
            if ($kind -eq 'fresh') { Remove-RunProfile $profile }

        }
    }
}
foreach ($label in $exes.Keys) { Remove-RunProfile (Join-Path $work "warm-$label") }
$csv = Join-Path $out 'paired-startup.csv'
$rows | Export-Csv -LiteralPath $csv -NoTypeInformation

function Get-Median([double[]] $xs) { if (-not $xs.Count) { return $null }; $s = $xs | Sort-Object; if ($s.Count % 2) { $s[[int][math]::Floor($s.Count / 2)] } else { ($s[$s.Count / 2 - 1] + $s[$s.Count / 2]) / 2 } }
$lines = @('# Paired startup', '', "Baseline: $($exes.baseline) (SHA-256 $((Get-FileHash $exes.baseline).Hash))", "Candidate: $($exes.candidate) (SHA-256 $((Get-FileHash $exes.candidate).Hash))", "Pairs: $Pairs, settle $SettleSeconds s, recorded $(Get-Date -Format s). Each included run presented the HTML chrome and exited cleanly. Runs whose process group exited within 90 s: $(@($rows | Where-Object clean_exit).Count) of $($rows.Count).", '', '| Profile | Metric | Baseline median | Candidate median | Median of paired ratios (candidate / baseline) | Valid pairs |', '| --- | --- | --- | --- | --- | --- |')
foreach ($kind in 'fresh','warm') {
    foreach ($metric in @('outer_visible_ms', 'host_private_mb') + ($Events | ForEach-Object { "${_}_ms" })) {
        $ratios = @(); $a = @(); $b = @()
        for ($i = 0; $i -lt $Pairs; $i++) {
            $ra = $rows | Where-Object { $_.pair -eq $i -and $_.kind -eq $kind -and $_.exe -eq 'baseline' -and $_.clean_exit -and $null -ne $_.html_chrome_shown_ms }
            $rb = $rows | Where-Object { $_.pair -eq $i -and $_.kind -eq $kind -and $_.exe -eq 'candidate' -and $_.clean_exit -and $null -ne $_.html_chrome_shown_ms }
            if ($ra -and $rb -and $null -ne $ra.$metric -and $null -ne $rb.$metric -and [double]$ra.$metric -gt 0) {
                $a += [double]$ra.$metric; $b += [double]$rb.$metric; $ratios += [double]$rb.$metric / [double]$ra.$metric
            }
        }
        $fmt = { param($v) if ($null -eq $v) { 'n/a' } else { '{0:N1}' -f $v } }
        $lines += "| $kind | $metric | $(& $fmt (Get-Median $a)) | $(& $fmt (Get-Median $b)) | $(if ($ratios.Count) { '{0:N3}' -f (Get-Median $ratios) } else { 'n/a' }) | $($ratios.Count) |"
    }
}
$lines += '', "Raw rows: paired-startup.csv. Event logs: fresh-*.csv and warm-*.csv in this folder."
$lines | Set-Content -LiteralPath (Join-Path $out 'paired-startup.md') -Encoding UTF8
$lines
