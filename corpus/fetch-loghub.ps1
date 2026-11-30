# Downloads the loghub 2k samples (https://github.com/logpai/loghub) into
# corpus/external/loghub and checks them against corpus/loghub.sha256.
#
# The data is not part of this repository: loghub is "freely available for research or
# academic work"; every copy must keep its license notice (downloaded as LICENSE) and refer
# to the loghub repository and paper (Zhu et al., "Loghub: A Large Collection of System Log
# Datasets for AI-driven Log Analytics", ISSRE 2023).
param([string]$Out = "corpus/external/loghub")

$ErrorActionPreference = "Stop"
$base = "https://raw.githubusercontent.com/logpai/loghub/master"
$datasets = "Android","Apache","BGL","Hadoop","HDFS","HealthApp","HPC","Linux","Mac","OpenSSH","OpenStack","Proxifier","Spark","Thunderbird","Windows","Zookeeper"
$extra = @{ "BGL" = @("BGL_templates.csv"); "HDFS" = @("HDFS_templates.csv") }

New-Item -ItemType Directory -Force $Out | Out-Null
Invoke-WebRequest -UseBasicParsing "$base/LICENSE" -OutFile (Join-Path $Out "LICENSE")
foreach ($d in $datasets) {
    $dir = Join-Path $Out $d
    New-Item -ItemType Directory -Force $dir | Out-Null
    $files = @("${d}_2k.log", "${d}_2k.log_structured.csv", "${d}_2k.log_templates.csv", "README.md")
    if ($extra.ContainsKey($d)) { $files += $extra[$d] }
    foreach ($f in $files) {
        Invoke-WebRequest -UseBasicParsing "$base/$d/$f" -OutFile (Join-Path $dir $f)
    }
}

# Check against the pinned digests.
$expected = Get-Content "corpus/loghub.sha256" | Where-Object { $_ -match '\S' }
$bad = 0
foreach ($line in $expected) {
    $hash, $rel = $line -split '\s+', 2
    $path = Join-Path $Out $rel
    $actual = (Get-FileHash -Algorithm SHA256 $path).Hash.ToLower()
    if ($actual -ne $hash) { Write-Error "digest mismatch: $rel" -ErrorAction Continue; $bad++ }
}
if ($bad -gt 0) { exit 1 }
Write-Output "loghub samples OK ($($expected.Count) files)"
