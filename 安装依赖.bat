@echo off
chcp 65001 >nul
setlocal
set "PY=C:\Users\borui\AppData\Local\Programs\Python\Python312\python.exe"
if not exist "%PY%" set "PY=python"
"%PY%" -m pip install --disable-pip-version-check sounddevice pystray pillow numpy sherpa-onnx soundfile
echo.
echo 下载 SenseVoice 中文识别模型（约 228MB，只需一次；exe 版已内置模型，无需此步）
"%PY%" "%~dp0download_model.py"
echo.
pause
endlocal