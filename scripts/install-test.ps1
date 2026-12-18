<#
.SYNOPSIS
  Tests scripts/install.ps1 against a packaged archive using temporary directories only:
  fresh install, upgrade, corrupted archive (nothing changes), and a bad new version whose smoke
  test fails (the previous version must be restored).
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Archive,
    [Parameter(Mandatory)][string]$Work
)
$ErrorActionPreference = 'Stop'
$installer = Join-Path $PSScriptRoot 'install.ps1'
$Archive = (Resolve-Path $Archive).Path
if ((Test-Path $Work) -and (Get-ChildItem $Work -Force | Select-Object -First 1)) { throw "$Work is not empty" }
New-Item -ItemType Directory -Force $Work | Out-Null
$Work = (Resolve-Path $Work).Path
$install = Join-Path $Work 'install\ace'
$fail = 0
function Check([string]$name, [bool]$ok, [string]$detail = '') {
    if (-not $ok) { $script:fail++ }
    Write-Host ("[{0}] {1} {2}" -f ($(if ($ok) { 'pass' } else { 'FAIL' })), $name, $detail)
}
function Install([string[]]$extra) {
    $out = & pwsh -NoProfile -File $installer @extra -InstallDir $install -NoPath 2>&1 | Out-String
    Write-Host $out
    return [pscustomobject]@{ Code = $LASTEXITCODE; Out = $out }
}
function Hash([string]$p) { (Get-FileHash $p -Algorithm SHA256).Hash }

# 1. fresh install
$r = Install @('-Archive', $Archive)
Check 'fresh install' ($r.Code -eq 0 -and (Test-Path "$install\ace.exe") -and (Test-Path "$install\DEPENDENCY-LICENSES.txt"))
$goodHash = Hash "$install\ace.exe"

# 2. upgrade over the existing install (same archive); no .previous/.new left behind
$r = Install @('-Archive', $Archive)
Check 'upgrade' ($r.Code -eq 0 -and (Hash "$install\ace.exe") -eq $goodHash -and -not (Test-Path "$install.previous") -and -not (Test-Path "$install.new"))

# 3. corrupted archive: rejected before extraction, install untouched
$bad = Join-Path $Work 'corrupt'; New-Item -ItemType Directory $bad | Out-Null
$badZip = Join-Path $bad (Split-Path $Archive -Leaf)
Copy-Item $Archive $badZip; Copy-Item "$Archive.sha256" "$badZip.sha256"
$fs = [System.IO.File]::Open($badZip, 'Open', 'ReadWrite'); $fs.Seek(1000, 'Begin') | Out-Null
$b = $fs.ReadByte(); $fs.Seek(1000, 'Begin') | Out-Null; $fs.WriteByte(($b -bxor 0xFF)); $fs.Close()
$r = Install @('-Archive', $badZip)
Check 'corrupted archive rejected' ($r.Code -ne 0 -and $r.Out -match 'Checksum mismatch' -and (Hash "$install\ace.exe") -eq $goodHash)

# 4. a "new version" whose ace.exe is not ace: valid checksum, failing smoke test -> rollback
$fake = Join-Path $Work 'fake'; $inner = Join-Path $fake 'ace-9.9.9-x86_64-pc-windows-msvc'
New-Item -ItemType Directory $inner | Out-Null
Copy-Item "$env:SystemRoot\System32\whoami.exe" "$inner\ace.exe"
$fakeZip = Join-Path $Work 'ace-9.9.9-x86_64-pc-windows-msvc.zip'
Compress-Archive $inner $fakeZip
"$((Get-FileHash $fakeZip -Algorithm SHA256).Hash.ToLowerInvariant())  ace-9.9.9-x86_64-pc-windows-msvc.zip" | Set-Content "$fakeZip.sha256"
$r = Install @('-Archive', $fakeZip)
Check 'failed smoke test exits non-zero' ($r.Code -ne 0)
Check 'previous version restored' ((Hash "$install\ace.exe") -eq $goodHash -and (Test-Path "$install\DEPENDENCY-LICENSES.txt") -and -not (Test-Path "$install.previous") -and -not (Test-Path "$install.new"))
$h = & "$install\ace.exe" --help 2>&1 | Out-String
Check 'restored ace.exe runs' ($LASTEXITCODE -eq 0 -and $h -match 'Adaptive Context Engine')

# 5. -From directory selects the archive by architecture
$r = Install @('-From', (Split-Path $Archive -Parent))
Check 'select from directory' ($r.Code -eq 0 -and $r.Out -match 'Checksum OK')

foreach ($dir in "$install.new", "$install.previous") {
    New-Item -ItemType Directory $dir | Out-Null
    Set-Content -LiteralPath "$dir\keep.txt" 'keep'
}
$r = Install @('-Archive', $Archive)
Check 'upgrade preserves existing siblings' ($r.Code -eq 0 -and
    (Test-Path "$install.new\keep.txt") -and (Test-Path "$install.previous\keep.txt"))
Set-Content -LiteralPath "$install\keep.txt" 'keep'
$r = Install @('-Archive', $Archive)
Check 'shared directory rejected' ($r.Code -ne 0 -and (Test-Path "$install\keep.txt") -and (Hash "$install\ace.exe") -eq $goodHash)
$r = Install @('-From', 'http://example.invalid', '-Version', '3.0.0')
Check 'HTTP rejected before download' ($r.Code -ne 0 -and $r.Out -match 'require HTTPS')

if ($fail) { Write-Host "$fail check(s) failed"; exit 1 } else { Write-Host 'all checks passed' }
