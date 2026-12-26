@echo off
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0tools\push.ps1" %*
set code=%errorlevel%
if "%~1"=="" pause
exit /b %code%
