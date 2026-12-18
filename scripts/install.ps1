<#
.SYNOPSIS
  Installs ace from a release archive into a user-owned directory (Windows).

  Selects the archive for this machine's architecture, verifies its SHA-256 checksum BEFORE
  extracting anything, stages the new version beside the install directory, swaps it in, runs a
  smoke test, and restores the previous version if the smoke test (or the swap) fails.

.PARAMETER From
  Directory or direct HTTPS base URL holding the archive and checksum. Redirects are disabled.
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

function Get-Checksum([string]$path) { (Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash.ToLowerInvariant() }

function Assert-AceDirectory([string]$path) {
    $dir = Get-Item -LiteralPath $path -Force
    if (-not $dir.PSIsContainer -or ($dir.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        throw "Expected a dedicated ACE directory at $path"
    }
    $files = @(Get-ChildItem -LiteralPath $path -Force)
    if (!$files.Count) { return }
    $allowed = 'ace.exe', 'DirectML.dll', 'DEPENDENCY-LICENSES.txt', 'LICENSE', 'THIRD-PARTY-NOTICES.md', 'BUILD-INFO.txt'
    foreach ($file in $files) {
        if ($file.PSIsContainer -or $file.Name -notin $allowed -or ($file.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
            throw "Refusing to replace unrelated content at $($file.FullName)"
        }
    }
    if ('BUILD-INFO.txt' -notin $files.Name -or 'ace.exe' -notin $files.Name) {
        throw "No ACE package metadata in $path"
    }
    $hash = Get-Checksum (Join-Path $path 'ace.exe')
    if ("ace.exe sha256: $hash" -notin (Get-Content -LiteralPath (Join-Path $path 'BUILD-INFO.txt'))) {
        throw "Installed executable does not match the ACE package in $path"
    }
}

$target = Get-Target
$InstallDir = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($InstallDir).TrimEnd('\')
$parent = Split-Path $InstallDir -Parent
if (!$parent) { throw 'Choose a dedicated ACE installation directory.' }
$id = [guid]::NewGuid().ToString('N')
$work = Join-Path $parent ".ace-install-$id"
$previous = Join-Path $parent ".ace-backup-$id"
New-Item -ItemType Directory -Force $parent | Out-Null
New-Item -ItemType Directory $work | Out-Null
try {
    # --- select and fetch the archive ------------------------------------------------------------
    if (-not $Archive) {
        if (-not $From) { throw 'Give -Archive <zip> or -From <directory-or-url>.' }
        if ($From -match '^\w+://') {
            if ($From -notmatch '^https://') { throw 'Remote installs require HTTPS.' }
            if ($Version -notmatch '^\d+\.\d+\.\d+([-+][a-z0-9.+-]+)?$') { throw 'A valid -Version is required with a URL source.' }
            $leaf = "ace-$Version-$target.zip"
            $Archive = Join-Path $work $leaf
            Invoke-WebRequest "$($From.TrimEnd('/'))/$leaf" -MaximumRedirection 0 -OutFile $Archive
            Invoke-WebRequest "$($From.TrimEnd('/'))/$leaf.sha256" -MaximumRedirection 0 -OutFile "$Archive.sha256"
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
    $Archive = (Resolve-Path -LiteralPath $Archive).Path
    $sumFile = "$Archive.sha256"
    if (-not (Test-Path -LiteralPath $sumFile)) { throw "Checksum file missing: $sumFile" }

    # --- verify before extracting ----------------------------------------------------------------
    $expected = ((Get-Content -LiteralPath $sumFile -Raw).Trim() -split '\s+')[0].ToLowerInvariant()
    $actual = Get-Checksum $Archive
    if ($expected -ne $actual) { throw "Checksum mismatch for $Archive`n  expected $expected`n  actual   $actual`nNothing was extracted or changed." }
    Write-Host "Checksum OK ($actual)"

    # --- stage next to the install directory (same volume, so the swap is a rename) --------------
    $unpack = Join-Path $work 'unpack'
    Expand-Archive -LiteralPath $Archive -DestinationPath $unpack
    $top = Get-ChildItem -LiteralPath $unpack -Directory | Select-Object -First 1
    if (-not $top -or -not (Test-Path -LiteralPath (Join-Path $top.FullName 'ace.exe'))) { throw 'Archive does not contain <name>\ace.exe.' }
    $staging = $top.FullName

    # --- swap, smoke test, roll back on failure --------------------------------------------------
    $hadPrevious = Test-Path -LiteralPath $InstallDir
    if ($hadPrevious) {
        Assert-AceDirectory $InstallDir
        [IO.Directory]::Move($InstallDir, $previous)
    }
    $swapped = $false
    try {
        [IO.Directory]::Move($staging, $InstallDir)
        $swapped = $true
        $exe = Join-Path $InstallDir 'ace.exe'
        $help = & $exe --help 2>&1 | Out-String
        if ($LASTEXITCODE -ne 0 -or $help -notmatch 'Adaptive Context Engine') {
            throw "Smoke test failed: 'ace --help' exited $LASTEXITCODE."
        }
        Assert-AceDirectory $InstallDir
        Write-Host 'Smoke test OK (ace --help)'
    } catch {
        Write-Warning $_.Exception.Message
        if ($swapped) { [IO.Directory]::Move($InstallDir, $staging) }
        if ($hadPrevious) {
            [IO.Directory]::Move($previous, $InstallDir)
            Write-Warning "Restored the previous version in $InstallDir"
        }
        exit 1
    }
    if ($hadPrevious) {
        Assert-AceDirectory $previous
        Remove-Item -LiteralPath $previous -Recurse -Force
    }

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
    Remove-Item -LiteralPath $work -Recurse -Force -ErrorAction SilentlyContinue
}
