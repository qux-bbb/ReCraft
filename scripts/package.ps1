# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) 2026 ReCraft contributors
#
# Builds the distributables (DESIGN §13):
#   dist/ReCraft-<version>/                        green directory (exe + docs + license)
#   dist/recraft-v<version>-windows-x64.zip        portable zip
#   dist/recraft-v<version>-windows-x64-setup.exe  Inno Setup 6 installer (needs ISCC.exe;
#                                                  install Inno Setup 6.3+ or set
#                                                  INNO_SETUP_HOME to its folder)
#   dist/SHA256SUMS.txt                            checksums
#
#   powershell -NoProfile -ExecutionPolicy Bypass -File scripts/package.ps1
#     -NoBuild            reuse target\release
#     -NoInstaller        zip only (no Inno Setup toolchain)
#     -RequireInstaller   fail if Inno Setup 6.3+ is missing (CI)
#
# The installer follows the conventions the WiX MSI used up to 0.3.0: per-machine
# installation under %ProgramFiles%\ReCraft (one UAC prompt), Start-menu shortcuts,
# an Apps & Features entry, a .rcraft project association, App Paths and the
# Settings > Default apps capability registration. The portable zip remains the
# no-elevation, per-user path.
#
# One setup.exe carries both wizard languages (English and Simplified Chinese).
# Setup preselects the user's UI language and always shows the Select Language
# dialog; package.ps1 no longer needs a -Culture switch.

[CmdletBinding()]
param(
    [string]$Version = '',
    [switch]$NoBuild,
    [Alias('NoMsi')]
    [switch]$NoInstaller,
    [Alias('RequireMsi')]
    [switch]$RequireInstaller
)

$ErrorActionPreference = 'Stop'

# ---- Inno Setup helpers ------------------------------------------------------------------------
# Shared with scripts/package-gpui.ps1: ISCC detection and the wizard art live in
# scripts/inno-tools.ps1 and scripts/installer-art.ps1.
. (Join-Path $PSScriptRoot 'inno-tools.ps1')
. (Join-Path $PSScriptRoot 'installer-art.ps1')

$repo = Split-Path -Parent $PSScriptRoot
Push-Location $repo
try {
    if (-not $Version) {
        $match = Select-String -Path 'Cargo.toml' -Pattern '^version\s*=\s*"([^"]+)"' | Select-Object -First 1
        if (-not $match) { throw 'cannot determine workspace version from Cargo.toml' }
        $Version = $match.Matches[0].Groups[1].Value
    }
    # Inno Setup's version resource takes four numeric parts; a prerelease suffix is dropped
    # (0.3.0-rc.1 installs and upgrades as 0.3.0.0, while the wizard and Apps & Features show
    # the full version).
    $versionNumeric = ConvertTo-InnoVersion $Version

    if (-not $NoBuild) {
        Write-Host '[package] cargo build --release -p recraft-cli -p recraft-ui'
        # Windows PowerShell 5.1 raises NativeCommandError for every line cargo writes to
        # stderr, and with $ErrorActionPreference = 'Stop' that aborts a healthy build.
        # Relax the preference for this call only and keep the exit code as the verdict.
        $previous = $ErrorActionPreference
        $ErrorActionPreference = 'Continue'
        try {
            & cargo build --release -p recraft-cli -p recraft-ui
        } finally {
            $ErrorActionPreference = $previous
        }
        if ($LASTEXITCODE -ne 0) { throw 'release build failed' }
    }

    $cli = Join-Path $repo 'target\release\recraft-cli.exe'
    $ui = Join-Path $repo 'target\release\recraft.exe'
    foreach ($binary in @($cli, $ui)) {
        if (-not (Test-Path -LiteralPath $binary)) { throw "missing release binary: $binary" }
    }

    $dist = Join-Path $repo 'dist'
    # Drop installers from earlier runs first, so a build that skips the installer cannot
    # leave a stale artifact in dist that SHA256SUMS.txt does not cover. The MSI pattern
    # also sweeps up the WiX package from the MSI era.
    foreach ($pattern in @('recraft-*-setup.exe', 'recraft-*-windows-x64.msi')) {
        Get-ChildItem -LiteralPath $dist -Filter $pattern -File -ErrorAction SilentlyContinue |
            Remove-Item -Force -ErrorAction SilentlyContinue
    }
    $stage = Join-Path $dist "ReCraft-$Version"
    Remove-Item -LiteralPath $stage -Recurse -Force -ErrorAction SilentlyContinue
    New-Item -ItemType Directory -Force -Path $stage | Out-Null

    Copy-Item -LiteralPath $cli -Destination (Join-Path $stage 'recraft-cli.exe')
    Copy-Item -LiteralPath $ui -Destination (Join-Path $stage 'recraft.exe')
    foreach ($file in @('LICENSE', 'NOTICE.md', 'README.md', 'CHANGELOG.md')) {
        if (Test-Path -LiteralPath $file) {
            Copy-Item -LiteralPath $file -Destination (Join-Path $stage $file)
        }
    }
    $icon = Join-Path $repo 'assets\recraft.ico'
    if (Test-Path -LiteralPath $icon) {
        Copy-Item -LiteralPath $icon -Destination (Join-Path $stage 'recraft.ico')
    }
    $docs = Join-Path $stage 'docs'
    New-Item -ItemType Directory -Force -Path $docs | Out-Null
    # The whole docs tree (docs/*.md, docs/adr, docs/cases, ...) so the zip and the installer
    # ship the same documentation and verify-setup.ps1 can compare them byte for byte.
    Copy-Item -Path (Join-Path $repo 'docs\*') -Destination $docs -Recurse -Force

    $stamp = (Get-Date).ToUniversalTime().ToString('yyyy-MM-ddTHH:mm:ssZ')
    @(
        "ReCraft $Version"
        "built: $stamp"
        "target: windows-x64"
        "license: AGPL-3.0-only (see LICENSE)"
    ) | Set-Content -LiteralPath (Join-Path $stage 'VERSION.txt') -Encoding ascii

    $zipName = "recraft-v$Version-windows-x64.zip"
    $zipPath = Join-Path $dist $zipName
    Remove-Item -LiteralPath $zipPath -Force -ErrorAction SilentlyContinue
    Compress-Archive -Path (Join-Path $stage '*') -DestinationPath $zipPath -CompressionLevel Optimal
    Write-Host ('[package] zip: {0} ({1:N1} MiB)' -f $zipPath, ((Get-Item -LiteralPath $zipPath).Length / 1MB))

    $exeHash = (Get-FileHash -LiteralPath (Join-Path $stage 'recraft-cli.exe') -Algorithm SHA256).Hash
    $uiHash = (Get-FileHash -LiteralPath (Join-Path $stage 'recraft.exe') -Algorithm SHA256).Hash
    $zipHash = (Get-FileHash -LiteralPath $zipPath -Algorithm SHA256).Hash

    # ---- setup.exe (Inno Setup 6) --------------------------------------------------------------
    $setup = $null
    if (-not $NoInstaller) {
        $iscc = Get-Iscc
        if ($iscc) {
            $iss = Join-Path $repo 'packaging\inno\recraft.iss'
            if (-not (Test-Path -LiteralPath $iss)) { throw "missing installer script: $iss" }

            $artDir = Join-Path $repo '.tmp\installer-art'
            Remove-Item -LiteralPath $artDir -Recurse -Force -ErrorAction SilentlyContinue
            New-Item -ItemType Directory -Force -Path $artDir | Out-Null
            $wizardImage = Join-Path $artDir 'wizard.png'
            $wizardSmallImage = Join-Path $artDir 'wizard-small.png'
            $artSource = Join-Path $repo 'assets\recraft.png'
            $artArgs = @()
            if (Test-Path -LiteralPath $artSource) {
                New-InstallerArt $artSource $wizardImage $wizardSmallImage
                $artArgs = @("/DWizardImage=$wizardImage", "/DWizardSmallImage=$wizardSmallImage")
            }

            $setupName = "recraft-v$Version-windows-x64-setup"
            $setup = Join-Path $dist "$setupName.exe"
            Remove-Item -LiteralPath $setup -Force -ErrorAction SilentlyContinue
            $shownVersion = if ($script:IsccVersion) { $script:IsccVersion.ToString() } else { 'unknown' }
            Write-Host "[package] iscc build (setup.exe, Inno Setup $shownVersion)"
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
            Write-Host ('[package] setup: {0} ({1:N1} MiB)' -f $setup, ((Get-Item -LiteralPath $setup).Length / 1MB))
        } elseif ($RequireInstaller) {
            throw 'Inno Setup 6.3+ not found; install it from https://jrsoftware.org/isdl.php (or winget install JRSoftware.InnoSetup, or set INNO_SETUP_HOME)'
        } else {
            Write-Host '[package] Inno Setup 6.3+ not found; skipped setup.exe'
        }
    }

    # Checksums are written after the optional installer so it is covered too.
    $sums = @(
        "$zipHash  $zipName"
        "$exeHash  recraft-cli.exe"
        "$uiHash  recraft.exe"
    )
    if ($setup) {
        $setupName = Split-Path -Leaf $setup
        $setupHash = (Get-FileHash -LiteralPath $setup -Algorithm SHA256).Hash
        $sums += "$setupHash  $setupName"
    }
    $sums | Set-Content -LiteralPath (Join-Path $dist 'SHA256SUMS.txt') -Encoding ascii

    Write-Host ('[package] staged: {0}' -f $stage)
    Write-Host ('[package] SHA256: {0}' -f (Join-Path $dist 'SHA256SUMS.txt'))
    Write-Host '[package] PASS'
} finally {
    Pop-Location
}
