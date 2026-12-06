; Runs inside Section Install / Section Uninstall of the Tauri NSIS template.
!macro NSIS_HOOK_POSTINSTALL
  ${If} $ExifWanted = 1
    DetailPrint "ExifTool..."
    nsExec::ExecToLog '"$SYSDIR\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -ExecutionPolicy Bypass -File "$INSTDIR\get-exiftool.ps1" "$INSTDIR\exiftool"'
    Pop $0
    ${If} $0 <> 0
      ${If} $LANGUAGE = 1053
        MessageBox MB_OK|MB_ICONEXCLAMATION "ExifTool kunde inte laddas ner. Dateshelf fungerar ändå. Du kan ladda ner den senare under Inställningar i programmet."
      ${Else}
        MessageBox MB_OK|MB_ICONEXCLAMATION "ExifTool could not be downloaded. Dateshelf still works. You can download it later under Settings in the program."
      ${EndIf}
    ${EndIf}
  ${EndIf}
!macroend

!macro NSIS_HOOK_POSTUNINSTALL
  RMDir /r "$INSTDIR\exiftool"
!macroend
