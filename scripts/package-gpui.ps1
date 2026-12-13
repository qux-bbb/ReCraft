# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) 2026 ReCraft contributors
#
# Packages the gpui-kit preview build (ADR-016). It is a *separate* artifact from
# scripts/package.ps1: the egui build stays the shipped product until the switch in
# ADR-016 S10 is approved, so this script never touches dist/ReCraft-* or the product
# installer. The preview now has its own Inno Setup installer too:
#
#   powershell -NoProfile -ExecutionPolicy Bypass -File scripts/package-gpui.ps1
#     -NoBuild            reuse crates\recraft-ui-gpui\target\release
#     -NoInstaller        zip only (no Inno Setup toolchain)
#     -RequireInstaller   fail if Inno Setup 6.3+ is missing (CI)
#
# Output:
#   dist/recraft-gpui-<version>/                        green directory (exe + README + license)
#   dist/recraft-gpui-v<version>-windows-x64.zip        portable zip
#   dist/recraft-gpui-v<version>-windows-x64-setup.exe  Inno Setup 6 installer
#   dist/SHA256SUMS-gpui.txt                            checksums

[CmdletBinding()]
param(
    [string]$Version = '',
    [switch]$NoBuild,
    [switch]$NoInstaller,
    [switch]$RequireInstaller
)

$ErrorActionPreference = 'Stop'

# Shared with scripts/package.ps1 (ISCC detection and the wizard art).
. (Join-Path $PSScriptRoot 'inno-tools.ps1')
. (Join-Path $PSScriptRoot 'installer-art.ps1')

$repo = Split-Path -Parent $PSScriptRoot
$crate = Join-Path $repo 'crates\recraft-ui-gpui'
$manifest = Join-Path $crate 'Cargo.toml'

if (-not $Version) {
    $line = Select-String -Path $manifest -Pattern '^version\s*=\s*"([^"]+)"' | Select-Object -First 1
    if (-not $line) { throw "no version in $manifest" }
    $Version = $line.Matches[0].Groups[1].Value
}
$versionNumeric = ConvertTo-InnoVersion $Version

if (-not $NoBuild) {
    Write-Host "building recraft-gpui $Version (release)..."
    # Windows PowerShell 5.1 raises NativeCommandError for every line cargo writes to
    # stderr; relax the preference for this call only and keep the exit code as the verdict.
    $previous = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        cargo build --release --manifest-path $manifest
    } finally {
        $ErrorActionPreference = $previous
    }
    if ($LASTEXITCODE -ne 0) { throw 'cargo build failed' }
}

$exe = Join-Path $crate 'target\release\recraft-gpui.exe'
if (-not (Test-Path -LiteralPath $exe)) { throw "missing $exe (run without -NoBuild)" }

$dist = Join-Path $repo 'dist'
# Drop a stale gpui installer from an earlier run, so a zip-only build cannot leave an
# artifact behind that SHA256SUMS-gpui.txt does not cover.
Get-ChildItem -LiteralPath $dist -Filter 'recraft-gpui-*-setup.exe' -File -ErrorAction SilentlyContinue |
    Remove-Item -Force -ErrorAction SilentlyContinue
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

$stamp = (Get-Date).ToUniversalTime().ToString('yyyy-MM-ddTHH:mm:ssZ')
@(
    "ReCraft GPUI $Version"
    "built: $stamp"
    "target: windows-x64"
    "ui: gpui-kit preview (ADR-016)"
    "license: AGPL-3.0-only (see LICENSE)"
) | Set-Content -LiteralPath (Join-Path $stage 'VERSION.txt') -Encoding ascii

$zipName = "recraft-gpui-v$Version-windows-x64.zip"
$zip = Join-Path $dist $zipName
if (Test-Path -LiteralPath $zip) { Remove-Item -LiteralPath $zip -Force }
Compress-Archive -Path (Join-Path $stage '*') -DestinationPath $zip

$zipHash = (Get-FileHash -LiteralPath $zip -Algorithm SHA256).Hash
$size = '{0:N1} MiB' -f ((Get-Item -LiteralPath $zip).Length / 1MB)
Write-Host "packaged $zip ($size)"
Write-Host "sha256 $zipHash"

# ---- setup.exe (Inno Setup 6) ------------------------------------------------------------------
$setup = $null
if (-not $NoInstaller) {
    $iscc = Get-Iscc
    if ($iscc) {
        $iss = Join-Path $repo 'packaging\inno\recraft-gpui.iss'
        if (-not (Test-Path -LiteralPath $iss)) { throw "missing installer script: $iss" }
        $icon = Join-Path $repo 'assets\recraft.ico'
        if (-not (Test-Path -LiteralPath $icon)) { throw "missing installer icon: $icon" }

        $artDir = Join-Path $repo '.tmp\installer-art-gpui'
        Remove-Item -LiteralPath $artDir -Recurse -Force -ErrorAction SilentlyContinue
        New-Item -ItemType Directory -Force -Path $artDir | Out-Null
        $wizardImage = Join-Path $artDir 'wizard.png'
        $wizardSmallImage = Join-Path $artDir 'wizard-small.png'
        $artSource = Join-Path $repo 'assets\recraft.png'
        $artArgs = @()
        if (Test-Path -LiteralPath $artSource) {
            # Purple accent so the preview wizard is distinguishable from the product one.
            New-InstallerArt -IconPng $artSource -ImageOut $wizardImage -SmallOut $wizardSmallImage -AccentColor '#7C5CFF'
            $artArgs = @("/DWizardImage=$wizardImage", "/DWizardSmallImage=$wizardSmallImage")
        }

        $setupName = "recraft-gpui-v$Version-windows-x64-setup"
        $setup = Join-Path $dist "$setupName.exe"
        Remove-Item -LiteralPath $setup -Force -ErrorAction SilentlyContinue
        $shownVersion = if ($script:IsccVersion) { $script:IsccVersion.ToString() } else { 'unknown' }
        Write-Host "[package-gpui] iscc build (setup.exe, Inno Setup $shownVersion)"
        $isccArgs = @(
            '/Qp'
            "/DAppVersion=$Version"
            "/DAppVersionNumeric=$versionNumeric"
            "/DBinDir=$stage"
            "/DOutputDir=$dist"
            "/DOutputBaseFilename=$setupName"
            "/DIconPath=$icon"
        ) + $artArgs + @($iss)
        & $iscc @isccArgs
        if ($LASTEXITCODE -ne 0) { throw 'Inno Setup compile failed (version 6.3 or newer is required)' }
        if (-not (Test-Path -LiteralPath $setup)) { throw "Inno Setup did not produce $setup" }
        Write-Host ('[package-gpui] setup: {0} ({1:N1} MiB)' -f $setup, ((Get-Item -LiteralPath $setup).Length / 1MB))
    } elseif ($RequireInstaller) {
        throw 'Inno Setup 6.3+ not found; install it from https://jrsoftware.org/isdl.php (or winget install JRSoftware.InnoSetup, or set INNO_SETUP_HOME)'
    } else {
        Write-Host '[package-gpui] Inno Setup 6.3+ not found; skipped setup.exe'
    }
}

$sumLines = @("$zipHash  $zipName")
if ($setup) {
    $setupName = Split-Path -Leaf $setup
    $setupHash = (Get-FileHash -LiteralPath $setup -Algorithm SHA256).Hash
    $sumLines += "$setupHash  $setupName"
    Write-Host "setup sha256 $setupHash"
}
$sums = Join-Path $dist 'SHA256SUMS-gpui.txt'
$sumLines | Set-Content -LiteralPath $sums -Encoding ascii
Write-Host "checksums $sums"
