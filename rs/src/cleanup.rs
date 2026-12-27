//! 清理缓存（%LOCALAPPDATA%\WinHVoiceInput 下的模型 / 运行库 / 内核缓存）
//! 当前内核 exe 正在缓存目录里运行，Windows 不允许删除正在运行的文件；
//! 所以写一个临时批处理，等本进程退出后循环尝试删除整个缓存目录（最多 90 秒），完事后自删。
use std::fs;
use std::path::PathBuf;
use std::process::Command;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

use crate::common;
use crate::win::CREATE_NO_WINDOW;

pub fn cache_root() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("WinHVoiceInput")
}

pub fn schedule_cache_cleanup() -> Result<PathBuf, String> {
    let root = cache_root();
    if !root.exists() {
        common::log(format!("[cleanup] cache dir not present: {}", root.display()));
        return Ok(root);
    }
    let script = std::env::temp_dir().join(format!("voiceinput_cleanup_{}.bat", std::process::id()));
    let root_s = root.to_string_lossy().replace('"', "");
    let content = format!(
        "@echo off\r\n\
setlocal\r\n\
cd /d \"%TEMP%\"\r\n\
for /L %%i in (1,1,90) do (\r\n\
  if not exist \"{root}\" goto done\r\n\
  rmdir /s /q \"{root}\" >nul 2>nul\r\n\
  if not exist \"{root}\" goto done\r\n\
  timeout /t 1 /nobreak >nul\r\n\
)\r\n\
:done\r\n\
(goto) 2>nul & del \"%~f0\" >nul 2>nul\r\n",
        root = root_s
    );
    fs::write(&script, content).map_err(|e| format!("写入清理脚本失败：{}", e))?;
    let mut cmd = Command::new("cmd.exe");
    cmd.arg("/c").arg(&script).creation_flags(CREATE_NO_WINDOW);
    cmd.spawn().map_err(|e| format!("启动清理脚本失败：{}", e))?;
    common::log(format!("[cleanup] scheduled cache cleanup: {}", root.display()));
    Ok(root)
}