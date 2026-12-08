# M13.3 comparison with ripgrep and grep (Windows): the same queries on the same files, each
# a separate process timed end to end, with its peak working set (resident memory, including
# the pages of mapped files) and peak private bytes (memory the process owns). LogScope is
# measured cold (no index: build, then query) and warm (cached index); ripgrep and grep scan
# the file on every run. The OS file cache is not flushed (that needs administrator rights):
# every tool reads a file already in memory after the first run.
# Usage (one file per run: -File does not split a list): powershell -File docs/benchmarks/scripts/tool-compare.ps1 -Files corpus/generated/noise/noise-100mib.log -Out bench-out/tools.json
param(
    [string]$Logscope = "target/release/logscope.exe",
    [string]$Rg = "rg",
    [string]$Grep = "C:\Program Files\Git\usr\bin\grep.exe",
    [Parameter(Mandatory = $true)][string[]]$Files,
    [int]$Runs = 5,
    [string]$Out = "bench-out/tool-compare.json",
    [string]$HomeDir = "bench-out/tool-compare-home"
)

$ErrorActionPreference = "Stop"
$Logscope = (Resolve-Path $Logscope).Path
$Rg = (Get-Command $Rg).Source
$Grep = (Get-Command $Grep).Source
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
    public static ulong[] Peaks(IntPtr process) {
        Counters c;
        if (!GetInfo(process, out c, (uint)Marshal.SizeOf(typeof(Counters)))) {
            throw new System.ComponentModel.Win32Exception(Marshal.GetLastWin32Error());
        }
        return new ulong[] { c.PeakWorkingSetSize.ToUInt64(), c.PeakPagefileUsage.ToUInt64() };
    }
}
"@

function Measure-Run([string]$Exe, [string[]]$Arguments) {
    $quoted = $Arguments | ForEach-Object { if ($_ -match '[\s|]') { '"' + $_ + '"' } else { $_ } }
    $watch = [Diagnostics.Stopwatch]::StartNew()
    $p = Start-Process -FilePath $Exe -ArgumentList $quoted -NoNewWindow -PassThru -RedirectStandardOutput $stdout
    # Holding the handle keeps the exit code and the memory counters readable after exit.
    $handle = $p.Handle
    $p.WaitForExit()
    $watch.Stop()
    $peaks = [PeakMemory]::Peaks($handle)
    [pscustomobject]@{
        ms          = $watch.ElapsedMilliseconds
        exit        = $p.ExitCode
        ws_mib      = [Math]::Round($peaks[0] / 1MB, 1)
        private_mib = [Math]::Round($peaks[1] / 1MB, 1)
        out_bytes   = (Get-Item $stdout).Length
    }
}

function Summary($file, $bytes, $tool, $case, $phase, $runsOut) {
    $sorted = @($runsOut | Sort-Object ms)
    [pscustomobject]@{
        file = $file; bytes = $bytes; tool = $tool; case = $case; phase = $phase; runs = $sorted.Count
        median_ms = $sorted[[int][Math]::Floor($sorted.Count / 2)].ms
        min_ms = $sorted[0].ms; max_ms = $sorted[-1].ms
        ws_mib = ($runsOut | Measure-Object ws_mib -Maximum).Maximum
        private_mib = ($runsOut | Measure-Object private_mib -Maximum).Maximum
        exit = $sorted[-1].exit; out_bytes = $sorted[-1].out_bytes
    }
}

# Each case: the LogScope command, then the ripgrep and grep arguments that count the same
# lines. `-list` variants print the matching lines, as an agent's grep would.
$cases = [ordered]@{
    "literal"   = @{ logscope = @("search", "{f}", "-t", "Request completed")
                     rg = @("-c", "-F", "Request completed", "{f}"); grep = @("-c", "-F", "Request completed", "{f}")
                     list = @("-F", "Request completed", "{f}") }
    "component" = @{ logscope = @("search", "{f}", "-c", "bt_hci", "--severity-min", "error")
                     rg = @("-c", " E bt_hci +:", "{f}"); grep = @("-c", "-E", " E bt_hci +:", "{f}")
                     list = @(" E bt_hci +:", "{f}") }
    "nomatch"   = @{ logscope = @("search", "{f}", "-t", "freeze", "-t", "stall", "-t", "buffering")
                     rg = @("-c", "-i", "freeze|stall|buffering", "{f}"); grep = @("-c", "-i", "-E", "freeze|stall|buffering", "{f}")
                     list = $null }
    "rank"      = @{ logscope = @("rank", "{f}", "-t", "timeout"); rg = $null; grep = $null; list = $null }
}

function Fill([string[]]$Template, [string]$Path) { $Template | ForEach-Object { $_.Replace("{f}", $Path) } }

$results = @()
foreach ($file in $Files) {
    $path = (Resolve-Path $file).Path
    $leaf = Split-Path $path -Leaf
    $size = (Get-Item $path).Length
    # Read the file once so that every tool starts from the same file cache.
    $null = Measure-Run $Rg @("-c", "-F", "a-string-that-does-not-occur", $path)
    Get-ChildItem $env:LOGSCOPE_HOME -Recurse -Filter "*.lsi" -ErrorAction SilentlyContinue | Remove-Item -Force
    $cold = Measure-Run $Logscope @("overview", $path)
    $results += Summary $leaf $size "logscope" "index" "cold" @($cold)
    $index = Get-ChildItem $env:LOGSCOPE_HOME -Recurse -Filter "*.lsi" | Select-Object -First 1
    $results[-1] | Add-Member index_bytes $index.Length
    foreach ($name in $cases.Keys) {
        $c = $cases[$name]
        $results += Summary $leaf $size "logscope" $name "warm" @(1..$Runs | ForEach-Object { Measure-Run $Logscope (Fill $c.logscope $path) })
        if ($c.rg) {
            $results += Summary $leaf $size "rg" $name "scan" @(1..$Runs | ForEach-Object { Measure-Run $Rg (Fill $c.rg $path) })
            $results += Summary $leaf $size "grep" $name "scan" @(1..$Runs | ForEach-Object { Measure-Run $Grep (Fill $c.grep $path) })
        }
        if ($c.list) {
            $results += Summary $leaf $size "rg" "$name-list" "scan" @(1..$Runs | ForEach-Object { Measure-Run $Rg (Fill $c.list $path) })
        }
    }
    # A cold query: the first one after the index is removed, build included.
    Get-ChildItem $env:LOGSCOPE_HOME -Recurse -Filter "*.lsi" | Remove-Item -Force
    $results += Summary $leaf $size "logscope" "literal" "cold" @(Measure-Run $Logscope (Fill $cases["literal"].logscope $path))
}
Remove-Item $stdout -ErrorAction SilentlyContinue
$results | ConvertTo-Json -Depth 3 | Out-File -Encoding utf8 $Out
$results | Format-Table file, tool, case, phase, median_ms, min_ms, max_ms, ws_mib, private_mib, exit, out_bytes -AutoSize | Out-String -Width 220
