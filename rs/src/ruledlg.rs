//! 热词 / 纠错规则管理窗口（原生 Win32，模态）
//! 支持查看、停用/启用、删除；每条操作立即写入 dict.json，主程序下次识别自动重载。
use core::ffi::c_void;
use std::mem::size_of;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::common::wide;
use crate::dict::{self, DictEntries};
use crate::ui::enter_modal;
use crate::win::*;

const CLS: &str = "VoiceInputRuleDlg";

const ID_RULES: i32 = 400;
const ID_HOT: i32 = 401;
const ID_FROM: i32 = 402;
const ID_TO: i32 = 403;
const ID_WORD: i32 = 404;
const ID_RULE_TOGGLE: i32 = 411;
const ID_RULE_DEL: i32 = 412;
const ID_RULE_ADD: i32 = 413;
const ID_HOT_TOGGLE: i32 = 414;
const ID_HOT_DEL: i32 = 415;
const ID_HOT_ADD: i32 = 416;

// ListBox 消息 / 样式（win.rs 只声明了用到的部分）
const LBS_NOTIFY: u32 = 0x0001;
const LB_ADDSTRING: u32 = 0x0180;
const LB_RESETCONTENT: u32 = 0x0184;
const LB_SETCURSEL: u32 = 0x0186;
const LB_GETCURSEL: u32 = 0x0188;

static CLASS_REGISTERED: AtomicBool = AtomicBool::new(false);

struct RuleState {
    font: HFONT,
    entries: DictEntries,
    hwnd_rules: HWND,
    hwnd_hot: HWND,
    hwnd_from: HWND,
    hwnd_to: HWND,
    hwnd_word: HWND,
    hwnd_status: HWND,
}

fn get_text(hwnd: HWND) -> String {
    let mut buf = [0u16; 512];
    let n = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
    if n <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..n as usize])
}

fn set_text(hwnd: HWND, s: &str) {
    let w = wide(s);
    unsafe {
        SetWindowTextW(hwnd, w.as_ptr());
    }
}

fn msg_box(hwnd: HWND, text: &str) -> i32 {
    unsafe {
        let t = wide(text);
        let c = wide("扶摇语音 · 热词和纠错");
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

unsafe fn lb_reset(h: HWND) {
    SendMessageW(h, LB_RESETCONTENT, 0, 0);
}

unsafe fn lb_add(h: HWND, s: &str) {
    let w = wide(s);
    SendMessageW(h, LB_ADDSTRING, 0, w.as_ptr() as LPARAM);
}

unsafe fn lb_sel(h: HWND) -> Option<usize> {
    let r = SendMessageW(h, LB_GETCURSEL, 0, 0);
    if r < 0 {
        None
    } else {
        Some(r as usize)
    }
}

unsafe fn lb_select(h: HWND, idx: usize) {
    SendMessageW(h, LB_SETCURSEL, idx, 0);
}

unsafe fn refresh_lists(st: &RuleState) {
    lb_reset(st.hwnd_rules);
    for (a, b) in &st.entries.rules {
        lb_add(st.hwnd_rules, &format!("{} → {}", a, b));
    }
    for (a, b) in &st.entries.disabled_rules {
        lb_add(st.hwnd_rules, &format!("【已停用】{} → {}", a, b));
    }
    lb_reset(st.hwnd_hot);
    for w in &st.entries.hotwords {
        lb_add(st.hwnd_hot, w);
    }
    for w in &st.entries.disabled_hotwords {
        lb_add(st.hwnd_hot, &format!("【已停用】{}", w));
    }
}

/// 保存并把状态写到界面；失败时弹出提示并返回 false
unsafe fn persist(hwnd: HWND, st: &RuleState) -> bool {
    match dict::save_entries(&st.entries) {
        Ok(()) => {
            let msg = format!(
                "已保存：生效纠错 {} 条，停用 {} 条；生效热词 {} 个，停用 {} 个。",
                st.entries.rules.len(),
                st.entries.disabled_rules.len(),
                st.entries.hotwords.len(),
                st.entries.disabled_hotwords.len()
            );
            set_text(st.hwnd_status, &msg);
            true
        }
        Err(e) => {
            msg_box(hwnd, &format!("写入 dict.json 失败：{}", e));
            false
        }
    }
}

unsafe fn toggle_rule(hwnd: HWND, st: &mut RuleState, idx: usize) {
    let n = st.entries.rules.len();
    if idx < n {
        let r = st.entries.rules.remove(idx);
        st.entries.disabled_rules.push(r);
    } else {
        let j = idx - n;
        if j < st.entries.disabled_rules.len() {
            let r = st.entries.disabled_rules.remove(j);
            st.entries.rules.push(r);
        }
    }
    if persist(hwnd, st) {
        refresh_lists(st);
        let total = st.entries.rules.len() + st.entries.disabled_rules.len();
        if total > 0 {
            lb_select(st.hwnd_rules, idx.min(total - 1));
        }
    }
}

unsafe fn delete_rule(hwnd: HWND, st: &mut RuleState, idx: usize) {
    let n = st.entries.rules.len();
    if idx < n {
        st.entries.rules.remove(idx);
    } else {
        let j = idx - n;
        if j < st.entries.disabled_rules.len() {
            st.entries.disabled_rules.remove(j);
        }
    }
    if persist(hwnd, st) {
        refresh_lists(st);
        let total = st.entries.rules.len() + st.entries.disabled_rules.len();
        if total > 0 {
            lb_select(st.hwnd_rules, idx.min(total - 1));
        }
    }
}

unsafe fn toggle_hot(hwnd: HWND, st: &mut RuleState, idx: usize) {
    let n = st.entries.hotwords.len();
    if idx < n {
        let w = st.entries.hotwords.remove(idx);
        st.entries.disabled_hotwords.push(w);
    } else {
        let j = idx - n;
        if j < st.entries.disabled_hotwords.len() {
            let w = st.entries.disabled_hotwords.remove(j);
            st.entries.hotwords.push(w);
        }
    }
    if persist(hwnd, st) {
        refresh_lists(st);
        let total = st.entries.hotwords.len() + st.entries.disabled_hotwords.len();
        if total > 0 {
            lb_select(st.hwnd_hot, idx.min(total - 1));
        }
    }
}

unsafe fn delete_hot(hwnd: HWND, st: &mut RuleState, idx: usize) {
    let n = st.entries.hotwords.len();
    if idx < n {
        st.entries.hotwords.remove(idx);
    } else {
        let j = idx - n;
        if j < st.entries.disabled_hotwords.len() {
            st.entries.disabled_hotwords.remove(j);
        }
    }
    if persist(hwnd, st) {
        refresh_lists(st);
        let total = st.entries.hotwords.len() + st.entries.disabled_hotwords.len();
        if total > 0 {
            lb_select(st.hwnd_hot, idx.min(total - 1));
        }
    }
}

fn validate_word(raw: &str, what: &str) -> Result<String, String> {
    let t = raw.trim();
    if t.is_empty() {
        return Err(format!("{}不能为空。", what));
    }
    if t.chars().count() > 64 {
        return Err(format!("{}太长（最多 64 个字符）。", what));
    }
    if t.chars().any(|c| c == '\n' || c == '\r' || c == '\t') {
        return Err(format!("{}不能包含换行或制表符。", what));
    }
    Ok(t.to_string())
}

unsafe fn add_rule(hwnd: HWND, st: &mut RuleState) {
    let from = match validate_word(&get_text(st.hwnd_from), "识别错的词") {
        Ok(s) => s,
        Err(e) => {
            msg_box(hwnd, &e);
            return;
        }
    };
    let to = match validate_word(&get_text(st.hwnd_to), "正确写法") {
        Ok(s) => s,
        Err(e) => {
            msg_box(hwnd, &e);
            return;
        }
    };
    if from == to {
        msg_box(hwnd, "识别错的词和正确写法相同，不需要纠错。");
        return;
    }
    // 停用列表里的同一条规则重新添加 = 启用并更新
    st.entries.disabled_rules.retain(|(a, _)| a != &from);
    if let Some(pos) = st.entries.rules.iter().position(|(a, _)| a == &from) {
        st.entries.rules[pos].1 = to.clone();
    } else {
        st.entries.rules.push((from.clone(), to.clone()));
    }
    if persist(hwnd, st) {
        set_text(st.hwnd_from, "");
        set_text(st.hwnd_to, "");
        refresh_lists(st);
        let idx = st.entries.rules.iter().position(|(a, _)| a == &from).unwrap_or(0);
        lb_select(st.hwnd_rules, idx);
    }
}

unsafe fn add_hot(hwnd: HWND, st: &mut RuleState) {
    let word = match validate_word(&get_text(st.hwnd_word), "热词") {
        Ok(s) => s,
        Err(e) => {
            msg_box(hwnd, &e);
            return;
        }
    };
    if word.chars().count() < 2 {
        msg_box(hwnd, "热词至少需要 2 个字符。");
        return;
    }
    st.entries.disabled_hotwords.retain(|w| w != &word);
    if !st.entries.hotwords.iter().any(|w| w == &word) {
        st.entries.hotwords.push(word.clone());
    }
    if persist(hwnd, st) {
        set_text(st.hwnd_word, "");
        refresh_lists(st);
        let idx = st.entries.hotwords.iter().position(|w| w == &word).unwrap_or(0);
        lb_select(st.hwnd_hot, idx);
    }
}

unsafe extern "system" fn rule_wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = &*(lp as *const CREATESTRUCTW);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
        return DefWindowProcW(hwnd, msg, wp, lp);
    }
    let ptr_state = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut RuleState;
    if msg == WM_COMMAND && !ptr_state.is_null() {
        let id = (wp & 0xFFFF) as i32;
        let code = ((wp >> 16) & 0xFFFF) as u32;
        // BN_CLICKED=0；LBN_DBLCLK=2；按钮和默认/ESC 命令都放行
        if code == 0 || code == 2 || id == IDOK || id == IDCANCEL {
            let st = &mut *ptr_state;
            match id {
                ID_RULE_TOGGLE => {
                    if let Some(i) = lb_sel(st.hwnd_rules) {
                        toggle_rule(hwnd, st, i);
                    } else {
                        set_text(st.hwnd_status, "请先在纠错规则列表里选中一条。");
                    }
                }
                ID_RULE_DEL => {
                    if let Some(i) = lb_sel(st.hwnd_rules) {
                        delete_rule(hwnd, st, i);
                    } else {
                        set_text(st.hwnd_status, "请先在纠错规则列表里选中一条。");
                    }
                }
                ID_HOT_TOGGLE => {
                    if let Some(i) = lb_sel(st.hwnd_hot) {
                        toggle_hot(hwnd, st, i);
                    } else {
                        set_text(st.hwnd_status, "请先在热词列表里选中一个。");
                    }
                }
                ID_HOT_DEL => {
                    if let Some(i) = lb_sel(st.hwnd_hot) {
                        delete_hot(hwnd, st, i);
                    } else {
                        set_text(st.hwnd_status, "请先在热词列表里选中一个。");
                    }
                }
                ID_RULE_ADD => add_rule(hwnd, st),
                ID_HOT_ADD => add_hot(hwnd, st),
                IDOK | IDCANCEL => {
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
    if msg == WM_CTLCOLORSTATIC {
        let hdc = wp as HDC;
        SetBkMode(hdc, TRANSPARENT);
        return GetStockObject(WHITE_BRUSH) as LRESULT;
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

pub fn show(owner: HWND) -> bool {
    let _modal = enter_modal();
    let entries = match dict::read_entries() {
        Ok(e) => e,
        Err(e) => {
            let t = wide(&e);
            let c = wide("扶摇语音 · 热词和纠错");
            unsafe {
                MessageBoxW(owner, t.as_ptr(), c.as_ptr(), MB_OK | MB_ICONWARNING);
            }
            return false;
        }
    };
    unsafe {
        let hinst = GetModuleHandleW(ptr::null());
        let cls_w = wide(CLS);
        if !CLASS_REGISTERED.load(Ordering::SeqCst) {
            let wc = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                style: CS_VREDRAW | 0x0002,
                lpfnWndProc: Some(rule_wndproc),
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
                return false;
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

        let inner_w = sx(610);
        let inner_h = sy(520);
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
        let state = Box::new(RuleState {
            font,
            entries,
            hwnd_rules: ptr::null_mut(),
            hwnd_hot: ptr::null_mut(),
            hwnd_from: ptr::null_mut(),
            hwnd_to: ptr::null_mut(),
            hwnd_word: ptr::null_mut(),
            hwnd_status: ptr::null_mut(),
        });
        let st_ptr = Box::into_raw(state);
        let title = wide("热词与纠错规则 · 扶摇语音");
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
            return false;
        }
        let st = &mut *st_ptr;
        let label = |text: &str, x: i32, y: i32, w: i32, h: i32| {
            add_ctrl(hwnd, hinst, "STATIC", text, 0, 0, sx(x), sy(y), sx(w), sy(h), 0, font)
        };
        let edit = |text: &str, x: i32, y: i32, w: i32, h: i32, id: i32| {
            add_ctrl(hwnd, hinst, "EDIT", text, WS_TABSTOP | ES_AUTOHSCROLL, WS_EX_CLIENTEDGE, sx(x), sy(y), sx(w), sy(h), id, font)
        };
        let listbox = |x: i32, y: i32, w: i32, h: i32, id: i32| {
            add_ctrl(
                hwnd,
                hinst,
                "LISTBOX",
                "",
                WS_TABSTOP | WS_VSCROLL | WS_BORDER | LBS_NOTIFY,
                WS_EX_CLIENTEDGE,
                sx(x),
                sy(y),
                sx(w),
                sy(h),
                id,
                font,
            )
        };
        let button = |text: &str, x: i32, y: i32, w: i32, h: i32, id: i32| {
            add_ctrl(hwnd, hinst, "BUTTON", text, WS_TABSTOP | BS_PUSHBUTTON, 0, sx(x), sy(y), sx(w), sy(h), id, font)
        };

        label("纠错规则（识别错 → 正确写法，精确替换；双击可停用/启用）", 18, 14, 560, 22);
        st.hwnd_rules = listbox(18, 38, 390, 176, ID_RULES);
        button("停用 / 启用所选", 420, 38, 170, 28, ID_RULE_TOGGLE);
        button("删除所选规则", 420, 74, 170, 28, ID_RULE_DEL);
        label("识别错的词", 18, 222, 160, 18);
        label("正确写法", 216, 222, 160, 18);
        st.hwnd_from = edit("", 18, 242, 180, 24, ID_FROM);
        label("→", 200, 244, 16, 22);
        st.hwnd_to = edit("", 216, 242, 190, 24, ID_TO);
        button("添加纠错规则", 420, 240, 170, 28, ID_RULE_ADD);

        label("热词（3 个汉字以上支持差 1 字/同音纠错；英文会自动纠正大小写）", 18, 280, 560, 22);
        st.hwnd_hot = listbox(18, 304, 390, 120, ID_HOT);
        button("停用 / 启用所选", 420, 304, 170, 28, ID_HOT_TOGGLE);
        button("删除所选热词", 420, 340, 170, 28, ID_HOT_DEL);
        label("新热词（至少 2 个字符）", 18, 432, 260, 18);
        st.hwnd_word = edit("", 18, 452, 260, 24, ID_WORD);
        button("添加热词", 288, 450, 120, 28, ID_HOT_ADD);

        st.hwnd_status = label("", 18, 490, 460, 22);
        button("关闭", 496, 480, 94, 28, IDOK);

        refresh_lists(st);
        ShowWindow(hwnd, SW_SHOW);
        UpdateWindow(hwnd);
        SetForegroundWindow(hwnd);
        let focus = if !st.hwnd_rules.is_null() { st.hwnd_rules } else { hwnd };
        SetFocus(focus);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, ptr::null_mut(), 0, 0) > 0 {
            if IsDialogMessageW(hwnd, &msg) == 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        let st_box = Box::from_raw(st_ptr);
        if !st_box.font.is_null() {
            DeleteObject(st_box.font);
        }
        true
    }
}