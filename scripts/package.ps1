<#
.SYNOPSIS
  Builds a locked release `ace` for Windows, checks its dynamic dependencies, and writes a zip
  archive plus a SHA-256 checksum file into dist/.

.PARAMETER Target
  Rust target triple. Defaults to the host triple. Only x86_64-pc-windows-msvc has been proven.

.PARAMETER OutDir
  Output directory (default: dist under the repository root, which is gitignored).

.PARAMETER SkipBuild
  Reuse an existing release build (CI never sets this).
#>
[CmdletBinding()]
param(
    [string]$Target,
    [string]$OutDir,
    [switch]$SkipBuild
)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$root = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
Set-Location $root
if (-not $OutDir) { $OutDir = Join-Path $root 'dist' }

function Invoke-Native([string]$exe, [string[]]$arguments) {
    & $exe @arguments
    if ($LASTEXITCODE -ne 0) { throw "$exe $($arguments -join ' ') failed with exit code $LASTEXITCODE" }
}

# --- version and target -------------------------------------------------------------------------
$meta = cargo metadata --locked --no-deps --format-version 1 | ConvertFrom-Json
$cli = $meta.packages | Where-Object { $_.name -eq 'ace-cli' }
if (-not $cli) { throw 'ace-cli not found in cargo metadata' }
$version = $cli.version
if (-not $Target) {
    $Target = (rustc -vV | Select-String '^host:').Line -replace '^host:\s*', ''
}
if ($Target -ne 'x86_64-pc-windows-msvc') {
    Write-Warning "$Target is not proven by this script; only x86_64-pc-windows-msvc has been tested."
}
$name = "ace-$version-$Target"
$hostTriple = (rustc -vV | Select-String '^host:').Line -replace '^host:\s*', ''

# --- locked release build -----------------------------------------------------------------------
if (-not $SkipBuild) {
    $buildArgs = @('build', '--release', '--locked', '-p', 'ace-cli')
    if ($Target -ne $hostTriple) { $buildArgs += @('--target', $Target) }
    Invoke-Native cargo $buildArgs
}
# A build for the host triple lands in target/release; a cross build in target/<triple>/release.
$releaseDir = if ($Target -eq $hostTriple) { Join-Path $root 'target/release' } else { Join-Path $root "target/$Target/release" }
$exe = Join-Path $releaseDir 'ace.exe'
if (-not (Test-Path $exe)) { throw "missing $exe" }

# --- dynamic dependencies -----------------------------------------------------------------------
function Find-Dumpbin {
    $cmd = Get-Command dumpbin.exe -ErrorAction SilentlyContinue
    if ($cmd) { return $cmd.Source }
    $vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
    if (Test-Path $vswhere) {
        $found = & $vswhere -latest -products * -find 'VC\Tools\MSVC\**\bin\Hostx64\x64\dumpbin.exe' |
            Select-Object -First 1
        if ($found) { return $found }
    }
    throw 'dumpbin.exe not found: install the MSVC build tools or run from a developer prompt'
}
$dumpbin = Find-Dumpbin
$dumpText = (& $dumpbin /dependents $exe) -join "`n"
if ($LASTEXITCODE -ne 0) { throw 'dumpbin failed' }
$dependents = [regex]::Matches($dumpText, '(?im)^\s{4}(\S+\.dll)\s*$') |
    ForEach-Object { $_.Groups[1].Value } | Sort-Object -Unique

# What we ship beside ace.exe: libraries the exe loads that Windows does not provide itself.
# DirectML.dll is delay-loaded and optional at run time (ace falls back to the CPU without it);
# the copy next to the exe is the one the ONNX Runtime build was made against.
$staged = @('DirectML.dll')
# Provided by the OS (System32 or an API set) or the Visual C++ runtime (documented prerequisite).
$vcRuntime = '^(MSVCP140|MSVCP140_1|VCRUNTIME140|VCRUNTIME140_1)\.dll$'
$system32 = Join-Path $env:SystemRoot 'System32'
$unexplained = @()
foreach ($dll in $dependents) {
    if ($staged -contains $dll) { continue }
    if ($dll -like 'api-ms-win-*') { continue }
    if ($dll -match $vcRuntime) { continue }
    if (Test-Path (Join-Path $system32 $dll)) { continue }
    $unexplained += $dll
}
if ($unexplained) {
    throw "ace.exe needs libraries that are neither staged nor provided by Windows: $($unexplained -join ', ')"
}
Write-Host "Dynamic dependencies (dumpbin /dependents):`n  $($dependents -join "`n  ")"

# --- stage --------------------------------------------------------------------------------------
$stageRoot = Join-Path $OutDir 'stage'
$stage = Join-Path $stageRoot $name
if (Test-Path $stageRoot) { Remove-Item $stageRoot -Recurse -Force }
New-Item -ItemType Directory -Force $stage | Out-Null
Copy-Item $exe $stage
foreach ($dll in $staged) {
    $src = Join-Path $releaseDir $dll
    if (-not (Test-Path $src)) { throw "$dll was not produced by the build in $releaseDir" }
    Copy-Item $src $stage
}
foreach ($doc in 'LICENSE', 'THIRD-PARTY-NOTICES.md') {
    $src = Join-Path $root $doc
    if (-not (Test-Path $src)) { throw "missing $doc at the repository root" }
    Copy-Item $src $stage
}
$commit = (git rev-parse HEAD).Trim()
$exeHash = (Get-FileHash $exe -Algorithm SHA256).Hash.ToLowerInvariant()
@(
    "ace $version ($Target)"
    "commit: $commit"
    "rustc: $((rustc -V).Trim())"
    "ace.exe sha256: $exeHash"
    "dynamic dependencies: $($dependents -join ', ')"
    "shipped beside ace.exe: $($staged -join ', ')"
    'prerequisite: Microsoft Visual C++ 2015-2022 Redistributable (x64)'
) | Set-Content (Join-Path $stage 'BUILD-INFO.txt') -Encoding utf8

# --- archive (fixed entry order and timestamps) -------------------------------------------------
Add-Type -AssemblyName System.IO.Compression
Add-Type -AssemblyName System.IO.Compression.FileSystem
$epoch = [int64](git log -1 --format=%ct).Trim()
$stamp = [DateTimeOffset]::FromUnixTimeSeconds($epoch)
$archive = Join-Path $OutDir "$name.zip"
if (Test-Path $archive) { Remove-Item $archive -Force }
$zip = [System.IO.Compression.ZipFile]::Open($archive, 'Create')
try {
    foreach ($file in (Get-ChildItem $stage -File | Sort-Object Name)) {
        $entry = $zip.CreateEntry("$name/$($file.Name)", [System.IO.Compression.CompressionLevel]::Optimal)
        $entry.LastWriteTime = $stamp
        $in = [System.IO.File]::OpenRead($file.FullName)
        $out = $entry.Open()
        try { $in.CopyTo($out) } finally { $out.Dispose(); $in.Dispose() }
    }
} finally { $zip.Dispose() }
Remove-Item $stageRoot -Recurse -Force

$hash = (Get-FileHash $archive -Algorithm SHA256).Hash.ToLowerInvariant()
[System.IO.File]::WriteAllText("$archive.sha256", "$hash  $name.zip`n", [System.Text.UTF8Encoding]::new($false))
$size = (Get-Item $archive).Length
Write-Host "Wrote $archive ($size bytes)"
Write-Host "Wrote $archive.sha256 ($hash)"
