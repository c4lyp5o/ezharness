@echo off
rem Install ezharness on Windows: install.cmd, or install.cmd rollback
powershell -NoLogo -NoProfile -ExecutionPolicy Bypass -File "%~dp0install.ps1" %*
exit /b %errorlevel%
