# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) 2026 ReCraft contributors
#
# Packages the gpui-kit preview build (ADR-016). It is a *separate* artifact from
# scripts/package.ps1: the egui build stays the shipped product until the switch in
# ADR-016 S10 is approved, so this script never touches dist/ReCraft-* or the MSI.
#
#   powershell -NoProfile -ExecutionPolicy Bypass -File scripts/package-gpui.ps1
#     -NoBuild        reuse target\release in crates\recraft-ui-gpui
#
# Output:
#   dist/recraft-gpui-<version>/                green directory (exe + README + license)
#   dist/recraft-gpui-v<version>-windows-x64.zip
#   dist/SHA256SUMS-gpui.txt

[CmdletBinding()]
param(
    [string]$Version = '',
    [switch]$NoBuild
)

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
$crate = Join-Path $repo 'crates\recraft-ui-gpui'
$manifest = Join-Path $crate 'Cargo.toml'

if (-not $Version) {
    $line = Select-String -Path $manifest -Pattern '^version\s*=\s*"([^"]+)"' | Select-Object -First 1
    if (-not $line) { throw "no version in $manifest" }
    $Version = $line.Matches[0].Groups[1].Value
}

if (-not $NoBuild) {
    Write-Host "building recraft-gpui $Version (release)..."
    cargo build --release --manifest-path $manifest
    if ($LASTEXITCODE -ne 0) { throw "cargo build failed" }
}

$exe = Join-Path $crate 'target\release\recraft-gpui.exe'
if (-not (Test-Path -LiteralPath $exe)) { throw "missing $exe (run without -NoBuild)" }

$dist = Join-Path $repo 'dist'
$stage = Join-Path $dist "recraft-gpui-$Version"
if (Test-Path -LiteralPath $stage) { Remove-Item -LiteralPath $stage -Recurse -Force }
New-Item -ItemType Directory -Path $stage -Force | Out-Null

Copy-Item -LiteralPath $exe -Destination (Join-Path $stage 'recraft-gpui.exe')
foreach ($doc in 'README.md', 'LICENSE', 'ADR-016-gpui-kit-migration.md') {
    $source = if ($doc -eq 'ADR-016-gpui-kit-migration.md') {
        Join-Path $repo 'docs\adr\ADR-016-gpui-kit-migration.md'
    } else {
        Join-Path $repo $doc
    }
    if (Test-Path -LiteralPath $source) {
        Copy-Item -LiteralPath $source -Destination (Join-Path $stage $doc)
    }
}

$zip = Join-Path $dist "recraft-gpui-v$Version-windows-x64.zip"
if (Test-Path -LiteralPath $zip) { Remove-Item -LiteralPath $zip -Force }
Compress-Archive -Path (Join-Path $stage '*') -DestinationPath $zip

$hash = (Get-FileHash -LiteralPath $zip -Algorithm SHA256).Hash
$sums = Join-Path $dist 'SHA256SUMS-gpui.txt'
"$hash  recraft-gpui-v$Version-windows-x64.zip" | Set-Content -LiteralPath $sums -Encoding ascii

$size = '{0:N1} MiB' -f ((Get-Item -LiteralPath $zip).Length / 1MB)
Write-Host "packaged $zip ($size)"
Write-Host "sha256 $hash"
