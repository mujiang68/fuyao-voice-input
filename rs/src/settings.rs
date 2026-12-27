//! 可视化设置窗口（原生 Win32 控件，无第三方 GUI 库）
use core::ffi::c_void;
use std::fs;
use std::mem::size_of;
use std::process::Command;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use crate::audio;
use crate::autostart;
use crate::common::{self, wide};
use crate::config::{self, Config, Device};
use crate::dict;
use crate::hook;
use crate::ruledlg;
use crate::ui::enter_modal;
use crate::win::*;

const CLS: &str = "VoiceInputSettings";

const ID_HOTKEY: i32 = 101;
const ID_ALT_HOTKEY: i32 = 102;
const ID_ENGINE: i32 = 103;
const ID_METHOD: i32 = 104;
const ID_MIC: i32 = 105;
const ID_GAIN: i32 = 106;
const ID_SILENCE: i32 = 107;
const ID_PREVIEW: i32 = 108;
const ID_OVERLAY: i32 = 109;
const ID_AUTOSTART: i32 = 110;
const ID_IDLE: i32 = 111;
const ID_VAD: i32 = 112;
const ID_MIC_TEST: i32 = 113;
const ID_ADAPTIVE: i32 = 114;
const ID_LOG_TEXT: i32 = 115;
const ID_MIC_APPLY: i32 = 116;
const TIMER_MIC: usize = 2;
const ID_DICT: i32 = 201;
const ID_CFGDIR: i32 = 202;
const ID_LOG: i32 = 203;
const ID_RESET: i32 = 204;
const ID_CLEAN: i32 = 205;
const ID_UNINSTALL: i32 = 206;
const ID_RULES: i32 = 207;
const ID_EXPORT: i32 = 208;
const ID_IMPORT: i32 = 209;

static CLASS_REGISTERED: AtomicBool = AtomicBool::new(false);

pub struct SettingsResult {
    pub cfg: Config,
    pub autostart: bool,
    pub reset_overlay: bool,
    pub clean_cache: bool,
    pub uninstall: bool,
}

struct SettingsState {
    orig_cfg: Config,
    devices: Vec<audio::InDevice>,
    reset_overlay: bool,
    font: HFONT,
    hwnd_hotkey: HWND,
    hwnd_alt_hotkey: HWND,
    hwnd_engine: HWND,
    hwnd_method: HWND,
    hwnd_mic: HWND,
    hwnd_gain: HWND,
    hwnd_silence: HWND,
    hwnd_preview: HWND,
    hwnd_overlay: HWND,
    hwnd_autostart: HWND,
    hwnd_idle: HWND,
    hwnd_vad: HWND,
    hwnd_adaptive: HWND,
    hwnd_log_text: HWND,
    hwnd_status: HWND,
    mic_result: Arc<Mutex<Option<Result<(f64, String), String>>>>,
    mic_live: Arc<Mutex<f32>>,
    mic_suggest: Option<f64>,
    mic_testing: bool,
    result: Option<SettingsResult>,
}

fn set_result(st: &mut SettingsState, res: SettingsResult, hwnd: HWND) {
    st.result = Some(res);
    unsafe {
        DestroyWindow(hwnd);
    }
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

fn msg_box(hwnd: HWND, text: &str, title: &str, flags: u32) -> i32 {
    unsafe {
        let t = wide(text);
        let c = wide(title);
        MessageBoxW(hwnd, t.as_ptr(), c.as_ptr(), flags)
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

unsafe fn combo_add(combo: HWND, s: &str) {
    let w = wide(s);
    SendMessageW(combo, CB_ADDSTRING, 0, w.as_ptr() as LPARAM);
}

unsafe fn combo_select(combo: HWND, idx: usize) {
    SendMessageW(combo, CB_SETCURSEL, idx, 0);
}

unsafe fn combo_selected(combo: HWND) -> usize {
    let r = SendMessageW(combo, CB_GETCURSEL, 0, 0);
    if r < 0 {
        0
    } else {
        r as usize
    }
}

unsafe fn check_get(chk: HWND) -> bool {
    SendMessageW(chk, BM_GETCHECK, 0, 0) as usize == BST_CHECKED
}

unsafe fn check_set(chk: HWND, on: bool) {
    SendMessageW(chk, BM_SETCHECK, if on { BST_CHECKED } else { 0 }, 0);
}

fn parse_f64(s: &str) -> Option<f64> {
    s.trim().replace(',', ".").parse::<f64>().ok().filter(|v| v.is_finite())
}

fn engine_from_index(i: usize) -> &'static str {
    match i {
        1 => "parakeet",
        2 => "windows",
        _ => "sensevoice",
    }
}

fn engine_index(name: &str) -> usize {
    match name {
        "parakeet" => 1,
        "windows" => 2,
        _ => 0,
    }
}

fn method_from_index(i: usize) -> &'static str {
    if i == 1 { "type" } else { "paste" }
}

fn method_index(name: &str) -> usize {
    if name == "type" { 1 } else { 0 }
}

fn vad_index(name: &str) -> usize {
    if name == "energy" { 1 } else { 0 }
}

fn vad_from_index(i: usize) -> &'static str {
    if i == 1 { "energy" } else { "silero" }
}

fn mic_device_from_combo(st: &SettingsState, mic_idx: usize) -> Device {
    if mic_idx == 0 {
        Device::Default
    } else {
        st.devices
            .get(mic_idx - 1)
            .map(|d| Device::Index(d.index))
            .unwrap_or(Device::Default)
    }
}

fn suggest_gain(db: f64) -> Option<f64> {
    if db <= -119.0 {
        None
    } else if db < -45.0 {
        Some(21.0)
    } else if db < -34.0 {
        Some(16.0)
    } else if db > -15.0 {
        Some(4.0)
    } else {
        None
    }
}

unsafe fn poll_mic_test(hwnd: HWND, st_ptr: *mut SettingsState) {
    if st_ptr.is_null() {
        return;
    }
    let st = &mut *st_ptr;
    if !st.mic_testing {
        KillTimer(hwnd, TIMER_MIC);
        return;
    }
    let res = match st.mic_result.lock() {
        Ok(mut g) => g.take(),
        Err(_) => None,
    };
    if let Some(r) = res {
        st.mic_testing = false;
        KillTimer(hwnd, TIMER_MIC);
        let text = match r {
            Err(e) => {
                st.mic_suggest = None;
                format!("麦克风测试失败：{}", e)
            }
            Ok((db, dev)) => {
                let gain_suggest = suggest_gain(db);
                st.mic_suggest = gain_suggest;
                let suggestion = if db <= -119.0 {
                    "几乎没有声音：请检查麦克风是否被静音，或换一个输入设备再试。".to_string()
                } else if db < -45.0 {
                    "声音很弱：建议把音量增益提高到 18 ~ 24 dB。".to_string()
                } else if db < -34.0 {
                    "声音偏小：建议把音量增益提高到 15 ~ 18 dB。".to_string()
                } else if db > -15.0 {
                    "声音偏大：建议把音量增益降到 0 ~ 6 dB，避免削波。".to_string()
                } else {
                    "音量正常：当前增益合适，可以保持不变。".to_string()
                };
                let gain_hint = match gain_suggest {
                    Some(g) => format!("（建议增益 {:.0} dB，可点“采用建议增益”）", g),
                    None if db > -119.0 => "（无需调整增益）".to_string(),
                    None => String::new(),
                };
                format!("测试结果：{:.1} dBFS（原始电平，{}）— {}{}", db, dev, suggestion, gain_hint)
            }
        };
        set_text(st.hwnd_status, &text);
    } else {
        // 测试进行中：把实时电平显示在状态栏里
        let live = st.mic_live.lock().map(|g| *g).unwrap_or(-120.0);
        let text = if live <= -119.0 {
            "正在测试麦克风（约 3 秒），请正常说话或让环境保持安静…".to_string()
        } else {
            format!("正在测试麦克风（约 3 秒）… 实时电平：{:.1} dBFS", live)
        };
        set_text(st.hwnd_status, &text);
    }
}

fn open_with_notepad(path: &std::path::Path) -> Result<(), String> {
    Command::new("notepad.exe")
        .arg(path)
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

fn open_dir(dir: &std::path::Path) -> Result<(), String> {
    Command::new("explorer.exe")
        .arg(dir)
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

unsafe fn collect_cfg(st: &SettingsState) -> Result<(Config, bool), String> {
    let hotkey = get_text(st.hwnd_hotkey).trim().replace(' ', "").to_lowercase();
    let alt_hotkey = get_text(st.hwnd_alt_hotkey).trim().replace(' ', "").to_lowercase();
    hook::validate_pair(&hotkey, &alt_hotkey)?;

    let gain = parse_f64(&get_text(st.hwnd_gain)).ok_or_else(|| "音量增益请输入数字（0 ~ 36 dB）".to_string())?;
    if !(0.0..=36.0).contains(&gain) {
        return Err("音量增益请在 0 ~ 36 dB 之间".into());
    }
    let silence = parse_f64(&get_text(st.hwnd_silence)).ok_or_else(|| "断句静音请输入数字（200 ~ 5000 ms）".to_string())?;
    if !(200.0..=5000.0).contains(&silence) {
        return Err("断句静音请在 200 ~ 5000 ms 之间".into());
    }
    let idle_min: u32 = get_text(st.hwnd_idle)
        .trim()
        .parse::<u32>()
        .map_err(|_| "低内存模式的分钟数请输入 0 ~ 1440 的整数".to_string())?;
    if idle_min > 1440 {
        return Err("低内存模式的分钟数请输入 0 ~ 1440 的整数".into());
    }

    let eng_idx = combo_selected(st.hwnd_engine);
    let method_idx = combo_selected(st.hwnd_method);
    let mic_idx = combo_selected(st.hwnd_mic);
    let vad_idx = combo_selected(st.hwnd_vad);

    let mut cfg = st.orig_cfg.clone();
    cfg.hotkey = hotkey;
    cfg.alt_hotkey = alt_hotkey;
    cfg.engine = engine_from_index(eng_idx).to_string();
    cfg.vad_engine = vad_from_index(vad_idx).to_string();
    cfg.output_method = method_from_index(method_idx).to_string();
    cfg.input_device = mic_device_from_combo(st, mic_idx);
    cfg.gain_db = gain;
    cfg.silence_ms = silence;
    cfg.adaptive_silence = check_get(st.hwnd_adaptive);
    cfg.live_preview = check_get(st.hwnd_preview);
    cfg.overlay_enabled = check_get(st.hwnd_overlay);
    cfg.log_text = check_get(st.hwnd_log_text);
    cfg.idle_unload_minutes = idle_min;
    let auto = check_get(st.hwnd_autostart);
    Ok((cfg, auto))
}

/// 导入备份后，把配置值回填到设置界面的各个控件
unsafe fn load_cfg_into_controls(st: &SettingsState, cfg: &Config) {
    set_text(st.hwnd_hotkey, &cfg.hotkey);
    set_text(st.hwnd_alt_hotkey, &cfg.alt_hotkey);
    combo_select(st.hwnd_engine, engine_index(&cfg.engine));
    combo_select(st.hwnd_method, method_index(&cfg.output_method));
    let mut mic_sel = 0usize;
    match &cfg.input_device {
        Device::Default => {}
        Device::Index(i) => {
            if let Some(pos) = st.devices.iter().position(|d| d.index == *i) {
                mic_sel = pos + 1;
            }
        }
        Device::Name(key) => {
            let k = key.to_lowercase();
            if let Some(pos) = st.devices.iter().position(|d| d.name.to_lowercase().contains(&k)) {
                mic_sel = pos + 1;
            }
        }
    }
    combo_select(st.hwnd_mic, mic_sel);
    set_text(st.hwnd_gain, &format!("{}", cfg.gain_db));
    set_text(st.hwnd_silence, &format!("{}", cfg.silence_ms));
    combo_select(st.hwnd_vad, vad_index(&cfg.vad_engine));
    check_set(st.hwnd_adaptive, cfg.adaptive_silence);
    check_set(st.hwnd_preview, cfg.live_preview);
    check_set(st.hwnd_overlay, cfg.overlay_enabled);
    check_set(st.hwnd_log_text, cfg.log_text);
    set_text(st.hwnd_idle, &format!("{}", cfg.idle_unload_minutes));
}

unsafe fn handle_command(hwnd: HWND, st_ptr: *mut SettingsState, id: i32, _code: u32) {
    if st_ptr.is_null() {
        return;
    }
    let st = &mut *st_ptr;
    match id {
        IDOK => match collect_cfg(st) {
            Ok((cfg, auto)) => {
                let res = SettingsResult {
                    cfg,
                    autostart: auto,
                    reset_overlay: st.reset_overlay,
                    clean_cache: false,
                    uninstall: false,
                };
                set_result(st, res, hwnd);
            }
            Err(e) => {
                msg_box(hwnd, &e, "扶摇语音 · 设置", MB_OK | MB_ICONWARNING);
            }
        },
        IDCANCEL => {
            st.mic_testing = false;
            st.result = None;
            DestroyWindow(hwnd);
        }
        ID_MIC_TEST => {
            if st.mic_testing {
                return;
            }
            let mic_idx = combo_selected(st.hwnd_mic);
            let dev = mic_device_from_combo(st, mic_idx);
            st.mic_testing = true;
            st.mic_suggest = None;
            if let Ok(mut g) = st.mic_result.lock() {
                *g = None;
            }
            if let Ok(mut g) = st.mic_live.lock() {
                *g = -120.0;
            }
            set_text(st.hwnd_status, "正在测试麦克风（约 3 秒），请正常说话或让环境保持安静…");
            let slot = st.mic_result.clone();
            let live = st.mic_live.clone();
            std::thread::spawn(move || {
                let r = audio::mic_monitor(3.0, &dev, live)
                    .map(|(db, info)| (db, format!("{} / {}", info.name, info.hostapi)));
                if let Ok(mut g) = slot.lock() {
                    *g = Some(r);
                }
            });
            SetTimer(hwnd, TIMER_MIC, 80, ptr::null());
        }
        ID_MIC_APPLY => {
            if let Some(g) = st.mic_suggest {
                set_text(st.hwnd_gain, &format!("{:.0}", g));
                set_text(
                    st.hwnd_status,
                    &format!("已采用建议增益：{:.0} dB，点“保存并应用”后生效。", g),
                );
            } else {
                set_text(st.hwnd_status, "请先点“测试麦克风”；测出结果后才能采用建议增益。");
            }
        }
        ID_RULES => {
            // 规则窗口里每次修改都会立刻写入 dict.json；关闭后无需再手动保存
            ruledlg::show(hwnd);
        }
        ID_EXPORT => match config::export_backup() {
            Ok(path) => {
                let msg = format!(
                    "已导出配置和热词/纠错规则到：\n{}\n\n把这个文件复制到其他电脑的扶摇语音同目录，再点“导入配置与规则”即可恢复。",
                    path.display()
                );
                msg_box(hwnd, &msg, "扶摇语音 · 导出备份", MB_OK | MB_ICONINFORMATION);
                set_text(st.hwnd_status, &format!("已导出备份：{}", path.display()));
            }
            Err(e) => {
                msg_box(hwnd, &format!("导出失败：{}", e), "扶摇语音 · 导出备份", MB_OK | MB_ICONWARNING);
            }
        },
        ID_IMPORT => {
            let r = msg_box(
                hwnd,
                "将用同目录的「扶摇语音备份.json」覆盖当前配置和热词/纠错规则。\n\n\
确定导入吗？（热词/纠错规则会立刻生效，其余配置点“保存并应用”后生效）",
                "导入备份 · 扶摇语音",
                MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
            );
            if r == IDYES {
                match config::import_backup() {
                    Ok(new_cfg) => {
                        st.orig_cfg = new_cfg.clone();
                        load_cfg_into_controls(st, &new_cfg);
                        // 让主程序词典缓存立即重载（若在设置窗口里直接读文件也能生效）
                        st.mic_suggest = None;
                        set_text(
                            st.hwnd_status,
                            "已导入配置和热词/纠错规则：规则已立刻生效，核对后点“保存并应用”。",
                        );
                    }
                    Err(e) => {
                        msg_box(hwnd, &format!("导入失败：{}", e), "扶摇语音 · 导入备份", MB_OK | MB_ICONWARNING);
                    }
                }
            }
        }
        ID_DICT => {
            dict::ensure_template();
            if let Err(e) = open_with_notepad(&common::dict_path()) {
                msg_box(hwnd, &format!("无法打开纠错词典：{}", e), "扶摇语音 · 设置", MB_OK | MB_ICONWARNING);
            }
        }
        ID_CFGDIR => {
            if let Err(e) = open_dir(common::base_dir()) {
                msg_box(hwnd, &format!("无法打开配置目录：{}", e), "扶摇语音 · 设置", MB_OK | MB_ICONWARNING);
            }
        }
        ID_LOG => {
            let p = common::log_path();
            if !p.exists() {
                let _ = fs::write(&p, "");
            }
            if let Err(e) = open_with_notepad(&p) {
                msg_box(hwnd, &format!("无法打开日志：{}", e), "扶摇语音 · 设置", MB_OK | MB_ICONWARNING);
            }
        }
        ID_RESET => {
            st.reset_overlay = true;
            set_text(st.hwnd_status, "已选择“恢复浮窗默认位置”，点“保存并应用”后生效（同时清除已保存的浮窗坐标）。");
        }
        ID_CLEAN => {
            let r = msg_box(
                hwnd,
                "将关闭“扶摇语音”并清理模型 / 运行库缓存（%LOCALAPPDATA%\\WinHVoiceInput）。\n\n\
不会删除 扶摇语音.exe、config.json、dict.json 和听写历史。\n\
下次启动时会从 exe 里重新解压，大约需要几秒。\n\n确定继续吗？",
                "清理缓存 · 扶摇语音",
                MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
            );
            if r == IDYES {
                let res = SettingsResult {
                    cfg: st.orig_cfg.clone(),
                    autostart: auto_start_enabled_safe(),
                    reset_overlay: false,
                    clean_cache: true,
                    uninstall: false,
                };
                set_result(st, res, hwnd);
            }
        }
        ID_UNINSTALL => {
            let r = msg_box(
                hwnd,
                "将关闭“扶摇语音”、关闭开机自启，并清理模型 / 运行库缓存（%LOCALAPPDATA%\\WinHVoiceInput）。\n\n\
不会删除 扶摇语音.exe 本身以及 config.json / dict.json / 历史记录；\n\
确认不再使用时可手动删除整个程序文件夹。\n\n确定继续吗？",
                "卸载 · 扶摇语音",
                MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
            );
            if r == IDYES {
                let res = SettingsResult {
                    cfg: st.orig_cfg.clone(),
                    autostart: false,
                    reset_overlay: false,
                    clean_cache: true,
                    uninstall: true,
                };
                set_result(st, res, hwnd);
            }
        }
        _ => {}
    }
}

fn auto_start_enabled_safe() -> bool {
    autostart::enabled()
}

unsafe extern "system" fn settings_wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = &*(lp as *const CREATESTRUCTW);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
        return DefWindowProcW(hwnd, msg, wp, lp);
    }
    if msg == WM_COMMAND {
        let id = (wp & 0xFFFF) as i32;
        let code = ((wp >> 16) & 0xFFFF) as u32;
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut SettingsState;
        // 按钮点击（BN_CLICKED=0）；IDOK / IDCANCEL 也可能是 IsDialogMessageW 发来的默认按钮/ESC 命令
        if code == 0 || id == IDOK || id == IDCANCEL {
            handle_command(hwnd, ptr, id, code);
        }
        return 0;
    }
    if msg == WM_TIMER && wp == TIMER_MIC {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut SettingsState;
        poll_mic_test(hwnd, ptr);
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
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut SettingsState;
        if !ptr.is_null() {
            (*ptr).mic_testing = false;
        }
        KillTimer(hwnd, TIMER_MIC);
        PostQuitMessage(0);
        return 0;
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

pub fn show(orig_cfg: Config, autostart_on: bool) -> Option<SettingsResult> {
    let _modal = enter_modal();
    let devices = audio::list_devices();
    unsafe {
        let hinst = GetModuleHandleW(ptr::null());
        let cls_w = wide(CLS);
        if !CLASS_REGISTERED.load(Ordering::SeqCst) {
            let cx = GetSystemMetrics(SM_CXSMICON).max(16);
            let cy = GetSystemMetrics(SM_CYSMICON).max(16);
            let icon = LoadImageW(hinst, 1usize as *const u16, IMAGE_ICON, 32, 32, 0) as HICON;
            let icon_sm = LoadImageW(hinst, 1usize as *const u16, IMAGE_ICON, cx, cy, 0) as HICON;
            let wc = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                style: CS_VREDRAW | 0x0002,
                lpfnWndProc: Some(settings_wndproc),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: hinst,
                hIcon: if icon.is_null() { ptr::null_mut() } else { icon },
                hCursor: LoadCursorW(ptr::null_mut(), 32512 as *const u16),
                hbrBackground: 6usize as HBRUSH, // COLOR_WINDOW + 1
                lpszMenuName: ptr::null(),
                lpszClassName: cls_w.as_ptr(),
                hIconSm: if icon_sm.is_null() { ptr::null_mut() } else { icon_sm },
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

        let style = WS_POPUP | WS_CAPTION | WS_SYSMENU;
        let ex_style = WS_EX_DLGMODALFRAME;
        let mut rc = RECT { left: 0, top: 0, right: sx(600), bottom: sy(640) };
        AdjustWindowRectEx(&mut rc, style, 0, ex_style);
        let outer_w = (rc.right - rc.left).max(sx(600));
        let outer_h = (rc.bottom - rc.top).max(sy(640));
        let scr_w = GetSystemMetrics(SM_CXSCREEN);
        let scr_h = GetSystemMetrics(SM_CYSCREEN);
        let wx = ((scr_w - outer_w) / 2).max(0);
        let wy = ((scr_h - outer_h) / 2).max(0);

        let state = Box::new(SettingsState {
            orig_cfg: orig_cfg.clone(),
            devices: devices.clone(),
            reset_overlay: false,
            font,
            hwnd_hotkey: ptr::null_mut(),
            hwnd_alt_hotkey: ptr::null_mut(),
            hwnd_engine: ptr::null_mut(),
            hwnd_method: ptr::null_mut(),
            hwnd_mic: ptr::null_mut(),
            hwnd_gain: ptr::null_mut(),
            hwnd_silence: ptr::null_mut(),
            hwnd_preview: ptr::null_mut(),
            hwnd_overlay: ptr::null_mut(),
            hwnd_autostart: ptr::null_mut(),
            hwnd_idle: ptr::null_mut(),
            hwnd_vad: ptr::null_mut(),
            hwnd_adaptive: ptr::null_mut(),
            hwnd_log_text: ptr::null_mut(),
            hwnd_status: ptr::null_mut(),
            mic_result: Arc::new(Mutex::new(None)),
            mic_live: Arc::new(Mutex::new(-120.0)),
            mic_suggest: None,
            mic_testing: false,
            result: None,
        });
        let st_ptr = Box::into_raw(state);
        let title = wide("扶摇语音 · 设置");
        let hwnd = CreateWindowExW(
            ex_style,
            cls_w.as_ptr(),
            title.as_ptr(),
            style,
            wx,
            wy,
            outer_w,
            outer_h,
            ptr::null_mut(),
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
            add_ctrl(
                hwnd,
                hinst,
                "EDIT",
                text,
                WS_TABSTOP | ES_AUTOHSCROLL,
                WS_EX_CLIENTEDGE,
                sx(x),
                sy(y),
                sx(w),
                sy(h),
                id,
                font,
            )
        };
        let combo = |x: i32, y: i32, w: i32, h: i32, id: i32| {
            add_ctrl(
                hwnd,
                hinst,
                "COMBOBOX",
                "",
                WS_TABSTOP | WS_VSCROLL | CBS_DROPDOWNLIST,
                WS_EX_CLIENTEDGE,
                sx(x),
                sy(y),
                sx(w),
                sy(h),
                id,
                font,
            )
        };
        let check = |text: &str, x: i32, y: i32, w: i32, h: i32, id: i32| {
            add_ctrl(hwnd, hinst, "BUTTON", text, WS_TABSTOP | BS_AUTOCHECKBOX, 0, sx(x), sy(y), sx(w), sy(h), id, font)
        };
        let button = |text: &str, x: i32, y: i32, w: i32, h: i32, id: i32, default: bool| {
            let bs = if default { BS_DEFPUSHBUTTON } else { BS_PUSHBUTTON };
            add_ctrl(hwnd, hinst, "BUTTON", text, WS_TABSTOP | bs, 0, sx(x), sy(y), sx(w), sy(h), id, font)
        };

        // 行 1：主快捷键
        label("主快捷键", 26, 18, 96, 22);
        st.hwnd_hotkey = edit(&orig_cfg.hotkey, 132, 18, 140, 24, ID_HOTKEY);
        label("如 win+h（主引擎听写）", 284, 18, 270, 22);

        // 行 2：英文快捷键
        label("英文快捷键", 26, 50, 100, 22);
        st.hwnd_alt_hotkey = edit(&orig_cfg.alt_hotkey, 132, 50, 140, 24, ID_ALT_HOTKEY);
        label("如 ctrl+alt+e（留空 = 关闭）", 284, 50, 290, 22);

        // 行 3：识别引擎
        label("识别引擎", 26, 86, 96, 22);
        st.hwnd_engine = combo(132, 84, 270, 160, ID_ENGINE);
        combo_add(st.hwnd_engine, "SenseVoice 中文（推荐）");
        combo_add(st.hwnd_engine, "Parakeet 英文（轻量高精度）");
        combo_add(st.hwnd_engine, "Windows 语音包（最轻）");
        combo_select(st.hwnd_engine, engine_index(&orig_cfg.engine));
        label("随时可在托盘切换", 414, 86, 160, 22);

        // 行 4：输入方式
        label("输入方式", 26, 118, 96, 22);
        st.hwnd_method = combo(132, 116, 270, 100, ID_METHOD);
        combo_add(st.hwnd_method, "剪贴板粘贴（推荐）");
        combo_add(st.hwnd_method, "模拟打字");
        combo_select(st.hwnd_method, method_index(&orig_cfg.output_method));
        label("粘贴更快，打字更兼容", 414, 118, 170, 22);

        // 行 5：麦克风
        label("麦克风", 26, 150, 96, 22);
        st.hwnd_mic = combo(132, 148, 440, 200, ID_MIC);
        combo_add(st.hwnd_mic, "跟随系统默认（优先实体麦克风）");
        for d in &devices {
            let nm = common::truncate_chars(&d.name, 48);
            combo_add(st.hwnd_mic, &format!("{}  [{}ch]", nm, d.channels));
        }
        let mut mic_sel = 0usize;
        match &orig_cfg.input_device {
            Device::Default => {}
            Device::Index(i) => {
                if let Some(pos) = devices.iter().position(|d| d.index == *i) {
                    mic_sel = pos + 1;
                }
            }
            Device::Name(key) => {
                let k = key.to_lowercase();
                if let Some(pos) = devices.iter().position(|d| d.name.to_lowercase().contains(&k)) {
                    mic_sel = pos + 1;
                }
            }
        }
        combo_select(st.hwnd_mic, mic_sel);
        button("测试麦克风", 470, 148, 96, 26, ID_MIC_TEST, false);

        // 行 6：增益 / 断句 / 一键采用建议增益
        label("音量增益 (dB)", 26, 192, 104, 22);
        st.hwnd_gain = edit(&format!("{}", orig_cfg.gain_db), 132, 188, 58, 24, ID_GAIN);
        button("采用建议增益", 198, 186, 96, 26, ID_MIC_APPLY, false);
        label("断句静音 (ms)", 304, 192, 100, 22);
        st.hwnd_silence = edit(&format!("{}", orig_cfg.silence_ms), 406, 188, 58, 24, ID_SILENCE);
        label("默认 12 dB / 800 ms", 472, 192, 108, 22);

        // 行 6b：断句方式（Silero 智能 VAD / 音量 VAD）
        label("断句方式", 26, 222, 96, 22);
        st.hwnd_vad = combo(132, 220, 240, 110, ID_VAD);
        combo_add(st.hwnd_vad, "智能断句（Silero，推荐）");
        combo_add(st.hwnd_vad, "音量断句（极轻量）");
        combo_select(st.hwnd_vad, vad_index(&orig_cfg.vad_engine));
        label("抗噪、不易吞字", 384, 222, 180, 22);

        // 行 6c：自适应静音
        st.hwnd_adaptive = check("自适应静音时长（安静环境更快断句，嘈杂环境更稳）", 132, 250, 450, 22, ID_ADAPTIVE);
        check_set(st.hwnd_adaptive, orig_cfg.adaptive_silence);

        // 行 7-9：复选
        st.hwnd_preview = check("实时预览（听写时在浮窗显示临时结果）", 132, 280, 420, 22, ID_PREVIEW);
        check_set(st.hwnd_preview, orig_cfg.live_preview);
        st.hwnd_overlay = check("显示听写浮窗（可拖动 / 双击回到底部 / 右键菜单）", 132, 308, 460, 22, ID_OVERLAY);
        check_set(st.hwnd_overlay, orig_cfg.overlay_enabled);
        st.hwnd_autostart = check("开机自启（随 Windows 自动运行）", 132, 336, 380, 22, ID_AUTOSTART);
        check_set(st.hwnd_autostart, autostart_on);

        // 行 10：低内存模式
        label("低内存模式", 26, 374, 96, 22);
        label("空闲", 132, 374, 38, 22);
        st.hwnd_idle = edit(&format!("{}", orig_cfg.idle_unload_minutes), 172, 370, 50, 24, ID_IDLE);
        label("分钟后释放模型（0 = 关闭；下次按热键自动加载）", 232, 374, 350, 22);

        // 行 10b：日志隐私
        st.hwnd_log_text = check("日志记录识别正文（默认关闭；只记时长与字数，更保护隐私）", 132, 404, 450, 22, ID_LOG_TEXT);
        check_set(st.hwnd_log_text, orig_cfg.log_text);

        // 行 11：提示
        label("提示：浮窗右键可复制 / 重新粘贴 / 查看历史 / 把本次文字加入热词或纠错；双击浮窗回到底部居中。", 22, 438, 560, 22);

        // 行 12：保存 / 取消 / 工具
        button("保存并应用", 22, 474, 116, 30, IDOK, true);
        button("取消", 144, 474, 74, 30, IDCANCEL, false);
        button("管理热词 / 纠错…", 224, 474, 138, 30, ID_RULES, false);
        button("打开配置目录", 368, 474, 104, 30, ID_CFGDIR, false);
        button("查看日志", 478, 474, 96, 30, ID_LOG, false);

        // 行 13：浮窗重置 / 导入导出 / 清理
        button("恢复浮窗默认位置", 22, 518, 140, 28, ID_RESET, false);
        button("导出配置与规则", 168, 518, 130, 28, ID_EXPORT, false);
        button("导入配置与规则", 304, 518, 130, 28, ID_IMPORT, false);
        button("清理缓存并退出…", 440, 518, 134, 28, ID_CLEAN, false);

        // 行 14：卸载 / 原始词典文件
        button("卸载（清除自启+缓存）…", 22, 558, 190, 28, ID_UNINSTALL, false);
        button("编辑 dict.json", 218, 558, 116, 28, ID_DICT, false);
        label("备份文件名：扶摇语音备份.json（程序同目录）", 342, 562, 232, 22);

        // 行 15：状态
        st.hwnd_status = label("", 22, 596, 554, 38);

        ShowWindow(hwnd, SW_SHOW);
        UpdateWindow(hwnd);
        SetForegroundWindow(hwnd);
        if !st.hwnd_hotkey.is_null() {
            SetFocus(st.hwnd_hotkey);
        }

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