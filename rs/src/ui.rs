//! 屏幕上的听写浮窗（可用鼠标拖动、不抢焦点）和系统托盘图标，全部原生 GDI 绘制
use core::ffi::c_void;
use std::mem::size_of;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::common::{truncate_chars, wide};
use crate::win::*;

/// 逻辑尺寸（96 DPI 下的像素），实际尺寸按屏幕 DPI 等比缩放
pub const OV_W: i32 = 660;
pub const OV_H: i32 = 116;

const MENU_TOGGLE: i32 = 1001;
const MENU_ENG_SV: i32 = 2001;
const MENU_ENG_WP: i32 = 2002;
const MENU_ENG_PK: i32 = 2003;
const MENU_SETTINGS: i32 = 2200;
const MENU_AUTOSTART: i32 = 2100;
const MENU_METHOD_PASTE: i32 = 3001;
const MENU_METHOD_TYPE: i32 = 3002;
const MENU_ABOUT: i32 = 3900;
const MENU_QUIT: i32 = 4000;
const MENU_CLEAN_CACHE: i32 = 4100;
// 浮窗右键菜单专用
const MENU_CTX_COPY_CUR: i32 = 6001;
const MENU_CTX_PASTE_CUR: i32 = 6002;
const MENU_CTX_COPY_LAST: i32 = 6003;
const MENU_CTX_RESET: i32 = 6004;
const MENU_CTX_HIDE: i32 = 6005;
const MENU_CTX_ADD_HOTWORD: i32 = 6006;
const MENU_CTX_ADD_CORRECTION: i32 = 6007;
// 听写历史动态菜单项：5000..5099 = 重新粘贴，5100..5199 = 复制
const HIST_PASTE_BASE: i32 = 5000;
const HIST_COPY_BASE: i32 = 5100;
const HIST_MENU_MAX: usize = 10;

static CLASS_REGISTERED: AtomicBool = AtomicBool::new(false);
static MODAL_ACTIVE: AtomicBool = AtomicBool::new(false);

pub fn modal_active() -> bool {
    MODAL_ACTIVE.load(Ordering::SeqCst)
}

/// 模态菜单 / 设置窗口期间置位：主控制窗口的 WM_TIMER / 托盘 / 热键消息暂不处理，
/// 避免嵌套消息循环里重入 App::poll
pub struct ModalGuard;

pub fn enter_modal() -> ModalGuard {
    MODAL_ACTIVE.store(true, Ordering::SeqCst);
    ModalGuard
}

impl Drop for ModalGuard {
    fn drop(&mut self) {
        MODAL_ACTIVE.store(false, Ordering::SeqCst);
    }
}

fn set_utf16(dst: &mut Vec<u16>, s: &str) {
    dst.clear();
    dst.extend(s.encode_utf16());
}

/// 浮窗位置：主显示器工作区（已扣除任务栏/停靠栏）水平居中、靠下
fn overlay_pos(w: i32, h: i32, scale: f32) -> (i32, i32) {
    let pt = POINT { x: 0, y: 0 };
    let (l, t, r, b) = unsafe {
        let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTOPRIMARY);
        let mut mi = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !mon.is_null() && GetMonitorInfoW(mon, &mut mi) != 0 {
            (mi.rcWork.left, mi.rcWork.top, mi.rcWork.right, mi.rcWork.bottom)
        } else {
            (0, 0, GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN))
        }
    };
    let margin = ((86.0 * scale) as i32).max(12);
    let x = l + ((r - l) - w) / 2;
    let y = b - h - margin;
    let x = x.max(l).min((r - w).max(l));
    let y = y.max(t).min((b - h).max(t));
    (x, y)
}

/// 把浮窗坐标限制在整个虚拟桌面（所有显示器）范围内，避免拖出屏幕后找不回来
fn clamp_to_virtual(x: i32, y: i32, w: i32, h: i32) -> (i32, i32) {
    unsafe {
        let vl = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let vt = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN);
        let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN);
        if vw <= 0 || vh <= 0 {
            return (x, y);
        }
        let vr = vl + vw;
        let vb = vt + vh;
        let x = x.max(vl).min((vr - w).max(vl));
        let y = y.max(vt).min((vb - h).max(vt));
        (x, y)
    }
}

pub struct Overlay {
    hwnd: HWND,
    /// 主控制窗口：浮窗右键时给它 PostMessage(WM_APP_OVERLAY_MENU) 弹菜单
    owner: HWND,
    pub visible: bool,
    w: i32,
    h: i32,
    scale: f32,
    /// 拖动后的窗口左上角坐标；None 表示跟随默认位置（主屏底部居中）
    pos: Option<(i32, i32)>,
    dragging: bool,
    drag_dx: i32,
    drag_dy: i32,
    /// 一次拖动结束后产出的最终坐标，由 App::poll 取走并写入 config.json
    drag_end: Option<(i32, i32)>,
    /// 双击浮窗回到底部后置位，由 App::poll 取走并清掉 config 里的 x/y
    reset_pending: bool,
    full_text: String,
    display: String,
    interim: String,
    status: String,
    status_color: u32,
    hint: String,
    dot_color: u32,
    meter_ratio: f32,
    meter_color: u32,
    // 预编码的 UTF-16 文本：25ms 级重绘时不再每帧重新分配
    status_w: Vec<u16>,
    hint_w: Vec<u16>,
    display_w: Vec<u16>,
    interim_w: Vec<u16>,
    mem_dc: HDC,
    bmp: HBITMAP,
    old_bmp: *mut c_void,
    font_small: HFONT,
    font_text: HFONT,
    brushes: Vec<(u32, HBRUSH)>,
    pens: Vec<(u32, i32, *mut c_void)>,
}

impl Overlay {
    pub fn create(hinst: HINSTANCE, saved_pos: Option<(i32, i32)>, owner: HWND) -> Result<Box<Overlay>, String> {
        let class_name = wide("VoiceInputOverlay");
        if !CLASS_REGISTERED.load(Ordering::SeqCst) {
            let wc = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                style: CS_VREDRAW | 0x0002 | CS_DBLCLKS,
                lpfnWndProc: Some(overlay_wndproc),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: hinst,
                hIcon: ptr::null_mut(),
                hCursor: unsafe { LoadCursorW(ptr::null_mut(), 32646 as *const u16) }, // IDC_SIZEALL：悬停提示可拖动
                hbrBackground: ptr::null_mut(),
                lpszMenuName: ptr::null(),
                lpszClassName: class_name.as_ptr(),
                hIconSm: ptr::null_mut(),
            };
            let atom = unsafe { RegisterClassExW(&wc) };
            if atom == 0 {
                return Err("RegisterClassExW(Overlay) 失败".into());
            }
            CLASS_REGISTERED.store(true, Ordering::SeqCst);
        }
        // 按系统 DPI 等比缩放浮窗（125% / 150% / 200% 下字号、圆角、边距、波浪位置一起放大，避免拥挤裁切）
        let (dpi_y, scale, w, h) = unsafe {
            let screen_dc = GetDC(ptr::null_mut());
            let dpi_y = GetDeviceCaps(screen_dc, LOGPIXELSY).max(96);
            ReleaseDC(ptr::null_mut(), screen_dc);
            let scale = (dpi_y as f32 / 96.0).clamp(1.0, 3.0);
            let w = (OV_W as f32 * scale).round() as i32;
            let h = (OV_H as f32 * scale).round() as i32;
            (dpi_y, scale, w, h)
        };
        let saved = saved_pos.map(|(x, y)| clamp_to_virtual(x, y, w, h));
        let (x, y) = saved.unwrap_or_else(|| overlay_pos(w, h, scale));

        let mut ov = Box::new(Overlay {
            hwnd: ptr::null_mut(),
            owner,
            visible: false,
            w,
            h,
            scale,
            pos: saved,
            dragging: false,
            drag_dx: 0,
            drag_dy: 0,
            drag_end: None,
            reset_pending: false,
            full_text: String::new(),
            display: String::new(),
            interim: String::new(),
            status: String::new(),
            status_color: rgb("#a1a1aa"),
            hint: String::new(),
            dot_color: rgb("#22c55e"),
            meter_ratio: 0.0,
            meter_color: rgb("#52525b"),
            status_w: Vec::new(),
            hint_w: Vec::new(),
            display_w: Vec::new(),
            interim_w: Vec::new(),
            mem_dc: ptr::null_mut(),
            bmp: ptr::null_mut(),
            old_bmp: ptr::null_mut(),
            font_small: ptr::null_mut(),
            font_text: ptr::null_mut(),
            brushes: Vec::new(),
            pens: Vec::new(),
        });
        let title = wide("");
        let this_ptr: *mut Overlay = &mut *ov as *mut Overlay;
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                class_name.as_ptr(),
                title.as_ptr(),
                WS_POPUP,
                x,
                y,
                w,
                h,
                ptr::null_mut(),
                ptr::null_mut(),
                hinst,
                this_ptr as *mut c_void,
            )
        };
        if hwnd.is_null() {
            return Err(format!("创建浮窗失败 (err={})", unsafe { GetLastError() }));
        }
        ov.hwnd = hwnd;
        unsafe {
            SetLayeredWindowAttributes(hwnd, 0, 242, LWA_ALPHA); // 0.95 不透明度
            let radius = ((16.0 * scale).round() as i32).max(8);
            let rgn = CreateRoundRectRgn(0, 0, w + 1, h + 1, radius, radius);
            SetWindowRgn(hwnd, rgn, 0);
            let face = wide("Microsoft YaHei UI");
            ov.font_small = CreateFontW(-MulDiv(9, dpi_y, 72), 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 5, 0, face.as_ptr());
            ov.font_text = CreateFontW(-MulDiv(12, dpi_y, 72), 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 5, 0, face.as_ptr());
            let wnd_dc = GetDC(hwnd);
            ov.mem_dc = CreateCompatibleDC(wnd_dc);
            ov.bmp = CreateCompatibleBitmap(wnd_dc, w, h);
            ov.old_bmp = SelectObject(ov.mem_dc, ov.bmp);
            ReleaseDC(hwnd, wnd_dc);
        }
        Ok(ov)
    }

    fn brush(&mut self, color: u32) -> HBRUSH {
        if let Some(&(_, b)) = self.brushes.iter().find(|(c, _)| *c == color) {
            return b;
        }
        let b = unsafe { CreateSolidBrush(color) };
        self.brushes.push((color, b));
        b
    }

    fn pen(&mut self, color: u32, width: i32) -> *mut c_void {
        if let Some(&(_, _, p)) = self.pens.iter().find(|(c, w, _)| *c == color && *w == width) {
            return p;
        }
        let p = unsafe { CreatePen(0, width, color) };
        self.pens.push((color, width, p));
        p
    }

    fn invalidate(&self) {
        if !self.hwnd.is_null() && self.visible {
            unsafe {
                InvalidateRect(self.hwnd, ptr::null(), 0);
            }
        }
    }

    // ---- 显示控制 ----
    fn show(&mut self) {
        // 用户拖动过就沿用保存的位置（并夹在屏幕内）；没拖过则每次按当前主屏工作区定位
        let (x, y) = match self.pos {
            Some((px, py)) => {
                let c = clamp_to_virtual(px, py, self.w, self.h);
                self.pos = Some(c);
                c
            }
            None => overlay_pos(self.w, self.h, self.scale),
        };
        unsafe {
            SetWindowPos(self.hwnd, HWND_TOPMOST, x, y, self.w, self.h, SWP_NOACTIVATE);
            ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
        }
        self.visible = true;
        self.invalidate();
    }

    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    pub fn is_dragging(&self) -> bool {
        self.dragging
    }

    pub fn take_drag_end(&mut self) -> Option<(i32, i32)> {
        self.drag_end.take()
    }

    pub fn take_reset(&mut self) -> bool {
        std::mem::take(&mut self.reset_pending)
    }

    pub fn text(&self) -> &str {
        &self.full_text
    }

    /// 把浮窗移回默认位置（主屏工作区底部居中），并清掉临时拖动状态
    pub fn reset_position(&mut self) {
        self.dragging = false;
        self.pos = None;
        self.drag_end = None;
        self.reset_pending = true;
        if !self.hwnd.is_null() {
            let (x, y) = overlay_pos(self.w, self.h, self.scale);
            unsafe {
                SetWindowPos(self.hwnd, HWND_TOPMOST, x, y, 0, 0, SWP_NOSIZE | SWP_NOACTIVATE);
            }
            self.invalidate();
        }
    }

    pub fn hide(&mut self) {
        if self.hwnd.is_null() {
            return;
        }
        unsafe {
            ShowWindow(self.hwnd, SW_HIDE);
        }
        self.visible = false;
    }

    // ---- 内容 ----
    pub fn begin(&mut self, engine_name: &str, hotkey_text: &str) {
        self.begin_with_hint(engine_name, hotkey_text, None);
    }

    pub fn begin_with_hint(&mut self, engine_name: &str, hotkey_text: &str, warn_hint: Option<&str>) {
        self.full_text.clear();
        self.display.clear();
        self.display_w.clear();
        self.interim.clear();
        self.interim_w.clear();
        // 电平条从 0 开始，避免沿用上一轮的显示值
        self.meter_ratio = 0.0;
        self.meter_color = rgb("#52525b");
        let st = format!("{} · 正在听写", engine_name);
        let hint = warn_hint
            .map(|s| s.to_string())
            .unwrap_or_else(|| format!("再按 {} 结束", hotkey_text));
        self.set_status(&st, "#22c55e", Some(&hint), "#22c55e");
        self.show();
    }

    /// 轻量提示（复制/重置位置/保存设置等），绿色状态并清空上一轮正文
    pub fn toast(&mut self, msg: &str) {
        self.full_text.clear();
        self.display.clear();
        self.display_w.clear();
        self.interim.clear();
        self.interim_w.clear();
        self.meter_ratio = 0.0;
        self.meter_color = rgb("#52525b");
        self.set_status(msg, "#22c55e", Some(""), "#22c55e");
        self.show();
    }

    pub fn set_status(&mut self, text: &str, color: &str, hint: Option<&str>, dot: &str) {
        self.status = text.to_string();
        self.status_color = rgb(color);
        self.dot_color = rgb(dot);
        set_utf16(&mut self.status_w, &self.status);
        if let Some(h) = hint {
            self.hint = h.to_string();
            set_utf16(&mut self.hint_w, &self.hint);
        }
        self.invalidate();
    }

    pub fn add_final(&mut self, text: &str) {
        self.full_text.push_str(text);
        self.interim.clear();
        self.interim_w.clear();
        let count = self.full_text.chars().count();
        if count > 66 {
            let tail: String = self.full_text.chars().skip(count - 64).collect();
            self.display = format!("…{}", tail);
        } else {
            self.display = self.full_text.clone();
        }
        set_utf16(&mut self.display_w, &self.display);
        self.invalidate();
    }

    pub fn set_interim(&mut self, text: &str) {
        self.interim = text.to_string();
        set_utf16(&mut self.interim_w, &self.interim);
        self.invalidate();
    }

    pub fn set_level(&mut self, db: f32) {
        let ratio = ((db + 55.0) / 45.0).clamp(0.0, 1.0);
        // 上升即时跟随，下降做轻微平滑衰减（约 150~200ms 落回），电平条更顺眼不闪烁
        let shown = if ratio >= self.meter_ratio {
            ratio
        } else {
            let v = self.meter_ratio * 0.86 + ratio * 0.14;
            if v < ratio + 0.002 { ratio } else { v }
        };
        let color = if shown > 0.85 {
            rgb("#ef4444")
        } else if shown > 0.2 {
            rgb("#22c55e")
        } else {
            rgb("#52525b")
        };
        if (shown - self.meter_ratio).abs() > 0.004 || color != self.meter_color {
            self.meter_ratio = shown;
            self.meter_color = color;
            self.invalidate();
        }
    }

    pub fn finish(&mut self, has_text: bool) {
        self.interim.clear();
        self.interim_w.clear();
        if has_text {
            self.set_status("完成，已填入光标处", "#22c55e", Some(""), "#22c55e");
        } else {
            self.set_status("没听清，请再说一次", "#f59e0b", Some(""), "#f59e0b");
        }
        if !self.visible {
            self.show();
        }
    }

    pub fn flash_error(&mut self, msg: &str) {
        let m = truncate_chars(msg, 46);
        self.display.clear();
        self.display_w.clear();
        self.interim.clear();
        self.interim_w.clear();
        self.meter_ratio = 0.0;
        self.meter_color = rgb("#52525b");
        self.set_status(&m, "#f87171", Some(""), "#ef4444");
        self.show();
    }

    pub fn paint_to(&mut self, hdc: HDC) {
        let dc = self.mem_dc;
        let w = self.w;
        let h = self.h;
        let scale = self.scale;
        let sc = |v: i32| -> i32 { ((v as f32) * scale).round() as i32 };
        let bg = self.brush(rgb("#18181b"));
        unsafe {
            FillRect(dc, &RECT { left: 0, top: 0, right: w, bottom: h }, bg);
            SetBkMode(dc, TRANSPARENT);

            // 状态圆点（逻辑坐标：外径 8px，圆心 21,14）
            let pw = (scale.round() as i32).max(1);
            let pen = self.pen(self.dot_color, pw);
            let old_pen = SelectObject(dc, pen);
            let dot_brush = self.brush(self.dot_color);
            let old_brush = SelectObject(dc, dot_brush);
            Ellipse(dc, sc(17), sc(10), sc(25), sc(18));
            SelectObject(dc, old_brush);
            SelectObject(dc, old_pen);

            let old_font = SelectObject(dc, self.font_small);
            // 状态文字（DrawTextW 在 cchText==0 时会把指针当成以 0 结尾的字符串去解引用，空串必须跳过）
            if !self.status_w.is_empty() {
                SetTextColor(dc, self.status_color);
                let mut r = RECT { left: sc(31), top: sc(8), right: sc(430), bottom: sc(28) };
                DrawTextW(dc, self.status_w.as_ptr(), self.status_w.len() as i32, &mut r, DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS);
            }
            // 右侧提示
            if !self.hint_w.is_empty() {
                SetTextColor(dc, rgb("#71717a"));
                let mut r2 = RECT { left: w - sc(280), top: sc(8), right: w - sc(16), bottom: sc(28) };
                DrawTextW(dc, self.hint_w.as_ptr(), self.hint_w.len() as i32, &mut r2, DT_RIGHT | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS);
            }
            // 正文（2 行）
            SelectObject(dc, self.font_text);
            SetTextColor(dc, rgb("#f4f4f5"));
            if !self.display_w.is_empty() {
                let mut r3 = RECT { left: sc(16), top: sc(32), right: w - sc(16), bottom: sc(75) };
                DrawTextW(dc, self.display_w.as_ptr(), self.display_w.len() as i32, &mut r3, DT_LEFT | DT_WORDBREAK | DT_NOPREFIX);
            }
            // 实时预览
            if !self.interim_w.is_empty() {
                SetTextColor(dc, rgb("#8b8b95"));
                let mut r4 = RECT { left: sc(16), top: sc(78), right: w - sc(16), bottom: sc(99) };
                DrawTextW(dc, self.interim_w.as_ptr(), self.interim_w.len() as i32, &mut r4, DT_LEFT | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS);
            }
            SelectObject(dc, old_font);

            // 底部电平条
            let track = self.brush(rgb("#27272a"));
            FillRect(dc, &RECT { left: sc(16), top: sc(102), right: w - sc(16), bottom: sc(106) }, track);
            if self.meter_ratio > 0.0 {
                let barw = ((w - sc(32)) as f32 * self.meter_ratio) as i32;
                if barw > 0 {
                    let bar = self.brush(self.meter_color);
                    FillRect(dc, &RECT { left: sc(16), top: sc(102), right: sc(16) + barw, bottom: sc(106) }, bar);
                }
            }
            BitBlt(hdc, 0, 0, w, h, dc, 0, 0, SRCCOPY);
        }
    }
}

unsafe extern "system" fn overlay_wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = &*(lp as *const CREATESTRUCTW);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
        return DefWindowProcW(hwnd, msg, wp, lp);
    }
    if msg == WM_MOUSEACTIVATE {
        // 点击浮窗只用于拖动，不激活窗口、不抢走当前输入框的焦点
        return MA_NOACTIVATE as LRESULT;
    }
    if msg == WM_LBUTTONDOWN {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Overlay;
        if !ptr.is_null() {
            let ov = &mut *ptr;
            let mut pt = POINT::default();
            let mut rc = RECT::default();
            if ov.visible && GetCursorPos(&mut pt) != 0 && GetWindowRect(hwnd, &mut rc) != 0 {
                ov.dragging = true;
                ov.drag_dx = pt.x - rc.left;
                ov.drag_dy = pt.y - rc.top;
                SetCapture(hwnd);
            }
        }
        return 0;
    }
    if msg == WM_MOUSEMOVE {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Overlay;
        if !ptr.is_null() {
            let ov = &mut *ptr;
            if ov.dragging {
                let mut pt = POINT::default();
                if GetCursorPos(&mut pt) != 0 {
                    let (nx, ny) = clamp_to_virtual(pt.x - ov.drag_dx, pt.y - ov.drag_dy, ov.w, ov.h);
                    ov.pos = Some((nx, ny));
                    SetWindowPos(hwnd, HWND_TOPMOST, nx, ny, 0, 0, SWP_NOSIZE | SWP_NOACTIVATE);
                }
                return 0;
            }
        }
    }
    if msg == WM_LBUTTONUP {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Overlay;
        if !ptr.is_null() {
            let ov = &mut *ptr;
            if ov.dragging {
                ov.dragging = false;
                let mut rc = RECT::default();
                if GetWindowRect(hwnd, &mut rc) != 0 {
                    let (nx, ny) = clamp_to_virtual(rc.left, rc.top, ov.w, ov.h);
                    ov.pos = Some((nx, ny));
                    ov.drag_end = Some((nx, ny));
                }
                ReleaseCapture();
            }
        }
        return 0;
    }
    if msg == WM_LBUTTONDBLCLK {
        // 双击浮窗：取消正在进行的拖动，回到底部居中（同时让 App 清掉保存的坐标）
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Overlay;
        if !ptr.is_null() {
            let ov = &mut *ptr;
            if ov.dragging {
                ov.dragging = false;
                ReleaseCapture();
            }
            ov.reset_position();
        }
        return 0;
    }
    if msg == WM_RBUTTONUP {
        // 右键浮窗：交给主控制窗口弹右键菜单（不抢走当前输入框焦点）
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Overlay;
        if !ptr.is_null() {
            let ov = &mut *ptr;
            if !ov.owner.is_null() {
                PostMessageW(ov.owner, WM_APP_OVERLAY_MENU, 0, 0);
            }
        }
        return 0;
    }
    if msg == WM_CAPTURECHANGED {
        // 拖动中途失去鼠标捕获（如切到别的程序）也要正常结束拖动并保存位置
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Overlay;
        if !ptr.is_null() {
            let ov = &mut *ptr;
            if ov.dragging {
                ov.dragging = false;
                let mut rc = RECT::default();
                if GetWindowRect(hwnd, &mut rc) != 0 {
                    let (nx, ny) = clamp_to_virtual(rc.left, rc.top, ov.w, ov.h);
                    ov.pos = Some((nx, ny));
                    ov.drag_end = Some((nx, ny));
                }
            }
        }
        return 0;
    }
    if msg == WM_ERASEBKGND {
        return 1;
    }
    if msg == WM_PAINT {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Overlay;
        let mut ps = PAINTSTRUCT::default();
        let hdc = BeginPaint(hwnd, &mut ps);
        if !ptr.is_null() {
            let ov = &mut *ptr;
            ov.paint_to(hdc);
        }
        EndPaint(hwnd, &ps);
        return 0;
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

// =====================================================================
//  托盘图标
// =====================================================================
pub struct Tray {
    hwnd: HWND,
    hicon_idle: HICON,
    hicon_rec: HICON,
    recording: bool,
    added: bool,
    hotkey_text: String,
}

impl Tray {
    /// 图标直接从 exe 内嵌资源加载（ID 1=空闲，ID 2=录音中），不再写临时文件
    pub fn new(hinst: HINSTANCE, hwnd: HWND, hotkey_text: &str) -> Tray {
        let cx = unsafe { GetSystemMetrics(SM_CXSMICON) };
        let cy = unsafe { GetSystemMetrics(SM_CYSMICON) };
        let mut hicon_idle =
            unsafe { LoadImageW(hinst, 1usize as *const u16, IMAGE_ICON, cx, cy, 0) as HICON };
        let mut hicon_rec =
            unsafe { LoadImageW(hinst, 2usize as *const u16, IMAGE_ICON, cx, cy, 0) as HICON };
        if hicon_idle.is_null() || hicon_rec.is_null() {
            // 极端兜底：资源缺失时从 exe 同目录 assets 读取
            let base = crate::common::base_dir().join("assets");
            if hicon_idle.is_null() {
                let w = wide(&base.join("app.ico").to_string_lossy());
                hicon_idle = unsafe { LoadImageW(ptr::null_mut(), w.as_ptr(), IMAGE_ICON, cx, cy, LR_LOADFROMFILE) as HICON };
            }
            if hicon_rec.is_null() {
                let w = wide(&base.join("app_rec.ico").to_string_lossy());
                hicon_rec = unsafe { LoadImageW(ptr::null_mut(), w.as_ptr(), IMAGE_ICON, cx, cy, LR_LOADFROMFILE) as HICON };
            }
        }
        if hicon_rec.is_null() {
            hicon_rec = hicon_idle;
        }
        Tray { hwnd, hicon_idle, hicon_rec, recording: false, added: false, hotkey_text: hotkey_text.to_string() }
    }

    fn make_data(&self, icon: HICON, tip: &str) -> NOTIFYICONDATAW {
        let mut d = NOTIFYICONDATAW::default();
        d.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
        d.hWnd = self.hwnd;
        d.uID = 1;
        d.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        d.uCallbackMessage = WM_APP_TRAY;
        d.hIcon = icon;
        for (i, ch) in tip.encode_utf16().take(127).enumerate() {
            d.szTip[i] = ch;
        }
        d
    }

    fn tip_idle(&self) -> String {
        format!("扶摇语音（{}）", self.hotkey_text)
    }

    fn tip_rec(&self) -> String {
        format!("扶摇语音 · 正在听写（{} 结束）", self.hotkey_text)
    }

    pub fn add(&mut self) -> bool {
        let tip = self.tip_idle();
        let d = self.make_data(self.hicon_idle, &tip);
        let ok = unsafe { Shell_NotifyIconW(NIM_ADD, &d) } != 0;
        self.added = ok;
        ok
    }

    /// Explorer 重启后会广播 TaskbarCreated，此时旧托盘图标已失效，需要重新注册。
    pub fn readd(&mut self) -> bool {
        let (icon, tip) = if self.recording {
            (self.hicon_rec, self.tip_rec())
        } else {
            (self.hicon_idle, self.tip_idle())
        };
        let d = self.make_data(icon, &tip);
        let mut ok = unsafe { Shell_NotifyIconW(NIM_ADD, &d) } != 0;
        if !ok {
            // 某些情况下旧注册残留，先删后加再试一次
            unsafe {
                Shell_NotifyIconW(NIM_DELETE, &d);
            }
            ok = unsafe { Shell_NotifyIconW(NIM_ADD, &d) } != 0;
        }
        self.added = ok;
        ok
    }

    pub fn set_recording(&mut self, on: bool) {
        if !self.added || self.recording == on {
            return;
        }
        self.recording = on;
        let (icon, tip) = if on {
            (self.hicon_rec, self.tip_rec())
        } else {
            (self.hicon_idle, self.tip_idle())
        };
        let d = self.make_data(icon, &tip);
        unsafe {
            Shell_NotifyIconW(NIM_MODIFY, &d);
        }
    }

    pub fn set_hotkey_text(&mut self, hotkey_text: &str) {
        self.hotkey_text = hotkey_text.to_string();
        if self.added {
            let (icon, tip) = if self.recording {
                (self.hicon_rec, self.tip_rec())
            } else {
                (self.hicon_idle, self.tip_idle())
            };
            let d = self.make_data(icon, &tip);
            unsafe {
                Shell_NotifyIconW(NIM_MODIFY, &d);
            }
        }
    }

    pub fn remove(&mut self) {
        if self.added {
            let d = self.make_data(self.hicon_idle, "");
            unsafe {
                Shell_NotifyIconW(NIM_DELETE, &d);
            }
            self.added = false;
        }
    }

    /// 弹出托盘右键菜单，返回被点中的命令 ID（0 表示取消）
    pub fn show_menu(&self, engine: &str, method: &str, autostart: bool, history: &[String], has_current: bool) -> i32 {
        let _modal = enter_modal();
        unsafe {
            let prev = GetForegroundWindow();
            SetForegroundWindow(self.hwnd);
            let menu = CreatePopupMenu();
            AppendMenuW(menu, MF_STRING, MENU_TOGGLE as usize, wide("开始 / 停止听写").as_ptr());

            let sub1 = CreatePopupMenu();
            let f1 = MF_STRING | if engine == "sensevoice" { MF_CHECKED } else { 0 };
            let fp = MF_STRING | if engine == "parakeet" { MF_CHECKED } else { 0 };
            let f2 = MF_STRING | if engine == "windows" { MF_CHECKED } else { 0 };
            AppendMenuW(sub1, f1, MENU_ENG_SV as usize, wide("SenseVoice 中文（推荐）").as_ptr());
            AppendMenuW(sub1, fp, MENU_ENG_PK as usize, wide("Parakeet 英文（轻量高精度）").as_ptr());
            AppendMenuW(sub1, f2, MENU_ENG_WP as usize, wide("Windows 语音包（最轻）").as_ptr());
            AppendMenuW(menu, MF_POPUP, sub1 as usize, wide("识别引擎").as_ptr());

            let sub2 = CreatePopupMenu();
            let f3 = MF_STRING | if method == "paste" { MF_CHECKED } else { 0 };
            let f4 = MF_STRING | if method == "type" { MF_CHECKED } else { 0 };
            AppendMenuW(sub2, f3, MENU_METHOD_PASTE as usize, wide("剪贴板粘贴（推荐）").as_ptr());
            AppendMenuW(sub2, f4, MENU_METHOD_TYPE as usize, wide("模拟打字").as_ptr());
            AppendMenuW(menu, MF_POPUP, sub2 as usize, wide("输入方式").as_ptr());

            append_history_submenu(menu, history, "听写历史（点击重新粘贴）");
            AppendMenuW(
                menu,
                MF_STRING | if history.is_empty() { MF_GRAYED } else { 0 },
                MENU_CTX_COPY_LAST as usize,
                wide("复制最近一条识别结果").as_ptr(),
            );
            AppendMenuW(menu, MF_SEPARATOR, 0, ptr::null());
            AppendMenuW(
                menu,
                MF_STRING | if has_current { 0 } else { MF_GRAYED },
                MENU_CTX_ADD_HOTWORD as usize,
                wide("把本次文字加入热词").as_ptr(),
            );
            AppendMenuW(menu, MF_STRING, MENU_CTX_ADD_CORRECTION as usize, wide("纠错本次文字…").as_ptr());
            AppendMenuW(menu, MF_SEPARATOR, 0, ptr::null());

            AppendMenuW(menu, MF_STRING, MENU_SETTINGS as usize, wide("设置…").as_ptr());
            let fa = MF_STRING | if autostart { MF_CHECKED } else { 0 };
            AppendMenuW(menu, fa, MENU_AUTOSTART as usize, wide("开机自启（随 Windows 自动运行）").as_ptr());
            AppendMenuW(menu, MF_STRING, MENU_ABOUT as usize, wide("关于 / 更多信息…").as_ptr());
            AppendMenuW(menu, MF_STRING, MENU_CLEAN_CACHE as usize, wide("清理缓存并退出…").as_ptr());
            AppendMenuW(menu, MF_SEPARATOR, 0, ptr::null());

            AppendMenuW(menu, MF_STRING, MENU_QUIT as usize, wide("退出").as_ptr());

            let mut pt = POINT::default();
            GetCursorPos(&mut pt);
            let cmd = TrackPopupMenuEx(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, pt.x, pt.y, self.hwnd, ptr::null());
            PostMessageW(self.hwnd, WM_NULL, 0, 0);
            DestroyMenu(menu);
            if !prev.is_null() && prev != self.hwnd {
                SetForegroundWindow(prev);
            }
            cmd
        }
    }
}

fn history_label(s: &str, idx: usize) -> String {
    let one: String = s.chars().map(|c| if c == '\r' || c == '\n' || c == '\t' { ' ' } else { c }).collect();
    format!("{}. {}", idx + 1, truncate_chars(one.trim(), 28))
}

unsafe fn append_history_submenu(menu: HMENU, history: &[String], title: &str) {
    let sub = CreatePopupMenu();
    if history.is_empty() {
        AppendMenuW(sub, MF_STRING | MF_GRAYED, 0, wide("（暂无记录）").as_ptr());
    } else {
        for (i, item) in history.iter().take(HIST_MENU_MAX).enumerate() {
            let label = history_label(item, i);
            let w = wide(&label);
            AppendMenuW(sub, MF_STRING, (HIST_PASTE_BASE + i as i32) as usize, w.as_ptr());
        }
    }
    let tw = wide(title);
    AppendMenuW(menu, MF_POPUP, sub as usize, tw.as_ptr());
}

unsafe fn append_engine_items(menu: HMENU, engine: &str) {
    let sub = CreatePopupMenu();
    let sv = MF_STRING | if engine == "sensevoice" { MF_CHECKED } else { 0 };
    let pk = MF_STRING | if engine == "parakeet" { MF_CHECKED } else { 0 };
    let wp = MF_STRING | if engine == "windows" { MF_CHECKED } else { 0 };
    AppendMenuW(sub, sv, MENU_ENG_SV as usize, wide("SenseVoice 中文（推荐）").as_ptr());
    AppendMenuW(sub, pk, MENU_ENG_PK as usize, wide("Parakeet 英文（轻量高精度）").as_ptr());
    AppendMenuW(sub, wp, MENU_ENG_WP as usize, wide("Windows 语音包（最轻）").as_ptr());
    AppendMenuW(menu, MF_POPUP, sub as usize, wide("识别引擎").as_ptr());
}

/// 浮窗右键菜单：复制/重新粘贴本次文字、最近一条、历史记录、切换引擎、设置、回到底部、隐藏
pub fn show_overlay_menu(
    menu_owner: HWND,
    engine: &str,
    history: &[String],
    has_current: bool,
    idle: bool,
) -> i32 {
    let _modal = enter_modal();
    unsafe {
        let prev = GetForegroundWindow();
        SetForegroundWindow(menu_owner);
        let menu = CreatePopupMenu();
        AppendMenuW(
            menu,
            MF_STRING | if has_current { 0 } else { MF_GRAYED },
            MENU_CTX_COPY_CUR as usize,
            wide("复制本次文字").as_ptr(),
        );
        AppendMenuW(
            menu,
            MF_STRING | if has_current && idle { 0 } else { MF_GRAYED },
            MENU_CTX_PASTE_CUR as usize,
            wide("重新粘贴本次文字").as_ptr(),
        );
        AppendMenuW(
            menu,
            MF_STRING | if history.is_empty() { MF_GRAYED } else { 0 },
            MENU_CTX_COPY_LAST as usize,
            wide("复制最近一条识别结果").as_ptr(),
        );
        append_history_submenu(menu, history, "听写历史（点击重新粘贴）");
        AppendMenuW(menu, MF_SEPARATOR, 0, ptr::null());
        AppendMenuW(
            menu,
            MF_STRING | if has_current && idle { 0 } else { MF_GRAYED },
            MENU_CTX_ADD_HOTWORD as usize,
            wide("把本次文字加入热词").as_ptr(),
        );
        AppendMenuW(
            menu,
            MF_STRING | if idle { 0 } else { MF_GRAYED },
            MENU_CTX_ADD_CORRECTION as usize,
            wide("纠错本次文字…").as_ptr(),
        );
        AppendMenuW(menu, MF_SEPARATOR, 0, ptr::null());

        append_engine_items(menu, engine);
        AppendMenuW(menu, MF_STRING, MENU_SETTINGS as usize, wide("设置…").as_ptr());
        AppendMenuW(menu, MF_STRING, MENU_CTX_RESET as usize, wide("浮窗回到底部居中（也可双击浮窗）").as_ptr());
        AppendMenuW(menu, MF_STRING, MENU_CTX_HIDE as usize, wide("隐藏浮窗").as_ptr());

        let mut pt = POINT::default();
        GetCursorPos(&mut pt);
        let cmd = TrackPopupMenuEx(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, pt.x, pt.y, menu_owner, ptr::null());
        PostMessageW(menu_owner, WM_NULL, 0, 0);
        DestroyMenu(menu);
        if !prev.is_null() && prev != menu_owner {
            SetForegroundWindow(prev);
        }
        cmd
    }
}

pub fn menu_command(cmd: i32) -> Option<String> {
    if cmd == 0 {
        return None;
    }
    if cmd >= HIST_PASTE_BASE && cmd < HIST_PASTE_BASE + 100 {
        return Some(format!("history_paste:{}", cmd - HIST_PASTE_BASE));
    }
    if cmd >= HIST_COPY_BASE && cmd < HIST_COPY_BASE + 100 {
        return Some(format!("history_copy:{}", cmd - HIST_COPY_BASE));
    }
    let s = match cmd {
        MENU_TOGGLE => "toggle",
        MENU_ENG_SV => "engine:sensevoice",
        MENU_ENG_WP => "engine:windows",
        MENU_ENG_PK => "engine:parakeet",
        MENU_AUTOSTART => "autostart",
        MENU_METHOD_PASTE => "method:paste",
        MENU_METHOD_TYPE => "method:type",
        MENU_SETTINGS => "settings",
        MENU_ABOUT => "about",
        MENU_QUIT => "quit",
        MENU_CLEAN_CACHE => "clean_cache",
        MENU_CTX_COPY_CUR => "copy_current",
        MENU_CTX_PASTE_CUR => "paste_current",
        MENU_CTX_COPY_LAST => "history_copy:0",
        MENU_CTX_RESET => "overlay_reset",
        MENU_CTX_HIDE => "overlay_hide",
        MENU_CTX_ADD_HOTWORD => "add_hotword_current",
        MENU_CTX_ADD_CORRECTION => "add_correction",
        _ => return None,
    };
    Some(s.to_string())
}

/// 「关于 / 更多信息」对话框
pub fn show_about(parent: HWND) {
    let cfg_path = crate::common::config_path().to_string_lossy().into_owned();
    let log_path = crate::common::log_path().to_string_lossy().into_owned();
    let dict_path = crate::common::dict_path().to_string_lossy().into_owned();
    let hist_path = crate::common::history_path().to_string_lossy().into_owned();
    let cfg = crate::config::load();
    let hk = crate::common::pretty_hotkey(&cfg.hotkey);
    let alt_hk = if cfg.alt_hotkey.trim().is_empty() {
        "未设置".to_string()
    } else {
        crate::common::pretty_hotkey(&cfg.alt_hotkey)
    };
    let text = format!(
        "扶摇语音  v{}\n\
三合一单文件 exe · 本地离线听写 · 自动适配 x64 / ARM64 / x86（当前内核：{}）\n\
\n\
制作人：木匠的世界\n\
发布日期：2026-12-26\n\
\n\
识别引擎与开源组件：\n\
· SenseVoice-Small int8 —— 阿里 FunAudioLLM（中/英/日/韩/粤，默认）\n\
· Parakeet-TDT_CTC 110M int8 —— NVIDIA（英文轻量高精度；把 0.6B 模型放进 exe 同目录 models\\parakeet 可自动换成最高精度版）\n\
· Windows 语音包 MS-2052 —— 微软系统语音（最轻，应急）\n\
· sherpa-onnx —— k2-fsa / Next-gen Kaldi（Apache-2.0）\n\
· ONNX Runtime —— Microsoft（MIT）\n\
\n\
主快捷键：{}（开始 / 结束听写，使用设置里选的主引擎）\n\
英文快捷键：{}（临时用 Parakeet 英文模型，不改主引擎）\n\
托盘图标右键：设置、引擎/输入方式、听写历史、清缓存等\n\
浮窗：可拖动；双击回到底部居中；右键可复制 / 重新粘贴 / 查历史\n\
纠错词典：{}（热词表与精确替换，自动重载）\n\
听写历史：{}（最近 20 条）\n\
配置：{}\n\
日志：{}（超过 512KB 自动轮转为 .old）",
        crate::common::APP_VERSION,
        crate::payload::arch_tag(),
        hk,
        alt_hk,
        dict_path,
        hist_path,
        cfg_path,
        log_path
    );
    unsafe {
        let t = wide(&text);
        let cap = wide("关于 · 扶摇语音");
        MessageBoxW(parent, t.as_ptr(), cap.as_ptr(), MB_OK | MB_ICONINFORMATION);
    }
}