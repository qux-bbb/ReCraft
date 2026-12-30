# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) 2026 ReCraft contributors
#
# Verifies the Inno Setup installer built by scripts/package.ps1 (DESIGN section 13).
#
# Always:
#   - structure: setup.exe has a PE header and the ReCraft version resources, its SHA-256
#     is listed in SHA256SUMS.txt, and packaging/inno/recraft.iss still declares both
#     wizard languages, the per-machine install, the destination page, the three optional
#     tasks (PATH, desktop shortcut, context-menu verb), the .rcraft association, App
#     Paths, Capabilities/RegisteredApplications and the VC++ runtime check;
#   - payload: an install into a temporary folder extracts the same binaries, documents
#     and docs/ tree as dist/ReCraft-<version>/ (byte-identical hashes).
#
# From an elevated prompt:
#   - silent install into a temporary folder with the desktop + context-menu tasks and the
#     PATH task off -> files / shortcuts / registry / installed CLI / no PATH entry ->
#     silent uninstall -> full cleanup (directory, shortcuts, registry);
#   - silent install with no tasks at all -> only the Start-menu shortcuts -> uninstall;
#   - silent install with the default folder and all tasks (PATH on, desktop shortcut on,
#     context menu on) -> %ProgramFiles%\ReCraft + PATH entry + desktop shortcut +
#     "Open with ReCraft" verb -> uninstall -> all removed, PATH restored.
#   Both languages are exercised (/LANG=english and /LANG=chinesesimplified); the CLI
#   shortcut name proves the selected language was applied.
#
#   powershell -NoProfile -ExecutionPolicy Bypass -File scripts/verify-setup.ps1
#     -SkipInstall          static structure/hash checks only (no elevation needed)
#     -Setup dist\...exe    explicit installer
#     -Language english     language of the first install (default: chinesesimplified)

[CmdletBinding()]
param(
    [string]$Setup = '',
    [switch]$SkipInstall,
    [ValidateSet('english', 'chinesesimplified')]
    [string]$Language = 'chinesesimplified'
)

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
if (-not $Setup) {
    $Setup = Get-ChildItem -Path (Join-Path $repo 'dist') -Filter 'recraft-v*-windows-x64-setup.exe' -ErrorAction SilentlyContinue |
        Sort-Object LastWriteTime -Descending |
        Select-Object -First 1 -ExpandProperty FullName
}
if (-not $Setup -or -not (Test-Path -LiteralPath $Setup)) {
    throw 'no setup.exe found; run scripts/package.ps1 -RequireInstaller first'
}
$Setup = (Resolve-Path -LiteralPath $Setup).Path
if ((Split-Path -Leaf $Setup) -notmatch '^recraft-v(.+)-windows-x64-setup\.exe$') {
    throw "unexpected installer filename: $(Split-Path -Leaf $Setup)"
}
$version = $Matches[1]
$stage = Join-Path $repo "dist\ReCraft-$version"
$otherLanguage = if ($Language -eq 'english') { 'chinesesimplified' } else { 'english' }

$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
$elevated = (New-Object Security.Principal.WindowsPrincipal $identity).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
if (-not $elevated -and -not $SkipInstall) {
    throw 'the installer is per-machine: run this from an elevated prompt, or pass -SkipInstall for the static checks'
}

$startMenu = Join-Path $env:ProgramData 'Microsoft\Windows\Start Menu\Programs'
$desktop = [Environment]::GetFolderPath('CommonDesktopDirectory')
$machineEnvironmentKey = 'SYSTEM\CurrentControlSet\Control\Session Manager\Environment'
$contextMenuKey = 'HKLM:\Software\Classes\*\shell\ReCraft'
$defaultTarget = Join-Path $env:ProgramFiles 'ReCraft'
$work = Join-Path $env:TEMP ('recraft-setup-check-' + [guid]::NewGuid().ToString('N').Substring(0, 8))
New-Item -ItemType Directory -Path $work | Out-Null
$uninstalled = $true

function Assert-Condition([bool]$Condition, [string]$What) {
    if (-not $Condition) { throw "setup verification failed: $What" }
}

function Get-MachinePathRaw {
    $key = [Microsoft.Win32.Registry]::LocalMachine.OpenSubKey($machineEnvironmentKey, $false)
    if ($null -eq $key) { return $null }
    try {
        return [pscustomobject]@{
            Value = [string]$key.GetValue('Path', '', [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
            Kind  = $key.GetValueKind('Path')
        }
    } finally {
        $key.Close()
    }
}

function Test-PathEntry([string]$PathValue, [string]$Folder) {
    $wanted = $Folder.TrimEnd('\')
    foreach ($entry in ($PathValue -split ';')) {
        if ($entry.TrimEnd('\') -ieq $wanted) { return $true }
    }
    return $false
}

function Find-ArpKey([string]$DisplayName) {
    foreach ($root in @(
            'HKLM:\Software\Microsoft\Windows\CurrentVersion\Uninstall',
            'HKLM:\Software\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall',
            'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall')) {
        if (-not (Test-Path -LiteralPath $root)) { continue }
        foreach ($key in Get-ChildItem -LiteralPath $root -ErrorAction SilentlyContinue) {
            $props = Get-ItemProperty -LiteralPath $key.PSPath -ErrorAction SilentlyContinue
            if ($props.DisplayName -eq $DisplayName) { return $key }
        }
    }
    return $null
}

function Install-Setup([string]$Target, [string]$SetupLanguage, $Tasks, [string]$LogPath) {
    $arguments = @('/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART', '/SP-',
        "/LANG=$SetupLanguage", "/LOG=`"$LogPath`"")
    if ($Target) { $arguments += "/DIR=`"$Target`"" }
    if ($null -ne $Tasks) { $arguments += "/TASKS=$Tasks" }
    $process = Start-Process -FilePath $Setup -Wait -PassThru -ArgumentList $arguments
    if ($process.ExitCode -ne 0) {
        $tail = (Get-Content -LiteralPath $LogPath -Tail 25 -ErrorAction SilentlyContinue) -join "`n"
        throw "setup exit code $($process.ExitCode)`n$tail"
    }
}

function Uninstall-Setup([string]$Target) {
    $uninstaller = Join-Path $Target 'unins000.exe'
    Assert-Condition (Test-Path -LiteralPath $uninstaller) "missing uninstaller: $uninstaller"
    $process = Start-Process -FilePath $uninstaller -Wait -PassThru -ArgumentList @(
        '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART'
    )
    if ($process.ExitCode -ne 0) { throw "uninstaller exit code $($process.ExitCode)" }
    for ($attempt = 0; $attempt -lt 60; $attempt++) {
        if (-not (Test-Path -LiteralPath $Target)) { return }
        Start-Sleep -Milliseconds 500
    }
    throw "install directory still exists after uninstall: $Target"
}

function Assert-Payload([string]$Target) {
    $staged = @(Get-ChildItem -LiteralPath $stage -Recurse -File |
        Where-Object { $_.Name -ne 'recraft.ico' })
    foreach ($file in $staged) {
        $relative = $file.FullName.Substring($stage.Length + 1)
        $installed = Join-Path $Target $relative
        Assert-Condition (Test-Path -LiteralPath $installed) "the installer payload is missing $relative"
        $expectedHash = (Get-FileHash -LiteralPath $file.FullName -Algorithm SHA256).Hash
        $actualHash = (Get-FileHash -LiteralPath $installed -Algorithm SHA256).Hash
        Assert-Condition ($expectedHash -eq $actualHash) "the installer payload differs from the staged $relative"
    }
    $installedCount = @(Get-ChildItem -LiteralPath $Target -Recurse -File |
        Where-Object { $_.Name -notlike 'unins*' }).Count
    Assert-Condition ($installedCount -eq $staged.Count) "the installer put $installedCount files in place, the staged tree has $($staged.Count)"
}

function Assert-StartMenu([string]$CliShortcutName) {
    $group = Join-Path $startMenu 'ReCraft'
    $links = @(Get-ChildItem -LiteralPath $group -Filter '*.lnk' -ErrorAction SilentlyContinue | Select-Object -ExpandProperty Name)
    Assert-Condition ($links.Count -eq 2) "expected the GUI and CLI Start-menu shortcuts, found $($links.Count)"
    Assert-Condition ($links -contains 'ReCraft.lnk') 'the ReCraft GUI Start-menu shortcut is missing'
    Assert-Condition ($links -contains $CliShortcutName) "the CLI Start-menu shortcut ($CliShortcutName) is missing"
    return $group
}

function Assert-NotInstalled([string]$Target, [string]$Group, $MachinePathBefore) {
    Assert-Condition (-not (Test-Path -LiteralPath $Target)) 'install directory still exists after uninstall'
    Assert-Condition (-not (Test-Path -LiteralPath $Group)) 'Start-menu folder still exists after uninstall'
    Assert-Condition (-not (Test-Path -LiteralPath (Join-Path $desktop 'ReCraft.lnk'))) 'desktop shortcut still exists after uninstall'
    $machinePath = Get-MachinePathRaw
    Assert-Condition (-not (Test-PathEntry $machinePath.Value $Target)) 'install folder still on the machine PATH after uninstall'
    Assert-Condition ($null -eq (Find-ArpKey 'ReCraft')) 'Apps & Features entry still exists after uninstall'
    $rcraft = Get-Item -LiteralPath 'HKLM:\Software\Classes\.rcraft' -ErrorAction SilentlyContinue
    Assert-Condition ($null -eq $rcraft -or -not $rcraft.GetValue('')) '.rcraft association value still exists after uninstall'
    $progId = Get-Item -LiteralPath 'HKLM:\Software\Classes\ReCraft.Project' -ErrorAction SilentlyContinue
    Assert-Condition ($null -eq $progId) 'ReCraft.Project ProgId still exists after uninstall'
    $applications = Get-Item -LiteralPath 'HKLM:\Software\Classes\Applications\recraft.exe' -ErrorAction SilentlyContinue
    Assert-Condition ($null -eq $applications -or -not $applications.GetValue('FriendlyAppName')) 'Applications\recraft.exe still exists after uninstall'
    $appPath = Get-Item -LiteralPath 'HKLM:\Software\Microsoft\Windows\CurrentVersion\App Paths\recraft-cli.exe' -ErrorAction SilentlyContinue
    Assert-Condition ($null -eq $appPath -or -not $appPath.GetValue('')) 'App Paths value still exists after uninstall'
    $capabilities = Get-ItemProperty -LiteralPath 'HKLM:\Software\ReCraft\Capabilities' -ErrorAction SilentlyContinue
    Assert-Condition ($null -eq $capabilities.ApplicationName) 'Capabilities\ApplicationName still exists after uninstall'
    $registeredApps = Get-ItemProperty -LiteralPath 'HKLM:\Software\RegisteredApplications' -ErrorAction SilentlyContinue
    Assert-Condition ($null -eq $registeredApps.ReCraft) 'RegisteredApplications\ReCraft still exists after uninstall'
    $reCraftKey = Get-ItemProperty -LiteralPath 'HKLM:\Software\ReCraft' -ErrorAction SilentlyContinue
    Assert-Condition ($null -eq $reCraftKey -or ($null -eq $reCraftKey.InstallDir -and $null -eq $reCraftKey.PathEntry -and $null -eq $reCraftKey.DesktopShortcut)) 'Software\ReCraft values still exist after uninstall'
    $contextMenu = Get-ItemProperty -LiteralPath $contextMenuKey -ErrorAction SilentlyContinue
    Assert-Condition ($null -eq $contextMenu -or -not $contextMenu.MUIVerb) 'the Explorer context-menu verb still exists after uninstall'
    # Inno Setup rewrites REG_EXPAND_SZ PATH data with its variables expanded; the expanded
    # forms must match the pre-install value again.
    $after = Get-MachinePathRaw
    Assert-Condition ([Environment]::ExpandEnvironmentVariables($after.Value) -eq [Environment]::ExpandEnvironmentVariables($MachinePathBefore.Value)) 'machine PATH was not restored to its pre-install value'
}

# ---- 1. static structure ----------------------------------------------------------------------
$magic = [System.IO.File]::ReadAllBytes($Setup)[0..1]
Assert-Condition ($magic[0] -eq 0x4D -and $magic[1] -eq 0x5A) 'the installer is not a PE executable'
$info = (Get-Item -LiteralPath $Setup).VersionInfo
Assert-Condition ($info.ProductName.Trim() -eq 'ReCraft') "unexpected ProductName: $($info.ProductName)"
Assert-Condition ($info.FileDescription.Trim() -eq 'ReCraft Setup') "unexpected FileDescription: $($info.FileDescription)"
Assert-Condition ($info.CompanyName.Trim() -eq 'ReCraft contributors') "unexpected CompanyName: $($info.CompanyName)"

$sumFile = Join-Path (Split-Path -Parent $Setup) 'SHA256SUMS.txt'
Assert-Condition (Test-Path -LiteralPath $sumFile) "missing $sumFile"
$sumLine = Get-Content -LiteralPath $sumFile | Where-Object { $_ -match [regex]::Escape((Split-Path -Leaf $Setup)) }
Assert-Condition ($null -ne $sumLine) 'setup.exe hash not listed in SHA256SUMS.txt'
$expectedHash = ($sumLine -split '\s+')[0]
$actualHash = (Get-FileHash -LiteralPath $Setup -Algorithm SHA256).Hash
Assert-Condition ($expectedHash -eq $actualHash) "setup.exe hash mismatch: $expectedHash != $actualHash"

$iss = Join-Path $repo 'packaging\inno\recraft.iss'
$issText = [System.IO.File]::ReadAllText($iss, [System.Text.Encoding]::UTF8)
$languageFile = Join-Path $repo 'packaging\inno\languages\ChineseSimplified.isl'
Assert-Condition (Test-Path -LiteralPath $languageFile) "missing Chinese language file: $languageFile"
$sourceChecks = @(
    @('Name: "english"; MessagesFile: "compiler:Default.isl"', 'English wizard language'),
    @('Name: "chinesesimplified"; MessagesFile: "languages\ChineseSimplified.isl"', 'Chinese wizard language'),
    @('ShowLanguageDialog=yes', 'Select Language dialog'),
    @('PrivilegesRequired=admin', 'per-machine install'),
    @('DefaultDirName={autopf}\ReCraft', 'default install folder'),
    @('UsePreviousTasks=no', 'fresh task defaults on upgrade'),
    @('Name: "addtopath"', 'PATH task'),
    @('Name: "desktopicon"', 'desktop-shortcut task'),
    @('Name: "contextmenu"', 'context-menu task'),
    @('ChangesEnvironment=yes', 'environment-change notification'),
    @('Software\Classes\.rcraft', '.rcraft association'),
    @('ReCraft.Project', '.rcraft ProgId'),
    @('App Paths\recraft.exe', 'GUI App Paths entry'),
    @('App Paths\recraft-cli.exe', 'CLI App Paths entry'),
    @('Software\ReCraft\Capabilities', 'Capabilities entry'),
    @('Software\RegisteredApplications', 'RegisteredApplications entry'),
    @('Software\Classes\*\shell\ReCraft', 'Explorer context-menu verb'),
    @('vcruntime140.dll', 'VC++ runtime check'),
    @('UninstallDisplayName=ReCraft', 'Apps & Features display name')
)
foreach ($check in $sourceChecks) {
    Assert-Condition ($issText.Contains($check[0])) "packaging\inno\recraft.iss is missing $($check[1])"
}
Assert-Condition (([regex]::Matches($issText, '(?m)^\s*UsePreviousTasks=')).Count -eq 1) 'the installer must set UsePreviousTasks exactly once'
Assert-Condition ($issText -match '(?m)^\s*UsePreviousTasks=no\s*$') 'the installer must not reuse previous task selections'
$taskLines = $issText -split "`r?`n" | Where-Object { $_ -match '^Name:\s*"(?:addtopath|desktopicon|contextmenu)"' }
Assert-Condition (@($taskLines).Count -eq 3) 'the installer must declare the three optional tasks once each'
foreach ($taskLine in $taskLines) {
    Assert-Condition ($taskLine -notmatch 'Flags:[^;]*\b(?:checkedonce|unchecked)\b') "an optional task is not checked by default: $taskLine"
}
Write-Host "[setup] structure OK ($($sourceChecks.Count) installer checks, two languages, per-machine)"

if ($SkipInstall) {
    Write-Host '[setup] install/uninstall skipped (-SkipInstall); run from an elevated prompt for the full check'
    Write-Host '[setup] PASS (static structure)'
    Remove-Item -LiteralPath $work -Recurse -Force -ErrorAction SilentlyContinue
    return
}

Assert-Condition (Test-Path -LiteralPath $stage) "missing staged directory: $stage"
Assert-Condition ($null -eq (Find-ArpKey 'ReCraft')) 'a ReCraft install is already registered; uninstall it before running this check'
Assert-Condition (-not (Test-Path -LiteralPath (Join-Path $startMenu 'ReCraft'))) 'a ReCraft Start-menu folder already exists; remove it before running this check'
Assert-Condition (-not (Test-Path -LiteralPath (Join-Path $desktop 'ReCraft.lnk'))) 'a ReCraft desktop shortcut already exists; remove it before running this check'
$originalMachinePath = Get-MachinePathRaw
$firstTarget = Join-Path $env:TEMP ('recraft-setup-install-' + [guid]::NewGuid().ToString('N').Substring(0, 8))
$allOffTarget = Join-Path $env:TEMP ('recraft-setup-notasks-' + [guid]::NewGuid().ToString('N').Substring(0, 8))

try {
    # ---- 2. temporary folder, PATH off, desktop + context menu on -----------------------------
    Write-Host "[install] $Setup -> $firstTarget ($Language, addtopath off, desktop + context menu on)"
    $uninstalled = $false
    Install-Setup $firstTarget $Language 'desktopicon,contextmenu' (Join-Path $work 'install-first.log')

    Assert-Payload $firstTarget
    $firstCliShortcut = if ($Language -eq 'english') { 'ReCraft CLI.lnk' } else { 'ReCraft 命令行.lnk' }
    $firstGroup = Assert-StartMenu $firstCliShortcut
    Assert-Condition (Test-Path -LiteralPath (Join-Path $desktop 'ReCraft.lnk')) 'desktop shortcut missing although the desktopicon task was selected'

    $machinePath = Get-MachinePathRaw
    Assert-Condition (-not (Test-PathEntry $machinePath.Value $firstTarget)) 'addtopath off still added the install folder to the machine PATH'
    Assert-Condition (Test-Path -LiteralPath $contextMenuKey) 'contextmenu on did not add the Explorer verb'
    $contextMenu = Get-ItemProperty -LiteralPath $contextMenuKey -ErrorAction SilentlyContinue
    Assert-Condition (-not [string]::IsNullOrEmpty($contextMenu.MUIVerb)) 'the Explorer context-menu verb has no MUIVerb'
    $contextMenuCommand = (Get-Item -LiteralPath "$contextMenuKey\command" -ErrorAction SilentlyContinue)
    $contextMenuCommand = if ($contextMenuCommand) { $contextMenuCommand.GetValue('') } else { $null }
    Assert-Condition ($contextMenuCommand -eq ('"{0}" "%1"' -f (Join-Path $firstTarget 'recraft.exe'))) "unexpected context-menu command: $contextMenuCommand"

    $arp = Find-ArpKey 'ReCraft'
    Assert-Condition ($null -ne $arp) 'Apps & Features entry missing'
    Assert-Condition ($arp.PSPath -like 'Microsoft.PowerShell.Core\Registry::HKEY_LOCAL_MACHINE*') "unexpected install scope: $($arp.PSPath)"
    $arpProps = Get-ItemProperty -LiteralPath $arp.PSPath
    Assert-Condition ($arpProps.DisplayName -eq 'ReCraft') "unexpected DisplayName: $($arpProps.DisplayName)"
    Assert-Condition ($arpProps.DisplayVersion -eq $version) "unexpected DisplayVersion: $($arpProps.DisplayVersion)"
    Assert-Condition ($arpProps.InstallLocation.TrimEnd('\') -eq $firstTarget.TrimEnd('\')) "unexpected InstallLocation: $($arpProps.InstallLocation)"

    $cliAppPath = Get-Item -LiteralPath 'HKLM:\Software\Microsoft\Windows\CurrentVersion\App Paths\recraft-cli.exe' -ErrorAction SilentlyContinue
    Assert-Condition ($null -ne $cliAppPath -and $cliAppPath.GetValue('') -eq (Join-Path $firstTarget 'recraft-cli.exe')) 'CLI App Paths entry missing or pointing elsewhere'
    $guiAppPath = Get-Item -LiteralPath 'HKLM:\Software\Microsoft\Windows\CurrentVersion\App Paths\recraft.exe' -ErrorAction SilentlyContinue
    Assert-Condition ($null -ne $guiAppPath -and $guiAppPath.GetValue('') -eq (Join-Path $firstTarget 'recraft.exe')) 'GUI App Paths entry missing or pointing elsewhere'
    $rcraft = Get-Item -LiteralPath 'HKLM:\Software\Classes\.rcraft' -ErrorAction SilentlyContinue
    Assert-Condition ($null -ne $rcraft -and $rcraft.GetValue('') -eq 'ReCraft.Project') '.rcraft does not point at ReCraft.Project'
    $progIdCommand = Get-Item -LiteralPath 'HKLM:\Software\Classes\ReCraft.Project\shell\open\command' -ErrorAction SilentlyContinue
    Assert-Condition ($null -ne $progIdCommand -and $progIdCommand.GetValue('') -eq ('"{0}" "%1"' -f (Join-Path $firstTarget 'recraft.exe'))) 'the .rcraft open command is wrong'
    $applications = Get-Item -LiteralPath 'HKLM:\Software\Classes\Applications\recraft.exe' -ErrorAction SilentlyContinue
    Assert-Condition ($null -ne $applications -and $applications.GetValue('FriendlyAppName') -eq 'ReCraft') 'Applications\recraft.exe is missing its FriendlyAppName'
    $capabilities = Get-ItemProperty -LiteralPath 'HKLM:\Software\ReCraft\Capabilities' -ErrorAction SilentlyContinue
    Assert-Condition ($capabilities.ApplicationName -eq 'ReCraft') 'Capabilities\ApplicationName missing'
    $fileAssociations = Get-ItemProperty -LiteralPath 'HKLM:\Software\ReCraft\Capabilities\FileAssociations' -ErrorAction SilentlyContinue
    Assert-Condition ($fileAssociations.'.rcraft' -eq 'ReCraft.Project') 'Capabilities\FileAssociations\.rcraft missing'
    $registeredApps = Get-ItemProperty -LiteralPath 'HKLM:\Software\RegisteredApplications' -ErrorAction SilentlyContinue
    Assert-Condition ($registeredApps.ReCraft -eq 'Software\ReCraft\Capabilities') 'RegisteredApplications\ReCraft missing'
    $software = Get-ItemProperty -LiteralPath 'HKLM:\Software\ReCraft' -ErrorAction SilentlyContinue
    Assert-Condition ($software.InstallDir -eq $firstTarget) "Software\ReCraft\InstallDir is $($software.InstallDir)"
    Assert-Condition ($null -eq $software.PathEntry) 'the PATH marker was written although addtopath was not selected'
    Assert-Condition ($software.DesktopShortcut -eq 1) 'the desktop-shortcut marker is missing'
    Assert-Condition ($software.ContextMenu -eq 1) 'the context-menu marker is missing'
    Write-Host "[install] files, shortcuts, registry and markers OK; PATH untouched, context-menu verb present"

    $installedCli = Join-Path $firstTarget 'recraft-cli.exe'
    $ErrorActionPreference = 'Continue'
    $versionOut = (& $installedCli --version 2>$null) -join ' '
    Assert-Condition ($versionOut -match [regex]::Escape($version)) "installed recraft-cli --version returned '$versionOut'"
    $infoOut = (& $installedCli info (Join-Path $env:SystemRoot 'System32\notepad.exe') 2>$null) -join "`n"
    Assert-Condition ($infoOut -match 'PE32') 'installed CLI info failed'
    $project = Join-Path $work 'installed.rcraft'
    & $installedCli import (Join-Path $env:SystemRoot 'System32\notepad.exe') -o $project 2>$null | Out-Null
    & $installedCli analyze $project 2>$null | Out-Null
    $metrics = (& $installedCli metrics $project --json 2>$null) | ConvertFrom-Json
    Assert-Condition ($metrics.functions -gt 100) "installed metrics returned $($metrics.functions) functions"
    $ErrorActionPreference = 'Stop'
    Write-Host "[install] installed CLI OK ($($metrics.functions) functions, coverage $([math]::Round($metrics.coverage * 100, 1))%)"

    Uninstall-Setup $firstTarget
    $uninstalled = $true
    Assert-NotInstalled $firstTarget $firstGroup $originalMachinePath
    Write-Host "[uninstall] $Language install: directory, shortcuts, App Paths, Capabilities, .rcraft and context-menu verb removed; PATH unchanged"

    # ---- 3. temporary folder, no tasks at all -------------------------------------------------
    Write-Host "[install] $Setup -> $allOffTarget ($otherLanguage, every task off)"
    $uninstalled = $false
    Install-Setup $allOffTarget $otherLanguage '' (Join-Path $work 'install-notasks.log')
    Assert-Payload $allOffTarget
    $allOffCliShortcut = if ($otherLanguage -eq 'english') { 'ReCraft CLI.lnk' } else { 'ReCraft 命令行.lnk' }
    $allOffGroup = Assert-StartMenu $allOffCliShortcut
    Assert-Condition (-not (Test-Path -LiteralPath (Join-Path $desktop 'ReCraft.lnk'))) 'desktopicon off still created a desktop shortcut'
    Assert-Condition (-not (Test-Path -LiteralPath $contextMenuKey)) 'contextmenu off still added the Explorer verb'
    Assert-Condition (-not (Test-PathEntry (Get-MachinePathRaw).Value $allOffTarget)) 'addtopath off still added the install folder to the machine PATH'
    $software = Get-ItemProperty -LiteralPath 'HKLM:\Software\ReCraft' -ErrorAction SilentlyContinue
    Assert-Condition ($null -eq $software -or ($null -eq $software.PathEntry -and $null -eq $software.DesktopShortcut -and $null -eq $software.ContextMenu)) 'optional-task markers were written although every task was off'
    Write-Host "[install] every optional task off: only the Start-menu shortcuts ($allOffCliShortcut) were created"

    Uninstall-Setup $allOffTarget
    $uninstalled = $true
    Assert-NotInstalled $allOffTarget $allOffGroup $originalMachinePath
    Write-Host '[uninstall] no-tasks install removed completely'

    # ---- 4. default folder, default tasks ------------------------------------------------------
    if (Test-Path -LiteralPath $defaultTarget) {
        Write-Host "[install] skipping the default-folder check: $defaultTarget already exists"
    } else {
        Write-Host "[install] default folder -> $defaultTarget (all tasks on, $Language)"
        $uninstalled = $false
        Install-Setup '' $Language $null (Join-Path $work 'install-default.log')
        Assert-Payload $defaultTarget
        $defaultCliShortcut = if ($Language -eq 'english') { 'ReCraft CLI.lnk' } else { 'ReCraft 命令行.lnk' }
        $defaultGroup = Assert-StartMenu $defaultCliShortcut
        Assert-Condition (Test-Path -LiteralPath (Join-Path $desktop 'ReCraft.lnk')) 'the default install did not create the desktop shortcut'
        Assert-Condition (Test-PathEntry (Get-MachinePathRaw).Value $defaultTarget) 'the default install did not add the install folder to the machine PATH'
        $contextMenu = Get-ItemProperty -LiteralPath $contextMenuKey -ErrorAction SilentlyContinue
        Assert-Condition ($null -ne $contextMenu -and $contextMenu.MUIVerb) 'the default install did not add the Explorer context-menu verb'
        $defaultExe = Join-Path $defaultTarget 'recraft.exe'
        Assert-Condition ($contextMenu.Icon -eq ('"{0}",0' -f $defaultExe)) "unexpected context-menu icon: $($contextMenu.Icon)"
        $contextMenuCommand = (Get-Item -LiteralPath "$contextMenuKey\command" -ErrorAction SilentlyContinue)
        $contextMenuCommand = if ($contextMenuCommand) { $contextMenuCommand.GetValue('') } else { $null }
        Assert-Condition ($contextMenuCommand -eq ('"{0}" "%1"' -f $defaultExe)) "unexpected context-menu command: $contextMenuCommand"
        $software = Get-ItemProperty -LiteralPath 'HKLM:\Software\ReCraft' -ErrorAction SilentlyContinue
        Assert-Condition ($software.PathEntry -eq 1 -and $software.DesktopShortcut -eq 1 -and $software.ContextMenu -eq 1) 'the default install did not write the optional-task markers'
        Write-Host "[install] default folder OK ($defaultTarget, PATH, desktop shortcut and context-menu verb added by default)"

        Uninstall-Setup $defaultTarget
        $uninstalled = $true
        Assert-NotInstalled $defaultTarget $defaultGroup $originalMachinePath
        Write-Host '[uninstall] default folder and context-menu verb removed'
    }

    Write-Host '[setup] PASS'
} finally {
    if (-not $uninstalled) {
        $leftovers = @($firstTarget, $allOffTarget, $defaultTarget)
        foreach ($target in $leftovers) {
            $uninstaller = Join-Path $target 'unins000.exe'
            if (Test-Path -LiteralPath $uninstaller) {
                Start-Process -FilePath $uninstaller -Wait -ArgumentList @(
                    '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART') -ErrorAction SilentlyContinue
            }
        }
    }
    # A failed run may have left the PATH entry behind; put the stored value (and its
    # REG_EXPAND_SZ kind) back so a rerun starts clean.
    if ($originalMachinePath -and $elevated) {
        $currentMachinePath = Get-MachinePathRaw
        if ($currentMachinePath -and $currentMachinePath.Value -ne $originalMachinePath.Value) {
            $key = [Microsoft.Win32.Registry]::LocalMachine.OpenSubKey($machineEnvironmentKey, $true)
            if ($key) {
                try {
                    $key.SetValue('Path', $originalMachinePath.Value, $originalMachinePath.Kind)
                    Write-Host '[uninstall] restored the machine PATH'
                } finally {
                    $key.Close()
                }
            }
        }
    }
    Remove-Item -LiteralPath $work -Recurse -Force -ErrorAction SilentlyContinue
}
