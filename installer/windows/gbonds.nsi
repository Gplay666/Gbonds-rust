Unicode true
ManifestDPIAware true
ManifestSupportedOS all

!include "MUI2.nsh"
!include "WordFunc.nsh"
!include "LogicLib.nsh"
!include "FileFunc.nsh"
!include "WinVer.nsh"
!include "x64.nsh"

!ifndef VERSION
  !define VERSION "0.0.0"
!endif
!ifndef VI_VERSION
  !define VI_VERSION "0.0.0.0"
!endif
!ifndef STAGE_DIR
  !error "STAGE_DIR is not defined"
!endif
!ifndef OUTFILE
  !define OUTFILE "gbonds-${VERSION}-setup.exe"
!endif

!define APP_NAME "Gbonds"
!define APP_KEY "Software\Gbonds"
!define UNINST_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\Gbonds"
!define APP_URL "https://github.com/Gplay666/Gbonds-rust"

Name "${APP_NAME} ${VERSION}"
BrandingText "${APP_NAME} ${VERSION}"
OutFile "${OUTFILE}"
InstallDir "$LOCALAPPDATA\Programs\Gbonds"
InstallDirRegKey HKCU "${APP_KEY}" "InstallDir"
RequestExecutionLevel user
SetCompressor /SOLID lzma
SetCompressorDictSize 64
CRCCheck on
XPStyle on
ShowInstDetails hide
ShowUninstDetails hide

VIProductVersion "${VI_VERSION}"
VIAddVersionKey "ProductName" "${APP_NAME}"
VIAddVersionKey "ProductVersion" "${VERSION}"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "FileDescription" "${APP_NAME} installer"
VIAddVersionKey "CompanyName" "Gplay666"
VIAddVersionKey "LegalCopyright" "AGPL-3.0-or-later"
VIAddVersionKey "URL" "${APP_URL}"

!define MUI_ICON "${STAGE_DIR}/gbonds.ico"
!define MUI_UNICON "${STAGE_DIR}/gbonds.ico"
!define MUI_ABORTWARNING

!define MUI_WELCOMEPAGE_TITLE "Установка ${APP_NAME} ${VERSION}"
!define MUI_WELCOMEPAGE_TEXT "Мастер установит ${APP_NAME} вместе с mpv, FFmpeg и ffprobe.$\r$\n$\r$\nПлеер будет запускаться в окне терминала из меню «Пуск», с рабочего стола или с панели задач.$\r$\n$\r$\nНажмите «Далее», чтобы продолжить."

!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_LICENSE "${STAGE_DIR}/LICENSE"
!insertmacro MUI_PAGE_COMPONENTS
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES

!define MUI_FINISHPAGE_TITLE "${APP_NAME} установлен"
!define MUI_FINISHPAGE_TEXT "${APP_NAME} ${VERSION} установлен.$\r$\n$\r$\nЗапускайте его из меню «Пуск», с рабочего стола или с панели задач. Откроется окно терминала с плеером.$\r$\n$\r$\nНастройки и кэш хранятся в %APPDATA%\gbonds и сохраняются при обновлении."
!define MUI_FINISHPAGE_RUN "$INSTDIR\gbonds.exe"
!define MUI_FINISHPAGE_RUN_TEXT "Запустить ${APP_NAME} в терминале"
!define MUI_FINISHPAGE_RUN_NOTCHECKED
!define MUI_FINISHPAGE_NOAUTOCLOSE
!insertmacro MUI_PAGE_FINISH

!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "Russian"

Var InstallMode
Var InstalledVersion

LangString DESC_SEC_APP ${LANG_RUSSIAN} "Плеер, mpv, FFmpeg, ffprobe и ярлык в меню «Пуск»."
LangString DESC_SEC_DESKTOP ${LANG_RUSSIAN} "Ярлык Gbonds на рабочем столе."
LangString DESC_SEC_TASKBAR ${LANG_RUSSIAN} "Попробовать закрепить Gbonds на панели задач. Windows может запросить подтверждение."

Function .onInit
  SetShellVarContext current
  ${IfNot} ${AtLeastWin10}
    MessageBox MB_OK|MB_ICONSTOP "${APP_NAME} поддерживает Windows 10 и новее."
    Abort
  ${EndIf}

  ${IfNot} ${RunningX64}
    ${IfNot} ${IsNativeARM64}
      MessageBox MB_OK|MB_ICONSTOP "${APP_NAME} требует 64-битную Windows (x64)."
      Abort
    ${EndIf}
  ${EndIf}

  ReadRegStr $InstalledVersion HKCU "${UNINST_KEY}" "DisplayVersion"
  ${If} $InstalledVersion == ""
    ReadRegStr $InstalledVersion HKLM "${UNINST_KEY}" "DisplayVersion"
  ${EndIf}

  ${If} $InstalledVersion == ""
    StrCpy $InstallMode "install"
  ${Else}
    ${VersionCompare} "$InstalledVersion" "${VERSION}" $R0
    ${If} $R0 == 2
      StrCpy $InstallMode "update"
      ${IfNot} ${Silent}
        MessageBox MB_YESNO|MB_ICONQUESTION "Установлена версия ${APP_NAME} $InstalledVersion.$\r$\n$\r$\nБудет выполнено обновление до ${VERSION}. Настройки и кэш сохранятся. Продолжить?" IDYES update_continue IDNO update_abort
        update_abort:
          Abort
        update_continue:
      ${EndIf}
    ${ElseIf} $R0 == 0
      StrCpy $InstallMode "reinstall"
      ${IfNot} ${Silent}
        MessageBox MB_YESNO|MB_ICONQUESTION "Версия ${APP_NAME} $InstalledVersion уже установлена.$\r$\n$\r$\nПереустановить её?" IDYES reinstall_continue IDNO reinstall_abort
        reinstall_abort:
          Abort
        reinstall_continue:
      ${EndIf}
    ${Else}
      StrCpy $InstallMode "downgrade"
      ${IfNot} ${Silent}
        MessageBox MB_YESNO|MB_ICONEXCLAMATION "Установлена более новая версия ${APP_NAME} $InstalledVersion.$\r$\n$\r$\nУстановить более старую версию ${VERSION} поверх неё?" IDYES downgrade_continue IDNO downgrade_abort
        downgrade_abort:
          Abort
        downgrade_continue:
      ${EndIf}
    ${EndIf}
  ${EndIf}

  ${IfNot} ${Silent}
    nsExec::ExecToStack 'cmd /C tasklist /FI "IMAGENAME eq gbonds.exe" /NH | find /I "gbonds.exe"'
    Pop $0
    Pop $1
    ${If} $0 == 0
      MessageBox MB_YESNO|MB_ICONQUESTION "${APP_NAME} сейчас запущен.$\r$\n$\r$\nЗакрыть его и продолжить установку?" IDYES close_running IDNO stop_install
      close_running:
        nsExec::ExecToStack 'taskkill /IM gbonds.exe /F'
        Pop $0
        Pop $1
        Sleep 400
        Goto running_closed
      stop_install:
        Abort
      running_closed:
    ${EndIf}
  ${EndIf}
FunctionEnd

Section "Gbonds" SEC_APP
  SectionIn RO
  SetShellVarContext current
  SetOutPath "$INSTDIR"
  SetOverwrite on

  File "${STAGE_DIR}/gbonds.exe"
  File "${STAGE_DIR}/mpv.exe"
  File "${STAGE_DIR}/d3dcompiler_43.dll"
  File "${STAGE_DIR}/ffmpeg.exe"
  File "${STAGE_DIR}/ffprobe.exe"
  File "${STAGE_DIR}/gbonds.ico"
  File "${STAGE_DIR}/LICENSE"
  File "${STAGE_DIR}/THIRD-PARTY.md"
  File "${STAGE_DIR}/pin-taskbar.ps1"
  SetOutPath "$INSTDIR\licenses"
  File "${STAGE_DIR}/licenses/*.txt"

  WriteUninstaller "$INSTDIR\uninstall.exe"

  CreateDirectory "$SMPROGRAMS\Gbonds"
  CreateShortCut "$SMPROGRAMS\Gbonds\Gbonds.lnk" "$INSTDIR\gbonds.exe" "" "$INSTDIR\gbonds.ico" 0 SW_SHOWNORMAL "" "Запустить Gbonds в окне терминала"
  CreateShortCut "$SMPROGRAMS\Gbonds\Удалить Gbonds.lnk" "$INSTDIR\uninstall.exe" "" "$INSTDIR\gbonds.ico" 0

  WriteRegStr HKCU "${APP_KEY}" "InstallDir" "$INSTDIR"
  WriteRegStr HKCU "${APP_KEY}" "Version" "${VERSION}"
  WriteRegStr HKCU "${UNINST_KEY}" "DisplayName" "${APP_NAME}"
  WriteRegStr HKCU "${UNINST_KEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNINST_KEY}" "DisplayIcon" "$INSTDIR\gbonds.ico"
  WriteRegStr HKCU "${UNINST_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${UNINST_KEY}" "Publisher" "Gplay666"
  WriteRegStr HKCU "${UNINST_KEY}" "URLInfoAbout" "${APP_URL}"
  WriteRegStr HKCU "${UNINST_KEY}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegStr HKCU "${UNINST_KEY}" "QuietUninstallString" '"$INSTDIR\uninstall.exe" /S'
  WriteRegDWORD HKCU "${UNINST_KEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINST_KEY}" "NoRepair" 1
  ${GetSize} "$INSTDIR" "/S=0K" $0 $1 $2
  WriteRegDWORD HKCU "${UNINST_KEY}" "EstimatedSize" "$0"
SectionEnd

Section "Ярлык на рабочем столе" SEC_DESKTOP
  SetShellVarContext current
  CreateShortCut "$DESKTOP\Gbonds.lnk" "$INSTDIR\gbonds.exe" "" "$INSTDIR\gbonds.ico" 0 SW_SHOWNORMAL "" "Запустить Gbonds в окне терминала"
SectionEnd

Section /o "Закрепить на панели задач" SEC_TASKBAR
  ${IfNot} ${Silent}
    DetailPrint "Пробую закрепить Gbonds на панели задач..."
    nsExec::ExecToStack '"$SYSDIR\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -ExecutionPolicy Bypass -File "$INSTDIR\pin-taskbar.ps1" -Shortcut "$SMPROGRAMS\Gbonds\Gbonds.lnk"'
    Pop $0
    Pop $1
    ${If} $0 != 0
      MessageBox MB_OK|MB_ICONINFORMATION "Windows не разрешил закрепить ярлык автоматически.$\r$\n$\r$\nОткройте меню «Пуск», найдите Gbonds, нажмите правой кнопкой и выберите «Закрепить на панели задач»."
    ${EndIf}
  ${EndIf}
SectionEnd

!insertmacro MUI_FUNCTION_DESCRIPTION_BEGIN
  !insertmacro MUI_DESCRIPTION_TEXT ${SEC_APP} $(DESC_SEC_APP)
  !insertmacro MUI_DESCRIPTION_TEXT ${SEC_DESKTOP} $(DESC_SEC_DESKTOP)
  !insertmacro MUI_DESCRIPTION_TEXT ${SEC_TASKBAR} $(DESC_SEC_TASKBAR)
!insertmacro MUI_FUNCTION_DESCRIPTION_END

Function un.onInit
  SetShellVarContext current
  ${IfNot} ${Silent}
    nsExec::ExecToStack 'cmd /C tasklist /FI "IMAGENAME eq gbonds.exe" /NH | find /I "gbonds.exe"'
    Pop $0
    Pop $1
    ${If} $0 == 0
      MessageBox MB_YESNO|MB_ICONQUESTION "${APP_NAME} сейчас запущен.$\r$\n$\r$\nЗакрыть его и продолжить удаление?" IDYES close_running IDNO stop_uninstall
      close_running:
        nsExec::ExecToStack 'taskkill /IM gbonds.exe /F'
        Pop $0
        Pop $1
        Sleep 400
        Goto running_closed
      stop_uninstall:
        Abort
      running_closed:
    ${EndIf}
  ${EndIf}
FunctionEnd

Section "Uninstall"
  SetShellVarContext current

  Delete "$SMPROGRAMS\Gbonds\Gbonds.lnk"
  Delete "$SMPROGRAMS\Gbonds\Удалить Gbonds.lnk"
  RMDir "$SMPROGRAMS\Gbonds"
  Delete "$DESKTOP\Gbonds.lnk"
  Delete "$APPDATA\Microsoft\Internet Explorer\Quick Launch\User Pinned\TaskBar\Gbonds*.lnk"

  DeleteRegKey HKCU "${UNINST_KEY}"
  DeleteRegKey HKCU "${APP_KEY}"

  RMDir /r "$INSTDIR"

  IfSilent skip_user_data
  MessageBox MB_YESNO|MB_ICONQUESTION "Удалить также настройки, кэш и плейлисты ${APP_NAME}?$\r$\n$\r$\nОни находятся в $APPDATA\gbonds." IDNO skip_user_data
  RMDir /r "$APPDATA\gbonds"
  skip_user_data:
SectionEnd
