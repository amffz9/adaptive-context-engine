<#
.SYNOPSIS
  Regenerates THIRD-PARTY-NOTICES.md: every Rust crate that can end up in the `ace` binary on any
  target (cargo tree, normal dependencies, all targets), with its declared license and repository,
  plus the hand-written native components section kept in scripts/notices-native.md.
  Uses only cargo; no extra tools.
#>
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
Set-Location $root
$lines = cargo tree -p ace-cli -e normal --target all --prefix none --locked -f '{p}|{l}|{r}'
if ($LASTEXITCODE -ne 0) { throw 'cargo tree failed' }
$rows = $lines | ForEach-Object {
    $parts = ($_ -replace ' \(\*\)$', '' -replace ' \(proc-macro\)', '') -split '\|', 3
    $pkg = $parts[0] -split ' '
    [pscustomobject]@{ Name = $pkg[0]; Version = $pkg[1].TrimStart('v'); License = $parts[1]; Repo = $parts[2].Trim() }
} | Where-Object { $_.Name -notlike 'ace-*' } | Sort-Object Name, Version -Unique
$out = New-Object System.Text.StringBuilder
[void]$out.AppendLine('# Third-party notices')
[void]$out.AppendLine()
[void]$out.AppendLine('ace is MIT licensed (see LICENSE). It includes the components below. This file is generated')
[void]$out.AppendLine('by `scripts/gen-notices.ps1`; edit `scripts/notices-native.md` for the native section.')
[void]$out.AppendLine()
[void]$out.AppendLine((Get-Content (Join-Path $PSScriptRoot 'notices-native.md') -Raw))
[void]$out.AppendLine('## Rust crates')
[void]$out.AppendLine()
[void]$out.AppendLine("$($rows.Count) crates reachable from ``ace-cli`` through normal dependencies on any target,")
[void]$out.AppendLine('with the license expression each declares in its manifest. The full license text of each is in')
[void]$out.AppendLine('its source package (crates.io) or repository.')
[void]$out.AppendLine()
[void]$out.AppendLine('### Summary by license')
[void]$out.AppendLine()
[void]$out.AppendLine('| License expression | Crates |')
[void]$out.AppendLine('|---|---|')
foreach ($g in ($rows | Group-Object License | Sort-Object Count -Descending)) {
    [void]$out.AppendLine("| ``$($g.Name)`` | $($g.Count) |")
}
[void]$out.AppendLine()
[void]$out.AppendLine('### Crates')
[void]$out.AppendLine()
[void]$out.AppendLine('| Crate | Version | License | Repository |')
[void]$out.AppendLine('|---|---|---|---|')
foreach ($r in $rows) {
    [void]$out.AppendLine("| $($r.Name) | $($r.Version) | $($r.License) | $($r.Repo) |")
}
[System.IO.File]::WriteAllText((Join-Path $root 'THIRD-PARTY-NOTICES.md'), $out.ToString().Replace("`r`n", "`n"), [System.Text.UTF8Encoding]::new($false))
Write-Host "Wrote THIRD-PARTY-NOTICES.md ($($rows.Count) crates)"
