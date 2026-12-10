!macro NSIS_HOOK_PREUNINSTALL
  ${If} $DeleteAppDataCheckboxState = 1
  ${AndIf} $UpdateMode <> 1
    !insertmacro CheckIfAppIsRunning "$INSTDIR\${MAINBINARYNAME}.exe" "${PRODUCTNAME}"
    ClearErrors
    ExecWait '"$INSTDIR\${MAINBINARYNAME}.exe" --remove-app-data' $0
    ${If} ${Errors}
    ${OrIf} $0 <> 0
      Abort "无法删除 Data 文件夹。请关闭应用后重试。 / Couldn't remove Data. Exit the app and try again."
    ${EndIf}
  ${EndIf}
!macroend
