; The Windows installer, built by `cargo xtask package`, which passes VERSION, SIZE_KB, EXE,
; ROOT and OUTFILE. It installs for the current user, so it never asks for an administrator.
;
; Installed copies depend on what is written here, so keep it: the folder, the two registry
; keys, `/S` (silent), `/R` (start the app afterwards; the app updates itself with `/S /R`)
; and, in the uninstaller, `/P` (an older installer replacing this copy: Cloud Drive stays).
; `/NS` installs without shortcuts and `/D=<folder>`, last, picks the folder.

Unicode true
ManifestDPIAware true
RequestExecutionLevel user
SetCompressor /SOLID lzma

!include MUI2.nsh
!include FileFunc.nsh
!include LogicLib.nsh
!include nsDialogs.nsh

; packaging/windows/test.ps1 builds a copy under another name, to install beside a real one.
!ifndef PRODUCT
  !define PRODUCT "TMA Cloud"
!endif
!ifndef PROGRAM
  !define PROGRAM "tma-cloud.exe"
!endif
!define PUBLISHER "TMA Cloud"
!define COPYRIGHT "Copyright (c) 2025 Zinadin Zidan"
!define SITE "https://github.com/TMA-Cloud/TMA"
!define UNINSTALL_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\${PRODUCT}"
!define FOLDER_KEY "Software\${PUBLISHER}\${PRODUCT}"
!define ICONS "${ROOT}\apps\tma-cloud\assets\icons"

Name "${PRODUCT}"
BrandingText "${COPYRIGHT}"
OutFile "${OUTFILE}"
InstallDir "$LOCALAPPDATA\${PRODUCT}"
InstallDirRegKey HKCU "${FOLDER_KEY}" ""

VIProductVersion "${VERSION_NUMBERS}.0"
VIAddVersionKey "ProductName" "${PRODUCT}"
VIAddVersionKey "FileDescription" "${PRODUCT} installer"
VIAddVersionKey "CompanyName" "${PUBLISHER}"
VIAddVersionKey "LegalCopyright" "${COPYRIGHT}"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "ProductVersion" "${VERSION}"

!define MUI_ICON "${ICONS}\icon.ico"
!define MUI_UNICON "${ICONS}\icon.ico"
!define MUI_WELCOMEFINISHPAGE_BITMAP "${ICONS}\installer-sidebar.bmp"
!define MUI_FINISHPAGE_NOAUTOCLOSE
; The finish page's second box is meant for a readme; here it offers the desktop shortcut.
!define MUI_FINISHPAGE_SHOWREADME
!define MUI_FINISHPAGE_SHOWREADME_TEXT "Create desktop shortcut"
!define MUI_FINISHPAGE_SHOWREADME_FUNCTION DesktopShortcut
!define MUI_FINISHPAGE_RUN "$INSTDIR\${PROGRAM}"

!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_LICENSE "${ROOT}\LICENSE"
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH

Var DeleteData
UninstPage custom un.ConfirmPage un.ConfirmLeave
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"

; Windows keeps a running program's file from being written, which tells whether this very
; copy runs, whatever other copies do. $0 is 1 while it does.
!macro IsRunning
  StrCpy $0 0
  ${If} ${FileExists} "$INSTDIR\${PROGRAM}"
    ClearErrors
    FileOpen $1 "$INSTDIR\${PROGRAM}" a
    ${If} ${Errors}
      StrCpy $0 1
    ${Else}
      FileClose $1
    ${EndIf}
  ${EndIf}
!macroend

; Close the app before its file is replaced or deleted. The updater starts the installer as the
; app exits, so give it a moment first.
!macro CloseApp un
Function ${un}CloseApp
  ${For} $2 1 10
    !insertmacro IsRunning
    ${If} $0 = 0
      Return
    ${EndIf}
    Sleep 200
  ${Next}
  MessageBox MB_OKCANCEL|MB_ICONEXCLAMATION "${PRODUCT} is running.$\nClick OK to close it." /SD IDOK IDOK close
  Abort "${PRODUCT} is running."
  close:
  nsExec::Exec '"$SYSDIR\taskkill.exe" /F /IM "${PROGRAM}"'
  Pop $0
  ${For} $2 1 25
    !insertmacro IsRunning
    ${If} $0 = 0
      Return
    ${EndIf}
    Sleep 200
  ${Next}
  SetErrorLevel 2
  Abort "${PRODUCT} could not be closed. Close it, then try again."
FunctionEnd
!macroend
!insertmacro CloseApp ""
!insertmacro CloseApp "un."

Section "Install"
  Call CloseApp
  ReadRegStr $R0 HKCU "${UNINSTALL_KEY}" "UninstallString"

  SetOutPath "$INSTDIR"
  File "/oname=${PROGRAM}" "${EXE}"
  WriteUninstaller "$INSTDIR\uninstall.exe"

  WriteRegStr HKCU "${FOLDER_KEY}" "" "$INSTDIR"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayName" "${PRODUCT}"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayIcon" '"$INSTDIR\${PROGRAM}"'
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "Publisher" "${PUBLISHER}"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "InstallLocation" '"$INSTDIR"'
  WriteRegStr HKCU "${UNINSTALL_KEY}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegStr HKCU "${UNINSTALL_KEY}" "QuietUninstallString" '"$INSTDIR\uninstall.exe" /S'
  WriteRegStr HKCU "${UNINSTALL_KEY}" "HelpLink" "https://tma-cloud.github.io/Wiki"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "URLInfoAbout" "${SITE}"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "URLUpdateInfo" "${SITE}/releases"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "Comments" "Desktop app for TMA Cloud, with Cloud Drive"
  WriteRegDWORD HKCU "${UNINSTALL_KEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINSTALL_KEY}" "NoRepair" 1
  WriteRegDWORD HKCU "${UNINSTALL_KEY}" "EstimatedSize" ${SIZE_KB}

  ${GetParameters} $R1
  ClearErrors
  ${GetOptions} $R1 "/NS" $R2
  ${If} ${Errors}
    CreateShortcut "$SMPROGRAMS\${PRODUCT}.lnk" "$INSTDIR\${PROGRAM}"
    ; Up to 4.0.6 the Start menu entry could be in a folder of its own.
    Delete "$SMPROGRAMS\${PRODUCT}\${PRODUCT}.lnk"
    RMDir "$SMPROGRAMS\${PRODUCT}"
    ; A silent update leaves the desktop as it is: the shortcut may have been deleted on purpose.
    ${If} ${Silent}
    ${AndIf} $R0 == ""
      Call DesktopShortcut
    ${EndIf}
  ${EndIf}
SectionEnd

Function DesktopShortcut
  CreateShortcut "$DESKTOP\${PRODUCT}.lnk" "$INSTDIR\${PROGRAM}"
FunctionEnd

Function .onInstSuccess
  ${If} ${Silent}
    ${GetParameters} $R1
    ClearErrors
    ${GetOptions} $R1 "/R" $R2
    ${IfNot} ${Errors}
      Exec '"$INSTDIR\${PROGRAM}"'
    ${EndIf}
  ${EndIf}
FunctionEnd

; NSIS's own confirm page, with a box for the data.
Function un.ConfirmPage
  !insertmacro MUI_HEADER_TEXT "Uninstall ${PRODUCT}" "Remove ${PRODUCT} from your computer."
  nsDialogs::Create 1018
  Pop $0
  ${NSD_CreateLabel} 0 0 100% 24u "${PRODUCT} will be uninstalled from this folder. Click Uninstall to start. Your files on the server stay."
  Pop $0
  ${NSD_CreateText} 0 30u 100% 12u "$INSTDIR"
  Pop $0
  SendMessage $0 ${EM_SETREADONLY} 1 0
  ${NSD_CreateCheckbox} 0 54u 100% 12u "Also &delete the app's settings and saved data"
  Pop $DeleteData
  GetDlgItem $0 $HWNDPARENT 1
  SendMessage $0 ${WM_SETTEXT} 0 "STR:&Uninstall"
  nsDialogs::Show
FunctionEnd

Function un.ConfirmLeave
  ${NSD_GetState} $DeleteData $DeleteData
FunctionEnd

Section "Uninstall"
  Call un.CloseApp

  ; Cloud Drive's folder is registered with Windows; only the app can undo that.
  ${GetParameters} $R1
  ClearErrors
  ${GetOptions} $R1 "/P" $R2
  ${If} ${Errors}
    DetailPrint "Removing the ${PRODUCT} folder's downloaded copies..."
    ExecWait '"$INSTDIR\${PROGRAM}" --forget-drive'
  ${EndIf}

  Delete "$INSTDIR\${PROGRAM}"
  Delete "$INSTDIR\uninstall.exe"
  RMDir "$INSTDIR"
  Delete "$DESKTOP\${PRODUCT}.lnk"
  Delete "$SMPROGRAMS\${PRODUCT}.lnk"
  Delete "$SMPROGRAMS\${PRODUCT}\${PRODUCT}.lnk"
  RMDir "$SMPROGRAMS\${PRODUCT}"
  DeleteRegKey HKCU "${UNINSTALL_KEY}"

  ${If} $DeleteData == ${BST_CHECKED}
    RMDir /r "$APPDATA\${PRODUCT}"
    RMDir /r "$LOCALAPPDATA\${PRODUCT}"
  ${EndIf}
SectionEnd
