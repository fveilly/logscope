# Clean-environment smoke test of the Windows release archive (ADR-0074).
#
# Without -Zip, packages target/x86_64-pc-windows-msvc/release/logscope.exe the way
# .github/workflows/release.yml does (build it first with the same RUSTFLAGS). With -Zip,
# tests an archive and its .sha256 file, for example a release workflow artifact.
#
# The archive is installed into a fresh directory, with a PATH holding only that directory
# and System32, and LOGSCOPE_HOME, LOGSCOPE_CONFIG and LOCALAPPDATA pointing to empty
# directories. Run from the repository root: powershell -File tools/release-smoke.ps1
param(
    [string]$Zip = "",
    [string]$Out = (Join-Path ([IO.Path]::GetTempPath()) "logscope-release-smoke")
)
$ErrorActionPreference = "Stop"
$repo = (Get-Location).Path
$fixture = Join-Path $repo "tests\fixtures\logcat\threadtime.log"
$fail = 0
function Check([string]$what, [bool]$ok, [string]$detail = "") {
    if ($ok) { "PASS $what" } else { "FAIL $what $detail"; $script:fail++ }
}

if (Test-Path $Out) { Remove-Item -Recurse -Force $Out }
New-Item -ItemType Directory -Force $Out | Out-Null

if ($Zip -eq "") {
    $target = "x86_64-pc-windows-msvc"
    $version = (cargo pkgid --locked -p logscope-cli) -replace '.*[#@]', ''
    $name = "logscope-$version-$target"
    $dir = Join-Path $Out $name
    New-Item -ItemType Directory -Force $dir | Out-Null
    cargo run -q --release --locked -p logscope-release -- notices --target $target --out "$dir/THIRD-PARTY-LICENSES.txt"
    cargo run -q --release --locked -p logscope-release -- sbom --target $target --out "$dir/logscope.cdx.json"
    Copy-Item "target/$target/release/logscope.exe" $dir
    Copy-Item -Recurse plugin "$dir/plugin"
    Copy-Item README.md, LICENSE $dir
    $Zip = Join-Path $Out "$name.zip"
    Compress-Archive -Path $dir -DestinationPath $Zip
    $hash = (Get-FileHash -Algorithm SHA256 $Zip).Hash.ToLower()
    Set-Content -Encoding ascii -Path "$Zip.sha256" -Value "$hash  $name.zip"
}
$name = [IO.Path]::GetFileNameWithoutExtension($Zip)
$version = ($name -split '-')[1]

$root = Join-Path $Out "clean"
New-Item -ItemType Directory -Force "$root/download", "$root/home", "$root/appdata", "$root/bin", "$root/work" | Out-Null
Copy-Item $Zip, "$Zip.sha256" "$root/download"
Set-Location "$root/download"
$expected = (Get-Content "$name.zip.sha256").Split(" ")[0]
Check "sha256 matches" ((Get-FileHash "$name.zip" -Algorithm SHA256).Hash.ToLower() -eq $expected)
Expand-Archive "$name.zip" -DestinationPath .
$base = (Resolve-Path $name).Path
$contents = Get-ChildItem -Recurse -File -Force $name | ForEach-Object { $_.FullName.Substring($base.Length + 1) }
foreach ($f in "logscope.exe", "README.md", "LICENSE", "THIRD-PARTY-LICENSES.txt", "logscope.cdx.json", "plugin\.claude-plugin\plugin.json", "plugin\.mcp.json", "plugin\skills\investigate\SKILL.md", "plugin\hooks\hooks.json") {
    Check "archive has $f" ($contents -contains $f)
}
$exe = Get-Content -Raw -Encoding Byte "$name\logscope.exe"
$imports = [Text.Encoding]::ASCII.GetString($exe)
Check "no vcruntime140.dll dependency" (-not ($imports -match "(?i)vcruntime140"))

Copy-Item "$name\logscope.exe" "$root/bin"
$env:PATH = "$root\bin;$env:SystemRoot\System32"
$env:LOGSCOPE_HOME = "$root\home"
$env:LOGSCOPE_CONFIG = "$root\home\none.toml"
$env:LOCALAPPDATA = "$root\appdata"
Set-Location "$root/work"
Copy-Item $fixture "$root/work/app.log"
$log = Join-Path "$root\work" "app.log"

$v = & logscope --version
Check "--version is $version" ($v -eq "logscope $version") $v
$plugin = (Get-Content "$root\download\$name\plugin\.claude-plugin\plugin.json" -Raw | ConvertFrom-Json).version
Check "plugin version is $version" ($plugin -eq $version) $plugin
$hookOut = '{}' | & logscope hook post-tool-use
Check "hook is inert" ($LASTEXITCODE -eq 0 -and [string]::IsNullOrWhiteSpace($hookOut)) "$LASTEXITCODE $hookOut"

$ov = & logscope overview $log --json | ConvertFrom-Json
Check "overview of a logcat file" ($ov.source.format -eq "logcat" -and $ov.source.events -eq 13) ($ov.source | ConvertTo-Json -Compress)
& logscope rank $log --terms timeout --json | Out-Null
Check "rank" ($LASTEXITCODE -eq 0)

$run = & logscope run -- cmd /c "echo smoke-out && exit 3"
Check "run keeps the exit code" ($LASTEXITCODE -eq 3) "$LASTEXITCODE"
Check "run prints a preview" (($run -join "`n") -match "smoke-out")
& logscope captures list | Out-Null
Check "captures list" ($LASTEXITCODE -eq 0)

$requests = @(
    '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"smoke","version":"0"}}}',
    '{"jsonrpc":"2.0","method":"notifications/initialized"}',
    '{"jsonrpc":"2.0","id":2,"method":"tools/list"}',
    ('{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"open_investigation","arguments":{"sources":[{"path":' + (ConvertTo-Json $log) + '}]}}}')
)
$responses = $requests | & logscope mcp 2>$null | ForEach-Object { $_ | ConvertFrom-Json }
$init = $responses | Where-Object { $_.id -eq 1 }
Check "mcp initialize reports $version" ($init.result.serverInfo.version -eq $version) ($init | ConvertTo-Json -Depth 4 -Compress)
$tools = ($responses | Where-Object { $_.id -eq 2 }).result.tools.name
Check "mcp lists 8 tools" ($tools.Count -eq 8) ($tools -join ",")
$open = $responses | Where-Object { $_.id -eq 3 }
Check "mcp open_investigation" ($open.result -and -not $open.result.isError) ($open | ConvertTo-Json -Depth 3 -Compress)

& logscope purge | Out-Null
Check "purge lists the state" ($LASTEXITCODE -eq 0)
& logscope purge --yes | Out-Null
Check "purge --yes" ($LASTEXITCODE -eq 0)
$left = @(Get-ChildItem -Recurse -Force "$root\home", "$root\appdata" -ErrorAction SilentlyContinue)
Check "nothing left after purge" ($left.Count -eq 0) (($left | ForEach-Object { $_.Name }) -join ",")

Set-Location $repo
"failures: $fail"
if ($fail -gt 0) { exit 1 }
