//! 添加热词 / 纠错的小弹窗（原生 Win32，模态）
use core::ffi::c_void;
use std::mem::size_of;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::common::wide;
use crate::ui::enter_modal;
use crate::win::*;

const CLS: &str = "VoiceInputDictDlg";
const ID_EDIT: i32 = 301;
const ID_EDIT2: i32 = 302;

static CLASS_REGISTERED: AtomicBool = AtomicBool::new(false);

struct DlgState {
    font: HFONT,
    hwnd_edit: HWND,
    hwnd_edit2: HWND,
    correction: bool,
    result: Option<(String, String)>,
}

fn get_text(hwnd: HWND) -> String {
    let mut buf = [0u16; 512];
    let n = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
    if n <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..n as usize])
}

fn msg_box(hwnd: HWND, text: &str) -> i32 {
    unsafe {
        let t = wide(text);
        let c = wide("扶摇语音 · 纠错词典");
        MessageBoxW(hwnd, t.as_ptr(), c.as_ptr(), MB_OK | MB_ICONWARNING)
    }
}

unsafe fn add_ctrl(
    parent: HWND,
    hinst: HINSTANCE,
    class: &str,
    text: &str,
    style: u32,
    ex_style: u32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    id: i32,
    font: HFONT,
) -> HWND {
    let cls = wide(class);
    let txt = wide(text);
    let hwnd = CreateWindowExW(
        ex_style,
        cls.as_ptr(),
        txt.as_ptr(),
        WS_CHILD | WS_VISIBLE | style,
        x,
        y,
        w,
        h,
        parent,
        id as usize as HMENU,
        hinst,
        ptr::null_mut(),
    );
    if !hwnd.is_null() && !font.is_null() {
        SendMessageW(hwnd, WM_SETFONT, font as usize, 1);
    }
    hwnd
}

unsafe extern "system" fn dlg_wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = &*(lp as *const CREATESTRUCTW);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
        return DefWindowProcW(hwnd, msg, wp, lp);
    }
    let ptr_state = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut DlgState;
    if msg == WM_COMMAND && !ptr_state.is_null() {
        let id = (wp & 0xFFFF) as i32;
        let code = ((wp >> 16) & 0xFFFF) as u32;
        if code == 0 || id == IDOK || id == IDCANCEL {
            let st = &mut *ptr_state;
            match id {
                IDOK => {
                    let a = get_text(st.hwnd_edit).trim().to_string();
                    if a.is_empty() {
                        msg_box(hwnd, if st.correction { "请填写识别错的词。" } else { "请输入要加入的热词。" });
                        return 0;
                    }
                    if a.chars().count() > 64 {
                        msg_box(hwnd, "内容太长（最多 64 个字符）。");
                        return 0;
                    }
                    if st.correction {
                        let b = get_text(st.hwnd_edit2).trim().to_string();
                        if b.is_empty() {
                            msg_box(hwnd, "请填写正确写法。");
                            return 0;
                        }
                        if b.chars().count() > 64 {
                            msg_box(hwnd, "正确写法太长（最多 64 个字符）。");
                            return 0;
                        }
                        if a == b {
                            msg_box(hwnd, "识别错的词和正确写法相同，不需要纠错。");
                            return 0;
                        }
                        st.result = Some((a, b));
                    } else {
                        if a.chars().count() < 2 {
                            msg_box(hwnd, "热词至少需要 2 个字符。");
                            return 0;
                        }
                        st.result = Some((a.clone(), a));
                    }
                    DestroyWindow(hwnd);
                }
                IDCANCEL => {
                    st.result = None;
                    DestroyWindow(hwnd);
                }
                _ => {}
            }
        }
        return 0;
    }
    if msg == WM_KEYDOWN && wp == VK_ESCAPE as usize {
        DestroyWindow(hwnd);
        return 0;
    }
    if msg == WM_CLOSE {
        DestroyWindow(hwnd);
        return 0;
    }
    if msg == WM_DESTROY {
        PostQuitMessage(0);
        return 0;
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

/// correction=true：两栏“识别错的词 / 正确写法”，返回 Some((错, 对))；
/// correction=false：单栏“热词”，返回 Some((热词, 热词))。取消返回 None。
pub fn show(owner: HWND, correction: bool, prefill: &str) -> Option<(String, String)> {
    let _modal = enter_modal();
    unsafe {
        let hinst = GetModuleHandleW(ptr::null());
        let cls_w = wide(CLS);
        if !CLASS_REGISTERED.load(Ordering::SeqCst) {
            let wc = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                style: CS_VREDRAW | 0x0002,
                lpfnWndProc: Some(dlg_wndproc),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: hinst,
                hIcon: ptr::null_mut(),
                hCursor: LoadCursorW(ptr::null_mut(), 32512 as *const u16),
                hbrBackground: 6usize as HBRUSH,
                lpszMenuName: ptr::null(),
                lpszClassName: cls_w.as_ptr(),
                hIconSm: ptr::null_mut(),
            };
            let atom = RegisterClassExW(&wc);
            if atom == 0 && GetLastError() != 1410 {
                return None;
            }
            CLASS_REGISTERED.store(true, Ordering::SeqCst);
        }
        let dpi_y = {
            let screen_dc = GetDC(ptr::null_mut());
            let d = GetDeviceCaps(screen_dc, LOGPIXELSY).max(96);
            ReleaseDC(ptr::null_mut(), screen_dc);
            d
        };
        let sx = |v: i32| MulDiv(v, dpi_y, 96);
        let sy = |v: i32| MulDiv(v, dpi_y, 96);
        let face = wide("Microsoft YaHei UI");
        let font = CreateFontW(-MulDiv(9, dpi_y, 72), 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 5, 0, face.as_ptr());

        let inner_w = sx(if correction { 470 } else { 430 });
        let inner_h = sy(if correction { 220 } else { 175 });
        let style = WS_POPUP | WS_CAPTION | WS_SYSMENU;
        let ex_style = WS_EX_DLGMODALFRAME;
        let mut rc = RECT { left: 0, top: 0, right: inner_w, bottom: inner_h };
        AdjustWindowRectEx(&mut rc, style, 0, ex_style);
        let outer_w = rc.right - rc.left;
        let outer_h = rc.bottom - rc.top;
        let scr_w = GetSystemMetrics(SM_CXSCREEN);
        let scr_h = GetSystemMetrics(SM_CYSCREEN);
        let mut wx = ((scr_w - outer_w) / 2).max(0);
        let mut wy = ((scr_h - outer_h) / 2).max(0);
        if !owner.is_null() {
            let mut orc = RECT::default();
            if GetWindowRect(owner, &mut orc) != 0 && orc.right > orc.left && orc.bottom > orc.top {
                wx = ((orc.left + orc.right - outer_w) / 2).max(0);
                wy = ((orc.top + orc.bottom - outer_h) / 2).max(0);
            }
        }
        let state = Box::new(DlgState {
            font,
            hwnd_edit: ptr::null_mut(),
            hwnd_edit2: ptr::null_mut(),
            correction,
            result: None,
        });
        let st_ptr = Box::into_raw(state);
        let title = wide(if correction { "纠错本次文字 · 扶摇语音" } else { "添加热词 · 扶摇语音" });
        let hwnd = CreateWindowExW(
            ex_style,
            cls_w.as_ptr(),
            title.as_ptr(),
            style,
            wx,
            wy,
            outer_w,
            outer_h,
            owner,
            ptr::null_mut(),
            hinst,
            st_ptr as *mut c_void,
        );
        if hwnd.is_null() {
            let _ = Box::from_raw(st_ptr);
            return None;
        }
        let st = &mut *st_ptr;
        let label = |text: &str, x: i32, y: i32, w: i32, h: i32| {
            add_ctrl(hwnd, hinst, "STATIC", text, 0, 0, sx(x), sy(y), sx(w), sy(h), 0, font)
        };
        let edit = |text: &str, x: i32, y: i32, w: i32, h: i32, id: i32| {
            add_ctrl(hwnd, hinst, "EDIT", text, WS_TABSTOP | ES_AUTOHSCROLL, WS_EX_CLIENTEDGE, sx(x), sy(y), sx(w), sy(h), id, font)
        };
        let button = |text: &str, x: i32, y: i32, w: i32, h: i32, id: i32, default: bool| {
            let bs = if default { BS_DEFPUSHBUTTON } else { BS_PUSHBUTTON };
            add_ctrl(hwnd, hinst, "BUTTON", text, WS_TABSTOP | bs, 0, sx(x), sy(y), sx(w), sy(h), id, font)
        };
        if correction {
            label("识别错的词：", 22, 24, 90, 22);
            st.hwnd_edit = edit(prefill, 112, 20, 330, 24, ID_EDIT);
            label("正确写法：", 22, 66, 90, 22);
            st.hwnd_edit2 = edit("", 112, 62, 330, 24, ID_EDIT2);
            label("保存后会写入 dict.json：自动替换错词，并把正确写法加入热词。", 22, 106, 430, 22);
            label("之后在浮窗右键可继续添加。", 22, 128, 430, 22);
            button("保存", 268, 168, 82, 28, IDOK, true);
            button("取消", 360, 168, 82, 28, IDCANCEL, false);
        } else {
            label("热词：", 22, 24, 70, 22);
            st.hwnd_edit = edit(prefill, 90, 20, 320, 24, ID_EDIT);
            label("2 个字符以上；3 个汉字以上的热词支持差 1 字 / 同音错字自动纠正。", 22, 62, 390, 22);
            label("例如：扶摇语音、木匠的世界、ESP32", 22, 86, 390, 22);
            button("保存", 228, 124, 82, 28, IDOK, true);
            button("取消", 320, 124, 82, 28, IDCANCEL, false);
        }
        ShowWindow(hwnd, SW_SHOW);
        UpdateWindow(hwnd);
        SetForegroundWindow(hwnd);
        let focus = if !st.hwnd_edit.is_null() { st.hwnd_edit } else { hwnd };
        SetFocus(focus);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, ptr::null_mut(), 0, 0) > 0 {
            if IsDialogMessageW(hwnd, &msg) == 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        let mut st_box = Box::from_raw(st_ptr);
        if !st_box.font.is_null() {
            DeleteObject(st_box.font);
        }
        st_box.result.take()
    }
}