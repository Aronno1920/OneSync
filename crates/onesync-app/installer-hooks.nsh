; The company in the properties of the installer, as in OneSync.exe. Tauri adds only the copyright.
VIAddVersionKey "CompanyName" "bdSpark"

; Up to version 1.3.0, OneSync was installed for one user, in AppData\Local. This is the folder of
; such a copy if the user who runs the installer has one. The installer for all users does not
; know it, so without the steps below, there would be two programs, icons and entries in Windows.
Var UserCopy

; The Windows service, if there is one that runs the program in this folder. Otherwise, and in
; versions without a service, this does nothing.
!macro Service action
  ${If} ${FileExists} "$INSTDIR\onesync-cli.exe"
    nsExec::Exec `"$INSTDIR\onesync-cli.exe" --service ${action}`
    Pop $0
  ${EndIf}
!macroend

!macro NSIS_HOOK_PREINSTALL
  ; It uses the files that are replaced.
  !insertmacro Service stop
  ReadRegStr $UserCopy HKCU "${UNINSTKEY}" "UninstallString"
  ${If} $UserCopy != ""
    StrCpy $UserCopy $UserCopy -1 1    ; without the quotes
    ${GetParent} $UserCopy $UserCopy
    ${If} ${FileExists} "$UserCopy\OneSyncData\*.*"
      ; It keeps its jobs in its own folder, where the new program would not find them.
      StrCpy $UserCopy ""
    ${Else}
      !insertmacro CheckIfAppIsRunning "$UserCopy\OneSync.exe" "${PRODUCTNAME}"
    ${EndIf}
  ${EndIf}
!macroend

!macro NSIS_HOOK_POSTINSTALL
  ; Version 1.0 named no company and kept the folder of the program under this key.
  DeleteRegKey HKCU "Software\onesync\OneSync"
  DeleteRegKey /ifempty HKCU "Software\onesync"
  ${If} $UserCopy != ""
    !insertmacro ReplaceUserCopy
  ${EndIf}
  !insertmacro Service start
!macroend

; Settings and history are in AppData\Roaming and are used by the new program as they are.
!macro ReplaceUserCopy
  SetShellVarContext current
  !insertmacro DeleteUserShortcut "$DESKTOP\${PRODUCTNAME}.lnk"
  !insertmacro DeleteUserShortcut "$SMPROGRAMS\${PRODUCTNAME}.lnk"
  SetShellVarContext all

  ; What OneSync added on request. It would correct the first two itself, but only once it is
  ; started, and nothing would start it at logon.
  ReadRegStr $0 HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "OneSync"
  ${If} $0 == '"$UserCopy\OneSync.exe" -m'
    WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "OneSync" '"$INSTDIR\OneSync.exe" -m'
  ${EndIf}
  ReadRegStr $0 HKCU "Software\Classes\Directory\shell\OneSync\command" ""
  ${If} $0 == '"$UserCopy\OneSync.exe" --folder "%1"'
    WriteRegStr HKCU "Software\Classes\Directory\shell\OneSync\command" "" '"$INSTDIR\OneSync.exe" --folder "%1"'
    WriteRegStr HKCU "Software\Classes\Directory\shell\OneSync" "Icon" '"$INSTDIR\OneSync.exe"'
  ${EndIf}

  ${If} $UserCopy != $INSTDIR
    ; Through the environment, because the path of a user may contain an apostrophe. The exit code
    ; is the number of tasks that Windows does not change without the password of the user.
    System::Call 'kernel32::SetEnvironmentVariableW(w "ONESYNC_OLD", w "$UserCopy\onesync-cli.exe")'
    System::Call 'kernel32::SetEnvironmentVariableW(w "ONESYNC_NEW", w "$INSTDIR\onesync-cli.exe")'
    nsExec::Exec `"$SYSDIR\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -NonInteractive -Command "$$left = 0; Get-ScheduledTask -TaskName OneSync_* -ErrorAction SilentlyContinue | Where-Object { $$_.Actions[0].Execute -eq $$env:ONESYNC_OLD } | ForEach-Object { $$_.Actions[0].Execute = $$env:ONESYNC_NEW; try { $$null = Set-ScheduledTask -InputObject $$_ -ErrorAction Stop } catch { $$left++ } }; exit $$left"`
    Pop $0
    ${If} $0 == 0
      Delete "$UserCopy\onesync-cli.exe"
    ${EndIf}    ; otherwise these tasks go on with the console program they have
    Delete "$UserCopy\OneSync.exe"
    Delete "$UserCopy\WebView2Loader.dll"
    Delete "$UserCopy\user-guide.html"
    Delete "$UserCopy\uninstall.exe"
    RMDir "$UserCopy"
  ${EndIf}
  DeleteRegKey HKCU "${UNINSTKEY}"
  DeleteRegValue HKCU "${MANUPRODUCTKEY}" ""
  DeleteRegKey /ifempty HKCU "${MANUPRODUCTKEY}"
!macroend

!macro DeleteUserShortcut file
  !insertmacro IsShortcutTarget "${file}" "$UserCopy\OneSync.exe"
  Pop $0
  ${If} $0 = 1
    Delete "${file}"
  ${EndIf}
!macroend

; The installer of a newer version usually runs this first. It runs the uninstaller where it is,
; while Windows runs a copy with another name. The service has to stay then: setting it up again
; would need the password of the user, and nobody would notice that jobs no longer run at night.
!macro NSIS_HOOK_PREUNINSTALL
  ${If} $UpdateMode = 1
  ${OrIf} $EXEFILE == "uninstall.exe"
    !insertmacro Service stop
  ${Else}
    !insertmacro Service remove
  ${EndIf}
!macroend

; Remove the entries that OneSync adds on request and that the standard uninstaller does not
; know. Settings, sync state and Task Scheduler tasks are kept.
!macro NSIS_HOOK_POSTUNINSTALL
  ${If} $UpdateMode <> 1
    ReadRegStr $0 HKCU "Software\Classes\Directory\shell\OneSync\command" ""
    ${If} $0 == '"$INSTDIR\OneSync.exe" --folder "%1"'
      DeleteRegKey HKCU "Software\Classes\Directory\shell\OneSync"
    ${EndIf}
    DeleteRegKey HKCU "Software\Classes\AppUserModelId\${BUNDLEID}"
  ${EndIf}
!macroend
