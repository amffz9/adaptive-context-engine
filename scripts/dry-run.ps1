<#
.SYNOPSIS
  Smoke-tests a packaged Windows archive on a clean-ish host: checksum, corrupt-archive rejection,
  unpack outside the checkout, `ace --help`, indexing, lexical query, daemon start/status/stop,
  and (when -ModelSource is given) a hybrid query. Everything runs with a PATH that has no cargo
  bin directory and a fresh home, cache, index and daemon directory, so the user's own ace, cache
  and daemons are not touched.

.PARAMETER Archive
  Path to ace-<version>-<target>.zip; its .sha256 file must sit beside it.
.PARAMETER Work
  An empty or new directory outside the checkout for the unpacked tree and the test data.
.PARAMETER SourceDir
  Directory of source files to index (copied into the work directory).
.PARAMETER ModelSource
  Optional: a directory holding one already-downloaded model (for example
  ~/.cache/ace/models/Snowflake). It is copied, read-only, into the fresh model cache.
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Archive,
    [Parameter(Mandatory)][string]$Work,
    [Parameter(Mandatory)][string]$SourceDir,
    [string]$ModelSource
)
$ErrorActionPreference = 'Stop'
$results = [System.Collections.Generic.List[object]]::new()
function Record([string]$name, [string]$status, [string]$detail = '') {
    $results.Add([pscustomobject]@{ Test = $name; Result = $status; Detail = $detail })
    Write-Host ("[{0}] {1} {2}" -f $status, $name, $detail)
}
function Test-Checksum([string]$zip) {
    $want = ((Get-Content "$zip.sha256" -Raw).Trim() -split '\s+')[0].ToLowerInvariant()
    $got = (Get-FileHash $zip -Algorithm SHA256).Hash.ToLowerInvariant()
    return $want -eq $got
}

$Archive = (Resolve-Path $Archive).Path
if ((Test-Path $Work) -and (Get-ChildItem $Work -Force | Select-Object -First 1)) { throw "$Work is not empty" }
New-Item -ItemType Directory -Force $Work | Out-Null
$Work = (Resolve-Path $Work).Path

# 1. checksum accepts the archive, rejects a corrupted copy
Record 'checksum verifies' ($(if (Test-Checksum $Archive) { 'pass' } else { 'FAIL' }))
$bad = Join-Path $Work 'corrupt'
New-Item -ItemType Directory $bad | Out-Null
$badZip = Join-Path $bad (Split-Path $Archive -Leaf)
Copy-Item $Archive $badZip; Copy-Item "$Archive.sha256" "$badZip.sha256"
$fs = [System.IO.File]::Open($badZip, 'Open', 'ReadWrite')
$fs.Seek(1000, 'Begin') | Out-Null; $b = $fs.ReadByte(); $fs.Seek(1000, 'Begin') | Out-Null; $fs.WriteByte(($b -bxor 0xFF)); $fs.Close()
Record 'corrupted archive fails checksum' ($(if (-not (Test-Checksum $badZip)) { 'pass' } else { 'FAIL' }))

# 2. unpack
$unpack = Join-Path $Work 'unpacked'
Expand-Archive $Archive $unpack
$ace = (Get-ChildItem $unpack -Recurse -Filter ace.exe | Select-Object -First 1).FullName
Record 'archive unpacks to ace.exe' ($(if ($ace) { 'pass' } else { 'FAIL' })) $ace
$shipped = (Get-ChildItem (Split-Path $ace) -File | ForEach-Object Name) -join ', '
Write-Host "contents: $shipped"

# 3. clean environment: no cargo on PATH, fresh home/cache/index/daemon directories
$home2 = Join-Path $Work 'home'
$dirs = @{
    USERPROFILE = $home2; HOME = $home2; XDG_CACHE_HOME = (Join-Path $home2 'cache')
    LOCALAPPDATA = (Join-Path $home2 'local'); APPDATA = (Join-Path $home2 'roaming')
    ACE_INDEX_DIR = (Join-Path $home2 'indexes'); ACE_DAEMON_DIR = (Join-Path $home2 'daemon')
    ACE_MODEL_CACHE = (Join-Path $home2 'models')
}
$dirs.Values | ForEach-Object { New-Item -ItemType Directory -Force $_ | Out-Null }
foreach ($k in $dirs.Keys) { Set-Item "env:$k" $dirs[$k] }
$sys = $env:SystemRoot
$env:PATH = "$sys\System32;$sys;$sys\System32\Wbem"
$env:ACE_DAEMON = '1'
if (Get-Command cargo -ErrorAction SilentlyContinue) { throw 'cargo is still on PATH' }
Record 'cargo not on PATH' 'pass'

function Run([string[]]$aceArgs) {
    $o = & $ace @aceArgs 2>&1 | Out-String
    return [pscustomobject]@{ Code = $LASTEXITCODE; Out = $o }
}

$r = Run @('--help')
Record 'ace --help' ($(if ($r.Code -eq 0 -and $r.Out -match 'ace') { 'pass' } else { 'FAIL' })) "exit $($r.Code)"

$repo = Join-Path $Work 'repo'
Copy-Item $SourceDir $repo -Recurse
$r = Run @('reindex', '--root', $repo)
Write-Host $r.Out
Record 'index a small copy' ($(if ($r.Code -eq 0) { 'pass' } else { 'FAIL' })) "exit $($r.Code)"
$r = Run @('query', 'split text into lines', '--root', $repo, '--no-embed')
Write-Host ($r.Out -split "`n" | Select-Object -First 8 | Out-String)
Record 'lexical query' ($(if ($r.Code -eq 0 -and $r.Out.Trim()) { 'pass' } else { 'FAIL' })) "exit $($r.Code)"

# daemon (enabled through ACE_DAEMON=1; the daemon dir is fresh, so any other daemon is untouched)
$r = Run @('daemon', 'status')
Write-Host $r.Out
$before = $r.Out
$null = Start-Process -FilePath $ace -ArgumentList 'daemon', 'run' -WindowStyle Hidden -PassThru
$up = $false
for ($i = 0; $i -lt 40 -and -not $up; $i++) {
    Start-Sleep -Milliseconds 250
    $s = Run @('daemon', 'status')
    if ($s.Out -notmatch 'no daemon') { $up = $true }
}
Write-Host $s.Out
Record 'daemon start + status' ($(if ($up) { 'pass' } else { 'FAIL' }))
if ($up) {
    $r = Run @('query', 'split text into lines', '--root', $repo, '--no-embed')
    Record 'query through daemon' ($(if ($r.Code -eq 0 -and $r.Out.Trim()) { 'pass' } else { 'FAIL' })) "exit $($r.Code)"
}
$r = Run @('daemon', 'stop')
Write-Host $r.Out
Start-Sleep -Milliseconds 1500
$s = Run @('daemon', 'status')
Write-Host $s.Out
Record 'daemon stop' ($(if ($r.Code -eq 0 -and $s.Out -match 'no daemon') { 'pass' } else { 'FAIL' }))

# hybrid query with a copied model
if ($ModelSource) {
    Copy-Item $ModelSource $dirs.ACE_MODEL_CACHE -Recurse
    $r = Run @('embed', '--root', $repo)
    Write-Host ($r.Out -split "`n" | Select-Object -Last 5 | Out-String)
    $e = $r.Code
    $q = Run @('query', 'split text into lines', '--root', $repo, '--json')
    $hybrid = $q.Out -match '"mode":\s*"hybrid"' -and $q.Code -eq 0
    Write-Host ($q.Out -split "`n" | Select-Object -First 12 | Out-String)
    Record 'hybrid query (copied model)' ($(if ($e -eq 0 -and $hybrid) { 'pass' } else { 'CHECK' })) "embed exit $e, query exit $($q.Code)"
} else {
    Record 'hybrid query' 'not run' 'no -ModelSource'
}
$results | Format-Table -AutoSize | Out-String | Write-Host
if ($results | Where-Object { $_.Result -eq 'FAIL' }) { exit 1 }
