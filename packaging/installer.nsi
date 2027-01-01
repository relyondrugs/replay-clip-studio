; Installer for one person, without administrator rights. Built by build.ps1:
;   makensis /DVERSION=0.3.0 installer.nsi
Unicode true
!include MUI2.nsh
!include LogicLib.nsh
!include FileFunc.nsh
!ifndef VERSION
  !error "Give the version with /DVERSION="
!endif
!define NAME "Replay Clip Studio"
; Test builds use other names, so that they never touch a real copy.
!ifndef ID
  !define ID "ReplayClipStudio"
  !define TITLE "${NAME}"
  !define DATA "$LOCALAPPDATA\Replay Clip Studio Native"
  !define RUNKEY "ReplayClipStudioNative"
!endif
!define EXE "Replay Clip Studio.exe"
!define UNINST "Software\Microsoft\Windows\CurrentVersion\Uninstall\${ID}"

Name "${TITLE}"
OutFile "..\target\dist\${TITLE} Setup.exe"
InstallDir "$LOCALAPPDATA\Programs\${TITLE}"
InstallDirRegKey HKCU "${UNINST}" "InstallLocation"
RequestExecutionLevel user
SetCompressor zlib ; the program is already packed
ManifestDPIAware true
VIProductVersion "${VERSION}.0"
VIAddVersionKey "ProductName" "${NAME}"
VIAddVersionKey "FileDescription" "${NAME} Setup"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "ProductVersion" "${VERSION}"
VIAddVersionKey "LegalCopyright" "Replay Clip Studio contributors. GPL-3.0-or-later"

Var Found
!define MUI_ICON "app.ico"
!define MUI_UNICON "app.ico"
!define MUI_ABORTWARNING
!define MUI_LICENSEPAGE_TEXT_TOP "This program is free and open source."
!define MUI_LICENSEPAGE_BUTTON "Next"
!define MUI_LICENSEPAGE_TEXT_BOTTOM "You may use, share and change it under these terms. Press Next to go on."
!define MUI_COMPONENTSPAGE_NODESC
!define MUI_COMPONENTSPAGE_TEXT_TOP "$Found"
!define MUI_FINISHPAGE_RUN "$INSTDIR\${EXE}"
!insertmacro MUI_PAGE_LICENSE "..\LICENSE"
!define MUI_PAGE_HEADER_TEXT "Privacy"
!define MUI_PAGE_HEADER_SUBTEXT "What the program sends, and how to turn it off."
!define MUI_LICENSEPAGE_TEXT_TOP "Your clips stay on this PC."
!define MUI_LICENSEPAGE_BUTTON "Next"
!define MUI_LICENSEPAGE_TEXT_BOTTOM "Press Next to go on."
!insertmacro MUI_PAGE_LICENSE "..\PRIVACY.txt"
!insertmacro MUI_PAGE_COMPONENTS
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_COMPONENTS
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"

Function .onInit
  StrCpy $Found "Older copies of the app on your desktop or in Downloads go to the Recycle Bin. Clips, scenes and settings stay."
  IfFileExists "$INSTDIR\${EXE}" 0 done
  ${GetFileVersion} "$INSTDIR\${EXE}" $0
  StrCpy $Found "You have version $0. Setup replaces it with ${VERSION}. Older copies on your desktop or in Downloads go to the Recycle Bin. Clips, scenes and settings stay."
  done:
FunctionEnd

; Two copies cannot run together, so an old one that is open or lies in Downloads would
; come up instead of this one. The new program closes and replaces it, after asking.
!define NEWCOPY "$INSTDIR\Replay Clip Studio.new.exe"
Function ReplaceOld
  ExecWait '"${NEWCOPY}" --setup-running' $0
  ${If} $0 > 0
    ${If} ${Silent}
      Delete "${NEWCOPY}"
      SetErrorLevel 3
      Abort "${NAME} is running."
    ${EndIf}
    MessageBox MB_OKCANCEL|MB_ICONINFORMATION "${NAME} is open. Setup will close it and put version ${VERSION} in its place. Older copies go to the Recycle Bin.$\r$\n$\r$\nIf you are recording, stop the recording first. Your clips, scenes and settings stay." IDOK go
    Delete "${NEWCOPY}"
    Abort "Cancelled. Nothing was changed."
    go:
  ${EndIf}
  DetailPrint "Replacing older copies"
  ExecWait '"${NEWCOPY}" --setup-replace "$INSTDIR"' $0
FunctionEnd

; The last check: a file that is still in use is never overwritten.
!macro WAIT_CLOSED UN
Function ${UN}WaitClosed
  again:
  IfFileExists "$INSTDIR\${EXE}" 0 done
  ClearErrors
  FileOpen $0 "$INSTDIR\${EXE}" a
  IfErrors 0 free
  IfSilent 0 ask
  SetErrorLevel 3
  Abort "${NAME} is running."
  ask:
  MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "${NAME} is running.$\r$\n$\r$\nRight-click its icon next to the clock, choose Exit, then press Retry." IDRETRY again
  Abort "${NAME} is running."
  free:
  FileClose $0
  done:
FunctionEnd
!macroend
!insertmacro WAIT_CLOSED ""
!insertmacro WAIT_CLOSED "un."

Section "${NAME}" SecApp
  SectionIn RO
  SetOutPath "$INSTDIR"
  File "/oname=Replay Clip Studio.new.exe" "..\target\dist\${EXE}"
  Call ReplaceOld
  Call WaitClosed
  ClearErrors
  Delete "$INSTDIR\${EXE}"
  Rename "${NEWCOPY}" "$INSTDIR\${EXE}"
  ${If} ${Errors}
    Abort "The new version could not be put in place. Close ${NAME} and run Setup again."
  ${EndIf}
  File "..\LICENSE"
  File "..\CHANGELOG.md"
  WriteUninstaller "$INSTDIR\Uninstall.exe"
  CreateShortcut "$SMPROGRAMS\${TITLE}.lnk" "$INSTDIR\${EXE}"
  WriteRegStr HKCU "${UNINST}" "DisplayName" "${TITLE}"
  WriteRegStr HKCU "${UNINST}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNINST}" "DisplayIcon" "$INSTDIR\${EXE}"
  WriteRegStr HKCU "${UNINST}" "Publisher" "Replay Clip Studio contributors"
  WriteRegStr HKCU "${UNINST}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${UNINST}" "UninstallString" '"$INSTDIR\Uninstall.exe"'
  WriteRegStr HKCU "${UNINST}" "QuietUninstallString" '"$INSTDIR\Uninstall.exe" /S'
  WriteRegDWORD HKCU "${UNINST}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINST}" "NoRepair" 1
  ${GetSize} "$INSTDIR" "/S=0K" $0 $1 $2
  IntFmt $0 "0x%08X" $0
  WriteRegDWORD HKCU "${UNINST}" "EstimatedSize" $0
SectionEnd
Section "Desktop shortcut" SecDesk
  CreateShortcut "$DESKTOP\${TITLE}.lnk" "$INSTDIR\${EXE}"
SectionEnd

Section "un.${NAME} (your clips are kept)" UnApp
  SectionIn RO
  Call un.WaitClosed
  ; "Start with Windows", only when it starts this copy.
  ReadRegStr $0 HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "${RUNKEY}"
  ${If} $0 != ""
    StrLen $1 '"$INSTDIR\${EXE}"'
    StrCpy $2 $0 $1
    ${If} $2 == '"$INSTDIR\${EXE}"'
      DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "${RUNKEY}"
    ${EndIf}
  ${EndIf}
  Delete "$INSTDIR\${EXE}"
  Delete "$INSTDIR\Replay Clip Studio.old.exe"
  Delete "$INSTDIR\Replay Clip Studio.new.exe"
  Delete "$INSTDIR\LICENSE"
  Delete "$INSTDIR\CHANGELOG.md"
  Delete "$INSTDIR\Uninstall.exe"
  RMDir "$INSTDIR"
  Delete "$SMPROGRAMS\${TITLE}.lnk"
  Delete "$DESKTOP\${TITLE}.lnk"
  DeleteRegKey HKCU "${UNINST}"
  ; The unpacked video tools; the program makes them again when it needs them.
  ; The virtual camera, if it was added in the app.
  SetRegView 64
  DeleteRegKey HKCU "Software\Classes\CLSID\{860BB310-5D01-11d0-BD3B-00A0C911CE86}\Instance\{5B1C6E0A-7D0F-4B57-9C0E-6A1D2F83B7C4}"
  DeleteRegKey HKCU "Software\Classes\CLSID\{5B1C6E0A-7D0F-4B57-9C0E-6A1D2F83B7C4}"
  SetRegView lastused
  RMDir /r "${DATA}\app"
  RMDir /r "${DATA}\update"
SectionEnd
Section /o "un.Settings and scenes too" UnData
  Delete "${DATA}\problems.txt"
  Delete "${DATA}\problems.old.txt"
  Delete "${DATA}\studio-preferences.txt"
  Delete "${DATA}\.replay-studio-extras-v1.txt"
  Delete "${DATA}\.replay-studio-scenes-v1.json"
  Delete "${DATA}\*.unreadable"
  RMDir /r "${DATA}\.clip-stems"
  RMDir "${DATA}"
SectionEnd
