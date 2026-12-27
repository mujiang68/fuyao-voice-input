//! 开机自启：写 HKCU\Software\Microsoft\Windows\CurrentVersion\Run
//! （同时兼容旧版 安装开机自启.bat 在「启动」文件夹里创建的 VoiceInput.lnk）
use std::path::PathBuf;
use std::ptr;

use crate::common;
use crate::win::*;

const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const VALUE_NAME: &str = "WinHVoiceInput";

fn startup_lnk() -> Option<PathBuf> {
    let appdata = std::env::var_os("APPDATA")?;
    Some(PathBuf::from(appdata).join("Microsoft\\Windows\\Start Menu\\Programs\\Startup\\VoiceInput.lnk"))
}

fn exe_command() -> String {
    // 三合一版：内核 exe 在缓存目录运行，开机自启必须注册外层单文件 exe（WINH_LAUNCHER 传入的路径）
    if let Some(p) = std::env::var_os("WINH_LAUNCHER").filter(|s| !s.is_empty()) {
        return format!("\"{}\"", PathBuf::from(p).to_string_lossy());
    }
    match std::env::current_exe() {
        Ok(p) => format!("\"{}\"", p.to_string_lossy()),
        Err(_) => "\"扶摇语音.exe\"".to_string(),
    }
}

/// 当前是否已开启开机自启（注册表 Run 值 或 启动文件夹快捷方式）
pub fn enabled() -> bool {
    if let Some(l) = startup_lnk() {
        if l.exists() {
            return true;
        }
    }
    unsafe {
        let sub = wide(RUN_KEY);
        let name = wide(VALUE_NAME);
        let rc = RegGetValueW(HKEY_CURRENT_USER, sub.as_ptr(), name.as_ptr(), RRF_RT_REG_SZ, ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
        rc == 0
    }
}

pub fn set(on: bool) -> Result<(), String> {
    if on {
        let cmd = exe_command();
        let val: Vec<u16> = cmd.encode_utf16().chain(core::iter::once(0)).collect();
        unsafe {
            let sub = wide(RUN_KEY);
            let mut hkey: HKEY = ptr::null_mut();
            let rc = RegCreateKeyExW(HKEY_CURRENT_USER, sub.as_ptr(), 0, ptr::null(), 0, KEY_SET_VALUE, ptr::null(), &mut hkey, ptr::null_mut());
            if rc != 0 {
                return Err(format!("RegCreateKeyExW 失败（{}）", rc));
            }
            let name = wide(VALUE_NAME);
            let rc = RegSetValueExW(hkey, name.as_ptr(), 0, REG_SZ, val.as_ptr() as *const u8, (val.len() * 2) as u32);
            RegCloseKey(hkey);
            if rc != 0 {
                return Err(format!("RegSetValueExW 失败（{}）", rc));
            }
        }
        common::log(format!("[autostart] enabled: {}", cmd));
        Ok(())
    } else {
        // 删注册表值
        unsafe {
            let sub = wide(RUN_KEY);
            let mut hkey: HKEY = ptr::null_mut();
            if RegOpenKeyExW(HKEY_CURRENT_USER, sub.as_ptr(), 0, KEY_SET_VALUE, &mut hkey) == 0 {
                let name = wide(VALUE_NAME);
                let rc = RegDeleteValueW(hkey, name.as_ptr());
                RegCloseKey(hkey);
                if rc != 0 && rc != 2 {
                    // 2 = ERROR_FILE_NOT_FOUND（本来就没有）
                    return Err(format!("RegDeleteValueW 失败（{}）", rc));
                }
            }
        }
        // 旧版 bat 创建的启动快捷方式也一并清掉
        if let Some(l) = startup_lnk() {
            if l.exists() {
                let _ = std::fs::remove_file(&l);
            }
        }
        common::log("[autostart] disabled");
        Ok(())
    }
}

pub fn toggle() -> Result<bool, String> {
    let want = !enabled();
    set(want)?;
    Ok(want)
}