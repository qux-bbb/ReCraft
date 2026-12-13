# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) 2026 ReCraft contributors
#
# Verifies the gpui-kit preview installer built by scripts/package-gpui.ps1
# (ADR-016). The product installer has its own verifier (scripts/verify-setup.ps1);
# this one checks the preview-specific shape:
#
# Always:
#   - structure: setup.exe has a PE header and ReCraft GPUI version resources, its
#     SHA-256 is listed in SHA256SUMS-gpui.txt, packaging/inno/recraft-gpui.iss still
#     declares both wizard languages, per-machine install, the destination page, the
#     desktop + .rcraft context-menu tasks, the separate AppId/folder/registry root,
#     OpenWithProgids/Capabilities registration, the VC++ check, and *no* PATH task;
#   - payload: the stage and the installed tree are byte-identical.
#
# From an elevated prompt:
#   - temp-dir install with both tasks and Chinese -> files, Start-menu shortcut,
#     desktop shortcut, ARP entry, ProgId description, OpenWithProgids, App Paths,
#     Capabilities, context-menu verb, markers -> uninstall -> full cleanup;
#   - temp-dir install with no tasks and English -> no desktop/context entry, English
#     ProgId description, then uninstall;
#   - default folder (%ProgramFiles%\ReCraft GPUI) with all tasks -> uninstall.
#   The preview never touches PATH, so every scenario asserts PATH is unchanged.
#
#   powershell -NoProfile -ExecutionPolicy Bypass -File scripts/verify-gpui-setup.ps1
#     -SkipInstall          static checks only (no elevation needed)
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
    $Setup = Get-ChildItem -Path (Join-Path $repo 'dist') -Filter 'recraft-gpui-v*-windows-x64-setup.exe' -ErrorAction SilentlyContinue |
        Sort-Object LastWriteTime -Descending |
        Select-Object -First 1 -ExpandProperty FullName
}
if (-not $Setup -or -not (Test-Path -LiteralPath $Setup)) {
    throw 'no gpui setup.exe found; run scripts/package-gpui.ps1 -RequireInstaller first'
}
$Setup = (Resolve-Path -LiteralPath $Setup).Path
if ((Split-Path -Leaf $Setup) -notmatch '^recraft-gpui-v(.+)-windows-x64-setup\.exe$') {
    throw "unexpected installer filename: $(Split-Path -Leaf $Setup)"
}
$version = $Matches[1]
$stage = Join-Path $repo "dist\recraft-gpui-$version"
$otherLanguage = if ($Language -eq 'english') { 'chinesesimplified' } else { 'english' }

$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
$elevated = (New-Object Security.Principal.WindowsPrincipal $identity).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
if (-not $elevated -and -not $SkipInstall) {
    throw 'the installer is per-machine: run this from an elevated prompt, or pass -SkipInstall for the static checks'
}

$startMenu = Join-Path $env:ProgramData 'Microsoft\Windows\Start Menu\Programs'
$startMenuGroup = Join-Path $startMenu 'ReCraft GPUI'
$desktop = [Environment]::GetFolderPath('CommonDesktopDirectory')
$desktopShortcut = Join-Path $desktop 'ReCraft GPUI.lnk'
$defaultTarget = Join-Path $env:ProgramFiles 'ReCraft GPUI'
$machineEnvironmentKey = 'SYSTEM\CurrentControlSet\Control\Session Manager\Environment'
$softwareKey = 'HKLM:\Software\ReCraft GPUI'
$progIdKey = 'HKLM:\Software\Classes\ReCraftGPUI.Project'
$applicationsKey = 'HKLM:\Software\Classes\Applications\recraft-gpui.exe'
$appPathKey = 'HKLM:\Software\Microsoft\Windows\CurrentVersion\App Paths\recraft-gpui.exe'
$openWithKey = 'HKLM:\Software\Classes\.rcraft\OpenWithProgids'
$contextMenuKey = 'HKLM:\Software\Classes\SystemFileAssociations\.rcraft\shell\ReCraftGPUI'
$work = Join-Path $env:TEMP ('recraft-gpui-check-' + [guid]::NewGuid().ToString('N').Substring(0, 8))
New-Item -ItemType Directory -Path $work | Out-Null
$uninstalled = $true

function Assert-Condition([bool]$Condition, [string]$What) {
    if (-not $Condition) { throw "gpui setup verification failed: $What" }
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
        '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART')
    if ($process.ExitCode -ne 0) { throw "uninstaller exit code $($process.ExitCode)" }
    for ($attempt = 0; $attempt -lt 60; $attempt++) {
        if (-not (Test-Path -LiteralPath $Target)) { return }
        Start-Sleep -Milliseconds 500
    }
    throw "install directory still exists after uninstall: $Target"
}

function Assert-Payload([string]$Target) {
    $staged = @(Get-ChildItem -LiteralPath $stage -Recurse -File)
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

function Assert-Shortcuts {
    $links = @(Get-ChildItem -LiteralPath $startMenuGroup -Filter '*.lnk' -ErrorAction SilentlyContinue |
        Select-Object -ExpandProperty Name)
    Assert-Condition ($links.Count -eq 1) "expected one Start-menu shortcut, found $($links.Count)"
    Assert-Condition ($links -contains 'ReCraft GPUI.lnk') 'the ReCraft GPUI Start-menu shortcut is missing'
}

function Assert-NotInstalled([string]$Target) {
    Assert-Condition (-not (Test-Path -LiteralPath $Target)) 'install directory still exists after uninstall'
    Assert-Condition (-not (Test-Path -LiteralPath $startMenuGroup)) 'Start-menu folder still exists after uninstall'
    Assert-Condition (-not (Test-Path -LiteralPath $desktopShortcut)) 'desktop shortcut still exists after uninstall'
    Assert-Condition ($null -eq (Find-ArpKey 'ReCraft GPUI')) 'Apps & Features entry still exists after uninstall'
    $progId = Get-Item -LiteralPath $progIdKey -ErrorAction SilentlyContinue
    Assert-Condition ($null -eq $progId) 'ReCraftGPUI.Project ProgId still exists after uninstall'
    $openWith = Get-Item -LiteralPath $openWithKey -ErrorAction SilentlyContinue
    Assert-Condition ($null -eq $openWith -or $openWith.GetValueNames() -notcontains 'ReCraftGPUI.Project') 'OpenWithProgids value still exists after uninstall'
    $applications = Get-Item -LiteralPath $applicationsKey -ErrorAction SilentlyContinue
    Assert-Condition ($null -eq $applications -or -not $applications.GetValue('FriendlyAppName')) 'Applications\recraft-gpui.exe still exists after uninstall'
    $appPath = Get-Item -LiteralPath $appPathKey -ErrorAction SilentlyContinue
    Assert-Condition ($null -eq $appPath -or -not $appPath.GetValue('')) 'App Paths value still exists after uninstall'
    $software = Get-ItemProperty -LiteralPath $softwareKey -ErrorAction SilentlyContinue
    Assert-Condition ($null -eq $software -or ($null -eq $software.InstallDir -and $null -eq $software.DesktopShortcut -and $null -eq $software.ContextMenu)) 'Software\ReCraft GPUI values still exist after uninstall'
    $capabilities = Get-ItemProperty -LiteralPath "$softwareKey\Capabilities" -ErrorAction SilentlyContinue
    Assert-Condition ($null -eq $capabilities.ApplicationName) 'Capabilities\ApplicationName still exists after uninstall'
    $registeredApps = Get-ItemProperty -LiteralPath 'HKLM:\Software\RegisteredApplications' -ErrorAction SilentlyContinue
    Assert-Condition ($null -eq $registeredApps.'ReCraft GPUI') 'RegisteredApplications\ReCraft GPUI still exists after uninstall'
    $contextMenu = Get-ItemProperty -LiteralPath $contextMenuKey -ErrorAction SilentlyContinue
    Assert-Condition ($null -eq $contextMenu -or -not $contextMenu.MUIVerb) 'the .rcraft context-menu verb still exists after uninstall'
}

# ---- 1. static structure ----------------------------------------------------------------------
$magic = [System.IO.File]::ReadAllBytes($Setup)[0..1]
Assert-Condition ($magic[0] -eq 0x4D -and $magic[1] -eq 0x5A) 'the installer is not a PE executable'
$info = (Get-Item -LiteralPath $Setup).VersionInfo
Assert-Condition ($info.ProductName.Trim() -eq 'ReCraft GPUI') "unexpected ProductName: $($info.ProductName)"
Assert-Condition ($info.FileDescription.Trim() -eq 'ReCraft GPUI Setup') "unexpected FileDescription: $($info.FileDescription)"
Assert-Condition ($info.CompanyName.Trim() -eq 'ReCraft contributors') "unexpected CompanyName: $($info.CompanyName)"

$sumFile = Join-Path (Split-Path -Parent $Setup) 'SHA256SUMS-gpui.txt'
Assert-Condition (Test-Path -LiteralPath $sumFile) "missing $sumFile"
$sumLine = Get-Content -LiteralPath $sumFile | Where-Object { $_ -match [regex]::Escape((Split-Path -Leaf $Setup)) }
Assert-Condition ($null -ne $sumLine) 'setup.exe hash not listed in SHA256SUMS-gpui.txt'
$expectedHash = ($sumLine -split '\s+')[0]
$actualHash = (Get-FileHash -LiteralPath $Setup -Algorithm SHA256).Hash
Assert-Condition ($expectedHash -eq $actualHash) "setup.exe hash mismatch: $expectedHash != $actualHash"

$iss = Join-Path $repo 'packaging\inno\recraft-gpui.iss'
$issText = [System.IO.File]::ReadAllText($iss, [System.Text.Encoding]::UTF8)
$languageFile = Join-Path $repo 'packaging\inno\languages\ChineseSimplified.isl'
Assert-Condition (Test-Path -LiteralPath $languageFile) "missing Chinese language file: $languageFile"
$sourceChecks = @(
    @('AppId={{6578F6A3-3853-481D-B239-DE9E8D2DF21A}', 'dedicated AppId'),
    @('Name: "english"; MessagesFile: "compiler:Default.isl"', 'English wizard language'),
    @('Name: "chinesesimplified"; MessagesFile: "languages\ChineseSimplified.isl"', 'Chinese wizard language'),
    @('ShowLanguageDialog=yes', 'Select Language dialog'),
    @('PrivilegesRequired=admin', 'per-machine install'),
    @('DefaultDirName={autopf}\ReCraft GPUI', 'default install folder'),
    @('Name: "desktopicon"', 'desktop-shortcut task'),
    @('Name: "contextmenu"', 'context-menu task'),
    @('Software\ReCraft GPUI', 'preview registry root'),
    @('ReCraftGPUI.Project', 'preview ProgId'),
    @('OpenWithProgids', 'OpenWithProgids registration'),
    @('SystemFileAssociations\.rcraft\shell\ReCraftGPUI', '.rcraft context-menu verb'),
    @('App Paths\recraft-gpui.exe', 'App Paths entry'),
    @('Software\ReCraft GPUI\Capabilities', 'Capabilities entry'),
    @('Software\RegisteredApplications', 'RegisteredApplications entry'),
    @('vcruntime140.dll', 'VC++ runtime check'),
    @('UninstallDisplayName=ReCraft GPUI', 'Apps & Features display name')
)
foreach ($check in $sourceChecks) {
    Assert-Condition ($issText.Contains($check[0])) "packaging\inno\recraft-gpui.iss is missing $($check[1])"
}
Assert-Condition (-not $issText.Contains('Name: "addtopath"')) 'the gpui preview installer must not offer the PATH task (GUI-only build)'
Write-Host "[gpui-setup] structure OK ($($sourceChecks.Count + 1) installer checks, two languages, per-machine, no PATH)"

if ($SkipInstall) {
    Write-Host '[gpui-setup] install/uninstall skipped (-SkipInstall); run from an elevated prompt for the full check'
    Write-Host '[gpui-setup] PASS (static structure)'
    Remove-Item -LiteralPath $work -Recurse -Force -ErrorAction SilentlyContinue
    return
}

Assert-Condition (Test-Path -LiteralPath $stage) "missing staged directory: $stage"
Assert-Condition ($null -eq (Find-ArpKey 'ReCraft GPUI')) 'a ReCraft GPUI install is already registered; uninstall it first'
Assert-Condition (-not (Test-Path -LiteralPath $startMenuGroup)) 'a ReCraft GPUI Start-menu folder already exists'
Assert-Condition (-not (Test-Path -LiteralPath $desktopShortcut)) 'a ReCraft GPUI desktop shortcut already exists'
$originalMachinePath = Get-MachinePathRaw
$firstTarget = Join-Path $env:TEMP ('recraft-gpui-install-' + [guid]::NewGuid().ToString('N').Substring(0, 8))
$allOffTarget = Join-Path $env:TEMP ('recraft-gpui-notasks-' + [guid]::NewGuid().ToString('N').Substring(0, 8))

try {
    # ---- 2. temp folder, both tasks, Chinese -------------------------------------------------
    Write-Host "[install] $Setup -> $firstTarget ($Language, desktop + .rcraft context menu on)"
    $uninstalled = $false
    Install-Setup $firstTarget $Language 'desktopicon,contextmenu' (Join-Path $work 'install-first.log')
    Assert-Payload $firstTarget
    Assert-Shortcuts
    Assert-Condition (Test-Path -LiteralPath $desktopShortcut) 'desktop shortcut missing although the desktopicon task was selected'
    Assert-Condition (-not (Test-Path -LiteralPath (Join-Path $firstTarget 'recraft-cli.exe'))) 'the gpui preview must not install a CLI'

    $arp = Find-ArpKey 'ReCraft GPUI'
    Assert-Condition ($null -ne $arp) 'Apps & Features entry missing'
    Assert-Condition ($arp.PSPath -like 'Microsoft.PowerShell.Core\Registry::HKEY_LOCAL_MACHINE*') "unexpected install scope: $($arp.PSPath)"
    $arpProps = Get-ItemProperty -LiteralPath $arp.PSPath
    Assert-Condition ($arpProps.DisplayName -eq 'ReCraft GPUI') "unexpected DisplayName: $($arpProps.DisplayName)"
    Assert-Condition ($arpProps.DisplayVersion -eq $version) "unexpected DisplayVersion: $($arpProps.DisplayVersion)"
    Assert-Condition ($arpProps.Publisher -eq 'ReCraft contributors') "unexpected Publisher: $($arpProps.Publisher)"
    Assert-Condition ($arpProps.InstallLocation.TrimEnd('\') -eq $firstTarget.TrimEnd('\')) "unexpected InstallLocation: $($arpProps.InstallLocation)"

    $appPath = Get-Item -LiteralPath $appPathKey -ErrorAction SilentlyContinue
    Assert-Condition ($null -ne $appPath -and $appPath.GetValue('') -eq (Join-Path $firstTarget 'recraft-gpui.exe')) 'App Paths entry missing or pointing elsewhere'
    $applications = Get-Item -LiteralPath $applicationsKey -ErrorAction SilentlyContinue
    Assert-Condition ($null -ne $applications -and $applications.GetValue('FriendlyAppName') -eq 'ReCraft GPUI') 'Applications\recraft-gpui.exe is missing its FriendlyAppName'
    $progId = Get-Item -LiteralPath $progIdKey -ErrorAction SilentlyContinue
    $expectedProgId = if ($Language -eq 'english') { 'ReCraft GPUI project' } else { 'ReCraft GPUI 工程' }
    $progIdDescription = if ($progId) { $progId.GetValue('') } else { $null }
    Assert-Condition ($null -ne $progId -and $progIdDescription -eq $expectedProgId) "unexpected ProgId description: $progIdDescription"
    $progIdCommand = Get-Item -LiteralPath "$progIdKey\shell\open\command" -ErrorAction SilentlyContinue
    Assert-Condition ($null -ne $progIdCommand -and $progIdCommand.GetValue('') -eq ('"{0}" "%1"' -f (Join-Path $firstTarget 'recraft-gpui.exe'))) 'the ProgId open command is wrong'
    $openWith = Get-Item -LiteralPath $openWithKey -ErrorAction SilentlyContinue
    Assert-Condition ($null -ne $openWith -and $openWith.GetValueNames() -contains 'ReCraftGPUI.Project') 'OpenWithProgids entry missing'
    $rcraft = Get-Item -LiteralPath 'HKLM:\Software\Classes\.rcraft' -ErrorAction SilentlyContinue
    Assert-Condition ($null -eq $rcraft -or $rcraft.GetValue('') -ne 'ReCraftGPUI.Project') 'the preview must not claim the .rcraft default handler'
    $capabilities = Get-ItemProperty -LiteralPath "$softwareKey\Capabilities" -ErrorAction SilentlyContinue
    Assert-Condition ($capabilities.ApplicationName -eq 'ReCraft GPUI') 'Capabilities\ApplicationName missing'
    $fileAssociations = Get-ItemProperty -LiteralPath "$softwareKey\Capabilities\FileAssociations" -ErrorAction SilentlyContinue
    Assert-Condition ($fileAssociations.'.rcraft' -eq 'ReCraftGPUI.Project') 'Capabilities\FileAssociations\.rcraft missing'
    $registeredApps = Get-ItemProperty -LiteralPath 'HKLM:\Software\RegisteredApplications' -ErrorAction SilentlyContinue
    Assert-Condition ($registeredApps.'ReCraft GPUI' -eq 'Software\ReCraft GPUI\Capabilities') 'RegisteredApplications\ReCraft GPUI missing'
    $contextMenu = Get-ItemProperty -LiteralPath $contextMenuKey -ErrorAction SilentlyContinue
    Assert-Condition ($null -ne $contextMenu -and $contextMenu.MUIVerb) 'the .rcraft context-menu verb is missing'
    $contextMenuCommand = Get-Item -LiteralPath "$contextMenuKey\command" -ErrorAction SilentlyContinue
    Assert-Condition ($null -ne $contextMenuCommand -and $contextMenuCommand.GetValue('') -eq ('"{0}" "%1"' -f (Join-Path $firstTarget 'recraft-gpui.exe'))) 'unexpected context-menu command'
    $software = Get-ItemProperty -LiteralPath $softwareKey -ErrorAction SilentlyContinue
    Assert-Condition ($software.InstallDir -eq $firstTarget) "Software\ReCraft GPUI\InstallDir is $($software.InstallDir)"
    Assert-Condition ($software.DesktopShortcut -eq 1 -and $software.ContextMenu -eq 1) 'optional-task markers missing'
    $machinePath = Get-MachinePathRaw
    Assert-Condition ([Environment]::ExpandEnvironmentVariables($machinePath.Value) -eq [Environment]::ExpandEnvironmentVariables($originalMachinePath.Value)) 'the gpui installer changed the machine PATH'
    Write-Host '[install] files, shortcut, desktop, ProgId/OpenWithProgids, App Paths, Capabilities, context menu and markers OK'

    Uninstall-Setup $firstTarget
    $uninstalled = $true
    Assert-NotInstalled $firstTarget
    Write-Host "[uninstall] $Language install removed completely (PATH untouched)"

    # ---- 3. temp folder, no tasks, English ----------------------------------------------------
    Write-Host "[install] $Setup -> $allOffTarget ($otherLanguage, every task off)"
    $uninstalled = $false
    Install-Setup $allOffTarget $otherLanguage '' (Join-Path $work 'install-notasks.log')
    Assert-Payload $allOffTarget
    Assert-Shortcuts
    Assert-Condition (-not (Test-Path -LiteralPath $desktopShortcut)) 'desktopicon off still created a desktop shortcut'
    Assert-Condition (-not (Test-Path -LiteralPath $contextMenuKey)) 'contextmenu off still added the .rcraft verb'
    $progId = Get-Item -LiteralPath $progIdKey -ErrorAction SilentlyContinue
    $expectedProgId = if ($otherLanguage -eq 'english') { 'ReCraft GPUI project' } else { 'ReCraft GPUI 工程' }
    $progIdDescription = if ($progId) { $progId.GetValue('') } else { $null }
    Assert-Condition ($null -ne $progId -and $progIdDescription -eq $expectedProgId) "unexpected ProgId description with $otherLanguage`: $progIdDescription"
    $software = Get-ItemProperty -LiteralPath $softwareKey -ErrorAction SilentlyContinue
    Assert-Condition ($null -eq $software -or ($null -eq $software.DesktopShortcut -and $null -eq $software.ContextMenu)) 'optional-task markers were written although every task was off'
    Write-Host "[install] every optional task off: only the Start-menu shortcut was created ($otherLanguage)"
    Uninstall-Setup $allOffTarget
    $uninstalled = $true
    Assert-NotInstalled $allOffTarget
    Write-Host '[uninstall] no-tasks install removed completely'

    # ---- 4. default folder, all tasks ---------------------------------------------------------
    if (Test-Path -LiteralPath $defaultTarget) {
        Write-Host "[install] skipping the default-folder check: $defaultTarget already exists"
    } else {
        Write-Host "[install] default folder -> $defaultTarget (all tasks on, $Language)"
        $uninstalled = $false
        Install-Setup '' $Language $null (Join-Path $work 'install-default.log')
        Assert-Payload $defaultTarget
        Assert-Shortcuts
        Assert-Condition (Test-Path -LiteralPath $desktopShortcut) 'the default install did not create the desktop shortcut'
        Assert-Condition (Test-Path -LiteralPath $contextMenuKey) 'the default install did not create the .rcraft verb'
        $software = Get-ItemProperty -LiteralPath $softwareKey -ErrorAction SilentlyContinue
        Assert-Condition ($software.InstallDir.TrimEnd('\') -eq $defaultTarget.TrimEnd('\')) "unexpected default InstallDir: $($software.InstallDir)"
        $machinePath = Get-MachinePathRaw
        Assert-Condition ([Environment]::ExpandEnvironmentVariables($machinePath.Value) -eq [Environment]::ExpandEnvironmentVariables($originalMachinePath.Value)) 'the gpui installer changed the machine PATH'
        Write-Host "[install] default folder OK ($defaultTarget)"
        Uninstall-Setup $defaultTarget
        $uninstalled = $true
        Assert-NotInstalled $defaultTarget
        Write-Host '[uninstall] default folder removed'
    }

    Write-Host '[gpui-setup] PASS'
} finally {
    if (-not $uninstalled) {
        foreach ($target in @($firstTarget, $allOffTarget, $defaultTarget)) {
            $uninstaller = Join-Path $target 'unins000.exe'
            if (Test-Path -LiteralPath $uninstaller) {
                Start-Process -FilePath $uninstaller -Wait -ArgumentList @(
                    '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART') -ErrorAction SilentlyContinue
            }
        }
    }
    Remove-Item -LiteralPath $work -Recurse -Force -ErrorAction SilentlyContinue
}
