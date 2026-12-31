@echo off
rem Double-click this file to remove Remote.
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0files\uninstall.ps1" %*
if errorlevel 1 echo Something was not removed. The text above says why.
if "%~1"=="" pause
