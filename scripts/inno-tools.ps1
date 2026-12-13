# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) 2026 ReCraft contributors
#
# Shared Inno Setup helpers for scripts/package.ps1 (the product installer) and
# scripts/package-gpui.ps1 (the gpui preview installer). Dot-source it:
#
#   . (Join-Path $PSScriptRoot 'inno-tools.ps1')

# ISCC.exe is installed by the standalone Inno Setup installer, which has no MSI/ARP
# convention we can query for its command line, but it does record InstallLocation (and
# DisplayIcon) in its uninstall entry. Look there, then in the usual folders and PATH.
# Inno Setup 6.3 is the floor: x64compatible and the modern wizard are newer than 6.0.
$script:Iscc = $null
$script:IsccVersion = $null

# ISCC.exe, Compil32.exe and ISCmplr.dll carry no usable version resource, so the version
# comes from the uninstall entry Inno Setup's own installer writes ("Inno Setup version
# 6.7.3", InstallLocation = the compiler folder). Portable/unknown layouts return $null and
# are accepted as-is; an older compiler then fails at build time with its own message.
function Get-IsccVersion([string]$Path) {
    $folder = Split-Path -Parent (Resolve-Path -LiteralPath $Path).Path
    foreach ($root in @(
            'HKLM:\Software\Microsoft\Windows\CurrentVersion\Uninstall',
            'HKLM:\Software\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall',
            'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall')) {
        if (-not (Test-Path -LiteralPath $root)) { continue }
        foreach ($key in Get-ChildItem -LiteralPath $root -ErrorAction SilentlyContinue) {
            $props = Get-ItemProperty -LiteralPath $key.PSPath -ErrorAction SilentlyContinue
            if ($props.DisplayName -notlike 'Inno Setup*') { continue }
            if (-not $props.InstallLocation) { continue }
            $location = (Resolve-Path -LiteralPath $props.InstallLocation -ErrorAction SilentlyContinue)
            if (-not $location -or $location.Path.TrimEnd('\') -ne $folder.TrimEnd('\')) { continue }
            if ($props.DisplayName -match '(\d+\.\d+(\.\d+)?)') {
                return [version]$Matches[1]
            }
        }
    }
    return $null
}

function Find-Iscc {
    $candidates = New-Object System.Collections.Generic.List[string]
    if ($env:INNO_SETUP_HOME) {
        $candidates.Add((Join-Path $env:INNO_SETUP_HOME 'ISCC.exe'))
    }
    $command = Get-Command ISCC.exe -ErrorAction SilentlyContinue
    if ($command) { $candidates.Add($command.Source) }
    if (${env:ProgramFiles(x86)}) {
        $candidates.Add((Join-Path ${env:ProgramFiles(x86)} 'Inno Setup 6\ISCC.exe'))
    }
    foreach ($folder in @(
            (Join-Path $env:ProgramFiles 'Inno Setup 6'),
            (Join-Path $env:LOCALAPPDATA 'Programs\Inno Setup 6'))) {
        $candidates.Add((Join-Path $folder 'ISCC.exe'))
    }

    # The uninstall registration covers non-default install folders (and portable
    # extractions).
    foreach ($root in @(
            'HKLM:\Software\Microsoft\Windows\CurrentVersion\Uninstall',
            'HKLM:\Software\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall',
            'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall')) {
        if (-not (Test-Path -LiteralPath $root)) { continue }
        foreach ($key in Get-ChildItem -LiteralPath $root -ErrorAction SilentlyContinue) {
            $props = Get-ItemProperty -LiteralPath $key.PSPath -ErrorAction SilentlyContinue
            if ($props.DisplayName -notlike 'Inno Setup*') { continue }
            if ($props.InstallLocation) {
                $candidates.Add((Join-Path $props.InstallLocation 'ISCC.exe'))
            }
            if ($props.DisplayIcon) {
                $icon = ($props.DisplayIcon -split ',')[0].Trim('"')
                if ($icon -match '(?i)\.exe$') {
                    $candidates.Add((Join-Path (Split-Path -Parent $icon) 'ISCC.exe'))
                }
            }
        }
    }

    foreach ($candidate in $candidates) {
        if (-not $candidate -or -not (Test-Path -LiteralPath $candidate)) { continue }
        $candidateVersion = Get-IsccVersion $candidate
        if ($candidateVersion -and $candidateVersion -lt [version]'6.3') { continue }
        $script:IsccVersion = $candidateVersion
        return (Resolve-Path -LiteralPath $candidate).Path
    }
    return $null
}

function Get-Iscc {
    if (-not $script:Iscc) { $script:Iscc = Find-Iscc }
    return $script:Iscc
}

# Inno Setup's version resource takes four numeric parts; a prerelease/build suffix is
# dropped (0.3.0-rc.1 installs and upgrades as 0.3.0.0, while the wizard and Apps &
# Features show the full version).
function ConvertTo-InnoVersion([string]$Version) {
    $numericVersion = ($Version -split '[-+]')[0]
    if ($numericVersion -notmatch '^\d+(\.\d+){0,3}$') {
        throw "cannot derive a numeric installer version from '$Version'"
    }
    $numericParts = @($numericVersion.Split('.'))
    while ($numericParts.Count -lt 4) { $numericParts += '0' }
    if ($numericParts.Count -gt 4) { $numericParts = $numericParts[0..3] }
    return ($numericParts -join '.')
}
