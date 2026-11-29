@echo off
rem VIctory-NVIDIA-RT launcher for AMD and Intel cards: PLAY.cmd's counterpart for a card without NVIDIA's features.
rem Put this file and victory.exe next to your own game_scarlett_master.exe. ASCII only.
rem   LaunchAMD.bat        menu (Enter on the first screen starts with your last choices)
rem   LaunchAMD.bat last   start with your last choices, no questions
rem DLSS, Ray Reconstruction, NVIDIA frame generation and Reflex are always off here, and no NVIDIA file is
rem asked for or downloaded. The game's own upscaling runs. Choices are kept in launcher-amd-last.cmd, not in
rem PLAY.cmd's file, so the two launchers never disturb each other.
setlocal EnableDelayedExpansion
set "VX=%~dp0victory.exe"
set "HOME_V=%LOCALAPPDATA%\victory"
rem victory.exe keeps its settings, logs and caches in VICTORY_HOME when it is set
if defined VICTORY_HOME set "HOME_V=%VICTORY_HOME%"
set "LAST=%HOME_V%\launcher-amd-last.cmd"
rem the F1 menu's own file: its rows this launcher also asks are taken over
rem from it below, and its NVIDIA rows are taken out of it before a start
set "SETS=%HOME_V%\victory-settings.txt"
if not exist "%VX%" (
  echo victory.exe not found next to this file: %VX%
  pause & exit /b 1
)
if not exist "%~dp0game_scarlett_master.exe" (
  echo game_scarlett_master.exe not found next to this file.
  echo Put LaunchAMD.bat and victory.exe into the folder of your own dump of the game.
  pause & exit /b 1
)

rem ---- Windows 10: Microsoft's D3D12 Agility SDK ----
rem Windows 10's own D3D12 stops at shader model 6.5 and the game needs 6.6.
rem victory.exe loads Microsoft's newer runtime from a D3D12 folder next to it;
rem victory-win10.exe, where it is there too, is started in its place.
set "HERE=%~dp0"
set "WINBUILD=0"
for /f "tokens=2 delims=[]" %%V in ('ver') do for /f "tokens=4 delims=. " %%B in ("%%V") do set "WINBUILD=%%B"
if %WINBUILD% GTR 0 if %WINBUILD% LSS 22000 call :win10

rem ---- defaults (the recommended start) ----
set "C_CONSOLE=x"
set "C_RES=1440"
set "C_WIDE="
rem frame generation: off, or fsr4 (AMD FSR 4, 2x, experimental, Series X only)
set "C_FG=off"
set "C_HDR=0"
set "C_HDRW=203"
set "C_FPS=1000"
set "C_FAST=1"
rem the game's own ray tracing, emulated (VICTORY_RT_NATIVE); the RTX cores' modes are NVIDIA only and not offered
set "C_RT=0"
set "C_UI=band"
set "C_WIN=full"
if exist "%LAST%" call "%LAST%"
rem what was changed in the F1 menu since goes over the last choices, so its
rem "SAVED. APPLIES AT THE NEXT START" holds through this launcher too
if exist "%SETS%" call :fromf1
rem a file edited by hand may hold a value this launcher or victory.exe
rem refuses: those are put right before anything is shown
call :valid

if /i "%~1"=="last" goto :go

rem what :valid said stays on the screen above the summary
if not defined V_SAID cls
echo ============================================================
echo   VIctory-NVIDIA-RT   AMD and Intel cards
echo ============================================================
call :show
echo.
echo   Enter  start with these
echo   C      change them
echo.
set "A="
set /p A=Choice [Enter]:
if /i not "%A%"=="C" goto :go

rem ---- 1. resolution ----
cls
echo 1/8  Resolution (output)
echo   1. 2560x1440  16:9                        (recommended)
echo   2. 1920x1080 rendered, upscaled to 2560x1440
echo   3. 3840x2160  16:9  (4K)
echo   4. 5120x1440  32:9  super ultrawide
echo   5. 3440x1440  21:9  ultrawide
echo   6. other width, 1440 high (2560 to 7680, in steps of 8)
set "A="
set /p A=Choice [1]:
if "%A%"=="" set A=1
set "C_WIDE="
if "%A%"=="1" set "C_RES=1440"
if "%A%"=="2" set "C_RES=1080to1440"
if "%A%"=="3" set "C_RES=4k"
if "%A%"=="4" set "C_RES=wide"
rem victory.exe's own name for 3440x1440; the F1 menu then shows that size
if "%A%"=="5" set "C_RES=ultrawide"
if "%A%"=="6" (
  set "C_RES=1440"
  set "C_W="
  set /p C_W=Width, for example 3840:
)
if "%A%"=="6" set "C_WIDE=!C_W!x1440"

rem ---- 2. window ----
cls
echo 2/8  Window
echo   1. Fullscreen, no border   (recommended; fills the whole screen)
echo   2. In a window
set "A="
set /p A=Choice [1]:
set "C_WIN=full"
if "%A%"=="2" set "C_WIN=window"

rem ---- 3. console profile ----
cls
echo 3/8  Console profile
echo   1. Series X   (default: the full-detail profile)
echo   2. Series S   (only for weaker cards: 1280x720 inside, much softer)
set "A="
set /p A=Choice [1]:
set "C_CONSOLE=x"
if "%A%"=="2" set "C_CONSOLE=s"

rem ---- 4. frame generation ----
cls
echo 4/8  Frame generation   (Series X only)
echo   The game's own upscaling runs: DLSS is off here, and AMD FSR 3 frame generation
echo   needs DLSS, so it is not offered.
echo   1. Off   (recommended)
echo   2. AMD FSR 4, 2x   (EXPERIMENTAL: with the PC FidelityFX upscaler. Needs AMD's three
echo      FidelityFX files in one folder: "victory.exe get-fsr" fetches two of them into
echo      %%LOCALAPPDATA%%\victory\amd-fidelityfx; the upscaler's file,
echo      amd_fidelityfx_upscaler_dx12.dll, goes into that same folder from AMD's own SDK)
set "A="
set /p A=Choice [1]:
set "C_FG=off"
if "%A%"=="2" set "C_FG=fsr4"

rem ---- 5. HDR ----
cls
echo 5/8  HDR10   (turn Windows HDR on first)
echo   1. Off
echo   2. On
set "A="
set /p A=Choice [1]:
set "C_HDR=0"
if "%A%"=="2" set "C_HDR=1"
if "%C_HDR%"=="1" call :hdrwhite

rem ---- 6. frame rate cap ----
cls
echo 6/8  Frame rate cap
echo   1. None        (recommended)
echo   2. 30   (the game's own rate)
echo   3. 60
echo   4. 120
echo   5. 144
echo   6. other
set "A="
set /p A=Choice [1]:
set "C_FPS=1000"
if "%A%"=="2" set "C_FPS=30"
if "%A%"=="3" set "C_FPS=60"
if "%A%"=="4" set "C_FPS=120"
if "%A%"=="5" set "C_FPS=144"
if "%A%"=="6" set /p C_FPS=Frames a second, 1 to 1000:

rem ---- 7. interface on wide screens ----
cls
echo 7/8  Menus and interface on ultrawide screens   (16:9 screens: no difference)
echo   1. Kept 16:9 in the middle, black bars   (recommended)
echo   2. Stretched over the whole width
set "A="
set /p A=Choice [1]:
set "C_UI=band"
if "%A%"=="2" set "C_UI=stretch"

rem ---- 8. speed and experiments ----
cls
echo 8/8  Speed settings
echo   1. Fast: pipelines from pieces, parallel submitting thread   (recommended)
echo   2. Plain: only the sampler tables, none of the fast switches
echo   3. Fast + the game's own ray tracing, emulated   (EXPERIMENTAL, slow)
echo   The RTX cores' ray tracing modes need an NVIDIA card and are not offered.
set "A="
set /p A=Choice [1]:
set "C_FAST=1" & set "C_RT=0"
if "%A%"=="2" set "C_FAST=0"
if "%A%"=="3" set "C_RT=1"

rem a typed width or cap is checked before it is saved or started
call :valid

:go
rem ---- remember the choices ----
rem also on Enter and "last": what was taken over from F1 is kept here once
rem F1's own lines are dropped below
if not exist "%HOME_V%" mkdir "%HOME_V%" >nul 2>nul
(
  echo set "C_CONSOLE=%C_CONSOLE%"
  echo set "C_RES=%C_RES%"
  echo set "C_WIDE=%C_WIDE%"
  echo set "C_FG=%C_FG%"
  echo set "C_HDR=%C_HDR%"
  echo set "C_HDRW=%C_HDRW%"
  echo set "C_FPS=%C_FPS%"
  echo set "C_FAST=%C_FAST%"
  echo set "C_RT=%C_RT%"
  echo set "C_UI=%C_UI%"
  echo set "C_WIN=%C_WIN%"
) > "%LAST%" 2>nul

rem ---- build the command ----
rem --dlss off: the game's own upscaling. With it victory.exe plans no DLSS, so it
rem asks for no NVIDIA file. Ray Reconstruction, DLSS frame generation and Reflex
rem get no switch at all.
set "ARGS=--res %C_RES% --dlss off --fps %C_FPS%"
if "%C_CONSOLE%"=="s" set "ARGS=!ARGS! --series-s"
rem AMD FSR 4 frame generation: Series X only (run.rs takes the PC upscaler on Series X),
rem and only where the three AMD files are found; else this start has none
set "FFX_NOTE="
if "%C_FG%"=="fsr4" if "%C_CONSOLE%"=="x" call :ffxcheck
if "%C_FG%"=="fsr4" if "%C_CONSOLE%"=="x" if not defined FFX_NOTE set "ARGS=!ARGS! --fg-type fsr4 --framegen 2"
if not "%C_WIDE%"=="" set "ARGS=!ARGS! --set VICTORY_DISPLAY_WIDE=%C_WIDE%"
rem HDR and fullscreen are on only for 1; off is no switch at all (the strip
rem below takes both out of the F1 file too), and F1 then shows OFF, not 0
set "A=%C_HDRW%"
call :hdrnits
rem (203 is the default white: not passed, so the log names it as the default)
if "%C_HDR%"=="1" set "ARGS=!ARGS! --hdr"
if "%C_HDR%"=="1" if not "%C_HDRW%"=="203" set "ARGS=!ARGS! --hdr-white %C_HDRW%"
if "%C_UI%"=="stretch" set "ARGS=!ARGS! --set VICTORY_UI_LETTERBOX=0"
if "%C_WIN%"=="full" set "ARGS=!ARGS! --set VICTORY_FULLSCREEN=1"
if "%C_RT%"=="1" set "ARGS=!ARGS! --set VICTORY_RT_NATIVE=1"
rem the stages' samplers as tables, so every pipeline can be kept in and
rem loaded from the pipeline library: this fork's loading fix, always
set "ARGS=!ARGS! --set VICTORY_PIPELINE_SAMPLER_TABLE=1"
rem the frame generation unlocker (an NVIDIA mod) stays off on this start: an empty --set
rem beats the F1 file's row, which PLAY.cmd's choices keep
set "ARGS=!ARGS! --set VICTORY_MFG_UNLOCKER= --set VICTORY_FORCE_MFG_RTX40="
if "%C_FAST%"=="1" call :fast

rem The F1 menu's choices of what this launcher asks were taken into the
rem launcher's own above, so they are dropped from the file here: the
rem arguments are then the one source of them at a start, and a restart from
rem F1 carries them. The NVIDIA rows (DLSS, Ray Reconstruction, frame generation
rem and its type, Reflex, the RTX cores) are dropped
rem as well: left in, a DLSS row saved on another card would turn DLSS back on and
rem victory.exe would ask for NVIDIA's files. Every other F1 choice is kept.
if exist "%SETS%" (
  findstr /v /b /i /c:"VICTORY_MENU_RES=" /c:"VICTORY_MENU_FPS=" /c:"VICTORY_MENU_CONSOLE=" /c:"VICTORY_HDR=" /c:"VICTORY_HDR_WHITE=" /c:"VICTORY_DISPLAY_WIDE=" /c:"VICTORY_RT_NATIVE=" /c:"VICTORY_UI_LETTERBOX=" /c:"VICTORY_FULLSCREEN=" /c:"VICTORY_MENU_DLSS=" /c:"VICTORY_DLSS_RR=" /c:"VICTORY_MENU_FRAMEGEN=" /c:"VICTORY_MENU_FG_TYPE=" /c:"VICTORY_REFLEX=" /c:"VICTORY_RT_HW=" "%SETS%" > "%SETS%.tmp" 2>nul
  if exist "%SETS%.tmp" move /y "%SETS%.tmp" "%SETS%" >nul
)

echo.
call :show
echo.
echo Starting...  F1 settings menu, F3 stats.
rem a crash leaves crash-<run>.log and crash-<run>.dmp next to this file
set "BEFORE="
for /f "delims=" %%F in ('dir /b /o-d "%~dp0crash-*.log" 2^>nul') do if not defined BEFORE set "BEFORE=%%F"
"%VX%" play !ARGS!
rem kept on the very next line: any later command may change errorlevel
set "RC=!errorlevel!"
set "AFTER="
set "CRASHED="
for /f "delims=" %%F in ('dir /b /o-d "%~dp0crash-*.log" 2^>nul') do if not defined AFTER set "AFTER=%%F"
if defined AFTER if not "!AFTER!"=="!BEFORE!" (
  set "CRASHED=1"
  echo.
  echo The game crashed. Send these two files from this folder:
  echo   !AFTER!
  echo   !AFTER:.log=.dmp!
  echo.
  pause
)
rem A normal end and a restart from F1 are 0. A start that failed (1, also
rem a card without shader model 6.6) or an option refused (2) printed why
rem and closed at once; the window stays open so that can be read. Compared
rem as text: a code can be large or negative.
if not "!RC!"=="0" if not defined CRASHED (
  echo.
  echo victory.exe ended with code !RC!. If the game did not start, the lines above say why.
  echo The log is in !HOME_V!\logs
  echo.
  pause
)
endlocal
exit /b 0

:fast
rem the same fast set as PLAY.cmd: none of it is NVIDIA specific
set "ARGS=!ARGS! --set VICTORY_PIPELINE_WAIT_ONCE=1 --set VICTORY_PIPELINE_WAIT_BACKLOG=64 --set VICTORY_PIPELINE_SLOW_WORKERS=8"
set "ARGS=!ARGS! --set VICTORY_TEXTURE_LOOK_ONCE=1 --set VICTORY_TEXTURE_READ_AHEAD=1 --set VICTORY_STAGING_NO_ZERO=1"
set "ARGS=!ARGS! --set VICTORY_SEND_COPIED_FIND=1 --set VICTORY_FILES_BUFFERED=1"
set "ARGS=!ARGS! --set VICTORY_MEMORY_FRESH=1 --set VICTORY_MEMORY_ARENAS_AHEAD=1 --set VICTORY_MEMORY_QUIET=1"
set "ARGS=!ARGS! --set VICTORY_MEMORY_LAND_SENT=1 --set VICTORY_MEMORY_ASK_RUNS=1 --set VICTORY_MEMORY_LEAN=1"
set "ARGS=!ARGS! --set VICTORY_MEMORY_DIRTY=1 --set VICTORY_MEMORY_BUFFER_FAULTS=1 --set VICTORY_MEMORY_FAULT_PAGES=40000"
set "ARGS=!ARGS! --set VICTORY_REFRESH_PROBE_US=300 --set VICTORY_DECLARE_ACROSS_LISTS=1 --set VICTORY_REFRESH_PROBE_TEXTURES=1"
set "ARGS=!ARGS! --set VICTORY_REFRESH_SPLIT=1 --set VICTORY_WAIT_SPLIT=1 --set VICTORY_DSTORAGE_STATS=1"
set "ARGS=!ARGS! --set VICTORY_PIPELINE_PIECES=1 --set VICTORY_PIPELINE_PIECES_REFUSE_UNTRANSLATED=1 --set VICTORY_PIPELINE_PIECES_ONLY=graphics"
set "ARGS=!ARGS! --set VICTORY_REFRESH_SET=1 --set VICTORY_TITLE_WRITE_RANGE=1 --set VICTORY_UNDER_PARTS=1 --set VICTORY_SEND_THREAD=1"
exit /b 0

:ffxcheck
rem Looks for AMD's FidelityFX files where victory.exe looks (play.rs fidelityfx_dir): the first
rem folder with the loader and the frame generation file is the one it uses, so the upscaler's
rem file has to be in that folder. FFX_NOTE says what is missing; empty when all three are there.
set "FFX_DIR="
set "FFX_NOTE="
if defined VICTORY_FIDELITYFX_DIR call :ffxdir "%VICTORY_FIDELITYFX_DIR%"
call :ffxdir "%HOME_V%\amd-fidelityfx"
call :ffxdir "%HERE%fidelityfx"
call :ffxdir "%HERE%amd-sdk\FidelityFX\bin"
call :ffxdir "%HERE%."
if not defined FFX_DIR (
  set "FFX_NOTE=AMD's loader and frame generation files are not found: run victory.exe get-fsr, which fills !HOME_V!\amd-fidelityfx"
  exit /b 0
)
if not exist "!FFX_DIR!\amd_fidelityfx_upscaler_dx12.dll" set "FFX_NOTE=amd_fidelityfx_upscaler_dx12.dll is missing from !FFX_DIR!"
exit /b 0

:ffxdir
if defined FFX_DIR exit /b 0
if not exist "%~1\amd_fidelityfx_loader_dx12.dll" exit /b 0
if not exist "%~1\amd_fidelityfx_framegeneration_dx12.dll" exit /b 0
set "FFX_DIR=%~1"
exit /b 0

:hdrwhite
echo.
echo   HDR paper white, in nits: how bright the menus, text and any SDR picture are
echo   80, 100, 120, 160, 203 (recommended), 250, 300 or 400; any from 80 to 1000
set "A="
set /p A=Nits [203]:
call :hdrnits
exit /b 0

:hdrnits
rem A whole number from 80 to 1000 in A becomes C_HDRW; anything else is 203.
rem (More than four digits, or a leading 0, which cmd reads as octal: 203.)
set "C_HDRW=203"
if "!A!"=="" exit /b 0
if not "!A:~4!"=="" exit /b 0
if "!A:~0,1!"=="0" exit /b 0
for /f "delims=0123456789" %%X in ("!A!") do exit /b 0
set /a "N=!A!" 2>nul
if !N! GEQ 80 if !N! LEQ 1000 set "C_HDRW=!N!"
exit /b 0

:show
set "S_RES=%C_RES%"
if "%C_RES%"=="1440" set "S_RES=2560x1440"
if "%C_RES%"=="1080to1440" set "S_RES=1920x1080 upscaled to 2560x1440"
if "%C_RES%"=="4k" set "S_RES=3840x2160"
if "%C_RES%"=="wide" set "S_RES=5120x1440 (32:9)"
if "%C_RES%"=="ultrawide" set "S_RES=3440x1440 (21:9)"
if not "%C_WIDE%"=="" set "S_RES=%C_WIDE%"
set "S_FG=off"
if "%C_FG%"=="fsr4" set "S_FG=AMD FSR 4, 2x (experimental)"
if "%C_FG%"=="fsr4" if /i "%C_CONSOLE%"=="s" set "S_FG=off (Series X only)"
if defined FFX_NOTE set "S_FG=off (!FFX_NOTE!)"
set "S_FPS=%C_FPS%"
if "%C_FPS%"=="1000" set "S_FPS=none"
set "S_HDR=off"
if "%C_HDR%"=="1" set "S_HDR=on, paper white %C_HDRW% nits"
set "S_SPEED=plain"
if "%C_FAST%"=="1" set "S_SPEED=fast"
rem RT NATIVE taken over from F1 on a plain start stays plain
if "%C_RT%"=="1" set "S_SPEED=!S_SPEED! + ray tracing emulated (experimental)"
set "S_WIN=fullscreen, no border"
if "%C_WIN%"=="window" set "S_WIN=in a window"
set "S_UI=16:9 in the middle"
if "%C_UI%"=="stretch" set "S_UI=stretched"
echo   Resolution      !S_RES!
echo   Window          !S_WIN!
if /i "%C_CONSOLE%"=="s" (echo   Console         Series S) else (echo   Console         Series X)
echo   Upscaling       the game's own   (DLSS, Ray Reconstruction and Reflex off)
echo   Frame gen       !S_FG!
echo   HDR10           !S_HDR!
echo   Frame cap       !S_FPS!
echo   Wide interface  !S_UI!
echo   Speed           !S_SPEED!
exit /b 0

:win10
rem victory.exe asks Windows for the runtime in D3D12 by itself, so the
rem download is offered whether victory-win10.exe is there or not
if not exist "%HERE%D3D12\D3D12Core.dll" (
  cls
  echo Windows 10 needs Microsoft's newer D3D12 runtime for this game
  echo ^(the D3D12 Agility SDK, about 35 MB^), from Microsoft's own NuGet:
  echo   https://www.nuget.org/packages/Microsoft.Direct3D.D3D12/1.620.2
  echo It goes into a D3D12 folder next to this file, once.
  set "A="
  set /p A=Download it now? [Y/n]:
  if /i "!A!"=="n" goto :eof
  set "PKG=%TEMP%\victory-d3d12"
  if exist "!PKG!" rd /s /q "!PKG!"
  mkdir "!PKG!"
  "%SystemRoot%\System32\curl.exe" -L --fail -o "!PKG!\d3d12.nupkg" "https://www.nuget.org/api/v2/package/Microsoft.Direct3D.D3D12/1.620.2"
  "%SystemRoot%\System32\tar.exe" -xf "!PKG!\d3d12.nupkg" -C "!PKG!" build/native/bin/x64/D3D12Core.dll
  rem only Microsoft's file goes in: its SHA-256 is checked first
  set "SUM="
  for /f "skip=1 delims=" %%H in ('certutil -hashfile "!PKG!\build\native\bin\x64\D3D12Core.dll" SHA256 2^>nul') do if not defined SUM set "SUM=%%H"
  set "SUM=!SUM: =!"
  if /i "!SUM!"=="70a6d47d335b4a15180544c01a35b84474522a369dc582d85fe057313a3aeaa0" (
    if not exist "%HERE%D3D12" mkdir "%HERE%D3D12"
    copy /y "!PKG!\build\native\bin\x64\D3D12Core.dll" "%HERE%D3D12\" >nul
    echo Done.
  ) else (
    echo The download did not work or is not Microsoft's file. Starting without it.
    pause
  )
  rd /s /q "!PKG!" 2>nul
)
if exist "%HERE%D3D12\D3D12Core.dll" if exist "%HERE%victory-win10.exe" set "VX=%HERE%victory-win10.exe"
goto :eof

:fromf1
rem Takes over what the F1 menu saved for the rows this launcher also asks.
rem Each line is split at its first = into a name and a value, compared whole
rem and never run; the last line of a name wins. The NVIDIA rows are not read.
for /f "usebackq tokens=1,* delims==" %%A in ("%SETS%") do (
  set "F_K=%%A"
  set "F_V=%%B"
  call :fromf1_one
)
exit /b 0

:fromf1_one
rem Only the values the menu's rows write (menu.rs ITEMS) are taken; any
rem other value leaves the launcher's choice as it was. F_V is expanded with
rem !...! only, so a quote, & or ) in a hand-edited line cannot break a line.
if /i not "!F_K:~0,8!"=="VICTORY_" exit /b 0
rem the Series X picture: one of the launcher's own sizes, so no width
if /i "!F_K!"=="VICTORY_MENU_RES" for %%R in (1440 1080to1440 4k wide ultrawide) do if /i "!F_V!"=="%%R" (
  set "C_RES=%%R"
  set "C_WIDE="
)
rem the cap only when it is one victory.exe takes, so a bad one changes nothing
if /i "!F_K!"=="VICTORY_MENU_FPS" (
  call :whole F_V 1 1000
  if defined V_N set "C_FPS=!V_N!"
)
if /i "!F_K!"=="VICTORY_MENU_CONSOLE" (
  if /i "!F_V!"=="series-x" set "C_CONSOLE=x"
  if /i "!F_V!"=="series-s" set "C_CONSOLE=s"
)
rem the switches that are on for 1 and off for an empty value
if /i "!F_K!"=="VICTORY_HDR" (
  if "!F_V!"=="1" set "C_HDR=1"
  if "!F_V!"=="" set "C_HDR=0"
)
rem the paper white: empty is the default 203, else a number victory.exe takes
if /i "!F_K!"=="VICTORY_HDR_WHITE" (
  if "!F_V!"=="" set "C_HDRW=203"
  call :whole F_V 80 1000
  if defined V_N set "C_HDRW=!V_N!"
)
if /i "!F_K!"=="VICTORY_FULLSCREEN" (
  if "!F_V!"=="1" set "C_WIN=full"
  if "!F_V!"=="" set "C_WIN=window"
)
rem RT NATIVE alone: the speed set (C_FAST) is the launcher's choice
if /i "!F_K!"=="VICTORY_RT_NATIVE" (
  if "!F_V!"=="1" set "C_RT=1"
  if "!F_V!"=="" set "C_RT=0"
)
rem the interface: 0 stretched, empty or 16x9 kept 16:9 in the middle
if /i "!F_K!"=="VICTORY_UI_LETTERBOX" (
  if "!F_V!"=="0" set "C_UI=stretch"
  if "!F_V!"=="" set "C_UI=band"
  if /i "!F_V!"=="16x9" set "C_UI=band"
)
exit /b 0

:valid
rem Puts right a value, a picture size and a frame cap victory.exe would refuse, so a
rem start cannot end on them. Typed text is only ever expanded with !...!:
rem a quote, & or ) in it then cannot break a line of this file.
set "V_SAID="
rem every choice is one of its own words; anything else is the default
if /i "!C_CONSOLE!"=="s" (set "C_CONSOLE=s") else set "C_CONSOLE=x"
if /i "!C_FG!"=="fsr4" (set "C_FG=fsr4") else set "C_FG=off"
if not "!C_HDR!"=="1" set "C_HDR=0"
if not "!C_FAST!"=="0" set "C_FAST=1"
if not "!C_RT!"=="1" set "C_RT=0"
if /i "!C_UI!"=="stretch" (set "C_UI=stretch") else set "C_UI=band"
if /i "!C_WIN!"=="window" (set "C_WIN=window") else set "C_WIN=full"
set "V_R="
for %%R in (1440 1080to1440 4k wide ultrawide) do if /i "!C_RES!"=="%%R" set "V_R=%%R"
rem the canonical lower case word goes back in: victory.exe's --res is case-sensitive
if defined V_R (set "C_RES=!V_R!") else set "C_RES=1440"
set "V_R="
rem the paper white: a whole number from 80 to 1000, else 203
set "A=!C_HDRW!"
call :hdrnits
rem older choices saved the two sizes with a name of their own as widths
if /i "!C_WIDE!"=="3440x1440" (set "C_RES=ultrawide" & set "C_WIDE=")
if /i "!C_WIDE!"=="5120x1440" (set "C_RES=wide" & set "C_WIDE=")
if not defined C_WIDE goto :valid_fps
rem the Series S profile ignores the size, and victory.exe leaves it out too
if /i "!C_CONSOLE!"=="s" (
  echo   The Series S profile has no picture size of its own: !C_WIDE! is left out.
  set "C_WIDE="
  set "V_SAID=1"
  goto :valid_fps
)
rem the rule of native_1440p.rs wide_of: 2560 to 7680 wide, in steps of 8, by 1440
set "V_W="
if /i "!C_WIDE:~-5!"=="x1440" set "V_W=!C_WIDE:~0,-5!"
call :whole V_W 2560 7680
set "V_M=1"
if defined V_N set /a "V_M=V_N %% 8"
if "!V_M!"=="0" (
  set "C_WIDE=!V_N!x1440"
) else (
  echo   !C_WIDE! is not a size the game takes ^(2560 to 7680 wide in steps of 8, by 1440^): not taken.
  set "C_WIDE="
  set "V_SAID=1"
)
:valid_fps
rem the cap of victory.exe's --fps: 1 to 1000; 1000 is none
call :whole C_FPS 1 1000
if defined V_N (
  set "C_FPS=!V_N!"
) else (
  if defined C_FPS echo   Frame cap !C_FPS! is not a number from 1 to 1000: none is set.
  if defined C_FPS set "V_SAID=1"
  set "C_FPS=1000"
)
exit /b 0

:whole
rem V_N becomes the number the variable named %1 holds when its text is that
rem number written plainly (digits only, no leading zero, 4 at most) and lies
rem from %2 to %3; else V_N is empty. The text is looked at before set /a
rem sees it: set /a reads a leading 0 as octal and a word as a variable.
set "V_N="
set "V_T=!%~1!"
if not defined V_T exit /b 0
rem every digit taken out: anything left is not a plain number
set "V_D=!V_T!"
for %%d in (0 1 2 3 4 5 6 7 8 9) do if defined V_D set "V_D=!V_D:%%d=!"
if defined V_D exit /b 0
if not "!V_T:~4!"=="" exit /b 0
if "!V_T:~0,1!"=="0" exit /b 0
set /a "V_X=V_T"
if !V_X! LSS %~2 exit /b 0
if !V_X! GTR %~3 exit /b 0
set "V_N=!V_X!"
exit /b 0
