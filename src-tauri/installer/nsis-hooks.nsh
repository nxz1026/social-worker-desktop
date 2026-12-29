!macro NSIS_HOOK_POSTINSTALL
  WriteRegStr HKCU "Software\Classes\*\shell\SocialWorkerSendTo" "" "发送到社工工作台"
  WriteRegStr HKCU "Software\Classes\*\shell\SocialWorkerSendTo" "Icon" "$INSTDIR\${MAINBINARYNAME}.exe,0"
  WriteRegStr HKCU "Software\Classes\*\shell\SocialWorkerSendTo\command" "" '"$INSTDIR\${MAINBINARYNAME}.exe" --send-file "%1"'

  WriteRegStr HKCU "Software\Classes\Directory\shell\SocialWorkerSendTo" "" "发送到社工工作台"
  WriteRegStr HKCU "Software\Classes\Directory\shell\SocialWorkerSendTo" "Icon" "$INSTDIR\${MAINBINARYNAME}.exe,0"
  WriteRegStr HKCU "Software\Classes\Directory\shell\SocialWorkerSendTo\command" "" '"$INSTDIR\${MAINBINARYNAME}.exe" --send-file "%1"'

  ; 清理 v0.6.3 及更早的中文名旧版安装，避免点击旧快捷方式导致反复更新回退与旧白底图标
  Delete "$DESKTOP\社工工作台.lnk"
  Delete "$SMPROGRAMS\社工工作台.lnk"
  RMDir /r "$SMPROGRAMS\社工工作台"
  RMDir /r /REBOOTOK "$LOCALAPPDATA\社工工作台"
  DeleteRegKey HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\社工工作台"

  ; 显式重建桌面与开始菜单快捷方式（确保静默覆盖升级后图标与入口始终存在）
  CreateShortCut "$DESKTOP\social-worker.lnk" "$INSTDIR\${MAINBINARYNAME}.exe" "" "$INSTDIR\${MAINBINARYNAME}.exe" 0
  CreateShortCut "$SMPROGRAMS\social-worker.lnk" "$INSTDIR\${MAINBINARYNAME}.exe" "" "$INSTDIR\${MAINBINARYNAME}.exe" 0

  ; 通知资源管理器刷新桌面与图标缓存
  System::Call 'shell32.dll::SHChangeNotify(i 0x08000000, i 0, i 0, i 0)'
!macroend

!macro NSIS_HOOK_POSTUNINSTALL
  DeleteRegKey HKCU "Software\Classes\*\shell\SocialWorkerSendTo"
  DeleteRegKey HKCU "Software\Classes\Directory\shell\SocialWorkerSendTo"
!macroend
