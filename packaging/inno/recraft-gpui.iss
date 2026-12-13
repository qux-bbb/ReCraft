; SPDX-License-Identifier: AGPL-3.0-only
; Copyright (c) 2026 ReCraft contributors
;
; Inno Setup 6.3+ script for the gpui-kit preview installer (ADR-016), built by
; scripts/package-gpui.ps1. The product installer (packaging/inno/recraft.iss) and
; this one are deliberately separate:
;
;   dist/recraft-gpui-v<version>-windows-x64-setup.exe
;
; A different AppId, install folder (%ProgramFiles%\ReCraft GPUI), Start-menu folder
; and registry root (HKLM\Software\ReCraft GPUI) let both installations coexist. This
; installer never claims the .rcraft default association; it only adds an "Open with
; ReCraft GPUI" ProgId + OpenWithProgids entry and an optional .rcraft context-menu
; verb, so the egui product stays the default handler.
;
; The gpui preview is GUI-only (no recraft-cli), so there is no PATH option. One
; setup.exe carries English and Simplified Chinese, chooses the language on startup
; (ShowLanguageDialog=yes), asks for the destination directory, and offers an
; optional desktop shortcut and an optional ".rcraft" context-menu verb.
;
; Build without package-gpui.ps1 (from the repo root; relative paths are based on
; this script's directory):
;
;   ISCC.exe /DAppVersion=0.3.0 /DAppVersionNumeric=0.3.0.0 ^
;     /DBinDir=..\..\dist\recraft-gpui-0.3.0 /DOutputDir=..\..\dist ^
;     /DOutputBaseFilename=recraft-gpui-v0.3.0-windows-x64-setup ^
;     packaging\inno\recraft-gpui.iss

#ifndef AppVersion
  #define AppVersion "0.0.0"
#endif

#ifndef AppVersionNumeric
  #define AppVersionNumeric "0.0.0.0"
#endif

#ifndef BinDir
  #define BinDir "..\..\dist\recraft-gpui-" + AppVersion
#endif

#ifndef IconPath
  #define IconPath "..\..\assets\recraft.ico"
#endif

#ifndef OutputDir
  #define OutputDir "..\..\dist"
#endif

#ifndef OutputBaseFilename
  #define OutputBaseFilename "recraft-gpui-setup"
#endif

[Setup]
; Separate from the product installer's AppId, so installing both is supported and
; uninstalling one never removes the other.
AppId={{6578F6A3-3853-481D-B239-DE9E8D2DF21A}
AppName=ReCraft GPUI
AppVersion={#AppVersion}
AppVerName=ReCraft GPUI {#AppVersion}
AppPublisher=ReCraft contributors
AppPublisherURL=https://github.com/qux-bbb/ReCraft
AppSupportURL=https://github.com/qux-bbb/ReCraft/tree/main/docs
AppUpdatesURL=https://github.com/qux-bbb/ReCraft/releases
AppCopyright=Copyright (C) 2026 ReCraft contributors
VersionInfoCompany=ReCraft contributors
VersionInfoDescription=ReCraft GPUI Setup
VersionInfoProductName=ReCraft GPUI
VersionInfoVersion={#AppVersionNumeric}
VersionInfoProductVersion={#AppVersionNumeric}
VersionInfoTextVersion={#AppVersion}
VersionInfoProductTextVersion={#AppVersion}
DefaultDirName={autopf}\ReCraft GPUI
DefaultGroupName=ReCraft GPUI
DisableProgramGroupPage=yes
DisableStartupPrompt=yes
DisableWelcomePage=no
; Per-machine like the product installer: one UAC prompt, HKLM registrations.
PrivilegesRequired=admin
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir={#OutputDir}
OutputBaseFilename={#OutputBaseFilename}
SetupIconFile={#IconPath}
UninstallDisplayName=ReCraft GPUI
UninstallDisplayIcon={app}\recraft-gpui.exe
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
; The preview registers an "Open with" ProgId and a context-menu verb for .rcraft.
ChangesAssociations=yes
ShowLanguageDialog=yes
UsePreviousAppDir=yes
UsePreviousTasks=yes
#ifdef WizardImage
WizardImageFile={#WizardImage}
#endif
#ifdef WizardSmallImage
WizardSmallImageFile={#WizardSmallImage}
#endif

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"
Name: "chinesesimplified"; MessagesFile: "languages\ChineseSimplified.isl"

[CustomMessages]
AdditionalTasks=Additional &tasks:
DesktopShortcut=Create a &desktop shortcut
ShellContextMenu=Add "Open with ReCraft GPUI" to the .rcraft context menu
GuiShortcutDescription=ReCraft GPUI preview
ProgIdDescription=ReCraft GPUI project
CapabilitiesDescription=ReCraft GPUI preview (gpui-kit)
ShellContextMenuVerb=Open with ReCraft GPUI
VCRuntimeMissing=ReCraft GPUI needs the Microsoft Visual C++ 2015-2022 Redistributable (x64). Install it from https://aka.ms/vs/17/release/vc_redist.x64.exe and run this setup again.

chinesesimplified.AdditionalTasks=附加任务(&T)：
chinesesimplified.DesktopShortcut=创建桌面快捷方式(&D)
chinesesimplified.ShellContextMenu=在 .rcraft 文件右键菜单中添加“用 ReCraft GPUI 打开”(&C)
chinesesimplified.GuiShortcutDescription=ReCraft GPUI 预览版
chinesesimplified.ProgIdDescription=ReCraft GPUI 工程
chinesesimplified.CapabilitiesDescription=ReCraft GPUI 预览版（gpui-kit）
chinesesimplified.ShellContextMenuVerb=用 ReCraft GPUI 打开
chinesesimplified.VCRuntimeMissing=ReCraft GPUI 需要 Microsoft Visual C++ 2015-2022 可再发行组件（x64）。请先从 https://aka.ms/vs/17/release/vc_redist.x64.exe 安装，然后重新运行安装程序。

[Tasks]
; The preview has no CLI, so there is no PATH task (unlike the product installer).
; Both tasks are optional and checked by default; checkedonce keeps a previous
; choice on upgrade.
Name: "desktopicon"; Description: "{cm:DesktopShortcut}"; GroupDescription: "{cm:AdditionalTasks}"; Flags: checkedonce
Name: "contextmenu"; Description: "{cm:ShellContextMenu}"; GroupDescription: "{cm:AdditionalTasks}"; Flags: checkedonce

[Files]
Source: "{#BinDir}\recraft-gpui.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#BinDir}\README.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#BinDir}\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#BinDir}\ADR-016-gpui-kit-migration.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#BinDir}\VERSION.txt"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{group}\ReCraft GPUI"; Filename: "{app}\recraft-gpui.exe"; WorkingDir: "{app}"; IconFilename: "{app}\recraft-gpui.exe"; Comment: "{cm:GuiShortcutDescription}"
Name: "{autodesktop}\ReCraft GPUI"; Filename: "{app}\recraft-gpui.exe"; WorkingDir: "{app}"; IconFilename: "{app}\recraft-gpui.exe"; Comment: "{cm:GuiShortcutDescription}"; Tasks: desktopicon

[Run]
Filename: "{app}\recraft-gpui.exe"; Description: "{cm:LaunchProgram,ReCraft GPUI}"; Flags: nowait postinstall skipifsilent

[Registry]
; "Open with" list for recraft-gpui.exe. The product installer owns .rcraft's default
; ProgId; this preview only offers itself through OpenWithProgids.
Root: HKA; Subkey: "Software\Classes\Applications\recraft-gpui.exe"; ValueType: string; ValueName: "FriendlyAppName"; ValueData: "ReCraft GPUI"; Flags: uninsdeletekey
Root: HKA; Subkey: "Software\Classes\Applications\recraft-gpui.exe\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\recraft-gpui.exe"" ""%1"""
Root: HKA; Subkey: "Software\Classes\Applications\recraft-gpui.exe\SupportedTypes"; ValueType: string; ValueName: ".rcraft"; ValueData: ""

; ProgId for .rcraft → ReCraft GPUI. Registered under OpenWithProgids only; the
; default .rcraft value is left to the product installer / the user.
Root: HKA; Subkey: "Software\Classes\ReCraftGPUI.Project"; ValueType: string; ValueName: ""; ValueData: "{cm:ProgIdDescription}"; Flags: uninsdeletekey
Root: HKA; Subkey: "Software\Classes\ReCraftGPUI.Project\DefaultIcon"; ValueType: string; ValueName: ""; ValueData: "{app}\recraft-gpui.exe,0"
Root: HKA; Subkey: "Software\Classes\ReCraftGPUI.Project\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\recraft-gpui.exe"" ""%1"""
Root: HKA; Subkey: "Software\Classes\.rcraft\OpenWithProgids"; ValueType: string; ValueName: "ReCraftGPUI.Project"; ValueData: ""; Flags: uninsdeletevalue

; Win+R / Start-menu search.
Root: HKA; Subkey: "Software\Microsoft\Windows\CurrentVersion\App Paths\recraft-gpui.exe"; ValueType: string; ValueName: ""; ValueData: "{app}\recraft-gpui.exe"; Flags: uninsdeletekey

; Install location and the optional-task markers (used by the uninstaller/tests).
Root: HKA; Subkey: "Software\ReCraft GPUI"; ValueType: string; ValueName: "InstallDir"; ValueData: "{app}"; Flags: uninsdeletekey
Root: HKA; Subkey: "Software\ReCraft GPUI"; ValueType: dword; ValueName: "DesktopShortcut"; ValueData: "1"; Tasks: desktopicon; Flags: uninsdeletevalue
Root: HKA; Subkey: "Software\ReCraft GPUI"; ValueType: dword; ValueName: "ContextMenu"; ValueData: "1"; Tasks: contextmenu; Flags: uninsdeletevalue

; Settings > Default apps entry; the user still chooses the default .rcraft handler.
Root: HKA; Subkey: "Software\ReCraft GPUI\Capabilities"; ValueType: string; ValueName: "ApplicationName"; ValueData: "ReCraft GPUI"; Flags: uninsdeletekey
Root: HKA; Subkey: "Software\ReCraft GPUI\Capabilities"; ValueType: string; ValueName: "ApplicationDescription"; ValueData: "{cm:CapabilitiesDescription}"
Root: HKA; Subkey: "Software\ReCraft GPUI\Capabilities"; ValueType: string; ValueName: "ApplicationIcon"; ValueData: """{app}\recraft-gpui.exe"",0"
Root: HKA; Subkey: "Software\ReCraft GPUI\Capabilities\FileAssociations"; ValueType: string; ValueName: ".rcraft"; ValueData: "ReCraftGPUI.Project"
Root: HKA; Subkey: "Software\RegisteredApplications"; ValueType: string; ValueName: "ReCraft GPUI"; ValueData: "Software\ReCraft GPUI\Capabilities"; Flags: uninsdeletevalue

; Optional Explorer verb on .rcraft files only (the product installer's verb covers
; every file type; this one is preview-specific and clearly named).
Root: HKA; Subkey: "Software\Classes\SystemFileAssociations\.rcraft\shell\ReCraftGPUI"; ValueType: string; ValueName: "MUIVerb"; ValueData: "{cm:ShellContextMenuVerb}"; Flags: uninsdeletekey; Tasks: contextmenu
Root: HKA; Subkey: "Software\Classes\SystemFileAssociations\.rcraft\shell\ReCraftGPUI"; ValueType: string; ValueName: "Icon"; ValueData: """{app}\recraft-gpui.exe"",0"; Tasks: contextmenu
Root: HKA; Subkey: "Software\Classes\SystemFileAssociations\.rcraft\shell\ReCraftGPUI"; ValueType: string; ValueName: "MultiSelectModel"; ValueData: "Single"; Tasks: contextmenu
Root: HKA; Subkey: "Software\Classes\SystemFileAssociations\.rcraft\shell\ReCraftGPUI\command"; ValueType: string; ValueName: ""; ValueData: """{app}\recraft-gpui.exe"" ""%1"""; Tasks: contextmenu

[Code]
function InitializeSetup: Boolean;
begin
  { The preview links the dynamic MSVC runtime (VCRUNTIME140.dll), which is not part
    of Windows. Setup runs as a 32-bit process, so the sysnative constant reaches
    the 64-bit System32 where the x64 DLL lives. }
  Result := FileExists(ExpandConstant('{sysnative}\vcruntime140.dll'));
  if not Result then
    MsgBox(ExpandConstant('{cm:VCRuntimeMissing}'), mbError, MB_OK);
end;
