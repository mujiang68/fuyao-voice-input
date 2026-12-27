//! 路径、日志等公共工具
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::win;

pub const APP_VERSION: &str = "3.10.0";
/// 单个日志文件上限：超过就轮转为 voice_input.log.old（只保留一份旧日志）
const LOG_MAX_BYTES: u64 = 512 * 1024;

static BASE_DIR: OnceLock<PathBuf> = OnceLock::new();
/// 是否允许在日志里记录识别正文 / 热词内容（默认关闭；由 config.privacy.log_text 控制）
static LOG_TEXT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn set_log_text(on: bool) {
    LOG_TEXT.store(on, std::sync::atomic::Ordering::Relaxed);
}

pub fn log_text_enabled() -> bool {
    LOG_TEXT.load(std::sync::atomic::Ordering::Relaxed)
}

pub fn backup_path() -> PathBuf {
    base_dir().join("扶摇语音备份.json")
}

pub fn init_paths() {
    // 三合一版：内核 exe 解压在缓存目录运行，配置 json / 日志仍然放在外层单文件 exe 所在目录
    // （启动器通过环境变量 WINH_LAUNCHER 传入外层 exe 的完整路径）
    let dir = std::env::var_os("WINH_LAUNCHER")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .and_then(|p| p.parent().map(|p| p.to_path_buf()))
        .or_else(|| {
            std::env::current_exe()
                .ok()
                .and_then(|p| p.parent().map(|p| p.to_path_buf()))
        })
        .unwrap_or_else(|| PathBuf::from("."));
    let _ = BASE_DIR.set(dir);
}

pub fn base_dir() -> &'static PathBuf {
    BASE_DIR.get().unwrap_or_else(|| {
        static FALLBACK: OnceLock<PathBuf> = OnceLock::new();
        FALLBACK.get_or_init(|| PathBuf::from("."))
    })
}

pub fn config_path() -> PathBuf {
    base_dir().join("config.json")
}

pub fn log_path() -> PathBuf {
    base_dir().join("voice_input.log")
}

pub fn dict_path() -> PathBuf {
    base_dir().join("dict.json")
}

pub fn history_path() -> PathBuf {
    base_dir().join("history.json")
}

pub fn local_time_string() -> String {
    unsafe {
        let mut st = win::SYSTEMTIME::default();
        win::GetLocalTime(&mut st);
        format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond
        )
    }
}

static LOG_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

fn rotate_log_if_needed() {
    let p = log_path();
    if let Ok(meta) = fs::metadata(&p) {
        if meta.len() >= LOG_MAX_BYTES {
            let old = base_dir().join("voice_input.log.old");
            let _ = fs::remove_file(&old);
            let _ = fs::rename(&p, &old);
        }
    }
}

pub fn log(msg: impl AsRef<str>) {
    let guard = LOG_LOCK.get_or_init(|| Mutex::new(())).lock().unwrap_or_else(|e| e.into_inner());
    rotate_log_if_needed();
    let line = format!("[{}] {}\n", local_time_string(), msg.as_ref());
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(log_path()) {
        let _ = f.write_all(line.as_bytes());
    }
    drop(guard);
}

pub fn pretty_hotkey(s: &str) -> String {
    let parts: Vec<String> = s
        .replace(' ', "")
        .split('+')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let low = p.to_lowercase();
            match low.as_str() {
                "win" => "Win".to_string(),
                "ctrl" => "Ctrl".to_string(),
                "alt" => "Alt".to_string(),
                "shift" => "Shift".to_string(),
                _ => {
                    if p.chars().count() == 1 {
                        p.to_uppercase()
                    } else {
                        let mut cs = low.chars();
                        match cs.next() {
                            Some(c) => c.to_uppercase().collect::<String>() + cs.as_str(),
                            None => String::new(),
                        }
                    }
                }
            }
        })
        .collect();
    parts.join("+")
}

/// 物理核心数（Win32 GetLogicalProcessorInformationEx，失败返回 0）——混合大小核/ARM 也适用
pub fn physical_cores() -> usize {
    unsafe {
        let mut len: u32 = 0;
        win::GetLogicalProcessorInformationEx(0 /*RelationProcessorCore*/, core::ptr::null_mut(), &mut len);
        if len == 0 {
            return 0;
        }
        let mut buf = vec![0u8; len as usize];
        if win::GetLogicalProcessorInformationEx(0, buf.as_mut_ptr(), &mut len) == 0 {
            return 0;
        }
        let mut off = 0usize;
        let mut count = 0usize;
        while off + 8 <= len as usize {
            let sz = u32::from_ne_bytes(buf[off + 4..off + 8].try_into().unwrap()) as usize;
            if sz < 8 {
                break;
            }
            count += 1;
            off += sz;
        }
        count
    }
}

/// 识别线程数：config 里 num_threads > 0 时按配置；否则自动 = 物理核心数（限制在 1~8，避免超线程反而变慢）
pub fn effective_threads(configured: i32) -> i32 {
    if configured > 0 {
        return configured.min(32);
    }
    let logical = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(2);
    let phys = physical_cores();
    let cores = if phys > 0 { phys } else { (logical / 2).max(1) };
    cores.clamp(1, 8) as i32
}

pub fn unix_secs() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

pub fn ensure_dir(p: &PathBuf) -> bool {
    fs::create_dir_all(p).is_ok()
}

pub fn to_wide_null(s: &str) -> Vec<u16> {
    wide(s)
}

pub fn wide(s: &str) -> Vec<u16> {
    win::wide(s)
}

/// 按字符数截断
pub fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        s.chars().take(max).collect()
    }
}