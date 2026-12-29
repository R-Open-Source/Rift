; Version and source directory come from tools.windows_installer.
[Setup]
AppId=R-Open-Source.Rift
AppName=Rift
AppVersion={#RiftVersion}
AppVerName=Rift {#RiftEdition} {#RiftVersion}
AppPublisher=R Open Source
AppPublisherURL=https://github.com/R-Open-Source
AppSupportURL=https://github.com/R-Open-Source/Rift/issues
AppUpdatesURL=https://github.com/R-Open-Source/Rift/releases
VersionInfoVersion={#RiftVersion}.0
VersionInfoDescription=Rift Setup
VersionInfoCompany=R Open Source
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
PrivilegesRequired=lowest
DefaultDirName={localappdata}\Programs\Rift
DefaultGroupName=Rift
DisableProgramGroupPage=yes
UninstallDisplayIcon={app}\rift.exe
SetupIconFile={#Payload}\rift.ico
WizardStyle=modern
OutputBaseFilename={#SetupName}
Compression=lzma2
SolidCompression=yes
RestartApplications=no
ShowLanguageDialog=no

[Languages]
Name: "zhcn"; MessagesFile: "{#Payload}\ChineseSimplified.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "{#Payload}\rift.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Payload}\Licenses\*.txt"; DestDir: "{app}\Licenses"; Flags: ignoreversion
Source: "{#Payload}\LICENSE.txt"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{userprograms}\Rift"; Filename: "{app}\rift.exe"; WorkingDir: "{app}"
Name: "{userdesktop}\Rift"; Filename: "{app}\rift.exe"; WorkingDir: "{app}"; Tasks: desktopicon

[Run]
Filename: "{app}\rift.exe"; Description: "{cm:LaunchProgram,Rift}"; Flags: postinstall nowait skipifsilent

[UninstallDelete]
Type: files; Name: "{app}\.rift-update.lock"
