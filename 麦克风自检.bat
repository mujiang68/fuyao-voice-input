@echo off
setlocal
set "PY=C:\Users\borui\AppData\Local\Programs\Python\Python312\python.exe"
if not exist "%PY%" set "PY=python"
"%PY%" "%~dp0selftest_mic.py"
echo.
pause
endlocal