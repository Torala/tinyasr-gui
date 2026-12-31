#define AppVersion "0.4.0"
[Setup]
AppId=TinyASRStudioZh
AppName=TinyASR Studio 中文版
AppVersion={#AppVersion}
DefaultDirName={localappdata}\Programs\TinyASR Studio 中文版
DefaultGroupName=TinyASR Studio 中文版
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir={#GetEnv("TINYASR_DIST")}
OutputBaseFilename=TinyASR-Studio-zh-CN-0.4.0-win-x64-offline-setup
Compression=none
WizardStyle=modern
UninstallDisplayIcon={app}\tinyasr-gui.exe

[Languages]
Name: "zhcn"; MessagesFile: "compiler:Languages\ChineseSimplified.isl"

[Files]
Source: "{#GetEnv("TINYASR_DIST")}\tinyasr-gui.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#GetEnv("TINYASR_DIST")}\models\*.gz"; DestDir: "{app}\models"; Flags: ignoreversion
Source: "{#GetEnv("TINYASR_DIST")}\models.sha256"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#GetEnv("TINYASR_DIST")}\README.zh-CN.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#GetEnv("TINYASR_DIST")}\source.zip"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#GetEnv("TINYASR_DIST")}\MicrosoftEdgeWebView2RuntimeInstallerX64.exe"; DestDir: "{tmp}"; Flags: deleteafterinstall; Check: not HasWebView2

[Icons]
Name: "{group}\TinyASR Studio 中文版"; Filename: "{app}\tinyasr-gui.exe"

[Run]
Filename: "{tmp}\MicrosoftEdgeWebView2RuntimeInstallerX64.exe"; Parameters: "/silent /install"; StatusMsg: "正在安装 Microsoft Edge WebView2 运行时…"; Flags: waituntilterminated; Check: not HasWebView2
Filename: "{app}\tinyasr-gui.exe"; Description: "启动 TinyASR Studio 中文版"; Flags: postinstall nowait skipifsilent

[Code]
const
  Client = 'Software\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}';

function HasWebView2: Boolean;
var Version: String;
begin
  Result := (RegQueryStringValue(HKLM32, Client, 'pv', Version) and (Version <> '') and (Version <> '0.0.0.0')) or
            (RegQueryStringValue(HKCU32, Client, 'pv', Version) and (Version <> '') and (Version <> '0.0.0.0'));
end;
