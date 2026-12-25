!ifndef APP_VERSION
  !define APP_VERSION "0.1.0"
!endif

Unicode True
!include "LogicLib.nsh"
!include "FileFunc.nsh"
Name "Ethra ${APP_VERSION}"
OutFile "${OUTPUT_FILE}"
InstallDir "$LOCALAPPDATA\Programs\Ethra"
RequestExecutionLevel user
SetCompressor /SOLID lzma
ShowInstDetails show
ShowUnInstDetails show
BrandingText "Ethra"

!define UNINSTALL_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\BloomSlint"
InstallDirRegKey HKCU "${UNINSTALL_KEY}" "InstallLocation"

VIProductVersion "${APP_VERSION}.0"
VIAddVersionKey "ProductName" "Ethra"
VIAddVersionKey "FileDescription" "Ethra desktop shell"
VIAddVersionKey "ProductVersion" "${APP_VERSION}"
VIAddVersionKey "FileVersion" "${APP_VERSION}"
VIAddVersionKey "LegalCopyright" "GPL-3.0-only; see LICENSE and NOTICE"

Page directory
Page instfiles
UninstPage uninstConfirm
UninstPage instfiles

!macro RequireLauncherClosed
  System::Call 'kernel32::OpenMutexW(i 0x00100000, i 0, w "BloomSlintLauncher") p.r0'
  ${If} $0 != 0
    System::Call 'kernel32::CloseHandle(p r0)'
    MessageBox MB_OK|MB_ICONEXCLAMATION "Quit Ethra or Bloom Slint from the system tray and try again." /SD IDOK
    SetErrorLevel 1
    Abort
  ${EndIf}
!macroend

Function .onInit
  ; The signed updater starts this process while holding a read lock on the
  ; verified file. Wait for launcher cleanup before replacing any executable.
  ${GetParameters} $R0
  ${GetOptions} $R0 "/ETHRAWAIT=" $R1
  ${IfNot} ${Errors}
    System::Call 'kernel32::OpenProcess(i 0x00100000, i 0, i R1) p.r0'
    ${If} $0 != 0
      System::Call 'kernel32::WaitForSingleObject(p r0, i 30000) i.r1'
      System::Call 'kernel32::CloseHandle(p r0)'
      ${If} $1 != 0
        SetErrorLevel 1
        Abort
      ${EndIf}
    ${EndIf}
  ${EndIf}
  !insertmacro RequireLauncherClosed
FunctionEnd

Function un.onInit
  !insertmacro RequireLauncherClosed
FunctionEnd

Section "Ethra" SEC_MAIN
  SectionIn RO
  SetOutPath "$INSTDIR"
  File "${APP_EXE}"
  File "${OVERLAY_EXE}"
  File /oname=icon.ico "${APP_ICON}"
  File /oname=LICENSE.txt "${APP_LICENSE}"
  File /oname=NOTICE.txt "${APP_NOTICE}"
  File /oname=LICENSE-Syne-OFL.txt "${FONT_LICENSE}"
  File /oname=LICENSE-Lucide-Feather.txt "${ICON_LICENSE}"
  !ifdef IDENTITY_PACKAGE
    File /oname=ethra-identity.msix "${IDENTITY_PACKAGE}"
    File "register-ethra-identity.ps1"
    nsExec::ExecToLog '"$SYSDIR\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "$INSTDIR\register-ethra-identity.ps1"'
    Pop $0
    ${If} $0 != 0
      MessageBox MB_OK|MB_ICONEXCLAMATION "Windows could not register Ethra notification access. Check that the Ethra package signer is trusted on this PC." /SD IDOK
    ${EndIf}
  !endif

  Delete "$SMPROGRAMS\Bloom Slint\Bloom.lnk"
  Delete "$SMPROGRAMS\Bloom Slint\Bloom Dock.lnk"
  Delete "$SMPROGRAMS\Bloom Slint\Bloom Settings.lnk"
  Delete "$SMPROGRAMS\Bloom Slint\Uninstall Bloom Slint.lnk"
  RMDir "$SMPROGRAMS\Bloom Slint"
  CreateDirectory "$SMPROGRAMS\Ethra"
  CreateShortcut "$SMPROGRAMS\Ethra\Ethra.lnk" "$INSTDIR\ethra-app.exe" "" "$INSTDIR\icon.ico"

  WriteUninstaller "$INSTDIR\uninstall.exe"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayName" "Ethra"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayVersion" "${APP_VERSION}"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "Publisher" "Ethra"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayIcon" "$INSTDIR\icon.ico"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegDWORD HKCU "${UNINSTALL_KEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINSTALL_KEY}" "NoRepair" 1
SectionEnd

Section "Uninstall"
  IfFileExists "$INSTDIR\register-ethra-identity.ps1" 0 identity_removed
  nsExec::ExecToLog '"$SYSDIR\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "$INSTDIR\register-ethra-identity.ps1" -Remove'
  Pop $0
  ${If} $0 != 0
    SetErrorLevel 1
    Abort "Windows could not remove the Ethra notification identity. Close Ethra and retry."
  ${EndIf}
identity_removed:
  Delete "$INSTDIR\register-ethra-identity.ps1"
  Delete "$INSTDIR\ethra-identity.msix"
  Delete "$SMPROGRAMS\Ethra\Ethra.lnk"
  RMDir "$SMPROGRAMS\Ethra"
  Delete "$SMPROGRAMS\Bloom Slint\Bloom.lnk"
  Delete "$SMPROGRAMS\Bloom Slint\Bloom Dock.lnk"
  Delete "$SMPROGRAMS\Bloom Slint\Bloom Settings.lnk"
  Delete "$SMPROGRAMS\Bloom Slint\Uninstall Bloom Slint.lnk"
  RMDir "$SMPROGRAMS\Bloom Slint"
  Delete "$INSTDIR\ethra-app.exe"
  Delete "$INSTDIR\ethra-overlay.exe"
  Delete "$INSTDIR\icon.ico"
  Delete "$INSTDIR\LICENSE.txt"
  Delete "$INSTDIR\NOTICE.txt"
  Delete "$INSTDIR\LICENSE-Syne-OFL.txt"
  Delete "$INSTDIR\LICENSE-Lucide-Feather.txt"
  Delete "$INSTDIR\uninstall.exe"
  RMDir "$INSTDIR"
  DeleteRegKey HKCU "${UNINSTALL_KEY}"
  DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "Ethra"
  DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run" "Ethra"
SectionEnd
