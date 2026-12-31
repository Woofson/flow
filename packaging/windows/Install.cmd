@echo off
rem Double-click this file to install Remote.
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0files\install.ps1" %*
if errorlevel 1 echo Something was not installed. The text above says why.
if "%~1"=="" pause
