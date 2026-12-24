!macro NSIS_HOOK_POSTINSTALL
  WriteRegStr HKCU "Software\Classes\*\shell\SocialWorkerSendTo" "" "发送到社工工作台"
  WriteRegStr HKCU "Software\Classes\*\shell\SocialWorkerSendTo" "Icon" "$INSTDIR\${MAINBINARYNAME}.exe,0"
  WriteRegStr HKCU "Software\Classes\*\shell\SocialWorkerSendTo\command" "" '"$INSTDIR\${MAINBINARYNAME}.exe" --send-file "%1"'
!macroend

!macro NSIS_HOOK_POSTUNINSTALL
  DeleteRegKey HKCU "Software\Classes\*\shell\SocialWorkerSendTo"
!macroend
