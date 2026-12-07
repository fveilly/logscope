# Downloads the LogChunks data set (Zenodo record 3632351, 24 MB) into
# corpus/external/logchunks, checks it against corpus/logchunks.sha256 and writes the
# bench-mcp annotations with `logscope-corpus logchunks`.
#
# The data is not part of this repository. LogChunks is published under CC BY 4.0 by
# Brandt, Panichella and Beller ("LogChunks: A Data Set for Build Log Analysis", MSR 2020,
# https://doi.org/10.5281/zenodo.3632351); every copy must credit them. Only the logs,
# the labels, the readme and the repository list are extracted.
param([string]$Out = "corpus/external/logchunks")

$ErrorActionPreference = "Stop"
$download = "$Out-download"
$zip = Join-Path $download "LogChunks.zip"
New-Item -ItemType Directory -Force $download | Out-Null
if (-not (Test-Path $zip)) {
    Invoke-WebRequest -UseBasicParsing "https://zenodo.org/api/records/3632351/files/LogChunks.zip/content" -OutFile $zip
}
$hash = ((Get-Content "corpus/logchunks.sha256" | Where-Object { $_ -match '\S' }) -split '\s+')[0]
if ((Get-FileHash -Algorithm SHA256 $zip).Hash.ToLower() -ne $hash) { throw "digest mismatch: $zip" }

if (Test-Path $Out) { Remove-Item -Recurse -Force $Out }
Add-Type -AssemblyName System.IO.Compression.FileSystem
$root = [System.IO.Path]::GetFullPath($Out)
$archive = [System.IO.Compression.ZipFile]::OpenRead((Resolve-Path $zip))
try {
    foreach ($e in $archive.Entries) {
        $name = $e.FullName
        if (-not $name.StartsWith("LogChunks/") -or $name.EndsWith("/") -or $name.EndsWith(".DS_Store")) { continue }
        $rel = $name.Substring("LogChunks/".Length)
        if (-not ($rel.StartsWith("logs/") -or $rel.StartsWith("build-failure-reason/") -or $rel -eq "readme.md" -or $rel -eq "repositories.txt")) { continue }
        $dest = [System.IO.Path]::GetFullPath((Join-Path $root $rel))
        if (-not $dest.StartsWith($root)) { throw "entry outside the target: $name" }
        New-Item -ItemType Directory -Force (Split-Path $dest) | Out-Null
        [System.IO.Compression.ZipFileExtensions]::ExtractToFile($e, $dest)
    }
} finally {
    $archive.Dispose()
}
cargo run -q --release -p logscope-corpus -- logchunks --dir $Out
