@echo off
chcp 65001 >nul
setlocal
rem 优先启动同目录下的 exe；没有 exe 时退回源码方式
for %%F in ("%~dp0*.exe") do (
    start "" "%%~fF"
    exit /b 0
)
set "PYW=C:\Users\borui\AppData\Local\Programs\Python\Python312\pythonw.exe"
if not exist "%PYW%" set "PYW=pythonw"
start "" "%PYW%" "%~dp0main.py"
endlocal