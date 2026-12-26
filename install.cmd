@echo off
rem Install ezharness on Windows: install.cmd, or install.cmd rollback
if not exist "%~dp0install.ps1" (
    echo ezharness install: install.ps1 is missing. Unpack the whole zip first, then run install.cmd in that folder.
    pause
    exit /b 1
)
powershell -NoLogo -NoProfile -ExecutionPolicy Bypass -File "%~dp0install.ps1" %*
exit /b %errorlevel%
