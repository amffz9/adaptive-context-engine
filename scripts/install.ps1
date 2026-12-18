<#
.SYNOPSIS
  Installs ace from a release archive into a user-owned directory (Windows).

  Selects the archive for this machine's architecture, verifies its SHA-256 checksum BEFORE
  extracting anything, stages the new version beside the install directory, swaps it in, runs a
  smoke test, and restores the previous version if the smoke test (or the swap) fails.

.PARAMETER From
  Directory or http(s) base URL that holds ace-<version>-<target>.zip and its .sha256 file.
.PARAMETER Archive
  Path to one archive (its .sha256 must sit beside it). Overrides -From.
.PARAMETER Version
  Version to pick from -From. Default: the newest ace-*-<target>.zip found (directory sources only).
.PARAMETER InstallDir
  Default: %LOCALAPPDATA%\Programs\ace\bin.
.PARAMETER NoPath
  Do not add the install directory to the user's PATH.

  A running ace daemon keeps running the old build until `ace daemon stop`; this script does not
  stop it.
#>
[CmdletBinding()]
param(
    [string]$From,
    [string]$Archive,
    [string]$Version,
    [string]$InstallDir = (Join-Path $env:LOCALAPPDATA 'Programs\ace\bin'),
    [switch]$NoPath
)
$ErrorActionPreference = 'Stop'

function Get-Target {
    $arch = [System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture.ToString()
    switch ($arch) {
        'X64' { return 'x86_64-pc-windows-msvc' }
        default { throw "No ace release for Windows $arch (only x64 is built)." }
    }
}

function Get-Checksum([string]$path) { (Get-FileHash $path -Algorithm SHA256).Hash.ToLowerInvariant() }

$target = Get-Target
$work = Join-Path ([System.IO.Path]::GetTempPath()) ("ace-install-" + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory $work | Out-Null
try {
    # --- select and fetch the archive ------------------------------------------------------------
    if (-not $Archive) {
        if (-not $From) { throw 'Give -Archive <zip> or -From <directory-or-url>.' }
        if ($From -match '^https?://') {
            if (-not $Version) { throw '-Version is required with a URL source.' }
            $leaf = "ace-$Version-$target.zip"
            $Archive = Join-Path $work $leaf
            Invoke-WebRequest "$($From.TrimEnd('/'))/$leaf" -OutFile $Archive
            Invoke-WebRequest "$($From.TrimEnd('/'))/$leaf.sha256" -OutFile "$Archive.sha256"
        } else {
            $pattern = if ($Version) { "ace-$Version-$target.zip" } else { "ace-*-$target.zip" }
            $rx = "^ace-(\d+(?:\.\d+)*)(?:-.+)?-$([regex]::Escape($target))\.zip$"
            $found = Get-ChildItem $From -Filter $pattern -File |
                Where-Object { $_.Name -match $rx } |
                Sort-Object { [version]([regex]::Match($_.Name, $rx).Groups[1].Value) } -Descending |
                Select-Object -First 1
            if (-not $found) { throw "No $pattern in $From" }
            $Archive = $found.FullName
        }
    }
    $Archive = (Resolve-Path $Archive).Path
    $sumFile = "$Archive.sha256"
    if (-not (Test-Path $sumFile)) { throw "Checksum file missing: $sumFile" }

    # --- verify before extracting ----------------------------------------------------------------
    $expected = ((Get-Content $sumFile -Raw).Trim() -split '\s+')[0].ToLowerInvariant()
    $actual = Get-Checksum $Archive
    if ($expected -ne $actual) { throw "Checksum mismatch for $Archive`n  expected $expected`n  actual   $actual`nNothing was extracted or changed." }
    Write-Host "Checksum OK ($actual)"

    # --- stage next to the install directory (same volume, so the swap is a rename) --------------
    $parent = Split-Path $InstallDir -Parent
    New-Item -ItemType Directory -Force $parent | Out-Null
    $leafDir = Split-Path $InstallDir -Leaf
    $staging = Join-Path $parent "$leafDir.new"
    $previous = Join-Path $parent "$leafDir.previous"
    foreach ($d in $staging, $previous) { if (Test-Path $d) { Remove-Item $d -Recurse -Force } }
    $unpack = Join-Path $work 'unpack'
    Expand-Archive $Archive $unpack
    $top = Get-ChildItem $unpack -Directory | Select-Object -First 1
    if (-not $top -or -not (Test-Path (Join-Path $top.FullName 'ace.exe'))) { throw 'Archive does not contain <name>\ace.exe.' }
    Move-Item $top.FullName $staging

    # --- swap, smoke test, roll back on failure --------------------------------------------------
    $hadPrevious = Test-Path $InstallDir
    if ($hadPrevious) { Move-Item $InstallDir $previous }
    try {
        Move-Item $staging $InstallDir
        $exe = Join-Path $InstallDir 'ace.exe'
        $help = & $exe --help 2>&1 | Out-String
        if ($LASTEXITCODE -ne 0 -or $help -notmatch 'Adaptive Context Engine') {
            throw "Smoke test failed: 'ace --help' exited $LASTEXITCODE."
        }
        Write-Host 'Smoke test OK (ace --help)'
    } catch {
        Write-Warning $_.Exception.Message
        if (Test-Path $InstallDir) { Remove-Item $InstallDir -Recurse -Force }
        if ($hadPrevious) {
            Move-Item $previous $InstallDir
            Write-Warning "Restored the previous version in $InstallDir"
        }
        if (Test-Path $staging) { Remove-Item $staging -Recurse -Force }
        exit 1
    }
    if ($hadPrevious) { Remove-Item $previous -Recurse -Force }

    if (-not $NoPath) {
        $userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
        if (($userPath -split ';') -notcontains $InstallDir) {
            [Environment]::SetEnvironmentVariable('Path', (($userPath, $InstallDir | Where-Object { $_ }) -join ';'), 'User')
            Write-Host "Added $InstallDir to your user PATH; open a new terminal to use it."
        }
    }
    Write-Host "Installed ace to $InstallDir"
    if ($hadPrevious) { Write-Host 'A running ace daemon still runs the old build; stop it with `ace daemon stop`.' }
} finally {
    if (Test-Path $work) { Remove-Item $work -Recurse -Force -ErrorAction SilentlyContinue }
}
