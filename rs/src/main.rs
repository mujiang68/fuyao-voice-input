#![windows_subsystem = "windows"]

mod app;
mod audio;
mod autostart;
mod cleanup;
mod common;
#[cfg(target_arch = "aarch64")]
mod compat_arm64;
mod config;
mod dict;
mod dictdlg;
mod history;
mod hook;
mod inject;
mod payload;
mod pinyin_data;
mod resampler;
mod ruledlg;
mod session;
mod settings;
mod sv;
mod text;
mod ui;
mod vad;
mod win;
mod wpack;

use core::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicI32};
use std::sync::mpsc;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use app::{App, Event};
use common::{log, wide};
use config::Device;
use win::*;

static mut APP_PTR: *mut App = ptr::null_mut();
static TASKBAR_CREATED_MSG: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

const TIMER_ID: usize = 1;
const CTL_CLASS: &str = "VoiceInputCtl";

fn app_mut<'a>() -> &'a mut App {
    unsafe { &mut *APP_PTR }
}

unsafe extern "system" fn ctl_wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // Explorer 崩溃/重启后会广播 TaskbarCreated；重新注册托盘图标，避免程序还在但图标消失。
    let taskbar_msg = TASKBAR_CREATED_MSG.load(std::sync::atomic::Ordering::Relaxed);
    if taskbar_msg != 0 && msg == taskbar_msg {
        if !APP_PTR.is_null() {
            let ok = app_mut().readd_tray();
            log(format!("[app] taskbar recreated, tray icon re-added ok={}", ok));
        }
        return 0;
    }
    // 设置窗口 / 右键菜单是模态嵌套消息循环，期间不跑主状态机、不响应热键和托盘，
    // 避免在菜单/设置窗口打开时重入 poll 或开始听写（事件会留在队列里，模态结束后再处理）。
    if ui::modal_active()
        && matches!(msg, WM_TIMER | WM_APP_TRAY | WM_APP_HOTKEY | WM_APP_OVERLAY_MENU | WM_APP_WAKE)
    {
        return 0;
    }
    match msg {
        WM_TIMER => {
            if !APP_PTR.is_null() {
                app_mut().poll();
            }
            0
        }
        WM_APP_TRAY => {
            if !APP_PTR.is_null() {
                let ev = (lp as usize & 0xFFFF) as u32;
                if ev == WM_RBUTTONUP || ev == WM_CONTEXTMENU {
                    app_mut().show_tray_menu();
                } else if ev == WM_LBUTTONUP {
                    app_mut().push(Event::Hotkey);
                }
                // 立即处理，不等下一次定时器（空闲时定时器是 100ms）
                app_mut().poll();
            }
            0
        }
        WM_APP_HOTKEY => {
            if !APP_PTR.is_null() {
                // wParam: 0 = 主快捷键，1 = 英文快捷键（见 hook.rs）
                if wp == 1 {
                    app_mut().push(Event::HotkeyAlt);
                } else {
                    app_mut().push(Event::Hotkey);
                }
                app_mut().poll();
            }
            0
        }
        WM_APP_OVERLAY_MENU => {
            if !APP_PTR.is_null() {
                app_mut().show_overlay_menu();
                app_mut().poll();
            }
            0
        }
        WM_APP_WAKE => {
            // 后台线程（识别 / 注入 / 模型加载 / Windows 语音包）发来事件后立即处理
            if !APP_PTR.is_null() {
                app_mut().poll();
            }
            0
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

fn set_dpi_aware() {
    unsafe {
        let name = wide("shcore.dll");
        let m = LoadLibraryExW(name.as_ptr(), ptr::null_mut(), 0);
        if !m.is_null() {
            let p = GetProcAddress(m, b"SetProcessDpiAwareness\0".as_ptr());
            if !p.is_null() {
                let f: unsafe extern "system" fn(i32) -> i32 = std::mem::transmute(p);
                let _ = f(1);
            }
        }
    }
}

fn fatal_box(text: &str) {
    unsafe {
        let msg = wide(text);
        let cap = wide("扶摇语音");
        MessageBoxW(ptr::null_mut(), msg.as_ptr(), cap.as_ptr(), 0x10);
    }
}

// =====================================================================
//  命令行辅助模式
// =====================================================================
fn mic_check() {
    log("[check-mic] input devices:");
    for d in audio::list_devices() {
        let lvl = match audio::mic_level(0.7, &Device::Index(d.index)) {
            Ok((db, _)) => format!("{:.1} dBFS", db),
            Err(e) => format!("打开失败: {}", e),
        };
        log(format!("    #{} {} | MME | {}ch | {}", d.index, d.name, d.channels, lvl));
    }
    match audio::mic_level(1.0, &Device::Default) {
        Ok((db, info)) => log(format!(
            "[check-mic] default(level {:.1} dBFS) | device={} ({}) native={}Hz",
            db, info.name, info.hostapi, info.native_sr
        )),
        Err(e) => log(format!("[check-mic] default failed: {}", e)),
    }
}

fn read_wav(path: &str) -> Result<(Vec<f32>, u32), String> {
    let data = std::fs::read(path).map_err(|e| e.to_string())?;
    if data.len() < 12 || &data[0..4] != b"RIFF" || &data[8..12] != b"WAVE" {
        return Err("不是 WAV 文件".into());
    }
    let mut pos = 12usize;
    let mut fmt_tag = 0u16;
    let mut channels = 1u16;
    let mut sr = 16000u32;
    let mut bits = 16u16;
    let mut pcm: Option<&[u8]> = None;
    while pos + 8 <= data.len() {
        let id = &data[pos..pos + 4];
        let size = u32::from_le_bytes(data[pos + 4..pos + 8].try_into().unwrap()) as usize;
        let end = (pos + 8 + size).min(data.len());
        let body = &data[pos + 8..end];
        if id == b"fmt " && body.len() >= 16 {
            fmt_tag = u16::from_le_bytes(body[0..2].try_into().unwrap());
            channels = u16::from_le_bytes(body[2..4].try_into().unwrap()).max(1);
            sr = u32::from_le_bytes(body[4..8].try_into().unwrap());
            bits = u16::from_le_bytes(body[14..16].try_into().unwrap());
        } else if id == b"data" {
            pcm = Some(body);
        }
        pos += 8 + size + (size & 1);
    }
    let pcm = pcm.ok_or_else(|| "缺少 data 块".to_string())?;
    let mut out: Vec<f32> = Vec::new();
    if fmt_tag == 3 && bits == 32 {
        for chunk in pcm.chunks_exact(4 * channels as usize) {
            out.push(f32::from_le_bytes(chunk[0..4].try_into().unwrap()));
        }
    } else if bits == 16 {
        for chunk in pcm.chunks_exact(2 * channels as usize) {
            out.push(i16::from_le_bytes(chunk[0..2].try_into().unwrap()) as f32 / 32768.0);
        }
    } else {
        return Err(format!("不支持的 WAV 格式 tag={} bits={}", fmt_tag, bits));
    }
    if sr != 16000 {
        let mut rs = resampler::Resampler::new(sr, 16000);
        out = rs.process(&out);
        sr = 16000;
    }
    Ok((out, sr))
}

fn decode_test(path: &str, engine: Option<&str>) {
    let mut cfg = config::load();
    if let Some(e) = engine {
        if e == "sensevoice" || e == "parakeet" {
            cfg.engine = e.to_string();
        }
    }
    let tag = if cfg.engine == "parakeet" { "parakeet" } else { "sensevoice" };
    match sv::Recognizer::load(&cfg) {
        Ok((rec, _)) => match read_wav(path) {
            Ok((samples, _)) => {
                let t0 = Instant::now();
                let text = rec.decode(&samples);
                let ms = t0.elapsed().as_secs_f64() * 1000.0;
                log(format!(
                    "[decode-test/{}] {} ({:.2}s) -> {:?} ({:.0}ms)",
                    tag,
                    path,
                    samples.len() as f64 / 16000.0,
                    text,
                    ms
                ));
            }
            Err(e) => log(format!("[decode-test] wav error: {}", e)),
        },
        Err(e) => log(format!("[decode-test] load failed: {}", e)),
    }
}

fn toggle_autostart_cli() {
    match autostart::toggle() {
        Ok(on) => {
            let msg = if on {
                "已开启开机自启：\n下次登录 Windows 时会自动启动 扶摇语音。\n（也可以在托盘图标右键菜单里看到 ✔）"
            } else {
                "已关闭开机自启：\n下次登录 Windows 时不会自动启动。"
            };
            unsafe {
                let t = wide(msg);
                let cap = wide("扶摇语音 · 开机自启");
                MessageBoxW(ptr::null_mut(), t.as_ptr(), cap.as_ptr(), MB_OK | MB_ICONINFORMATION);
            }
        }
        Err(e) => unsafe {
            let t = wide(&format!("设置开机自启失败：\n{}", e));
            let cap = wide("扶摇语音 · 开机自启");
            MessageBoxW(ptr::null_mut(), t.as_ptr(), cap.as_ptr(), MB_OK | MB_ICONWARNING);
        },
    }
}

fn session_test(path: &str) {
    let cfg = config::load();
    match sv::Recognizer::load(&cfg) {
        Ok((rec, _)) => match read_wav(path) {
            Ok((samples, _)) => {
                let (chunk_tx, chunk_rx) = mpsc::channel::<Vec<f32>>();
                let (ev_tx, ev_rx) = mpsc::channel::<Event>();
                let ev_tx = app::EventTx::new(ev_tx, ptr::null_mut());
                let stop = Arc::new(AtomicBool::new(true));
                let level = Arc::new(AtomicI32::new(-1200));
                for c in samples.chunks(480) {
                    let _ = chunk_tx.send(c.to_vec());
                }
                drop(chunk_tx);
                let params = session::SessionParams::from_cfg(&cfg);
                let rec = Arc::new(rec);
                let h = thread::spawn(move || session::run_worker(rec, params, chunk_rx, stop, ev_tx, 1, level));
                let mut finals = 0;
                loop {
                    match ev_rx.recv_timeout(Duration::from_secs(8)) {
                        Ok(Event::Final(_, t)) => {
                            finals += 1;
                            log(format!("[session-test] FINAL {:?}", t));
                        }
                        Ok(Event::Partial(_, t)) => log(format!("[session-test] PARTIAL {:?}", t)),
                        Ok(Event::Done(_)) => {
                            log(format!("[session-test] DONE finals={}", finals));
                            break;
                        }
                        Ok(_) => {}
                        Err(_) => {
                            log("[session-test] TIMEOUT");
                            break;
                        }
                    }
                }
                let _ = h.join();
            }
            Err(e) => log(format!("[session-test] wav error: {}", e)),
        },
        Err(e) => log(format!("[session-test] load failed: {}", e)),
    }
}

// --demo：只显示浮窗 6 秒，用来人工/截图检查渲染
static mut DEMO_OV: *mut ui::Overlay = ptr::null_mut();
static mut DEMO_START: Option<Instant> = None;
static mut DEMO_STEP: u8 = 0;

unsafe extern "system" fn demo_wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_TIMER {
        let el = DEMO_START.map(|t| t.elapsed().as_secs_f64()).unwrap_or(0.0);
        let step = DEMO_STEP;
        if step == 0 && el > 2.0 {
            DEMO_STEP = 1;
            let ov = &mut *DEMO_OV;
            ov.set_interim("识别预览：我们下午去操场");
            ov.set_level(-6.0);
        } else if step == 1 && el > 3.4 {
            DEMO_STEP = 2;
            let ov = &mut *DEMO_OV;
            ov.set_level(-22.0);
            ov.finish(true);
        } else if step == 2 && el > 6.0 {
            DEMO_STEP = 3;
            PostQuitMessage(0);
        }
        return 0;
    }
    if msg == WM_DESTROY {
        PostQuitMessage(0);
        return 0;
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

fn demo_mode() {
    set_dpi_aware();
    let hinst = unsafe { GetModuleHandleW(ptr::null()) };
    let cls = wide("VoiceInputDemoCtl");
    unsafe {
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: 0,
            lpfnWndProc: Some(demo_wndproc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: ptr::null_mut(),
            hCursor: ptr::null_mut(),
            hbrBackground: ptr::null_mut(),
            lpszMenuName: ptr::null(),
            lpszClassName: cls.as_ptr(),
            hIconSm: ptr::null_mut(),
        };
        RegisterClassExW(&wc);
        let title = wide("demo");
        let hwnd = CreateWindowExW(
            0,
            cls.as_ptr(),
            title.as_ptr(),
            WS_POPUP,
            0,
            0,
            0,
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            hinst,
            ptr::null_mut(),
        );
        if hwnd.is_null() {
            log("[demo] ctl create failed");
            return;
        }
        let mut ov = match ui::Overlay::create(hinst, None, ptr::null_mut()) {
            Ok(o) => o,
            Err(e) => {
                log(format!("[demo] overlay create failed: {}", e));
                return;
            }
        };
        ov.begin("SenseVoice 中文", "Win+H");
        ov.add_final("今天天气不错，我们下午去操场打篮球。");
        ov.set_level(-18.0);
        DEMO_OV = &mut *ov as *mut ui::Overlay;
        DEMO_START = Some(Instant::now());
        SetTimer(hwnd, 1, 40, ptr::null());
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        log("[demo] done");
    }
}

// =====================================================================
fn main() {
    common::init_paths();
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--check-mic") {
        mic_check();
        return;
    }
    if args.iter().any(|a| a == "--toggle-autostart") {
        toggle_autostart_cli();
        return;
    }
    if args.iter().any(|a| a == "--about") {
        ui::show_about(ptr::null_mut());
        return;
    }
    if let Some(i) = args.iter().position(|a| a == "--decode-test") {
        if let Some(p) = args.get(i + 1) {
            let eng = args.get(i + 2).map(|s| s.as_str());
            decode_test(p, eng);
        }
        return;
    }
    if let Some(i) = args.iter().position(|a| a == "--session-test") {
        if let Some(p) = args.get(i + 1) {
            session_test(p);
        }
        return;
    }
    if args.iter().any(|a| a == "--demo") {
        demo_mode();
        return;
    }

    std::panic::set_hook(Box::new(|info| {
        let msg = format!("[app] panic: {}", info);
        common::log(msg.clone());
        fatal_box(&format!("扶摇语音发生内部错误：\n\n{}", info));
    }));

    set_dpi_aware();

    // 单实例
    let mname = wide("Local\\WinHVoiceInput_SingleInstance");
    let _mutex = unsafe { CreateMutexW(ptr::null_mut(), 0, mname.as_ptr()) };
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        // 已有实例在跑：再次双击 扶摇语音.exe 等同于按一次热键（开始/结束听写），而不是毫无反应
        unsafe {
            let cls = wide(CTL_CLASS);
            let hwnd = FindWindowW(cls.as_ptr(), ptr::null());
            if !hwnd.is_null() {
                PostMessageW(hwnd, WM_APP_HOTKEY, 0, 0);
                log("[app] another instance is running, forwarded hotkey toggle");
            } else {
                log("[app] another instance is already running, exit");
            }
        }
        return;
    }

    let cfg = config::load();
    common::set_log_text(cfg.log_text);
    // 注册 Explorer 重启通知消息，托盘图标消失后自动重新加回
    let tb = wide("TaskbarCreated");
    TASKBAR_CREATED_MSG.store(unsafe { RegisterWindowMessageW(tb.as_ptr()) }, std::sync::atomic::Ordering::Relaxed);
    let hinst = unsafe { GetModuleHandleW(ptr::null()) };
    let cls = wide(CTL_CLASS);
    unsafe {
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: 0,
            lpfnWndProc: Some(ctl_wndproc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: ptr::null_mut(),
            hCursor: ptr::null_mut(),
            hbrBackground: ptr::null_mut(),
            lpszMenuName: ptr::null(),
            lpszClassName: cls.as_ptr(),
            hIconSm: ptr::null_mut(),
        };
        RegisterClassExW(&wc);
        let title = wide("VoiceInputCtl");
        let hwnd = CreateWindowExW(
            0,
            cls.as_ptr(),
            title.as_ptr(),
            WS_POPUP,
            0,
            0,
            0,
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            hinst,
            ptr::null_mut(),
        );
        if hwnd.is_null() {
            log(format!("[app] fatal: CreateWindowExW failed err={}", GetLastError()));
            return;
        }
        let app = match App::new(cfg, hinst, hwnd) {
            Ok(a) => a,
            Err(e) => {
                log(format!("[app] fatal: {}", e));
                fatal_box(&format!("扶摇语音启动失败：\n\n{}", e));
                return;
            }
        };
        APP_PTR = Box::into_raw(app);
        log(format!("[app] started v{} (rust native, {})", common::APP_VERSION, payload::arch_tag()));
        let _ = SetTimer(hwnd, TIMER_ID, 25, ptr::null());
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    #[cfg(target_arch = "aarch64")]
    compat_arm64::run_atexit_handlers();
}

#[allow(dead_code)]
fn _keep(_: *mut c_void) {}