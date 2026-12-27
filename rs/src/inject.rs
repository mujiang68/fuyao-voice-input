//! 把文字送进当前光标所在窗口：剪贴板粘贴 或 模拟 Unicode 打字
use std::mem::size_of;
use std::ptr;
use std::thread;
use std::time::{Duration, Instant};

use crate::common;
use crate::win::*;

const VK_RETURN: u32 = 0x0D;
const VK_V: u32 = 0x56;
/// 粘贴后延迟恢复旧剪贴板的时间：给目标程序足够时间读取剪贴板
const RESTORE_DELAY_MS: u64 = 350;

fn key_input(vk: u16, scan: u16, flags: u32) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        u: INPUTUNION { ki: KEYBDINPUT { wVk: vk, wScan: scan, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
    }
}

pub fn vk_event(vk: u32, up: bool) -> INPUT {
    let scan = (unsafe { MapVirtualKeyW(vk, 0) } & 0xFF) as u16;
    let flags = if up { KEYEVENTF_KEYUP } else { 0 };
    key_input(vk as u16, scan, flags)
}

fn unicode_event(code: u16, up: bool) -> INPUT {
    let mut flags = KEYEVENTF_UNICODE;
    if up {
        flags |= KEYEVENTF_KEYUP;
    }
    key_input(0, code, flags)
}

pub fn send_inputs(events: &[INPUT]) -> u32 {
    if events.is_empty() {
        return 0;
    }
    unsafe { SendInput(events.len() as u32, events.as_ptr(), size_of::<INPUT>() as i32) }
}

/// 逐字符模拟键盘输入（Unicode），兼容大部分输入框；返回 Err 表示被系统拦截（如目标窗口是管理员权限）
pub fn type_text(text: &str) -> Result<(), String> {
    let codes: Vec<u16> = text.encode_utf16().collect();
    let mut events: Vec<INPUT> = Vec::with_capacity(40);
    for code in codes {
        events.push(unicode_event(code, false));
        events.push(unicode_event(code, true));
        if events.len() >= 40 {
            let n = events.len() as u32;
            if send_inputs(&events) < n {
                return Err("SendInput 被拦截（目标窗口可能是管理员权限）".into());
            }
            events.clear();
        }
    }
    if !events.is_empty() {
        let n = events.len() as u32;
        if send_inputs(&events) < n {
            return Err("SendInput 被拦截（目标窗口可能是管理员权限）".into());
        }
    }
    Ok(())
}

pub fn get_clipboard_text() -> Option<String> {
    for _ in 0..10 {
        unsafe {
            if OpenClipboard(ptr::null_mut()) != 0 {
                let mut out = None;
                if IsClipboardFormatAvailable(CF_UNICODETEXT) != 0 {
                    let h = GetClipboardData(CF_UNICODETEXT);
                    if !h.is_null() {
                        let p = GlobalLock(h) as *const u16;
                        if !p.is_null() {
                            let mut len = 0usize;
                            while *p.add(len) != 0 {
                                len += 1;
                            }
                            let slice = std::slice::from_raw_parts(p, len);
                            out = Some(String::from_utf16_lossy(slice));
                            GlobalUnlock(h);
                        }
                    }
                }
                CloseClipboard();
                return out;
            }
        }
        thread::sleep(Duration::from_millis(30));
    }
    None
}

pub fn set_clipboard_text(text: &str) -> Result<(), String> {
    let mut last = String::from("unknown");
    for _ in 0..15 {
        unsafe {
            if OpenClipboard(ptr::null_mut()) != 0 {
                let mut ok = false;
                let mut err = String::new();
                if EmptyClipboard() != 0 {
                    let w: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
                    let bytes = w.len() * 2;
                    let h = GlobalAlloc(GMEM_MOVEABLE, bytes);
                    if !h.is_null() {
                        let p = GlobalLock(h) as *mut u16;
                        if !p.is_null() {
                            ptr::copy_nonoverlapping(w.as_ptr(), p, w.len());
                            GlobalUnlock(h);
                            if SetClipboardData(CF_UNICODETEXT, h).is_null() {
                                GlobalFree(h);
                                err = "SetClipboardData failed".into();
                            } else {
                                ok = true;
                            }
                        } else {
                            GlobalFree(h);
                            err = "GlobalLock failed".into();
                        }
                    } else {
                        err = "GlobalAlloc failed".into();
                    }
                } else {
                    err = "EmptyClipboard failed".into();
                }
                CloseClipboard();
                if ok {
                    return Ok(());
                }
                last = err;
            }
        }
        thread::sleep(Duration::from_millis(30));
    }
    Err(format!("无法写入剪贴板: {}", last))
}

pub fn send_enter() {
    send_inputs(&[vk_event(VK_RETURN, false), vk_event(VK_RETURN, true)]);
}

struct PendingRestore {
    old: String,
    pasted: String,
    due: Instant,
}

/// 剪贴板粘贴状态机：粘贴后把「恢复旧剪贴板」改成非阻塞的定时任务，
/// 连续分段听写时后续文字不用再排等 350ms 的恢复延迟；同时正确接力保留最早的剪贴板内容。
pub struct PasteState {
    pending: Option<PendingRestore>,
}

impl PasteState {
    pub fn new() -> PasteState {
        PasteState { pending: None }
    }

    fn restore_now(&mut self) {
        if let Some(pr) = self.pending.take() {
            // 只有剪贴板仍然是本次粘贴的文字时才恢复，避免覆盖用户中途新复制的内容
            if get_clipboard_text().as_deref() == Some(pr.pasted.as_str()) {
                if let Err(e) = set_clipboard_text(&pr.old) {
                    common::log(format!("[inject] restore clipboard failed: {}", e));
                }
            }
        }
    }

    /// 到期则立即恢复（由注入线程的等待循环调用）
    pub fn restore_if_due(&mut self) {
        let expired = self.pending.as_ref().map(|p| Instant::now() >= p.due).unwrap_or(false);
        if expired {
            self.restore_now();
        }
    }

    /// 下次需要执行恢复的时间点
    pub fn next_due(&self) -> Option<Instant> {
        self.pending.as_ref().map(|p| p.due)
    }

    /// 把文字放进剪贴板并 Ctrl+V 粘贴；恢复旧剪贴板延后到 due 时刻，不阻塞本函数
    pub fn paste(&mut self, text: &str, restore: bool, press_enter: bool) -> Result<(), String> {
        // 上一次还没到恢复时间的：先立即恢复，保证新一次粘贴的 old 仍是最早的用户剪贴板
        self.restore_now();
        let old = if restore { get_clipboard_text() } else { None };
        set_clipboard_text(text)?;
        thread::sleep(Duration::from_millis(15));
        let ev = [
            vk_event(VK_CONTROL as u32, false),
            vk_event(VK_V, false),
            vk_event(VK_V, true),
            vk_event(VK_CONTROL as u32, true),
        ];
        let sent = send_inputs(&ev);
        if sent == 0 {
            // 文字已经留在剪贴板里：不恢复旧剪贴板，方便用户直接 Ctrl+V 手动粘贴
            return Err("无法自动粘贴（目标窗口可能是管理员权限），文字已放到剪贴板，请按 Ctrl+V 粘贴".into());
        }
        if press_enter {
            thread::sleep(Duration::from_millis(60));
            send_enter();
        }
        if let Some(old) = old {
            self.pending = Some(PendingRestore {
                old,
                pasted: text.to_string(),
                due: Instant::now() + Duration::from_millis(RESTORE_DELAY_MS),
            });
        }
        Ok(())
    }
}