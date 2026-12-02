param(
    [Parameter(Mandatory)][string]$Fixtures,
    [Parameter(Mandatory)][string]$Output
)

$ErrorActionPreference = 'Stop'
$root = (Get-Item -LiteralPath (Join-Path $PSScriptRoot '../..')).FullName
$rust = Join-Path $root 'target/release/radicom-codec-benchmarks.exe'
$native = Join-Path $root '.interop/benchmarks-native/radicom-native-bench.exe'
$work = Join-Path $root ('.interop/benchmark-generation/' + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Force -Path $work | Out-Null
New-Item -ItemType Directory -Force -Path $Output | Out-Null
$cases = @(
    @('mono12-smooth', 1, 51, 'ref-jpeg-extended-12bit'),
    @('rgb8-odd', 0, 57, 'ref-jpeg-lossless-p14'),
    @('mono12-smooth', 1, 201, 'ref-htj2k-lossless'),
    @('mono12-smooth', 1, 202, 'ref-htj2k-lossless-rpcl'),
    @('mono12-smooth', 1, 203, 'ref-htj2k-lossy')
)
foreach ($case in $cases) {
    $source = Join-Path $Fixtures ($case[0] + '.dcm')
    $raw = Join-Path $work ($case[3] + '.raw')
    $stream = Join-Path $work ($case[3] + '.stream')
    $outputPath = Join-Path $Output ($case[3] + '.dcm')
    $shape = (& $rust frame $source $case[1] $raw) -split ' '
    if ($LASTEXITCODE -ne 0) { throw "Frame extraction failed for $source" }
    $null = & $native $raw $stream $case[2] encode 1 @shape
    if ($LASTEXITCODE -ne 0) { throw "Native encoding failed for $source" }
    & $rust pack-stream $source "1.2.840.10008.1.2.4.$($case[2])" $stream $outputPath
    if ($LASTEXITCODE -ne 0) { throw "DICOM write failed for $outputPath" }
}
