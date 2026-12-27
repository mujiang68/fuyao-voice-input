//! config.json 的读取、合并默认值、保存
use serde_json::{json, Value};
use std::fs;

use crate::common;
use crate::win;

pub const DEFAULT_ENGINE: &str = "sensevoice";

#[derive(Clone, Debug, PartialEq)]
pub enum Device {
    Default,
    Index(u32),
    Name(String),
}

#[derive(Clone, Debug)]
pub struct Config {
    /// 断句方式："silero"（Silero VAD 智能断句，默认）或 "energy"（音量阈值）
    pub vad_engine: String,
    pub hotkey: String,
    /// 英文 / 中英混排独立快捷键（默认 ctrl+alt+e；留空 = 关闭），触发 Parakeet 英文引擎
    pub alt_hotkey: String,
    pub engine: String,
    pub model_dir: String,
    pub model_path: Option<String>,
    pub num_threads: i32,
    pub language: String,
    pub use_itn: bool,
    pub culture: String,
    pub gain_db: f64,
    pub energy_threshold: f64,
    pub noise_multiplier: f64,
    pub silence_ms: f64,
    /// 自适应静音：按环境噪声自动在 silence_ms 基础上缩短/延长断句等待
    pub adaptive_silence: bool,
    pub max_segment_s: f64,
    pub min_segment_ms: f64,
    pub live_preview: bool,
    pub preview_interval_s: f64,
    pub output_method: String,
    pub restore_clipboard: bool,
    pub press_enter: bool,
    /// 日志是否记录识别正文 / 热词内容（默认 false，只记时长和字数）
    pub log_text: bool,
    pub overlay_enabled: bool,
    pub overlay_x: Option<i32>,
    pub overlay_y: Option<i32>,
    pub input_device: Device,
    /// 低内存模式：空闲 N 分钟后释放模型（0 = 关闭；下次按热键自动重新加载）
    pub idle_unload_minutes: u32,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            vad_engine: "silero".into(),
            hotkey: "win+h".into(),
            alt_hotkey: "ctrl+alt+e".into(),
            engine: DEFAULT_ENGINE.into(),
            model_dir: "models".into(),
            model_path: None,
            num_threads: 0,
            language: "zh".into(),
            use_itn: true,
            culture: "zh-CN".into(),
            gain_db: 12.0,
            energy_threshold: 0.006,
            noise_multiplier: 2.0,
            silence_ms: 800.0,
            adaptive_silence: true,
            max_segment_s: 20.0,
            min_segment_ms: 300.0,
            live_preview: true,
            preview_interval_s: 0.5,
            output_method: "paste".into(),
            restore_clipboard: true,
            press_enter: false,
            log_text: false,
            overlay_enabled: true,
            overlay_x: None,
            overlay_y: None,
            input_device: Device::Default,
            idle_unload_minutes: 0,
        }
    }
}

fn default_value() -> Value {
    json!({
        "hotkey": "win+h",
        "alt_hotkey": "ctrl+alt+e",
        "engine": "sensevoice",
        "sensevoice": {
            "model_dir": "models",
            "num_threads": 0,
            "language": "zh",
            "use_itn": true
        },
        "windows_pack": { "culture": "zh-CN" },
        "audio": { "gain_db": 12 },
        "vad": {
            "engine": "silero",
            "energy_threshold": 0.006,
            "noise_multiplier": 2.0,
            "silence_ms": 800,
            "adaptive_silence": true,
            "max_segment_s": 20,
            "min_segment_ms": 300
        },
        "live_preview": true,
        "preview_interval_s": 0.5,
        "output": {
            "method": "paste",
            "restore_clipboard": true,
            "press_enter": false
        },
        "privacy": { "log_text": false },
        "overlay": { "enabled": true },
        "memory": { "idle_unload_minutes": 0 },
        "input_device": null
    })
}

fn merge(base: &mut Value, user: &Value) {
    if let (Value::Object(b), Value::Object(u)) = (base, user) {
        for (k, v) in u {
            match b.get_mut(k) {
                Some(bv) if bv.is_object() && v.is_object() => merge(bv, v),
                _ => {
                    b.insert(k.clone(), v.clone());
                }
            }
        }
    }
}

fn s(v: &Value, path: &[&str], def: &str) -> String {
    let mut cur = v;
    for p in path {
        match cur.get(*p) {
            Some(x) => cur = x,
            None => return def.to_string(),
        }
    }
    match cur {
        Value::String(t) => t.clone(),
        _ => def.to_string(),
    }
}

fn f(v: &Value, path: &[&str], def: f64) -> f64 {
    let mut cur = v;
    for p in path {
        match cur.get(*p) {
            Some(x) => cur = x,
            None => return def,
        }
    }
    cur.as_f64().unwrap_or(def)
}

fn b(v: &Value, path: &[&str], def: bool) -> bool {
    let mut cur = v;
    for p in path {
        match cur.get(*p) {
            Some(x) => cur = x,
            None => return def,
        }
    }
    cur.as_bool().unwrap_or(def)
}

impl Config {
    fn from_value(v: &Value) -> Config {
        let d = Config::default();
        let mut c = Config {
            vad_engine: s(v, &["vad", "engine"], &d.vad_engine),
            hotkey: s(v, &["hotkey"], &d.hotkey),
            alt_hotkey: s(v, &["alt_hotkey"], &d.alt_hotkey),
            engine: s(v, &["engine"], &d.engine),
            model_dir: s(v, &["sensevoice", "model_dir"], &d.model_dir),
            model_path: v
                .pointer("/sensevoice/model_path")
                .and_then(|x| x.as_str())
                .filter(|x| !x.is_empty())
                .map(|x| x.to_string()),
            num_threads: f(v, &["sensevoice", "num_threads"], 0.0) as i32,
            language: {
                let l = s(v, &["sensevoice", "language"], "zh");
                if l.trim().is_empty() { "zh".into() } else { l }
            },
            use_itn: b(v, &["sensevoice", "use_itn"], true),
            culture: s(v, &["windows_pack", "culture"], &d.culture),
            gain_db: f(v, &["audio", "gain_db"], 12.0),
            energy_threshold: f(v, &["vad", "energy_threshold"], 0.006),
            noise_multiplier: f(v, &["vad", "noise_multiplier"], 2.0),
            silence_ms: f(v, &["vad", "silence_ms"], 800.0),
            adaptive_silence: b(v, &["vad", "adaptive_silence"], true),
            max_segment_s: f(v, &["vad", "max_segment_s"], 20.0),
            min_segment_ms: f(v, &["vad", "min_segment_ms"], 300.0),
            live_preview: b(v, &["live_preview"], true),
            preview_interval_s: f(v, &["preview_interval_s"], 0.5),
            output_method: s(v, &["output", "method"], "paste"),
            restore_clipboard: b(v, &["output", "restore_clipboard"], true),
            press_enter: b(v, &["output", "press_enter"], false),
            log_text: b(v, &["privacy", "log_text"], false),
            overlay_enabled: b(v, &["overlay", "enabled"], true),
            overlay_x: v.pointer("/overlay/x").and_then(|x| x.as_i64()).map(|x| x.clamp(i32::MIN as i64, i32::MAX as i64) as i32),
            overlay_y: v.pointer("/overlay/y").and_then(|y| y.as_i64()).map(|y| y.clamp(i32::MIN as i64, i32::MAX as i64) as i32),
            input_device: match v.get("input_device") {
                Some(Value::Number(n)) => Device::Index(n.as_u64().unwrap_or(0) as u32),
                Some(Value::String(t)) => {
                    let low = t.trim().to_lowercase();
                    if low.is_empty() || low == "default" || low == "auto" {
                        Device::Default
                    } else {
                        Device::Name(t.trim().to_string())
                    }
                }
                _ => Device::Default,
            },
            idle_unload_minutes: f(v, &["memory", "idle_unload_minutes"], 0.0).max(0.0).min(1440.0) as u32,
        };
        if c.vad_engine != "silero" && c.vad_engine != "energy" {
            common::log(format!("vad.engine {:?} invalid, fallback to silero", c.vad_engine));
            c.vad_engine = "silero".into();
        }
        if c.engine != "sensevoice" && c.engine != "parakeet" && c.engine != "windows" {
            common::log(format!("engine {:?} not available, fallback to {}", c.engine, DEFAULT_ENGINE));
            c.engine = DEFAULT_ENGINE.to_string();
        }
        // 0 = 自动（按物理核心数，限制 1~8；见 common::effective_threads）
        if c.num_threads < 0 {
            c.num_threads = 0;
        }
        if c.num_threads > 32 {
            c.num_threads = 32;
        }
        if c.output_method != "paste" && c.output_method != "type" {
            c.output_method = "paste".into();
        }
        // 快捷键校验：主快捷键非法则回退 win+h；英文快捷键非法或与主快捷键重复则关闭
        c.hotkey = c.hotkey.trim().to_lowercase();
        c.alt_hotkey = c.alt_hotkey.trim().to_lowercase();
        let main_ok = crate::hook::parse_hotkey(&c.hotkey).ok();
        if main_ok.is_none() {
            common::log(format!("hotkey {:?} invalid, fallback to win+h", c.hotkey));
            c.hotkey = "win+h".into();
        }
        if !c.alt_hotkey.is_empty() {
            match crate::hook::parse_hotkey(&c.alt_hotkey) {
                Ok(alt) if Some(alt) != main_ok => {}
                Ok(_) => {
                    common::log(format!("alt_hotkey {:?} conflicts with main hotkey, disabled", c.alt_hotkey));
                    c.alt_hotkey.clear();
                }
                Err(e) => {
                    common::log(format!("alt_hotkey {:?} invalid ({}), disabled", c.alt_hotkey, e));
                    c.alt_hotkey.clear();
                }
            }
        }
        c
    }

    fn to_value(&self) -> Value {
        let dev = match &self.input_device {
            Device::Default => Value::Null,
            Device::Index(i) => json!(i),
            Device::Name(n) => json!(n),
        };
        let mut sv = json!({
            "model_dir": self.model_dir,
            "num_threads": self.num_threads,
            "language": self.language,
            "use_itn": self.use_itn,
        });
        if let Some(mp) = &self.model_path {
            if let Some(o) = sv.as_object_mut() {
                o.insert("model_path".into(), json!(mp));
            }
        }
        let mut ov = json!({ "enabled": self.overlay_enabled });
        if let (Some(x), Some(y)) = (self.overlay_x, self.overlay_y) {
            if let Some(o) = ov.as_object_mut() {
                o.insert("x".into(), json!(x));
                o.insert("y".into(), json!(y));
            }
        }
        json!({
            "hotkey": self.hotkey,
            "alt_hotkey": self.alt_hotkey,
            "engine": self.engine,
            "sensevoice": sv,
            "windows_pack": { "culture": self.culture },
            "audio": { "gain_db": self.gain_db },
            "vad": {
                "engine": self.vad_engine,
                "energy_threshold": self.energy_threshold,
                "noise_multiplier": self.noise_multiplier,
                "silence_ms": self.silence_ms,
                "adaptive_silence": self.adaptive_silence,
                "max_segment_s": self.max_segment_s,
                "min_segment_ms": self.min_segment_ms
            },
            "live_preview": self.live_preview,
            "preview_interval_s": self.preview_interval_s,
            "output": {
                "method": self.output_method,
                "restore_clipboard": self.restore_clipboard,
                "press_enter": self.press_enter
            },
            "privacy": { "log_text": self.log_text },
            "overlay": ov,
            "memory": { "idle_unload_minutes": self.idle_unload_minutes },
            "input_device": dev
        })
    }
}

pub fn load() -> Config {
    let path = common::config_path();
    if path.exists() {
        match fs::read_to_string(&path) {
            Ok(text) => match serde_json::from_str::<Value>(&text) {
                Ok(user) => {
                    let mut base = default_value();
                    merge(&mut base, &user);
                    return Config::from_value(&base);
                }
                Err(e) => {
                    common::log(format!("config load failed, use defaults: {}", e));
                }
            },
            Err(e) => {
                common::log(format!("config load failed, use defaults: {}", e));
            }
        }
        Config::default()
    } else {
        let cfg = Config::default();
        save(&cfg);
        cfg
    }
}

pub fn save(cfg: &Config) {
    let path = common::config_path();
    match serde_json::to_string_pretty(&cfg.to_value()) {
        Ok(text) => {
            if let Err(e) = fs::write(&path, text) {
                common::log(format!("config save failed: {}", e));
            }
        }
        Err(e) => common::log(format!("config save failed: {}", e)),
    }
}

/// 备份路径：exe 同目录的「扶摇语音备份.json」（含配置 + 热词/纠错规则）
pub fn export_backup() -> Result<std::path::PathBuf, String> {
    let cfg_val = {
        let p = common::config_path();
        if p.exists() {
            let text = fs::read_to_string(&p).map_err(|e| format!("读取 config.json 失败：{}", e))?;
            serde_json::from_str::<Value>(&text).map_err(|e| format!("config.json 格式错误：{}", e))?
        } else {
            Config::default().to_value()
        }
    };
    let dict_val = crate::dict::raw_value()?;
    let bundle = json!({
        "app": "扶摇语音",
        "version": common::APP_VERSION,
        "config": cfg_val,
        "dict": dict_val
    });
    let path = common::backup_path();
    let mut text = serde_json::to_string_pretty(&bundle).map_err(|e| e.to_string())?;
    text.push('\n');
    fs::write(&path, text).map_err(|e| format!("写入备份失败：{}", e))?;
    common::log(format!("[backup] exported: {}", path.display()));
    Ok(path)
}

/// 从备份文件恢复配置 + 规则；返回恢复后的配置（词典已立即写入）
pub fn import_backup() -> Result<Config, String> {
    let path = common::backup_path();
    let text = fs::read_to_string(&path).map_err(|e| format!("未找到备份文件或无法读取（{}）：{}", path.display(), e))?;
    let bundle: Value = serde_json::from_str(&text).map_err(|e| format!("备份文件格式错误：{}", e))?;
    let cfg_v = bundle.get("config").cloned().unwrap_or(Value::Null);
    let dict_v = bundle.get("dict").cloned().unwrap_or(Value::Null);
    if !cfg_v.is_object() {
        return Err("备份文件缺少 config 配置对象".into());
    }
    if !dict_v.is_object() {
        return Err("备份文件缺少 dict 规则对象".into());
    }
    let mut base = default_value();
    merge(&mut base, &cfg_v);
    let cfg = Config::from_value(&base);
    crate::dict::import_raw_value(&dict_v)?;
    save(&cfg);
    common::log("[backup] imported config and dict");
    Ok(cfg)
}

pub fn _unused(_: &win::GUID) {}