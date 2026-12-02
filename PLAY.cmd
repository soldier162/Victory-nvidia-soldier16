@echo off
rem VIctory-NVIDIA-RT launcher. Pick resolution, DLSS, frame generation, HDR and more.
rem Put this file and victory.exe next to your own game_scarlett_master.exe. ASCII only.
rem   PLAY.cmd        menu (Enter on the first screen starts with your last choices)
rem   PLAY.cmd last   start with your last choices, no questions
rem   PLAY.cmd precompile [all]   translate the shaders and make the pipelines ahead, no game (PRECOMPILE.cmd)
setlocal EnableDelayedExpansion
set "VX=%~dp0victory.exe"
set "HOME_V=%LOCALAPPDATA%\victory"
rem victory.exe keeps its settings, logs and caches in VICTORY_HOME when it is set
if defined VICTORY_HOME set "HOME_V=%VICTORY_HOME%"
set "LAST=%HOME_V%\launcher-last.cmd"
rem the F1 menu's own file: its rows the launcher also asks are taken over
rem from it below, and taken out of it before a start
set "SETS=%HOME_V%\victory-settings.txt"
if not exist "%VX%" (
  echo victory.exe not found next to this file: %VX%
  pause & exit /b 1
)
if not exist "%~dp0game_scarlett_master.exe" (
  echo game_scarlett_master.exe not found next to this file.
  echo Put PLAY.cmd and victory.exe into the folder of your own dump of the game.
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
set "C_DLSS=performance"
set "C_RR=0"
set "C_FG=none"
set "C_HDR=0"
set "C_HDRW=203"
set "C_FPS=1000"
set "C_FAST=1"
set "C_RT=0"
rem the RTX cores in front of the title's walks (VICTORY_RT_HW), passed only with C_RT=1:
rem empty emulated (the default, F1's OFF), 1 guided walks, bound the bound alone,
rem native, native-card and check-native the card-driven walks;
rem check and check-guided come from F1. The RTX modes are opt-in: guided is still
rem slower than the emulated walks in the world
set "C_RTHW="
set "C_UI=band"
set "C_WIN=full"
set "C_REFLEX=boost"
set "DO_PC="
if exist "%LAST%" call "%LAST%"
rem what was changed in the F1 menu since goes over the last choices, so its
rem "SAVED. APPLIES AT THE NEXT START" holds through this launcher too
if exist "%SETS%" call :fromf1
rem a file from an older launcher, or one edited by hand, may hold a size or
rem a cap victory.exe refuses: those are put right before anything is shown
call :valid

if /i "%~1"=="last" goto :go
if /i "%~1"=="precompile" goto :go

rem what :valid said stays on the screen above the summary
if not defined V_SAID cls
echo ============================================================
echo   VIctory-NVIDIA-RT
echo ============================================================
call :show
echo.
echo   Enter  start with these
echo   C      change them
echo   P      precompile shaders first, then start (far less stutter; takes a while)
echo.
set "A="
set /p A=Choice [Enter]:
if /i "%A%"=="P" set "DO_PC=1"
if /i not "%A%"=="C" goto :go

rem ---- 1. resolution ----
cls
echo 1/10  Resolution (output)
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
echo 2/10  Window
echo   1. Fullscreen, no border   (recommended; fills the whole screen)
echo   2. In a window
set "A="
set /p A=Choice [1]:
set "C_WIN=full"
if "%A%"=="2" set "C_WIN=window"

rem ---- 3. console profile ----
cls
echo 3/10  Console profile
echo   1. Series X   (default: the full-detail profile)
echo   2. Series S   (only for weaker cards: 1280x720 inside, much softer)
set "A="
set /p A=Choice [1]:
set "C_CONSOLE=x"
if "%A%"=="2" set "C_CONSOLE=s"

rem ---- 3. DLSS ----
cls
echo 4/10  DLSS upscaling
echo   1. Quality       (recommended)
echo   2. Balanced
echo   3. Performance
echo   4. DLAA          (native resolution, best looking, slowest)
echo   5. Off           (the game's own upscaling)
set "A="
set /p A=Choice [1]:
set "C_DLSS=quality"
if "%A%"=="2" set "C_DLSS=balanced"
if "%A%"=="3" set "C_DLSS=performance"
if "%A%"=="4" set "C_DLSS=dlaa"
if "%A%"=="5" set "C_DLSS=off"
rem Ray Reconstruction takes Super Resolution's place, so it is asked only with DLSS on,
rem and is on unless the answer is Off. victory.exe fetches NVIDIA's two files for it at
rem the start, into its own folder; where they do not arrive, Super Resolution draws.
set "C_RR=1"
if "%C_DLSS%"=="off" goto :rr_asked
echo.
echo   DLSS Ray Reconstruction in place of Super Resolution   (drawn in the world at 16:9 and 32:9;
echo   NVIDIA's two files for it, 46 MB, are downloaded at the first start)
echo   1. On
echo   2. Off
set "A="
set /p A=Choice [1]:
if "%A%"=="2" set "C_RR=0"
:rr_asked

rem ---- 4. frame generation ----
cls
echo 5/10  Frame generation   (needs DLSS on; by DLSS on RTX 40 and later, 3x-6x on an RTX 50; by AMD FSR 3, 2x, on other cards)
echo   1. Not loaded at all   (native DXGI swap chain; recommended)
echo   2. 2x
echo   3. 3x
echo   4. 4x
echo   5. 5x
echo   6. 6x
echo   7. Ready, off          (switch it on in the F1 menu while playing)
set "A="
set /p A=Choice [1]:
set "C_FG=none"
if "%A%"=="2" set "C_FG=2"
if "%A%"=="3" set "C_FG=3"
if "%A%"=="4" set "C_FG=4"
if "%A%"=="5" set "C_FG=5"
if "%A%"=="6" set "C_FG=6"
if "%A%"=="7" set "C_FG=ready"

rem ---- reflex ----
cls
echo 6/10  NVIDIA Reflex   (lower input lag; always on with frame generation)
echo   1. On + boost   (recommended)
echo   2. On
echo   3. Off          (frame generation still turns it on)
set "A="
set /p A=Choice [1]:
set "C_REFLEX=boost"
if "%A%"=="2" set "C_REFLEX=on"
if "%A%"=="3" set "C_REFLEX=off"

rem ---- 5. HDR ----
cls
echo 7/10  HDR10   (turn Windows HDR on first)
echo   1. Off
echo   2. On
set "A="
set /p A=Choice [1]:
set "C_HDR=0"
if "%A%"=="2" set "C_HDR=1"
if "%C_HDR%"=="1" call :hdrwhite

rem ---- 6. frame rate cap ----
cls
echo 8/10  Frame rate cap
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
echo 9/10  Menus and interface on ultrawide screens   (16:9 screens: no difference)
echo   1. Kept 16:9 in the middle, black bars   (recommended)
echo   2. Stretched over the whole width
set "A="
set /p A=Choice [1]:
set "C_UI=band"
if "%A%"=="2" set "C_UI=stretch"

rem ---- 8. speed and experiments ----
cls
echo 10/10  Speed settings
echo   1. Fast: pipelines from pieces, parallel submitting thread   (recommended)
echo   2. Fast + ray tracing on the RTX cores, native with the card's triangle   (EXPERIMENTAL: the RTX cores trace every ray)
echo   3. Plain: only the sampler tables, none of the fast switches
echo   4. Fast + the game's own ray tracing, emulated   (EXPERIMENTAL)
echo   5. Fast + ray tracing on the RTX cores, guided   (EXPERIMENTAL, slower than 4 for now)
echo   6. Fast + ray tracing on the RTX cores, bound only   (EXPERIMENTAL, the older RTX mode, to compare with 5)
echo   7. Fast + ray tracing on the RTX cores, native   (EXPERIMENTAL: the card walks, the game decides each triangle)
echo   8. Fast + ray tracing on the RTX cores, check native   (measuring only: slow, counts into the log)
set "A="
set /p A=Choice [1]:
set "C_FAST=1" & set "C_RT=0" & set "C_RTHW="
if "%A%"=="2" (set "C_RT=1" & set "C_RTHW=native-card")
if "%A%"=="3" set "C_FAST=0"
if "%A%"=="4" set "C_RT=1"
if "%A%"=="5" (set "C_RT=1" & set "C_RTHW=1")
if "%A%"=="6" (set "C_RT=1" & set "C_RTHW=bound")
if "%A%"=="7" (set "C_RT=1" & set "C_RTHW=native")
if "%A%"=="8" (set "C_RT=1" & set "C_RTHW=check-native")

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
  echo set "C_DLSS=%C_DLSS%"
  echo set "C_RR=%C_RR%"
  echo set "C_FG=%C_FG%"
  echo set "C_HDR=%C_HDR%"
  echo set "C_HDRW=%C_HDRW%"
  echo set "C_FPS=%C_FPS%"
  echo set "C_FAST=%C_FAST%"
  echo set "C_RT=%C_RT%"
  echo set "C_RTHW=%C_RTHW%"
  echo set "C_UI=%C_UI%"
  echo set "C_WIN=%C_WIN%"
  echo set "C_REFLEX=%C_REFLEX%"
) > "%LAST%" 2>nul

rem ---- build the command ----
set "ARGS=--res %C_RES% --dlss %C_DLSS% --fps %C_FPS%"
if "%C_CONSOLE%"=="s" set "ARGS=!ARGS! --series-s"
rem on is the runner's default with DLSS on, passed all the same so the line says it;
rem off is passed as the option that wins. With DLSS off the choice is not asked and
rem not passed, so it stays what it was when DLSS is turned back on.
if not "%C_DLSS%"=="off" if "%C_RR%"=="1" (set "ARGS=!ARGS! --ray-reconstruction") else (set "ARGS=!ARGS! --no-ray-reconstruction")
if "%C_FG%"=="none" set "ARGS=!ARGS! --no-framegen-ready"
if "%C_FG%"=="ready" set "ARGS=!ARGS! --framegen-ready"
if not "%C_FG%"=="ready" if not "%C_FG%"=="none" set "ARGS=!ARGS! --framegen %C_FG%"
if not "%C_WIDE%"=="" set "ARGS=!ARGS! --set VICTORY_DISPLAY_WIDE=%C_WIDE%"
rem HDR and fullscreen are on only for 1; off is no switch at all (the strip
rem below takes both out of the F1 file too), and F1 then shows OFF, not 0
set "A=%C_HDRW%"
call :hdrnits
rem (203 is the default white: not passed, so the log names it as the default)
if "%C_HDR%"=="1" set "ARGS=!ARGS! --hdr"
if "%C_HDR%"=="1" if not "%C_HDRW%"=="203" set "ARGS=!ARGS! --hdr-white %C_HDRW%"
if "%C_UI%"=="stretch" set "ARGS=!ARGS! --set VICTORY_UI_LETTERBOX=0"
if not "%C_REFLEX%"=="off" set "ARGS=!ARGS! --set VICTORY_REFLEX=%C_REFLEX%"
if "%C_WIN%"=="full" set "ARGS=!ARGS! --set VICTORY_FULLSCREEN=1"
if "%C_RT%"=="1" set "ARGS=!ARGS! --set VICTORY_RT_NATIVE=1"
if "%C_RT%"=="1" if defined C_RTHW set "ARGS=!ARGS! --set VICTORY_RT_HW=!C_RTHW!"
if "%C_RT%"=="1" if /i "!C_RTHW!"=="native" set "ARGS=!ARGS! --set VICTORY_RT_HW_MASK=1"
if "%C_RT%"=="1" if /i "!C_RTHW!"=="native-card" set "ARGS=!ARGS! --set VICTORY_RT_HW_MASK=1"
rem the stages' samplers as tables, so every pipeline can be kept in and
rem loaded from the pipeline library: this fork's loading fix, always
set "ARGS=!ARGS! --set VICTORY_PIPELINE_SAMPLER_TABLE=1"
if "%C_FAST%"=="1" call :fast

rem The F1 menu's choices of what this launcher asks were taken into the
rem launcher's own above, so they are dropped from the file here: the
rem arguments are then the one source of them at a start, and a restart from
rem F1 carries them. Every other F1 choice is kept and applies as saved.
if exist "%SETS%" (
  findstr /v /b /i /c:"VICTORY_MENU_RES=" /c:"VICTORY_MENU_DLSS=" /c:"VICTORY_DLSS_RR=" /c:"VICTORY_MENU_FRAMEGEN=" /c:"VICTORY_MENU_FPS=" /c:"VICTORY_MENU_CONSOLE=" /c:"VICTORY_HDR=" /c:"VICTORY_HDR_WHITE=" /c:"VICTORY_DISPLAY_WIDE=" /c:"VICTORY_RT_NATIVE=" /c:"VICTORY_RT_HW=" /c:"VICTORY_UI_LETTERBOX=" /c:"VICTORY_FULLSCREEN=" /c:"VICTORY_REFLEX=" "%SETS%" > "%SETS%.tmp" 2>nul
  if exist "%SETS%.tmp" move /y "%SETS%.tmp" "%SETS%" >nul
)

rem ---- precompile: the very switches and folder of the start ----
if /i "%~1"=="precompile" goto :pc_only
if not defined DO_PC if /i not "%~1"=="last" call :pc_offer
if defined DO_PC call :pc_run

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
set "ARGS=!ARGS! --set VICTORY_PIPELINE_WAIT_ONCE=1 --set VICTORY_PIPELINE_WAIT_BACKLOG=64 --set VICTORY_PIPELINE_SLOW_WORKERS=8"
set "ARGS=!ARGS! --set VICTORY_TEXTURE_LOOK_ONCE=1 --set VICTORY_TEXTURE_READ_AHEAD=1 --set VICTORY_STAGING_NO_ZERO=1"
set "ARGS=!ARGS! --set VICTORY_SEND_COPIED_FIND=1 --set VICTORY_FILES_BUFFERED=1"
set "ARGS=!ARGS! --set VICTORY_MEMORY_FRESH=1 --set VICTORY_MEMORY_ARENAS_AHEAD=1 --set VICTORY_MEMORY_QUIET=1"
set "ARGS=!ARGS! --set VICTORY_MEMORY_LAND_SENT=1 --set VICTORY_MEMORY_ASK_RUNS=1 --set VICTORY_MEMORY_LEAN=1"
set "ARGS=!ARGS! --set VICTORY_MEMORY_DIRTY=1 --set VICTORY_MEMORY_BUFFER_FAULTS=1 --set VICTORY_MEMORY_FAULT_PAGES=40000"
set "ARGS=!ARGS! --set VICTORY_REFRESH_PROBE_US=300 --set VICTORY_DECLARE_ACROSS_LISTS=1 --set VICTORY_REFRESH_PROBE_TEXTURES=1"
set "ARGS=!ARGS! --set VICTORY_WAIT_SPLIT=1 --set VICTORY_DSTORAGE_STATS=1 --set VICTORY_TEXSPK_PASS_MS=5"
set "ARGS=!ARGS! --set VICTORY_PIPELINE_PIECES=1 --set VICTORY_PIPELINE_PIECES_REFUSE_UNTRANSLATED=1 --set VICTORY_PIPELINE_PIECES_ONLY=graphics"
set "ARGS=!ARGS! --set VICTORY_REFRESH_SET=1 --set VICTORY_TITLE_WRITE_RANGE=1 --set VICTORY_UNDER_PARTS=1 --set VICTORY_SEND_THREAD=1"
set "ARGS=!ARGS! --set VICTORY_SHARED_TABLES=1 --set VICTORY_SAME_TABLES=1 --set VICTORY_TABLE_SAME=1 --set VICTORY_WAIT_SPIN=150 --set VICTORY_DUE_INDEX=1"
set "ARGS=!ARGS! --set VICTORY_PROCESS_MEMORY=0 --set VICTORY_PC_PIPELINE=1 --set VICTORY_SETTLE_UNLOCKED=1 --set VICTORY_THIN_COALESCE=1"
set "ARGS=!ARGS! --set VICTORY_SWEEP_ASYNC=1 --set VICTORY_SWEEP_AHEAD=1 --set VICTORY_SUBMIT_SPLIT=1 --set VICTORY_OFF_LINE=1 --set VICTORY_LATE_WAIT_LISTS=128 --set VICTORY_SUBMIT_DEPTH=12"
set "ARGS=!ARGS! --set VICTORY_JOIN_PARTS=16 --set VICTORY_JOIN_LISTS=96 --set VICTORY_CARD_STEPS_JOIN=4096"
set "ARGS=!ARGS! --set VICTORY_LIBRARY_KEEP_MB=0 --set VICTORY_WARM_LIBRARY_ALL=1 --set VICTORY_TEXTURE_CACHE=1 --set VICTORY_ALIAS_TARGETS=1 --set VICTORY_STREAMLINE_PRESENT=1"
set "ARGS=!ARGS! --set VICTORY_CARD_CPU_HEAP=1 --set VICTORY_INDIRECT_MERGE=1 --set VICTORY_INDIRECT_BATCH=2 --set VICTORY_REFRESH_SPANS=1 --set VICTORY_HEAP_HOOKS=1"
set "ARGS=!ARGS! --set VICTORY_CARD_COALESCE_RUNS=1 --set VICTORY_REFRESH_COMPARE=1 --set VICTORY_REFLEX_NO_SLEEP=1 --set VICTORY_DLSS_PRESET=auto --set VICTORY_POOL_SMALL=1"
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
set "S_FG=%C_FG%x"
if "%C_FG%"=="ready" set "S_FG=ready, switch on in F1"
if "%C_FG%"=="none" set "S_FG=not loaded"
set "S_FPS=%C_FPS%"
if "%C_FPS%"=="1000" set "S_FPS=none"
set "S_REFLEX=on + boost"
if "%C_REFLEX%"=="on" set "S_REFLEX=on"
if "%C_REFLEX%"=="off" set "S_REFLEX=off (on with frame generation)"
set "S_HDR=off"
if "%C_HDR%"=="1" set "S_HDR=on, paper white %C_HDRW% nits"
set "S_RR=off"
if "%C_RR%"=="1" set "S_RR=on"
if "%C_DLSS%"=="off" set "S_RR=off (DLSS is off)"
set "S_SPEED=plain"
if "%C_FAST%"=="1" set "S_SPEED=fast"
rem RT NATIVE taken over from F1 on a plain start stays plain
if "%C_RT%"=="1" set "S_SPEED=!S_SPEED! + ray tracing emulated (experimental)"
if "%C_RT%"=="1" if "!C_RTHW!"=="1" set "S_SPEED=!S_SPEED:emulated=on the RTX cores, guided!"
if "%C_RT%"=="1" if /i "!C_RTHW!"=="bound" set "S_SPEED=!S_SPEED:emulated=on the RTX cores, bound only!"
if "%C_RT%"=="1" if /i "!C_RTHW!"=="check" set "S_SPEED=!S_SPEED:emulated=on the RTX cores, check (slow)!"
if "%C_RT%"=="1" if /i "!C_RTHW!"=="check-guided" set "S_SPEED=!S_SPEED:emulated=on the RTX cores, check guided (slow)!"
if "%C_RT%"=="1" if /i "!C_RTHW!"=="native" set "S_SPEED=!S_SPEED:emulated=on the RTX cores, native!"
if "%C_RT%"=="1" if /i "!C_RTHW!"=="native-card" set "S_SPEED=!S_SPEED:emulated=on the RTX cores, native with the card's triangle!"
if "%C_RT%"=="1" if /i "!C_RTHW!"=="check-native" set "S_SPEED=!S_SPEED:emulated=on the RTX cores, check native (slow)!"
set "S_WIN=fullscreen, no border"
if "%C_WIN%"=="window" set "S_WIN=in a window"
set "S_UI=16:9 in the middle"
if "%C_UI%"=="stretch" set "S_UI=stretched"
echo   Resolution      !S_RES!
echo   Window          !S_WIN!
if /i "%C_CONSOLE%"=="s" (echo   Console         Series S) else (echo   Console         Series X)
echo   DLSS            %C_DLSS%
echo   Ray reconstr.   !S_RR!
echo   Frame gen       !S_FG!
echo   Reflex          !S_REFLEX!
echo   HDR10           !S_HDR!
echo   Frame cap       !S_FPS!
echo   Wide interface  !S_UI!
echo   Speed           !S_SPEED!
exit /b 0

rem PLAY.cmd precompile [all]: only the precompile, its status passed on
:pc_only
set "PC_MORE="
if /i "%~2"=="all" set "PC_MORE=--every-pipeline"
"%VX%" precompile !ARGS! !PC_MORE!
set "PC_RC=!errorlevel!"
endlocal & exit /b %PC_RC%

rem Asked once for each version of victory.exe and its shader settings
rem (victory precompile --offer: status 10 when a precompile is due).
:pc_offer
"%VX%" precompile !ARGS! --offer >nul 2>nul
if not "!errorlevel!"=="10" goto :eof
echo.
echo The shaders are not precompiled for this version yet.
echo Doing it now means far less stutter and fewer things missing on the first launch.
set "A="
set /p A=Precompile now? [Y/n]:
if /i not "!A!"=="n" set "DO_PC=1"
goto :eof

rem The precompile before the start; the game starts either way.
:pc_run
echo.
"%VX%" precompile !ARGS!
if not "!errorlevel!"=="0" echo The precompile did not finish. What it did is kept; the game starts anyway.
goto :eof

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
rem and never run; the last line of a name wins.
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
if /i "!F_K!"=="VICTORY_MENU_DLSS" for %%D in (quality balanced performance dlaa off) do if /i "!F_V!"=="%%D" set "C_DLSS=%%D"
rem frame generation: F1's OFF is not loaded ("none")
if /i "!F_K!"=="VICTORY_MENU_FRAMEGEN" (
  for %%N in (2 3 4 5 6) do if "!F_V!"=="%%N" set "C_FG=%%N"
  if "!F_V!"=="0" set "C_FG=none"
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
rem Ray Reconstruction is on by default: the row's off is saved as 0, and an empty value
rem (a line written before the default changed, or by hand) is the default, on
if /i "!F_K!"=="VICTORY_DLSS_RR" (
  if "!F_V!"=="1" set "C_RR=1"
  if "!F_V!"=="0" set "C_RR=0"
  if "!F_V!"=="" set "C_RR=1"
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
rem the RTX cores' row: its own values, empty OFF; on is the same as 1
if /i "!F_K!"=="VICTORY_RT_HW" (
  for %%H in (1 bound check check-guided native native-card check-native) do if /i "!F_V!"=="%%H" set "C_RTHW=%%H"
  if /i "!F_V!"=="on" set "C_RTHW=1"
  if "!F_V!"=="" set "C_RTHW="
)
if /i "!F_K!"=="VICTORY_REFLEX" (
  if /i "!F_V!"=="on" set "C_REFLEX=on"
  if /i "!F_V!"=="boost" set "C_REFLEX=boost"
  if "!F_V!"=="" set "C_REFLEX=off"
)
rem the interface: 0 stretched, empty or 16x9 kept 16:9 in the middle
if /i "!F_K!"=="VICTORY_UI_LETTERBOX" (
  if "!F_V!"=="0" set "C_UI=stretch"
  if "!F_V!"=="" set "C_UI=band"
  if /i "!F_V!"=="16x9" set "C_UI=band"
)
exit /b 0

:valid
rem Puts right a picture size and a frame cap victory.exe would refuse, so a
rem start cannot end on them. Typed text is only ever expanded with !...!:
rem a quote, & or ) in it then cannot break a line of this file.
set "V_SAID="
rem the RTX cores' mode is passed only with the title's ray tracing on (C_RT=1)
rem and kept while it is off; a value no build takes is the default, emulated
if defined C_RTHW (
  set "V_HW="
  for %%H in (1 bound check check-guided native native-card check-native) do if /i "!C_RTHW!"=="%%H" set "V_HW=%%H"
  set "C_RTHW=!V_HW!"
  set "V_HW="
)
rem older launchers saved the two sizes with a name of their own as widths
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
