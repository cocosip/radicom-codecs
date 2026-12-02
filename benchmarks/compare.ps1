param(
    [string]$Fixtures = (Join-Path $PSScriptRoot 'fixtures'),
    [string]$Format = 'all',
    [string]$Case,
    [ValidateRange(1, 100000)][int]$Runs = 7
)

$ErrorActionPreference = 'Stop'
$root = (Get-Item -LiteralPath (Join-Path $PSScriptRoot '..')).FullName
$rust = Join-Path $root 'target/release/radicom-codec-benchmarks.exe'
$native = Join-Path $root '.interop/benchmarks-native/radicom-native-bench.exe'
$comparison = @('compare', $Fixtures, $native, $Runs, $Format)
if ($Case) { $comparison += $Case }
& $rust @comparison
if ($LASTEXITCODE -ne 0) { throw "benchmark exited with code $LASTEXITCODE" }
