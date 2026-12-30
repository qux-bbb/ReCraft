; SPDX-License-Identifier: AGPL-3.0-only
; Copyright (c) 2026 ReCraft contributors
;
; Inno Setup 6.3+ script for the ReCraft installer, built by scripts/package.ps1
; (DESIGN section 13). It replaces the WiX MSI that shipped up to 0.3.0:
;
;   dist/recraft-v<version>-windows-x64-setup.exe
;
; One setup.exe carries both wizard languages (English and Simplified Chinese):
; Setup detects the user's UI language, preselects it, and always offers the
; Select Language dialog (ShowLanguageDialog=yes). A silent install can pin one
; with /LANG=english or /LANG=chinesesimplified.
;
; The install is per-machine (PrivilegesRequired=admin), landing in
; %ProgramFiles%\ReCraft with one UAC prompt. The wizard always asks for the
; destination directory (DisableDirPage=no is the default) and offers three
; optional tasks, all checked by default for fresh installs and upgrades alike
; (UsePreviousTasks=no, and no checkedonce flag):
;
;   addtopath    append the install directory to the system PATH
;   desktopicon  create a desktop shortcut
;   contextmenu  add "Open with ReCraft" to Explorer's classic file menu
;
; The portable zip remains the no-install, no-elevation path. Start-menu
; shortcuts, the .rcraft project association, App Paths and the
; Capabilities/RegisteredApplications entry match the MSI's behaviour, and the
; VC++ 2015-2022 runtime is still checked before anything is installed.
;
; Build without package.ps1 (any Inno Setup 6.3+ installation, run from the repo
; root; relative paths below are relative to this script's directory):
;
;   ISCC.exe -DAppVersion=0.3.0 -DAppVersionNumeric=0.3.0.0 ^
;     -DBinDir=..\..\dist\ReCraft-0.3.0 -DOutputDir=..\..\dist ^
;     -DOutputBaseFilename=recraft-v0.3.0-windows-x64-setup ^
;     packaging\inno\recraft.iss
;
; Wizard art is optional: pass -DWizardImage=... -DWizardSmallImage=... to use
; the branded images package.ps1 generates from assets/recraft.png; without
; them Inno Setup's stock wizard images are used.

#ifndef AppVersion
  #define AppVersion "0.0.0"
#endif

; Numeric version for the setup.exe's version resource: major.minor.build.revision.
#ifndef AppVersionNumeric
  #define AppVersionNumeric "0.0.0.0"
#endif

#ifndef BinDir
  #define BinDir "..\..\dist\ReCraft-" + AppVersion
#endif

#ifndef IconPath
  #define IconPath "..\..\assets\recraft.ico"
#endif

#ifndef OutputDir
  #define OutputDir "..\..\dist"
#endif

#ifndef OutputBaseFilename
  #define OutputBaseFilename "recraft-setup"
#endif

[Setup]
; A stable AppId identifies the product across upgrades and versions. It is
; deliberately unrelated to the old MSI's UpgradeCode: Inno Setup and Windows
; Installer keep separate uninstall registrations.
AppId={{192DAAA4-54D1-4382-BB4E-463E01825D3B}
AppName=ReCraft
AppVersion={#AppVersion}
AppVerName=ReCraft {#AppVersion}
AppPublisher=ReCraft contributors
AppPublisherURL=https://github.com/qux-bbb/ReCraft
AppSupportURL=https://github.com/qux-bbb/ReCraft/tree/main/docs
AppUpdatesURL=https://github.com/qux-bbb/ReCraft/releases
AppCopyright=Copyright (C) 2026 ReCraft contributors
VersionInfoCompany=ReCraft contributors
VersionInfoDescription=ReCraft Setup
VersionInfoProductName=ReCraft
VersionInfoVersion={#AppVersionNumeric}
VersionInfoProductVersion={#AppVersionNumeric}
VersionInfoTextVersion={#AppVersion}
VersionInfoProductTextVersion={#AppVersion}
DefaultDirName={autopf}\ReCraft
DefaultGroupName=ReCraft
DisableProgramGroupPage=yes
; The Welcome page replaces Inno Setup's "This will install..." prompt.
DisableStartupPrompt=yes
; Show the branded Welcome page; the destination page follows it, as in the
; old MSI wizard.
DisableWelcomePage=no
; Per-machine, exactly like the MSI: files under %ProgramFiles%\ReCraft, one
; UAC prompt, HKLM registrations. The portable zip covers the no-elevation
; case.
PrivilegesRequired=admin
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir={#OutputDir}
OutputBaseFilename={#OutputBaseFilename}
SetupIconFile={#IconPath}
UninstallDisplayName=ReCraft
UninstallDisplayIcon={app}\recraft.exe
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
; Tell Explorer that PATH changed, and announce the new .rcraft association.
ChangesEnvironment=yes
ChangesAssociations=yes
; Always offer the language choice; the detected UI language is preselected.
ShowLanguageDialog=yes
; Keep the install directory on an upgrade, but always start the optional tasks
; from this script's defaults (all checked): do not reuse the previous choices,
; otherwise a user who once declined a task would never get it offered by
; default again.
UsePreviousAppDir=yes
UsePreviousTasks=no
; The app is unsigned by decision (docs/SIGNING.md): SmartScreen will warn.
#ifdef WizardImage
WizardImageFile={#WizardImage}
#endif
#ifdef WizardSmallImage
WizardSmallImageFile={#WizardSmallImage}
#endif

[Languages]
; The stock English messages come from Inno Setup itself. ChineseSimplified.isl
; is the community translation bundled in packaging\inno\languages (see
; NOTICE.md) because Inno Setup does not ship Chinese.
Name: "english"; MessagesFile: "compiler:Default.isl"
Name: "chinesesimplified"; MessagesFile: "languages\ChineseSimplified.isl"

[CustomMessages]
; English is the fallback; the chinesesimplified.* entries override it for the
; Chinese wizard. Keep both lists in sync.
AdditionalTasks=Additional &tasks:
AddToPath=Add recraft-cli to the system &PATH
DesktopShortcut=Create a &desktop shortcut
ShellContextMenu=Add "Open with ReCraft" to the file context menu
CliShortcutName=ReCraft CLI
CliShortcutDescription=Open a command prompt in the install folder to run recraft-cli
GuiShortcutDescription=ReCraft reverse engineering workbench
ProgIdDescription=ReCraft project
CapabilitiesDescription=ReCraft binary reverse engineering workbench
ShellContextMenuVerb=Open with ReCraft
VCRuntimeMissing=ReCraft needs the Microsoft Visual C++ 2015-2022 Redistributable (x64). Install it from https://aka.ms/vs/17/release/vc_redist.x64.exe and run this setup again.

chinesesimplified.AdditionalTasks=附加任务(&T)：
chinesesimplified.AddToPath=将 recraft-cli 加入系统 PATH(&P)
chinesesimplified.DesktopShortcut=创建桌面快捷方式(&D)
chinesesimplified.ShellContextMenu=在文件右键菜单中添加“用 ReCraft 打开”(&C)
chinesesimplified.CliShortcutName=ReCraft 命令行
chinesesimplified.CliShortcutDescription=在安装目录打开命令提示符，直接运行 recraft-cli
chinesesimplified.GuiShortcutDescription=ReCraft 逆向工程工作台
chinesesimplified.ProgIdDescription=ReCraft 工程
chinesesimplified.CapabilitiesDescription=ReCraft 二进制逆向工程工作台
chinesesimplified.ShellContextMenuVerb=用 ReCraft 打开
chinesesimplified.VCRuntimeMissing=ReCraft 需要 Microsoft Visual C++ 2015-2022 可再发行组件（x64）。请先从 https://aka.ms/vs/17/release/vc_redist.x64.exe 安装，然后重新运行安装程序。

[Tasks]
; All three are optional and checked by default. UsePreviousTasks=no keeps these
; defaults on upgrades too: the previous installation's selections are ignored
; and the user may still clear any task on this wizard page.
Name: "addtopath"; Description: "{cm:AddToPath}"; GroupDescription: "{cm:AdditionalTasks}"
Name: "desktopicon"; Description: "{cm:DesktopShortcut}"; GroupDescription: "{cm:AdditionalTasks}"
Name: "contextmenu"; Description: "{cm:ShellContextMenu}"; GroupDescription: "{cm:AdditionalTasks}"

[Files]
Source: "{#BinDir}\recraft.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#BinDir}\recraft-cli.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#BinDir}\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#BinDir}\NOTICE.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#BinDir}\README.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#BinDir}\CHANGELOG.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#BinDir}\VERSION.txt"; DestDir: "{app}"; Flags: ignoreversion
; The same docs/ tree the portable zip carries, so both downloads document the
; same version.
Source: "{#BinDir}\docs\*"; DestDir: "{app}\docs"; Flags: ignoreversion recursesubdirs createallsubdirs

[Icons]
; Shortcuts always go into a Start-menu folder named ReCraft. The CLI entry
; opens a prompt already sitting in the install folder, so recraft-cli works
; there even without the PATH task.
Name: "{group}\ReCraft"; Filename: "{app}\recraft.exe"; WorkingDir: "{app}"; IconFilename: "{app}\recraft.exe"; Comment: "{cm:GuiShortcutDescription}"
Name: "{group}\{cm:CliShortcutName}"; Filename: "{cmd}"; Parameters: "/k cd /d ""{app}"""; WorkingDir: "{app}"; IconFilename: "{app}\recraft.exe"; Comment: "{cm:CliShortcutDescription}"
Name: "{autodesktop}\ReCraft"; Filename: "{app}\recraft.exe"; WorkingDir: "{app}"; IconFilename: "{app}\recraft.exe"; Comment: "{cm:GuiShortcutDescription}"; Tasks: desktopicon

[Run]
; The Finish page offers to start the GUI; skipped for silent installs.
Filename: "{app}\recraft.exe"; Description: "{cm:LaunchProgram,ReCraft}"; Flags: nowait postinstall skipifsilent

[Registry]
; .rcraft projects: the GUI opens the path given as its first argument. Only
; the ability is registered; the user still picks the default handler.
Root: HKA; Subkey: "Software\Classes\.rcraft"; ValueType: string; ValueName: ""; ValueData: "ReCraft.Project"; Flags: uninsdeletevalue
Root: HKA; Subkey: "Software\Classes\ReCraft.Project"; ValueType: string; ValueName: ""; ValueData: "{cm:ProgIdDescription}"; Flags: uninsdeletekey
Root: HKA; Subkey: "Software\Classes\ReCraft.Project\DefaultIcon"; ValueType: string; ValueName: ""; ValueData: "{app}\recraft.exe,0"
Root: HKA; Subkey: "Software\Classes\ReCraft.Project\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\recraft.exe"" ""%1"""

; "Open with" app list. PEs are offered, never claimed: ReCraft must not become
; the default handler for .exe/.dll.
Root: HKA; Subkey: "Software\Classes\Applications\recraft.exe"; ValueType: string; ValueName: "FriendlyAppName"; ValueData: "ReCraft"; Flags: uninsdeletekey
Root: HKA; Subkey: "Software\Classes\Applications\recraft.exe\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\recraft.exe"" ""%1"""
Root: HKA; Subkey: "Software\Classes\Applications\recraft.exe\SupportedTypes"; ValueType: string; ValueName: ".rcraft"; ValueData: ""
Root: HKA; Subkey: "Software\Classes\Applications\recraft.exe\SupportedTypes"; ValueType: string; ValueName: ".exe"; ValueData: ""
Root: HKA; Subkey: "Software\Classes\Applications\recraft.exe\SupportedTypes"; ValueType: string; ValueName: ".dll"; ValueData: ""

; Win+R / Start-menu search.
Root: HKA; Subkey: "Software\Microsoft\Windows\CurrentVersion\App Paths\recraft.exe"; ValueType: string; ValueName: ""; ValueData: "{app}\recraft.exe"; Flags: uninsdeletekey
Root: HKA; Subkey: "Software\Microsoft\Windows\CurrentVersion\App Paths\recraft-cli.exe"; ValueType: string; ValueName: ""; ValueData: "{app}\recraft-cli.exe"; Flags: uninsdeletekey

; Install location plus the markers the uninstaller uses to tell whether the
; optional PATH entry/desktop shortcut/context-menu verb were installed.
Root: HKA; Subkey: "Software\ReCraft"; ValueType: string; ValueName: "InstallDir"; ValueData: "{app}"; Flags: uninsdeletekey
Root: HKA; Subkey: "Software\ReCraft"; ValueType: dword; ValueName: "PathEntry"; ValueData: "1"; Tasks: addtopath; Flags: uninsdeletevalue
Root: HKA; Subkey: "Software\ReCraft"; ValueType: dword; ValueName: "DesktopShortcut"; ValueData: "1"; Tasks: desktopicon; Flags: uninsdeletevalue
Root: HKA; Subkey: "Software\ReCraft"; ValueType: dword; ValueName: "ContextMenu"; ValueData: "1"; Tasks: contextmenu; Flags: uninsdeletevalue

; Settings > Default apps. This registers the capability, not the default.
Root: HKA; Subkey: "Software\ReCraft\Capabilities"; ValueType: string; ValueName: "ApplicationName"; ValueData: "ReCraft"; Flags: uninsdeletekey
Root: HKA; Subkey: "Software\ReCraft\Capabilities"; ValueType: string; ValueName: "ApplicationDescription"; ValueData: "{cm:CapabilitiesDescription}"
Root: HKA; Subkey: "Software\ReCraft\Capabilities"; ValueType: string; ValueName: "ApplicationIcon"; ValueData: """{app}\recraft.exe"",0"
Root: HKA; Subkey: "Software\ReCraft\Capabilities\FileAssociations"; ValueType: string; ValueName: ".rcraft"; ValueData: "ReCraft.Project"
Root: HKA; Subkey: "Software\RegisteredApplications"; ValueType: string; ValueName: "ReCraft"; ValueData: "Software\ReCraft\Capabilities"; Flags: uninsdeletevalue

; Explorer's classic right-click verb ("Open with ReCraft" on every file).
; Windows 11 keeps classic verbs under "Show more options"; the modern menu
; would need a packaged IExplorerCommand, which is out of scope for an unsigned
; installer.
Root: HKA; Subkey: "Software\Classes\*\shell\ReCraft"; ValueType: string; ValueName: "MUIVerb"; ValueData: "{cm:ShellContextMenuVerb}"; Flags: uninsdeletekey; Tasks: contextmenu
Root: HKA; Subkey: "Software\Classes\*\shell\ReCraft"; ValueType: string; ValueName: "Icon"; ValueData: """{app}\recraft.exe"",0"; Tasks: contextmenu
Root: HKA; Subkey: "Software\Classes\*\shell\ReCraft"; ValueType: string; ValueName: "MultiSelectModel"; ValueData: "Single"; Tasks: contextmenu
Root: HKA; Subkey: "Software\Classes\*\shell\ReCraft\command"; ValueType: string; ValueName: ""; ValueData: """{app}\recraft.exe"" ""%1"""; Tasks: contextmenu

[Code]
const
  EnvironmentKey = 'SYSTEM\CurrentControlSet\Control\Session Manager\Environment';

function InitializeSetup: Boolean;
begin
  { The GUI links the dynamic MSVC runtime (VCRUNTIME140.dll), which is not
    part of Windows. Refuse early with a message that says what to do instead
    of installing an app that cannot start. Setup runs as a 32-bit process, so
    the sysnative constant reaches the 64-bit System32 where the x64 DLL lives;
    on 32-bit Windows it resolves like sys. }
  Result := FileExists(ExpandConstant('{sysnative}\vcruntime140.dll'));
  if not Result then
    MsgBox(ExpandConstant('{cm:VCRuntimeMissing}'), mbError, MB_OK);
end;

function NeedsAddPath(const AppDir: String): Boolean;
var
  Paths: String;
begin
  if not RegQueryStringValue(HKLM, EnvironmentKey, 'Path', Paths) or
     (Paths = '') then
  begin
    Result := True;
    Exit;
  end;
  Result := Pos(';' + LowerCase(AppDir) + ';',
    ';' + LowerCase(Paths) + ';') = 0;
end;

procedure AddToPath;
var
  AppDir, Paths: String;
begin
  AppDir := ExpandConstant('{app}');
  if not NeedsAddPath(AppDir) then
    Exit;
  if not RegQueryStringValue(HKLM, EnvironmentKey, 'Path', Paths) or
     (Paths = '') then
    Paths := AppDir
  else
    Paths := Paths + ';' + AppDir;
  RegWriteExpandStringValue(HKLM, EnvironmentKey, 'Path', Paths);
end;

procedure RemoveFromPath;
var
  AppDir, Paths, Needle: String;
  Position: Integer;
begin
  AppDir := ExpandConstant('{app}');
  if not RegQueryStringValue(HKLM, EnvironmentKey, 'Path', Paths) then
    Exit;
  Needle := ';' + LowerCase(AppDir) + ';';
  Position := Pos(Needle, ';' + LowerCase(Paths) + ';');
  if Position = 0 then
    Exit;
  { Position indexes the temporary leading semicolon; the real separator (or
    the first character of the entry when it is at the front) is at
    Position - 1 in Paths. Remove the entry together with its following ';'. }
  if Position = 1 then
    Delete(Paths, 1, Length(AppDir) + 1)
  else
    Delete(Paths, Position - 1, Length(AppDir) + 1);
  RegWriteExpandStringValue(HKLM, EnvironmentKey, 'Path', Paths);
end;

function PathEntryInstalled: Boolean;
var
  Value: Cardinal;
begin
  Result := RegQueryDWordValue(HKLM, 'Software\ReCraft', 'PathEntry',
    Value) and (Value = 1);
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  { Add PATH after the files are in place. The PathEntry marker written by the
    Registry section tells the uninstaller whether this install owns the
    entry; an upgrade keeps the existing entry because NeedsAddPath sees it. }
  if (CurStep = ssPostInstall) and WizardIsTaskSelected('addtopath') then
    AddToPath;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  { usUninstall runs before the uninstaller removes the registry values, so
    the PathEntry marker is still readable here. }
  if (CurUninstallStep = usUninstall) and PathEntryInstalled then
    RemoveFromPath;
end;
