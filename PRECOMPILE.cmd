@echo off
rem VIctory-NVIDIA-RT precompile. Translates every shader of the game and makes
rem the pipelines before you play, with your PLAY.cmd choices; no game runs.
rem Put this file next to PLAY.cmd and victory.exe. ASCII only.
rem   PRECOMPILE.cmd       asks which pipelines
rem   PRECOMPILE.cmd all   every pipeline, no question
setlocal EnableDelayedExpansion
if not exist "%~dp0victory.exe" (
  echo victory.exe not found next to this file: %~dp0victory.exe
  pause & exit /b 1
)
if not exist "%~dp0PLAY.cmd" (
  echo PLAY.cmd not found next to this file: %~dp0PLAY.cmd
  pause & exit /b 1
)

set "MORE="
if /i "%~1"=="all" set "MORE=all"
if /i "%~1"=="all" goto :go

cls
echo ============================================================
echo   VIctory-NVIDIA-RT   precompile
echo ============================================================
echo   Every shader of the game is translated and the pipelines are
echo   made before you play: far less stutter on the first launch.
echo   It uses your PLAY.cmd choices. The game is not started.
echo   Close this window or press Ctrl+C at any time: it goes on
echo   from there next time. After Ctrl+C, answer N when asked
echo   "Terminate batch job": the summary stays on screen.
echo   Do not start the game while it runs.
echo.
echo   1. Shaders, and the pipelines your earlier runs drew with   (recommended)
echo   2. The same, and every pipeline the game ever created on this PC   (much longer)
echo.
set "A="
set /p A=Choice [1]:
if "%A%"=="2" set "MORE=all"

:go
call "%~dp0PLAY.cmd" precompile %MORE%
set "RC=%errorlevel%"
echo.
if "%RC%"=="0" echo Done. Start the game with PLAY.cmd.
if "%RC%"=="3" echo Stopped. What is done is kept: run PRECOMPILE.cmd again to go on.
if "%RC%"=="4" echo Nothing was done: close the game, then run PRECOMPILE.cmd again.
if not "%RC%"=="0" if not "%RC%"=="3" if not "%RC%"=="4" echo The precompile did not finish: status %RC%. What it did is kept.
pause
endlocal
exit /b %RC%
