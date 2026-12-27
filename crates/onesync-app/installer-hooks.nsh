; The company in the properties of the installer, as in OneSync.exe. Tauri adds only the copyright.
VIAddVersionKey "CompanyName" "bdSpark"

; Version 1.0 named no company and kept the folder of the program under this key.
!macro NSIS_HOOK_POSTINSTALL
  DeleteRegKey HKCU "Software\onesync\OneSync"
  DeleteRegKey /ifempty HKCU "Software\onesync"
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
