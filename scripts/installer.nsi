; Craftools NSIS 安装脚本（单用户安装，无需管理员权限）
; 构建：makensis /DVERSION=0.1.0 scripts\installer.nsi
; 或：pwsh -NoProfile -File .\scripts\build-installer.ps1
; 安装/卸载前自动结束运行中的 Craftools.exe，安装完成后自动启动。

Unicode true

!ifndef VERSION
  !define VERSION "0.1.0"
!endif
!ifndef ARCH
  !define ARCH "x64"
!endif

!define APPNAME "Craftools"
!define APPNAMEWITHVERSION "Craftools v${VERSION}"
!define EXE_NAME "Craftools.exe"
!define REG_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\Craftools"
!define DEFAULT_DIR "$LOCALAPPDATA\Programs\Craftools"
!define PROJECT_ROOT "${__FILEDIR__}\.."
!ifndef EXE_SOURCE
  !define EXE_SOURCE "${PROJECT_ROOT}\dist\${EXE_NAME}"
!endif
!ifndef OUT_DIR
  !define OUT_DIR "${PROJECT_ROOT}\Output"
!endif

Name "${APPNAMEWITHVERSION}"
OutFile "${OUT_DIR}\Craftools-v${VERSION}-win-${ARCH}-setup.exe"
InstallDir "${DEFAULT_DIR}"
InstallDirRegKey HKCU "${REG_KEY}" "InstallLocation"
RequestExecutionLevel user
SetCompressor /SOLID lzma
BrandingText "${APPNAMEWITHVERSION}"
ShowInstDetails show
ShowUninstDetails show

!include "MUI2.nsh"
!include "FileFunc.nsh"
!include "LogicLib.nsh"

!define MUI_ABORTWARNING
!define MUI_WELCOMEPAGE_TITLE "${APPNAMEWITHVERSION} 安装向导"
!define MUI_WELCOMEPAGE_TEXT "欢迎安装 ${APPNAMEWITHVERSION}：`秒搜、预览、截图/贴图、录屏` 的 Windows 原生效率工具。$\r$\n$\r$\n安装无需管理员权限，程序与配置均保存在当前用户目录下。若 ${APPNAME} 正在运行，安装程序将自动结束它。"
!define MUI_DIRECTORYPAGE_TEXT_TOP "请选择安装目录（建议保持默认，单用户安装无需管理员权限）："
!define MUI_FINISHPAGE_TITLE "安装完成"
!define MUI_FINISHPAGE_TEXT "${APPNAMEWITHVERSION} 已安装完成并自动启动。$\r$\n$\r$\n首次启动会自动建立文件索引（全盘约需数秒），随后可通过 Alt+Space 呼出搜索启动器。"

!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_LICENSE "${PROJECT_ROOT}\LICENSE"
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH

!define MUI_UNCONFIRMPAGE_TEXT_TOP "将从本机卸载 ${APPNAMEWITHVERSION}。$\r$\n用户配置、笔记与书签会始终保留，重装或升级后可继续使用。"
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES

!insertmacro MUI_LANGUAGE "SimpChinese"

; 结束正在运行的 Craftools.exe，避免覆盖锁定中的文件。
; 安装与卸载段使用不同命名空间，故用宏生成两份。
!macro KillRunningFunc PREFIX
Function ${PREFIX}KillRunning
  ; 无进程时 taskkill 返回非 0 并输出本地化提示，直接忽略。
  nsExec::ExecToStack 'taskkill /F /IM "${EXE_NAME}"'
  Pop $0
  Pop $1
  ; 等待进程退出以释放 exe 文件锁，最多约 2 秒。
  StrCpy $2 0
wait_loop:
  nsExec::ExecToStack 'tasklist /FI "IMAGENAME eq ${EXE_NAME}" /NH /FO CSV'
  Pop $0
  Pop $1
  ; tasklist /FO CSV 在进程存在时行首为 "<EXE_NAME>"，否则为本地化的 INFO/信息提示。
  StrCpy $3 $1 13
  StrCmp $3 '"${EXE_NAME}"' 0 wait_done
  IntOp $2 $2 + 1
  IntCmp $2 10 wait_done 0 0
  Sleep 200
  Goto wait_loop
wait_done:
FunctionEnd
!macroend
!insertmacro KillRunningFunc ""
!insertmacro KillRunningFunc "un."

Section "安装 ${APPNAME}" SecInstall
  Call KillRunning
  SetOutPath "$INSTDIR"

  File "${EXE_SOURCE}"
  File "${PROJECT_ROOT}\README.md"
  File "${PROJECT_ROOT}\LICENSE"

  WriteUninstaller "$INSTDIR\Uninstall.exe"

  ; 开始菜单与桌面快捷方式
  CreateDirectory "$SMPROGRAMS\${APPNAME}"
  CreateShortCut "$SMPROGRAMS\${APPNAME}\${APPNAME}.lnk" "$INSTDIR\${EXE_NAME}" "" "$INSTDIR\${EXE_NAME}" 0
  CreateShortCut "$SMPROGRAMS\${APPNAME}\卸载 ${APPNAME}.lnk" "$INSTDIR\Uninstall.exe"
  CreateShortCut "$DESKTOP\${APPNAME}.lnk" "$INSTDIR\${EXE_NAME}" "" "$INSTDIR\${EXE_NAME}" 0

  ; 程序卸载信息（仅 HKCU，不需要管理员权限）
  WriteRegStr HKCU "${REG_KEY}" "DisplayName" "${APPNAMEWITHVERSION}"
  WriteRegStr HKCU "${REG_KEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${REG_KEY}" "Publisher" "Kris"
  WriteRegStr HKCU "${REG_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${REG_KEY}" "UninstallString" '"$INSTDIR\Uninstall.exe"'
  WriteRegStr HKCU "${REG_KEY}" "QuietUninstallString" '"$INSTDIR\Uninstall.exe" /S'
  WriteRegStr HKCU "${REG_KEY}" "DisplayIcon" "$INSTDIR\${EXE_NAME},0"
  WriteRegDWORD HKCU "${REG_KEY}" "NoModify" 1
  WriteRegDWORD HKCU "${REG_KEY}" "NoRepair" 1
  ${GetSize} "$INSTDIR" "/S=0K" $0 $1 $2
  WriteRegDWORD HKCU "${REG_KEY}" "EstimatedSize" $0

  ; 安装完成后自动启动（Exec 不等待进程退出；静默安装 /S 同样生效）。
  Exec '"$INSTDIR\${EXE_NAME}"'
SectionEnd

; NSIS 规定卸载段名必须以 "Uninstall" 开头，否则会被编译进安装流程。
Section "Uninstall"
  Call un.KillRunning
  Delete "$INSTDIR\${EXE_NAME}"
  Delete "$INSTDIR\README.md"
  Delete "$INSTDIR\LICENSE"
  Delete "$INSTDIR\Uninstall.exe"

  Delete "$SMPROGRAMS\${APPNAME}\${APPNAME}.lnk"
  Delete "$SMPROGRAMS\${APPNAME}\卸载 ${APPNAME}.lnk"
  Delete "$DESKTOP\${APPNAME}.lnk"
  RMDir "$SMPROGRAMS\${APPNAME}"
  RMDir "$INSTDIR"
  DeleteRegKey HKCU "${REG_KEY}"

  MessageBox MB_YESNO|MB_ICONQUESTION "是否删除搜索索引、组件包与日志缓存？$\r$\n用户配置、笔记与书签（%LOCALAPPDATA%\Craftools\config 与 notes.json）始终保留，重装/升级不会丢失。" /SD IDNO IDNO done
  RMDir /r "$LOCALAPPDATA\Craftools\index"
  RMDir /r "$LOCALAPPDATA\Craftools\packs"
  RMDir /r "$LOCALAPPDATA\Craftools\logs"
  RMDir /r "$LOCALAPPDATA\Craftools\update"
done:
SectionEnd
