# M8 index benchmark (Windows): each command is a separate `logscope` process, timed end to end.
# Peak working set and peak private bytes come from GetProcessMemoryInfo on the process handle
# after exit: the .NET Framework counters of PowerShell 5.1 saturate at 2 GiB.
# Usage: powershell -File docs/benchmarks/scripts/index-bench.ps1 -Files corpus/generated/noise/noise-1024mib.log -Out bench-out/m8.json
param(
    [string]$Logscope = "target/release/logscope.exe",
    [Parameter(Mandatory = $true)][string[]]$Files,
    [int]$Runs = 3,
    [string]$Out = "bench-out/m8-index.json",
    [string]$HomeDir = "bench-out/m8-home"
)

$ErrorActionPreference = "Stop"
$Logscope = (Resolve-Path $Logscope).Path
New-Item -ItemType Directory -Force (Split-Path $Out) | Out-Null
New-Item -ItemType Directory -Force $HomeDir | Out-Null
$env:LOGSCOPE_HOME = (Resolve-Path $HomeDir).Path
$stdout = Join-Path $env:LOGSCOPE_HOME "stdout.txt"

Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
public static class PeakMemory {
    [StructLayout(LayoutKind.Sequential)]
    struct Counters {
        public uint cb; public uint PageFaultCount;
        public UIntPtr PeakWorkingSetSize; public UIntPtr WorkingSetSize;
        public UIntPtr QuotaPeakPagedPoolUsage; public UIntPtr QuotaPagedPoolUsage;
        public UIntPtr QuotaPeakNonPagedPoolUsage; public UIntPtr QuotaNonPagedPoolUsage;
        public UIntPtr PagefileUsage; public UIntPtr PeakPagefileUsage;
    }
    [DllImport("kernel32.dll", EntryPoint = "K32GetProcessMemoryInfo", SetLastError = true)]
    static extern bool GetInfo(IntPtr process, out Counters counters, uint size);
    // Peak working set and peak private (pagefile-backed) bytes.
    public static ulong[] Peaks(IntPtr process) {
        Counters c;
        if (!GetInfo(process, out c, (uint)Marshal.SizeOf(typeof(Counters)))) {
            throw new System.ComponentModel.Win32Exception(Marshal.GetLastWin32Error());
        }
        return new ulong[] { c.PeakWorkingSetSize.ToUInt64(), c.PeakPagefileUsage.ToUInt64() };
    }
}
"@

function Measure-Logscope([string[]]$Arguments) {
    $quoted = $Arguments | ForEach-Object { if ($_ -match '\s') { '"' + $_ + '"' } else { $_ } }
    $watch = [Diagnostics.Stopwatch]::StartNew()
    $p = Start-Process -FilePath $Logscope -ArgumentList $quoted -NoNewWindow -PassThru -RedirectStandardOutput $stdout
    # Holding the handle keeps the exit code and the memory counters readable after exit.
    $handle = $p.Handle
    $p.WaitForExit()
    $watch.Stop()
    $peaks = [PeakMemory]::Peaks($handle)
    $ws = $peaks[0]; $private = $peaks[1]
    [pscustomobject]@{
        ms          = $watch.ElapsedMilliseconds
        exit        = $p.ExitCode
        ws_mib      = [Math]::Round($ws / 1MB, 1)
        private_mib = [Math]::Round($private / 1MB, 1)
        out_bytes   = (Get-Item $stdout).Length
    }
}

$cases = [ordered]@{
    "overview"         = @("overview")
    "search-component" = @("search", "-c", "bt_hci", "--severity-min", "error")
    "search-literal"   = @("search", "-t", "Request completed")
    "search-nomatch"   = @("search", "-t", "freeze", "-t", "stall", "-t", "buffering")
    "search-relevance" = @("search", "-t", "restartIfDisabled", "--sort", "relevance")
    "anomalies"        = @("anomalies")
}

$results = @()
foreach ($file in $Files) {
    $path = (Resolve-Path $file).Path
    $size = (Get-Item $path).Length
    Get-ChildItem $env:LOGSCOPE_HOME -Recurse -Filter "*.lsi" -ErrorAction SilentlyContinue | Remove-Item -Force
    $cold = Measure-Logscope (@("overview", $path))
    $index = Get-ChildItem $env:LOGSCOPE_HOME -Recurse -Filter "*.lsi" | Select-Object -First 1
    $results += [pscustomobject]@{ file = (Split-Path $path -Leaf); bytes = $size; case = "overview-cold"; runs = 1
        median_ms = $cold.ms; max_ms = $cold.ms; ws_mib = $cold.ws_mib; private_mib = $cold.private_mib
        exit = $cold.exit; out_bytes = $cold.out_bytes; index_bytes = $index.Length }
    foreach ($name in $cases.Keys) {
        $runsOut = @()
        for ($i = 0; $i -lt $Runs; $i++) {
            $case = @($cases[$name])
            $cmd = @($case[0], $path)
            if ($case.Count -gt 1) { $cmd += $case[1..($case.Count - 1)] }
            $runsOut += Measure-Logscope $cmd
        }
        $sorted = $runsOut | Sort-Object ms
        $results += [pscustomobject]@{ file = (Split-Path $path -Leaf); bytes = $size; case = $name; runs = $Runs
            median_ms = $sorted[[int][Math]::Floor($Runs / 2)].ms; max_ms = ($runsOut | Measure-Object ms -Maximum).Maximum
            ws_mib = ($runsOut | Measure-Object ws_mib -Maximum).Maximum
            private_mib = ($runsOut | Measure-Object private_mib -Maximum).Maximum
            exit = ($runsOut | Select-Object -Last 1).exit; out_bytes = ($runsOut | Select-Object -Last 1).out_bytes
            index_bytes = $index.Length }
    }
}
$results | ConvertTo-Json -Depth 3 | Out-File -Encoding utf8 $Out
$results | Format-Table file, case, median_ms, max_ms, ws_mib, private_mib, exit, out_bytes -AutoSize | Out-String -Width 200
