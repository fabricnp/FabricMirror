@echo off
setlocal
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%~dp0Install-FabricMirrorLocalDriver.ps1" -PauseOnExit %*
exit /b %errorlevel%
