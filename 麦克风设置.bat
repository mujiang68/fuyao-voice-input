@echo off
setlocal
set "PY=C:\Users\borui\AppData\Local\Programs\Python\Python312\python.exe"
if not exist "%PY%" set "PY=python"
start "" "%PY%" "%~dp0mic_tools.py"
endlocal