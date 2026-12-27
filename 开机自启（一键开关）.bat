@echo off
chcp 65001 >nul
rem 双击切换开机自启：已有则关闭，没有则开启（写入 HKCU Run，无需管理员权限）
start "" "%~dp0扶摇语音.exe" --toggle-autostart