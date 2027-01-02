@echo off
rem Double-click this file to remove Remote.
if not exist "%~dp0files\uninstall.ps1" goto missing
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0files\uninstall.ps1" %*
set result=%errorlevel%
if not "%result%"=="0" echo Something was not removed. The text above says why.
if "%~1"=="" pause
exit /b %result%
:missing
echo Files are missing. Extract the whole zip file first: right-click it, "Extract All".
if "%~1"=="" pause
exit /b 1
