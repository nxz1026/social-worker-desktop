!macro NSIS_HOOK_POSTINSTALL
  WriteRegStr HKCU "Software\Classes\*\shell\SocialWorkerSendTo" "" "发送到社工工作台"
  WriteRegStr HKCU "Software\Classes\*\shell\SocialWorkerSendTo" "Icon" "$INSTDIR\social-worker-desktop.exe,0"
  WriteRegStr HKCU "Software\Classes\*\shell\SocialWorkerSendTo\command" "" '"$INSTDIR\social-worker-desktop.exe" --send-file "%1"'
!macroend

!macro NSIS_HOOK_POSTUNINSTALL
  DeleteRegKey HKCU "Software\Classes\*\shell\SocialWorkerSendTo"
!macroend
