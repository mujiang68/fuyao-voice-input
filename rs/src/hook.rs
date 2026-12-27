//! 全局低级键盘钩子：在系统处理之前吃掉主快捷键（默认 Win+H）和英文快捷键（默认 Ctrl+Alt+E），触发听写
use std::ptr;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use crate::inject;
use crate::win::*;

const MOD_WIN: u32 = 1;
const MOD_CTRL: u32 = 2;
const MOD_ALT: u32 = 4;
const MOD_SHIFT: u32 = 8;

#[derive(Clone, Copy)]
struct HotkeySlot {
    mods: u32,
    vk: u32,
    swallow: bool,
}

pub struct HotkeyState {
    slots: [HotkeySlot; 2],
    n: usize,
    hwnd: HWND,
    win_down: bool,
    win_combo_used: bool,
    process_injected: bool,
}

static mut HK_PTR: *mut HotkeyState = ptr::null_mut();

pub fn parse_hotkey(s: &str) -> Result<(u32, u32), String> {
    let low = s.replace(' ', "").to_lowercase();
    let parts: Vec<&str> = low.split('+').filter(|p| !p.is_empty()).collect();
    if parts.is_empty() {
        return Err("空快捷键".into());
    }
    let key = parts[parts.len() - 1];
    let mut mods = 0u32;
    for m in &parts[..parts.len() - 1] {
        match *m {
            "win" => mods |= MOD_WIN,
            "ctrl" => mods |= MOD_CTRL,
            "alt" => mods |= MOD_ALT,
            "shift" => mods |= MOD_SHIFT,
            other => return Err(format!("不支持的修饰键: {}", other)),
        }
    }
    if matches!(key, "win" | "ctrl" | "alt" | "shift") {
        return Err(format!("快捷键缺少主键: {}", s));
    }
    let chars: Vec<char> = key.chars().collect();
    let vk: u32 = if chars.len() == 1 && chars[0].is_ascii_alphanumeric() {
        chars[0].to_ascii_uppercase() as u32
    } else if let Some(rest) = key.strip_prefix('f') {
        match rest.parse::<u32>() {
            Ok(n) if (1..=12).contains(&n) => 0x70 + n - 1,
            _ => return Err(format!("不支持的按键: {}", key)),
        }
    } else {
        return Err(format!("不支持的按键: {}", key));
    };
    Ok((mods, vk))
}

/// 设置窗口保存前校验两个快捷键：主快捷键必填；英文快捷键可留空；两者不能完全相同
pub fn validate_pair(hotkey: &str, alt_hotkey: &str) -> Result<(), String> {
    let main = parse_hotkey(hotkey).map_err(|e| format!("主快捷键无效：{}", e))?;
    let alt = alt_hotkey.trim();
    if !alt.is_empty() {
        let a = parse_hotkey(alt).map_err(|e| format!("英文快捷键无效：{}", e))?;
        if a == main {
            return Err("英文快捷键不能与主快捷键相同".into());
        }
    }
    Ok(())
}

unsafe fn mods_match(slot: &HotkeySlot, win_down: bool) -> bool {
    let mut have = 0u32;
    if win_down {
        have |= MOD_WIN;
    }
    if (GetAsyncKeyState(VK_CONTROL) as u16 & 0x8000) != 0 {
        have |= MOD_CTRL;
    }
    if (GetAsyncKeyState(VK_MENU) as u16 & 0x8000) != 0 {
        have |= MOD_ALT;
    }
    if (GetAsyncKeyState(VK_SHIFT) as u16 & 0x8000) != 0 {
        have |= MOD_SHIFT;
    }
    have == slot.mods
}

unsafe fn mask_start_menu() {
    let ev = [
        inject::vk_event(VK_LCONTROL, false),
        inject::vk_event(VK_LCONTROL, true),
        inject::vk_event(VK_LWIN, true),
    ];
    inject::send_inputs(&ev);
}

unsafe extern "system" fn hook_proc(n_code: i32, w_param: WPARAM, l_param: LPARAM) -> LRESULT {
    if n_code < 0 || HK_PTR.is_null() {
        return CallNextHookEx(ptr::null_mut(), n_code, w_param, l_param);
    }
    let st = &mut *HK_PTR;
    let kb = &*(l_param as *const KBDLLHOOKSTRUCT);
    if (kb.flags & LLKHF_INJECTED) != 0 && !st.process_injected {
        return CallNextHookEx(ptr::null_mut(), n_code, w_param, l_param);
    }
    let vk = kb.vkCode;
    let wp = w_param as u32;
    let down = wp == WM_KEYDOWN || wp == WM_SYSKEYDOWN;
    let up = wp == WM_KEYUP || wp == WM_SYSKEYUP;

    if vk == VK_LWIN || vk == VK_RWIN {
        if down {
            st.win_down = true;
            return CallNextHookEx(ptr::null_mut(), n_code, w_param, l_param);
        }
        if up {
            st.win_down = false;
            if st.win_combo_used {
                st.win_combo_used = false;
                let any_win = st.slots[..st.n].iter().any(|s| s.mods & MOD_WIN != 0);
                if any_win {
                    // 吞掉物理 Win 抬起，自行补发干净的事件序列，避免弹出开始菜单
                    mask_start_menu();
                    return 1;
                }
                return CallNextHookEx(ptr::null_mut(), n_code, w_param, l_param);
            }
        }
    }

    if down {
        for i in 0..st.n {
            if st.slots[i].vk == vk {
                if st.slots[i].swallow {
                    return 1; // 按住不放的自动重复一并吞掉
                }
                if mods_match(&st.slots[i], st.win_down) {
                    st.slots[i].swallow = true;
                    if st.slots[i].mods & MOD_WIN != 0 {
                        st.win_combo_used = true;
                    }
                    PostMessageW(st.hwnd, WM_APP_HOTKEY, i as WPARAM, 0);
                    return 1;
                }
            }
        }
    } else if up {
        let mut swallowed = false;
        for i in 0..st.n {
            if st.slots[i].vk == vk && st.slots[i].swallow {
                st.slots[i].swallow = false;
                swallowed = true;
            }
        }
        if swallowed {
            return 1;
        }
    }
    CallNextHookEx(ptr::null_mut(), n_code, w_param, l_param)
}

pub struct HookHandle {
    pub tid: u32,
    pub hook: HHOOK,
    _state: Box<HotkeyState>,
}

impl HookHandle {
    pub fn stop(&self) {
        unsafe {
            let _ = UnhookWindowsHookEx(self.hook);
            PostThreadMessageW(self.tid, WM_QUIT, 0, 0);
        }
    }
}

pub fn start(hotkey: &str, alt_hotkey: &str, target: HWND) -> Result<HookHandle, String> {
    validate_pair(hotkey, alt_hotkey)?;
    let (mods, vk) = parse_hotkey(hotkey)?;
    let mut slots = [
        HotkeySlot { mods, vk, swallow: false },
        HotkeySlot { mods: 0, vk: 0, swallow: false },
    ];
    let mut n = 1usize;
    let alt = alt_hotkey.trim();
    if !alt.is_empty() {
        let (am, av) = parse_hotkey(alt)?;
        slots[1] = HotkeySlot { mods: am, vk: av, swallow: false };
        n = 2;
    }
    let state = Box::new(HotkeyState {
        slots,
        n,
        hwnd: target,
        win_down: false,
        win_combo_used: false,
        process_injected: false,
    });
    let state_ptr = Box::into_raw(state);
    unsafe {
        HK_PTR = state_ptr;
    }
    let (tx, rx) = mpsc::channel::<Result<(u32, usize), String>>();
    thread::spawn(move || unsafe {
        let tid = GetCurrentThreadId();
        let hook = SetWindowsHookExW(WH_KEYBOARD_LL, hook_proc, ptr::null_mut(), 0);
        if hook.is_null() {
            let _ = tx.send(Err(format!("SetWindowsHookExW 失败 (err={})", GetLastError())));
            return;
        }
        let _ = tx.send(Ok((tid, hook as usize)));
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    });
    match rx.recv_timeout(Duration::from_secs(3)) {
        Ok(Ok((tid, hook))) => Ok(HookHandle { tid, hook: hook as HHOOK, _state: unsafe { Box::from_raw(state_ptr) } }),
        Ok(Err(e)) => {
            unsafe {
                let _ = Box::from_raw(state_ptr);
                HK_PTR = ptr::null_mut();
            }
            Err(e)
        }
        Err(_) => Err("热键钩子启动超时".into()),
    }
}