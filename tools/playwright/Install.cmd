@echo off
setlocal DisableDelayedExpansion
"%~dp0node.exe" "%~dp0install.cjs" %*
set "result=%errorlevel%"
if /i not "%~1"=="--test" pause
exit /b %result%
