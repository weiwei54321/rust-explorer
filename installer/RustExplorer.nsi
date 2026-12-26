; 安裝檔。在專案根目錄執行 makensis installer/RustExplorer.nsi（說明見 README「安裝檔」）。
; 可用的定義：EXE＝要包進去的程式，OUT＝安裝檔的輸出位置。
Unicode true
ManifestDPIAware true
ManifestSupportedOS all
; 不需要系統管理員：裝在使用者自己的資料夾，自動更新才寫得進去
RequestExecutionLevel user
SetCompressor /SOLID lzma

; makensis 會先切到這個檔案所在的資料夾
!cd ".."
!ifndef EXE
  ; Windows 版的 File 指令只認得反斜線（Linux 版兩種都可以）
  !ifdef NSIS_WIN32_MAKENSIS
    !define EXE "target\release\explorer.exe"
  !else
    !define EXE "target/release/explorer.exe"
  !endif
!endif
!searchparse /file "Cargo.toml" 'version = "' VERSION '"'
; 避免把舊的編譯結果包進新版
!getdllversion "${EXE}" EXE_
!if "${EXE_1}.${EXE_2}.${EXE_3}" != "${VERSION}"
  !error "${EXE} is ${EXE_1}.${EXE_2}.${EXE_3} but Cargo.toml says ${VERSION}: run cargo build --release first"
!endif
!ifndef OUT
  !define OUT "target/RustExplorer-${VERSION}-setup.exe"
!endif

!include MUI2.nsh
!include LogicLib.nsh
!include Sections.nsh
!include WinVer.nsh
!include WordFunc.nsh
!include x64.nsh

!define APP "RustExplorer"
!define SITE "https://github.com/weiwei54321/rust-explorer"
; src/backend/update.rs 也會用到這個機碼，更新後要改裡面的版本
!define UNKEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APP}"
!define DATA "$APPDATA\${APP}"

Name "${APP}"
OutFile "${OUT}"
InstallDir "$LOCALAPPDATA\Programs\${APP}"
BrandingText "${APP} ${VERSION}"
ShowInstDetails nevershow
ShowUninstDetails nevershow

; 結束代碼：0 完成，1 使用者取消，2 沒有完成（程式還開著、版本較舊、會蓋掉別人的檔案、無法還原檔案總管）

Var Installed ; 已經裝過時是 1

!define MUI_ICON "assets/icon.ico"
!define MUI_UNICON "assets/icon.ico"
!define MUI_WELCOMEFINISHPAGE_BITMAP "installer\side.bmp"
!define MUI_ABORTWARNING
!define MUI_COMPONENTSPAGE_SMALLDESC
!define MUI_LANGDLL_INFO "Language / 語言 / 语言 / 言語 / 언어"
!define MUI_LANGDLL_REGISTRY_ROOT HKCU
!define MUI_LANGDLL_REGISTRY_KEY "${UNKEY}"
!define MUI_LANGDLL_REGISTRY_VALUENAME "InstallerLanguage"
!define MUI_WELCOMEPAGE_TEXT "$(Welcome)"
!define MUI_FINISHPAGE_TITLE "$(FinishTitle)"
!define MUI_FINISHPAGE_TEXT "$(Finish)"
!define MUI_FINISHPAGE_RUN "$INSTDIR\explorer.exe"

!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_COMPONENTS
!define MUI_PAGE_CUSTOMFUNCTION_PRE SkipIfInstalled
!define MUI_PAGE_CUSTOMFUNCTION_LEAVE CheckFolder
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH

!insertmacro MUI_UNPAGE_COMPONENTS
!insertmacro MUI_UNPAGE_INSTFILES

; 第一個是沒有對應語言時用的
!insertmacro MUI_LANGUAGE "English"
!insertmacro MUI_LANGUAGE "TradChinese"
!insertmacro MUI_LANGUAGE "SimpChinese"
!insertmacro MUI_LANGUAGE "Japanese"
!insertmacro MUI_LANGUAGE "Korean"
!include "installer\strings.nsh"
!insertmacro MUI_RESERVEFILE_LANGDLL

VIProductVersion "${VERSION}.0"
!macro VersionInfo LANG
  VIAddVersionKey /LANG=${LANG} "ProductName" "${APP}"
  VIAddVersionKey /LANG=${LANG} "FileDescription" "${APP} Setup"
  VIAddVersionKey /LANG=${LANG} "FileVersion" "${VERSION}"
  VIAddVersionKey /LANG=${LANG} "ProductVersion" "${VERSION}"
  VIAddVersionKey /LANG=${LANG} "LegalCopyright" "GNU AGPL v3"
!macroend
!insertmacro VersionInfo ${LANG_ENGLISH}
!insertmacro VersionInfo ${LANG_TRADCHINESE}
!insertmacro VersionInfo ${LANG_SIMPCHINESE}
!insertmacro VersionInfo ${LANG_JAPANESE}
!insertmacro VersionInfo ${LANG_KOREAN}

; ───────────── 安裝和解除安裝共用 ─────────────

; 檔案正在執行時不能以寫入方式開啟。只看安裝資料夾裡的那個檔案，不看程式名稱：
; Windows 的檔案總管也叫 explorer.exe，絕對不能去找或結束同名的程式。
!macro IsRunning FILE RESULT
  System::Call 'kernel32::CreateFileW(w "${FILE}", i 0x40000000, i 7, p 0, i 3, i 0, p 0) p.r8 ?e'
  Pop $9
  ${If} $8 P<> -1
    System::Call 'kernel32::CloseHandle(p r8)'
    StrCpy ${RESULT} 0
  ${ElseIf} $9 = 32
    StrCpy ${RESULT} 1
  ${Else}
    StrCpy ${RESULT} 0
  ${EndIf}
!macroend

!macro Shared UN
; 對每個更新換下來的 explorer.old-數字.exe（見 update.rs 的 original）做事；$R0 傳入 delete 或 check
; check 時，還有任何一個在執行就在 $R1 放 1
Function ${UN}OldFiles
  FindFirst $0 $1 "$INSTDIR\explorer.old-*.exe"
  ${DoWhile} $1 != ""
    StrCpy $2 $1 -4 13
    IntOp $3 $2 + 0
    ${If} $2 S== $3
      ${If} $R0 == "delete"
        Delete "$INSTDIR\$1"
      ${Else}
        !insertmacro IsRunning "$INSTDIR\$1" $4
        ${If} $4 = 1
          StrCpy $R1 1
        ${EndIf}
      ${EndIf}
    ${EndIf}
    FindNext $0 $1
  ${Loop}
  FindClose $0
FunctionEnd

; 還開著就請使用者自己關，不替他結束程式
Function ${UN}WaitClosed
  retry:
    StrCpy $R0 "check"
    !insertmacro IsRunning "$INSTDIR\explorer.exe" $R1
    Call ${UN}OldFiles
    ${If} $R1 = 1
      MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "$(Running)" /SD IDCANCEL IDRETRY retry
      Abort "$(NotDone)"
    ${EndIf}
FunctionEnd
!macroend
!insertmacro Shared ""
!insertmacro Shared "un."

; ───────────── 安裝 ─────────────

Section "$(SecProgram)" SecProgram
  SectionIn RO
  Call WaitClosed

  SetOutPath "$INSTDIR"
  ; 先放好再換上，空間不足或中途斷電時原本的程式還在
  ClearErrors
  File "/oname=explorer.exe.new" "${EXE}"
  ${IfNot} ${Errors}
    Delete "$INSTDIR\explorer.exe"
    Rename "$INSTDIR\explorer.exe.new" "$INSTDIR\explorer.exe"
  ${EndIf}
  ${If} ${Errors}
    Delete "$INSTDIR\explorer.exe.new"
    MessageBox MB_OK|MB_ICONSTOP "$(CannotWrite)" /SD IDOK
    Abort "$(NotDone)"
  ${EndIf}
  StrCpy $R0 "delete"
  Call OldFiles

  ; 這裡每加一個檔案，解除安裝和 CheckConflict 也要跟著加
  File "README.md"
  File "/oname=LICENSE.txt" "LICENSE"
  SetOutPath "$INSTDIR\docs"
  File "docs\PLUGINS.md"
  File "docs\PLUGINS-REFERENCE.md"
  SetOutPath "$INSTDIR\examples\plugins"
  File "examples\plugins\add-date.rhai"
  File "examples\plugins\add-prefix.rhai"
  File "examples\plugins\backup.rhai"
  File "examples\plugins\clean-temp.rhai"
  File "examples\plugins\copy-names.rhai"
  File "examples\plugins\folder-summary.rhai"
  File "examples\plugins\night-look.rhai"
  File "examples\plugins\number-files.rhai"
  File "examples\plugins\rotate-images.rhai"
  File "examples\plugins\search-web.rhai"
  File "examples\plugins\selection-summary.rhai"
  File "examples\plugins\shrink-images.rhai"
  File "examples\plugins\sort-by-type.rhai"
  File "examples\plugins\text-stats.rhai"
  File "examples\plugins\tidy-new-files.rhai"
  File "examples\plugins\trim-lines.rhai"
  File "examples\plugins\weather.rhai"
  File "examples\plugins\wikipedia.rhai"
  SetOutPath "$INSTDIR"

  WriteUninstaller "$INSTDIR\uninstall.exe"
  WriteRegStr HKCU "${UNKEY}" "DisplayName" "${APP}"
  WriteRegStr HKCU "${UNKEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNKEY}" "DisplayIcon" "$INSTDIR\explorer.exe"
  WriteRegStr HKCU "${UNKEY}" "Publisher" "weiwei54321"
  WriteRegStr HKCU "${UNKEY}" "URLInfoAbout" "${SITE}"
  WriteRegStr HKCU "${UNKEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${UNKEY}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegStr HKCU "${UNKEY}" "QuietUninstallString" '"$INSTDIR\uninstall.exe" /S'
  WriteRegStr HKCU "${UNKEY}" "InstallerLanguage" "$LANGUAGE"
  WriteRegDWORD HKCU "${UNKEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNKEY}" "NoRepair" 1
  SectionGetSize ${SecProgram} $0
  WriteRegDWORD HKCU "${UNKEY}" "EstimatedSize" $0
SectionEnd

Section "$(SecStart)" SecStart
  CreateShortcut "$SMPROGRAMS\${APP}.lnk" "$INSTDIR\explorer.exe"
SectionEnd

Section "$(SecDesktop)" SecDesktop
  CreateShortcut "$DESKTOP\${APP}.lnk" "$INSTDIR\explorer.exe"
SectionEnd

!insertmacro MUI_FUNCTION_DESCRIPTION_BEGIN
  !insertmacro MUI_DESCRIPTION_TEXT ${SecProgram} "$(DescProgram)"
  !insertmacro MUI_DESCRIPTION_TEXT ${SecStart} "$(DescStart)"
  !insertmacro MUI_DESCRIPTION_TEXT ${SecDesktop} "$(DescDesktop)"
!insertmacro MUI_FUNCTION_DESCRIPTION_END

Function .onInit
  !insertmacro MUI_LANGDLL_DISPLAY
  ${IfNot} ${RunningX64}
  ${OrIfNot} ${AtLeastWin10}
    MessageBox MB_OK|MB_ICONSTOP "$(NeedWin10)" /SD IDOK
    Call Fail
  ${EndIf}

  ReadRegStr $0 HKCU "${UNKEY}" "InstallLocation"
  ${If} $0 != ""
  ${AndIf} ${FileExists} "$0\uninstall.exe"
    ; 升級一定裝在原本的地方，不然舊的那份會沒有解除安裝的紀錄
    StrCpy $INSTDIR $0
    StrCpy $Installed 1
    ; 看檔案本身的版本：自動更新過的話，登錄裡的可能比較舊
    ClearErrors
    GetDLLVersion "$INSTDIR\explorer.exe" $1 $2
    ${IfNot} ${Errors}
      IntOp $3 $1 >> 16
      IntOp $3 $3 & 0xFFFF
      IntOp $4 $1 & 0xFFFF
      IntOp $5 $2 >> 16
      IntOp $5 $5 & 0xFFFF
      StrCpy $R2 "$3.$4.$5"
      ${VersionCompare} "$R2" "${VERSION}" $6
      ${If} $6 = 1
        MessageBox MB_YESNO|MB_DEFBUTTON2|MB_ICONEXCLAMATION "$(Newer)" /SD IDNO IDYES older
        Call Fail
        older:
      ${EndIf}
    ${EndIf}
    ; 使用者刪掉的捷徑，升級時不要又放回去
    ${IfNot} ${FileExists} "$SMPROGRAMS\${APP}.lnk"
      !insertmacro UnselectSection ${SecStart}
    ${EndIf}
    ${IfNot} ${FileExists} "$DESKTOP\${APP}.lnk"
      !insertmacro UnselectSection ${SecDesktop}
    ${EndIf}
  ${EndIf}
  ${If} ${Silent}
    Call CheckFolder
  ${EndIf}
FunctionEnd

Function Fail
  SetErrorLevel 2
  Quit
FunctionEnd

Function SkipIfInstalled
  ${If} $Installed = 1
    Abort
  ${EndIf}
FunctionEnd

; 資料夾頁按「安裝」時；靜默安裝時由 .onInit 呼叫，不合適就結束
Function CheckFolder
  ${If} $Installed = 1
    Return
  ${EndIf}
  ; 絕不能碰到 Windows 自己的 explorer.exe
  StrLen $0 "$WINDIR"
  StrCpy $1 "$INSTDIR\" $0
  StrCpy $2 "$INSTDIR\" 1 $0
  ${If} $1 == "$WINDIR"
  ${AndIf} $2 == "\"
    MessageBox MB_OK|MB_ICONSTOP "$(CannotWrite)" /SD IDOK
    Goto refuse
  ${EndIf}
  ClearErrors
  CreateDirectory "$INSTDIR"
  GetTempFileName $0 "$INSTDIR"
  ${If} ${Errors}
    MessageBox MB_OK|MB_ICONSTOP "$(CannotWrite)" /SD IDOK
    Goto refuse
  ${EndIf}
  Delete $0
  Call CheckConflict
  ${If} $R3 != ""
    MessageBox MB_YESNO|MB_DEFBUTTON2|MB_ICONEXCLAMATION "$(Conflict)" /SD IDNO IDYES accept
    Goto refuse
  ${EndIf}
  accept:
  Return
  refuse:
  ${If} ${Silent}
    Call Fail
  ${EndIf}
  Abort
FunctionEnd

; 不是我們裝的資料夾裡如果有同名檔案，會被蓋掉，解除安裝時也會刪掉。$R3 是第一個找到的
Function CheckConflict
  StrCpy $R3 ""
  !macro Conflict PATH
    ${If} ${FileExists} "$INSTDIR\${PATH}"
      StrCpy $R3 "${PATH}"
      Return
    ${EndIf}
  !macroend
  !insertmacro Conflict "explorer.exe"
  !insertmacro Conflict "explorer.exe.new"
  !insertmacro Conflict "uninstall.exe"
  !insertmacro Conflict "README.md"
  !insertmacro Conflict "LICENSE.txt"
  !insertmacro Conflict "docs\PLUGINS.md"
  !insertmacro Conflict "docs\PLUGINS-REFERENCE.md"
  !insertmacro Conflict "examples\plugins\add-date.rhai"
  !insertmacro Conflict "examples\plugins\add-prefix.rhai"
  !insertmacro Conflict "examples\plugins\backup.rhai"
  !insertmacro Conflict "examples\plugins\clean-temp.rhai"
  !insertmacro Conflict "examples\plugins\copy-names.rhai"
  !insertmacro Conflict "examples\plugins\folder-summary.rhai"
  !insertmacro Conflict "examples\plugins\night-look.rhai"
  !insertmacro Conflict "examples\plugins\number-files.rhai"
  !insertmacro Conflict "examples\plugins\rotate-images.rhai"
  !insertmacro Conflict "examples\plugins\search-web.rhai"
  !insertmacro Conflict "examples\plugins\selection-summary.rhai"
  !insertmacro Conflict "examples\plugins\shrink-images.rhai"
  !insertmacro Conflict "examples\plugins\sort-by-type.rhai"
  !insertmacro Conflict "examples\plugins\text-stats.rhai"
  !insertmacro Conflict "examples\plugins\tidy-new-files.rhai"
  !insertmacro Conflict "examples\plugins\trim-lines.rhai"
  !insertmacro Conflict "examples\plugins\weather.rhai"
  !insertmacro Conflict "examples\plugins\wikipedia.rhai"
FunctionEnd

; ───────────── 解除安裝 ─────────────

Section "un.$(SecProgram)" UnProgram
  SectionIn RO
  Call un.WaitClosed

  ; 取代檔案總管和自動啟動的登錄要由程式自己還原，所以在刪檔之前做。沒有成功就停下，不然會打不開資料夾
  ${IfNot} ${FileExists} "$INSTDIR\explorer.exe"
    MessageBox MB_OK|MB_ICONSTOP "$(NoProgram)" /SD IDOK
    Abort "$(NotDone)"
  ${EndIf}
  nsExec::Exec /TIMEOUT=60000 '"$INSTDIR\explorer.exe" --restore-explorer'
  Pop $0
  ${If} $0 != "0"
    MessageBox MB_OK|MB_ICONSTOP "$(NotRestored)" /SD IDOK
    Abort "$(NotDone)"
  ${EndIf}
  ; 還原期間可能又被打開
  Call un.WaitClosed

  ; 逐一刪除自己放的檔案。安裝位置可以自己選，絕不能遞迴刪除整個資料夾
  ClearErrors
  Delete "$INSTDIR\explorer.exe"
  ${If} ${Errors}
    MessageBox MB_OK|MB_ICONSTOP "$(CannotWrite)" /SD IDOK
    Abort "$(NotDone)"
  ${EndIf}
  Delete "$INSTDIR\explorer.exe.new"
  StrCpy $R0 "delete"
  Call un.OldFiles
  Delete "$INSTDIR\README.md"
  Delete "$INSTDIR\LICENSE.txt"
  Delete "$INSTDIR\docs\PLUGINS.md"
  Delete "$INSTDIR\docs\PLUGINS-REFERENCE.md"
  Delete "$INSTDIR\examples\plugins\add-date.rhai"
  Delete "$INSTDIR\examples\plugins\add-prefix.rhai"
  Delete "$INSTDIR\examples\plugins\backup.rhai"
  Delete "$INSTDIR\examples\plugins\clean-temp.rhai"
  Delete "$INSTDIR\examples\plugins\copy-names.rhai"
  Delete "$INSTDIR\examples\plugins\folder-summary.rhai"
  Delete "$INSTDIR\examples\plugins\night-look.rhai"
  Delete "$INSTDIR\examples\plugins\number-files.rhai"
  Delete "$INSTDIR\examples\plugins\rotate-images.rhai"
  Delete "$INSTDIR\examples\plugins\search-web.rhai"
  Delete "$INSTDIR\examples\plugins\selection-summary.rhai"
  Delete "$INSTDIR\examples\plugins\shrink-images.rhai"
  Delete "$INSTDIR\examples\plugins\sort-by-type.rhai"
  Delete "$INSTDIR\examples\plugins\text-stats.rhai"
  Delete "$INSTDIR\examples\plugins\tidy-new-files.rhai"
  Delete "$INSTDIR\examples\plugins\trim-lines.rhai"
  Delete "$INSTDIR\examples\plugins\weather.rhai"
  Delete "$INSTDIR\examples\plugins\wikipedia.rhai"
  Delete "$INSTDIR\uninstall.exe"
  ; 沒有 /r：裡面還有別的檔案時不會刪
  RMDir "$INSTDIR\examples\plugins"
  RMDir "$INSTDIR\examples"
  RMDir "$INSTDIR\docs"
  RMDir "$INSTDIR"

  Delete "$SMPROGRAMS\${APP}.lnk"
  Delete "$DESKTOP\${APP}.lnk"
  DeleteRegKey HKCU "${UNKEY}"
SectionEnd

Section /o "un.$(SecData)" UnData
  ; 程式自己的資料夾，位置固定，而且使用者特別勾選了才會刪
  RMDir /r "${DATA}"
SectionEnd

!insertmacro MUI_UNFUNCTION_DESCRIPTION_BEGIN
  !insertmacro MUI_DESCRIPTION_TEXT ${UnProgram} "$(DescUnProgram)"
  !insertmacro MUI_DESCRIPTION_TEXT ${UnData} "$(DescUnData)"
!insertmacro MUI_UNFUNCTION_DESCRIPTION_END

Function un.onInit
  !insertmacro MUI_UNGETLANGUAGE
FunctionEnd
