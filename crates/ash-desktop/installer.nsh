; The finish page uses its "readme" checkbox for the desktop shortcut.
!macro NSIS_HOOK_PREFINISHPAGE
  !define MUI_FINISHPAGE_SHOWREADME_NOTCHECKED
!macroend

; Without a finish page, create only the Start menu entry.
!macro NSIS_HOOK_PREINSTALL
  ${If} $PassiveMode = 1
  ${OrIf} ${Silent}
    Call CreateOrUpdateStartMenuShortcut
    StrCpy $NoShortcutMode 1
  ${EndIf}
!macroend

; Normal uninstall clears caches. The optional checkbox also removes the WebView profile.
!macro NSIS_HOOK_POSTUNINSTALL
  ${If} $UpdateMode <> 1
    DeleteRegKey HKCU "${MANUPRODUCTKEY}"
    DeleteRegKey /ifempty HKCU "${MANUKEY}"
    !define ASH_PROFILE "$LOCALAPPDATA\${BUNDLEID}\EBWebView\Default"
    RMDir /r "${ASH_PROFILE}\Cache"
    RMDir /r "${ASH_PROFILE}\Code Cache"
    RMDir /r "${ASH_PROFILE}\GPUCache"
    !undef ASH_PROFILE
  ${EndIf}
!macroend
