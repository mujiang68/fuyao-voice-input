//! 本地纠错词典 / 热词表（dict.json）
//!
//! 格式（UTF-8 JSON）：
//! {
//!   "replace": [["识别错的词", "正确写法"], ["from", "to"]],
//!   "hotwords": ["扶摇语音", "木匠的世界"]
//! }
//! - replace：精确替换，按从上到下的顺序执行（也兼容 {"from":"..","to":".."} 对象写法）。
//! - hotwords：热词表。3 个汉字及以上的纯中文热词，若识别结果里出现“只差 1 个字”的等长片段，
//!   或整个片段与热词“无声调拼音完全相同”（同音/近音错字，差几个字都能纠正），会自动纠正。
//! - 含英文字母的热词（如 ESP32、KiCad、GitHub）以及内置常用技术术语，会按正确大小写自动纠正
//!   （只在词边界匹配，不会改到更长的英文单词内部）。
//! - disabled_replace / disabled_hotwords：规则管理器里“停用”的条目，保留但不生效。
//! 文件修改后下一次出结果时自动重新加载，无需重启。
use serde_json::{json, Value};
use std::fs;
use std::path::PathBuf;
use std::time::SystemTime;

use crate::common;
use crate::pinyin_data::pinyin_id;

const TEMPLATE: &str = r#"{
  "replace": [
    ["扶摇雨音", "扶摇语音"]
  ],
  "hotwords": [
    "扶摇语音",
    "木匠的世界"
  ]
}
"#;

/// 常见英文技术术语的标准大小写：用户不用手动添加也会纠正
const BUILTIN_EN_TERMS: &[&str] = &[
    "GitHub",
    "GitLab",
    "KiCad",
    "Gerber",
    "ESP32",
    "ESP32-S3",
    "ESP32-C3",
    "ESP-IDF",
    "Minecraft",
    "OpenAI",
    "DeepSeek",
    "ChatGPT",
    "ONNX",
    "SQLite",
    "JavaScript",
    "TypeScript",
    "PowerShell",
];

fn is_cjk(c: char) -> bool {
    matches!(c, '\u{3400}'..='\u{9fff}')
}

#[derive(Clone, Debug)]
pub struct Dict {
    path: PathBuf,
    mtime: Option<SystemTime>,
    len: u64,
    rules: Vec<(String, String)>,
    hotwords: Vec<String>,
    last_error: Option<String>,
}

impl Dict {
    pub fn load() -> Dict {
        let path = common::dict_path();
        ensure_template_at(&path);
        Dict::from_path(path)
    }

    fn from_path(path: PathBuf) -> Dict {
        let mut d = Dict { path, mtime: None, len: 0, rules: Vec::new(), hotwords: Vec::new(), last_error: None };
        d.read_into();
        d
    }

    fn read_into(&mut self) {
        let meta = fs::metadata(&self.path).ok();
        self.mtime = meta.as_ref().and_then(|m| m.modified().ok());
        self.len = meta.as_ref().map(|m| m.len()).unwrap_or(0);
        match fs::read_to_string(&self.path) {
            Ok(text) => match parse_dict(&text) {
                Ok((rules, hotwords)) => {
                    // 长度优先的替换规则更符合直觉（先匹配长词，避免短词抢先拆开长词）
                    let mut rules = rules;
                    rules.sort_by(|a, b| b.0.chars().count().cmp(&a.0.chars().count()));
                    let mut hotwords: Vec<String> = hotwords
                        .into_iter()
                        .map(|h| h.trim().to_string())
                        .filter(|h| h.chars().count() >= 2)
                        .collect();
                    hotwords.sort_by(|a, b| b.chars().count().cmp(&a.chars().count()));
                    hotwords.dedup();
                    self.rules = rules;
                    self.hotwords = hotwords;
                    self.last_error = None;
                }
                Err(e) => {
                    if self.last_error.as_deref() != Some(e.as_str()) {
                        common::log(format!("[dict] parse failed, keep previous rules: {}", e));
                        self.last_error = Some(e);
                    }
                }
            },
            Err(e) => {
                let msg = e.to_string();
                if self.last_error.as_deref() != Some(msg.as_str()) {
                    common::log(format!("[dict] read failed: {}", msg));
                    self.last_error = Some(msg);
                }
            }
        }
    }

    pub fn reload_if_changed(&mut self) {
        let meta = fs::metadata(&self.path).ok();
        let mtime = meta.as_ref().and_then(|m| m.modified().ok());
        let len = meta.as_ref().map(|m| m.len()).unwrap_or(0);
        if mtime != self.mtime || len != self.len {
            self.read_into();
        }
    }

    pub fn apply(&mut self, text: &str) -> String {
        self.reload_if_changed();
        apply_rules(text, &self.rules, &self.hotwords)
    }

    pub fn reload_now(&mut self) {
        self.read_into();
    }
}

pub fn ensure_template() {
    ensure_template_at(&common::dict_path());
}

fn read_value_for_edit() -> Result<(PathBuf, Value), String> {
    ensure_template();
    let path = common::dict_path();
    let text = fs::read_to_string(&path).map_err(|e| format!("读取 dict.json 失败：{}", e))?;
    let v: Value = serde_json::from_str(&text).map_err(|e| format!("dict.json 格式错误：{}", e))?;
    if !v.is_object() {
        return Err("dict.json 顶层必须是 JSON 对象".into());
    }
    Ok((path, v))
}

fn write_dict_value(path: &PathBuf, v: &Value) -> Result<(), String> {
    let mut text = serde_json::to_string_pretty(v).map_err(|e| e.to_string())?;
    text.push('\n');
    // 先写临时文件再替换，避免写一半断电/崩溃导致原词典损坏
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, &text).map_err(|e| format!("写入 dict.json 失败：{}", e))?;
    fs::rename(&tmp, path).or_else(|_| {
        let _ = fs::remove_file(&tmp);
        fs::write(path, &text).map_err(|e| format!("写入 dict.json 失败：{}", e))
    })
}

fn sanitize_word(s: &str, what: &str) -> Result<String, String> {
    let t = s.trim();
    if t.is_empty() {
        return Err(format!("{}不能为空", what));
    }
    if t.chars().count() > 64 {
        return Err(format!("{}太长（最多 64 个字符）", what));
    }
    if t.chars().any(|c| c == '\n' || c == '\r' || c == '\t') {
        return Err(format!("{}不能包含换行或制表符", what));
    }
    Ok(t.to_string())
}

fn ensure_hotword_in(v: &mut Value, word: &str) -> Result<(), String> {
    let obj = v.as_object_mut().ok_or_else(|| "dict.json 顶层必须是 JSON 对象".to_string())?;
    while !word.is_empty() {
        // 重新添加已停用的热词 = 启用
        if let Some(disabled) = obj.get_mut("disabled_hotwords").and_then(|x| x.as_array_mut()) {
            let before = disabled.len();
            disabled.retain(|x| x.as_str() != Some(word));
            if disabled.len() != before {
                continue;
            }
        }
        break;
    }
    let hw = obj.entry("hotwords".to_string()).or_insert_with(|| Value::Array(Vec::new()));
    let arr = hw.as_array_mut().ok_or_else(|| "hotwords 字段必须是数组".to_string())?;
    if !arr.iter().any(|x| x.as_str() == Some(word)) {
        arr.push(Value::String(word.to_string()));
    }
    Ok(())
}

/// 从 dict.json 解析出来的完整条目（含停用项），供规则管理界面使用
#[derive(Clone, Debug, Default)]
pub struct DictEntries {
    pub rules: Vec<(String, String)>,
    pub disabled_rules: Vec<(String, String)>,
    pub hotwords: Vec<String>,
    pub disabled_hotwords: Vec<String>,
}

fn parse_rules_field(v: &Value, key: &str) -> Vec<(String, String)> {
    let mut rules: Vec<(String, String)> = Vec::new();
    if let Some(arr) = v.get(key).and_then(|x| x.as_array()) {
        for item in arr {
            let pair = match item {
                Value::Array(p) if p.len() >= 2 => Some((p[0].as_str(), p[1].as_str())),
                Value::Object(o) => Some((
                    o.get("from").and_then(|x| x.as_str()),
                    o.get("to").and_then(|x| x.as_str()),
                )),
                _ => None,
            };
            if let Some((Some(from), Some(to))) = pair {
                let from = from.trim();
                let to = to.trim();
                if !from.is_empty() && !to.is_empty() && from != to {
                    rules.push((from.to_string(), to.to_string()));
                }
            }
        }
    }
    rules
}

fn parse_hotwords_field(v: &Value, key: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    if let Some(arr) = v.get(key).and_then(|x| x.as_array()) {
        for item in arr {
            if let Some(s) = item.as_str() {
                let t = s.trim();
                if t.chars().count() >= 2 && !out.iter().any(|x| x == t) {
                    out.push(t.to_string());
                }
            }
        }
    }
    out
}

fn rules_json(rules: &[(String, String)]) -> Value {
    Value::Array(rules.iter().map(|(a, b)| json!([a, b])).collect())
}

fn hotwords_json(hotwords: &[String]) -> Value {
    Value::Array(hotwords.iter().map(|s| Value::String(s.clone())).collect())
}

pub fn read_entries() -> Result<DictEntries, String> {
    let (_, v) = read_value_for_edit()?;
    Ok(DictEntries {
        rules: parse_rules_field(&v, "replace"),
        disabled_rules: parse_rules_field(&v, "disabled_replace"),
        hotwords: parse_hotwords_field(&v, "hotwords"),
        disabled_hotwords: parse_hotwords_field(&v, "disabled_hotwords"),
    })
}

pub fn save_entries(e: &DictEntries) -> Result<(), String> {
    let (path, mut v) = read_value_for_edit()?;
    {
        let obj = v.as_object_mut().ok_or_else(|| "dict.json 顶层必须是 JSON 对象".to_string())?;
        obj.insert("replace".into(), rules_json(&e.rules));
        if e.disabled_rules.is_empty() {
            obj.remove("disabled_replace");
        } else {
            obj.insert("disabled_replace".into(), rules_json(&e.disabled_rules));
        }
        obj.insert("hotwords".into(), hotwords_json(&e.hotwords));
        if e.disabled_hotwords.is_empty() {
            obj.remove("disabled_hotwords");
        } else {
            obj.insert("disabled_hotwords".into(), hotwords_json(&e.disabled_hotwords));
        }
    }
    write_dict_value(&path, &v)?;
    if common::log_text_enabled() {
        common::log(format!(
            "[dict] entries saved: rules={} disabled_rules={} hotwords={} disabled_hotwords={}",
            e.rules.len(),
            e.disabled_rules.len(),
            e.hotwords.len(),
            e.disabled_hotwords.len()
        ));
    } else {
        common::log(format!(
            "[dict] entries saved (text hidden): rules={} disabled_rules={} hotwords={} disabled_hotwords={}",
            e.rules.len(),
            e.disabled_rules.len(),
            e.hotwords.len(),
            e.disabled_hotwords.len()
        ));
    }
    Ok(())
}

/// 备份用：读取 dict.json 原始 JSON（不存在时先建模板）
pub fn raw_value() -> Result<Value, String> {
    let (_, v) = read_value_for_edit()?;
    Ok(v)
}

/// 备份导入：校验并覆盖 dict.json
pub fn import_raw_value(v: &Value) -> Result<(), String> {
    if !v.is_object() {
        return Err("备份里的词典不是 JSON 对象".into());
    }
    // 先按正常解析流程检查一遍，确认没问题再覆盖 dict.json
    let text = serde_json::to_string_pretty(v).map_err(|e| e.to_string())?;
    parse_dict(&text)?;
    let path = common::dict_path();
    let mut text = text;
    text.push('\n');
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, &text).map_err(|e| format!("写入 dict.json 失败：{}", e))?;
    fs::rename(&tmp, &path).or_else(|_| {
        let _ = fs::remove_file(&tmp);
        fs::write(&path, &text).map_err(|e| format!("写入 dict.json 失败：{}", e))
    })
}

/// 添加精确纠错规则 `from → to`；also_hotword=true 时同时把 `to` 加入热词表。
pub fn add_replace(from: &str, to: &str, also_hotword: bool) -> Result<(), String> {
    let from = sanitize_word(from, "识别错的词")?;
    let to = sanitize_word(to, "正确写法")?;
    if from == to {
        return Err("识别错的词和正确写法相同，不需要纠错".into());
    }
    let (path, mut v) = read_value_for_edit()?;
    {
        let obj = v.as_object_mut().ok_or_else(|| "dict.json 顶层必须是 JSON 对象".to_string())?;
        let rv = obj.entry("replace".to_string()).or_insert_with(|| Value::Array(Vec::new()));
        let arr = rv.as_array_mut().ok_or_else(|| "replace 字段必须是数组".to_string())?;
        let mut found = false;
        for item in arr.iter_mut() {
            let same = match item {
                Value::Array(p) if p.len() >= 2 => p[0].as_str() == Some(from.as_str()),
                Value::Object(o) => o.get("from").and_then(|x| x.as_str()) == Some(from.as_str()),
                _ => false,
            };
            if same {
                *item = serde_json::json!([from, to]);
                found = true;
                break;
            }
        }
        if !found {
            arr.push(serde_json::json!([from, to]));
        }
        // 重新添加已停用的规则 = 启用
        if let Some(disabled) = obj.get_mut("disabled_replace").and_then(|x| x.as_array_mut()) {
            disabled.retain(|item| match item {
                Value::Array(p) if p.len() >= 2 => p[0].as_str() != Some(from.as_str()),
                Value::Object(o) => o.get("from").and_then(|x| x.as_str()) != Some(from.as_str()),
                _ => true,
            });
        }
    }
    if also_hotword {
        ensure_hotword_in(&mut v, &to)?;
    }
    write_dict_value(&path, &v)?;
    if common::log_text_enabled() {
        common::log(format!("[dict] add replace: {:?} -> {:?}", from, to));
    } else {
        common::log("[dict] add replace (text hidden)");
    }
    Ok(())
}

/// 添加热词（2 个字符以上；3 个汉字及以上支持差 1 字/同音纠错）
pub fn add_hotword(word: &str) -> Result<(), String> {
    let word = sanitize_word(word, "热词")?;
    if word.chars().count() < 2 {
        return Err("热词至少需要 2 个字符".into());
    }
    let (path, mut v) = read_value_for_edit()?;
    ensure_hotword_in(&mut v, &word)?;
    write_dict_value(&path, &v)?;
    if common::log_text_enabled() {
        common::log(format!("[dict] add hotword: {:?}", word));
    } else {
        common::log("[dict] add hotword (text hidden)");
    }
    Ok(())
}

fn ensure_template_at(path: &PathBuf) {
    if !path.exists() {
        if let Err(e) = fs::write(path, TEMPLATE) {
            common::log(format!("[dict] create template failed: {}", e));
        }
    }
}

fn parse_dict(text: &str) -> Result<(Vec<(String, String)>, Vec<String>), String> {
    let v: Value = serde_json::from_str(text).map_err(|e| format!("JSON 格式错误: {}", e))?;
    if !v.is_object() {
        return Err("顶层必须是 JSON 对象".into());
    }
    Ok((parse_rules_field(&v, "replace"), parse_hotwords_field(&v, "hotwords")))
}

fn has_ascii_alpha(s: &str) -> bool {
    s.chars().any(|c| c.is_ascii_alphabetic())
}

/// 只把“大小写不一致、但字母完全相同”的词改成标准写法；不做拼写替换，避免误改普通英文。
fn apply_case_term(out: &str, term: &str) -> String {
    let tc: Vec<char> = term.chars().collect();
    if tc.len() < 2 || !has_ascii_alpha(term) {
        return out.to_string();
    }
    let first_alnum = tc[0].is_ascii_alphanumeric();
    let last_alnum = tc[tc.len() - 1].is_ascii_alphanumeric();
    let chars: Vec<char> = out.chars().collect();
    let mut res = String::with_capacity(out.len());
    let mut i = 0usize;
    let mut changed = false;
    while i < chars.len() {
        if i + tc.len() <= chars.len()
            && chars[i..i + tc.len()].iter().zip(tc.iter()).all(|(a, b)| a.eq_ignore_ascii_case(b))
        {
            let left_ok = !first_alnum
                || i == 0
                || !(chars[i - 1].is_ascii_alphanumeric() || chars[i - 1] == '_');
            let j = i + tc.len();
            let right_ok = !last_alnum
                || j == chars.len()
                || !(chars[j].is_ascii_alphanumeric() || chars[j] == '_');
            if left_ok && right_ok {
                res.extend(tc.iter());
                i = j;
                changed = true;
                continue;
            }
        }
        res.push(chars[i]);
        i += 1;
    }
    if changed { res } else { out.to_string() }
}

fn apply_case_terms(out: &str, hotwords: &[String]) -> String {
    let mut terms: Vec<String> = Vec::new();
    for t in BUILTIN_EN_TERMS.iter().map(|s| s.to_string()).chain(hotwords.iter().cloned()) {
        if has_ascii_alpha(&t) && t.chars().count() >= 2 && !terms.iter().any(|x| x == &t) {
            terms.push(t);
        }
    }
    terms.sort_by(|a, b| b.chars().count().cmp(&a.chars().count()));
    let mut cur = out.to_string();
    for term in &terms {
        cur = apply_case_term(&cur, term);
    }
    cur
}

fn apply_rules(text: &str, rules: &[(String, String)], hotwords: &[String]) -> String {
    let mut out = text.to_string();
    // 1) 精确替换（rules 已按 from 长度降序）
    for (from, to) in rules {
        if !from.is_empty() && out.contains(from.as_str()) {
            out = out.replace(from.as_str(), to.as_str());
        }
    }
    // 1b) 英文术语 / 热词的大小写纠正（GitHub、KiCad、ESP32…）
    out = apply_case_terms(&out, hotwords);
    // 2) 热词纠错：只对 3 个汉字及以上的纯中文热词：
    //    a. 窗口与热词只差 1 个字；
    //    b. 窗口与热词的无声调拼音完全相同（如“福瑶雨音”→“扶摇语音”），差 2 个字以上也能纠正。
    for hw in hotwords {
        let hwc: Vec<char> = hw.chars().collect();
        let n = hwc.len();
        if n < 3 || !hwc.iter().all(|&c| is_cjk(c)) {
            continue;
        }
        let hp: Vec<u16> = hwc.iter().map(|&c| pinyin_id(c)).collect();
        let use_py = hp.iter().all(|&p| p != 0);
        let chars: Vec<char> = out.chars().collect();
        if chars.len() < n {
            continue;
        }
        let mut replaced = false;
        let mut res: Vec<char> = Vec::with_capacity(chars.len());
        let mut i = 0usize;
        while i < chars.len() {
            if i + n <= chars.len() {
                let win = &chars[i..i + n];
                if win != hwc.as_slice() && win.iter().all(|&c| is_cjk(c)) {
                    let mut diff = 0usize;
                    for k in 0..n {
                        if win[k] != hwc[k] {
                            diff += 1;
                            if diff > 1 {
                                break;
                            }
                        }
                    }
                    let mut ok = diff == 1;
                    if !ok && use_py {
                        ok = win.iter().enumerate().all(|(k, &c)| pinyin_id(c) == hp[k]);
                    }
                    if ok {
                        res.extend_from_slice(&hwc);
                        i += n;
                        replaced = true;
                        continue;
                    }
                }
            }
            res.push(chars[i]);
            i += 1;
        }
        if replaced {
            out = res.into_iter().collect();
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_both_rule_forms() {
        let txt = r#"{"replace":[["甲","乙"],{"from":"丙","to":"丁"}],"hotwords":["扶摇语音","ab"]}"#;
        let (r, h) = parse_dict(txt).unwrap();
        assert_eq!(r, vec![("甲".to_string(), "乙".to_string()), ("丙".to_string(), "丁".to_string())]);
        assert_eq!(h, vec!["扶摇语音".to_string(), "ab".to_string()]);
    }

    #[test]
    fn exact_replace_and_fuzzy_hotword() {
        let rules = vec![("扶摇雨音".to_string(), "扶摇语音".to_string())];
        let hot = vec!["木匠的世界".to_string(), "扶摇语音".to_string()];
        assert_eq!(apply_rules("这是扶摇雨音", &rules, &hot), "这是扶摇语音");
        assert_eq!(apply_rules("制作人木匠的世介", &rules, &hot), "制作人木匠的世界");
        // 差 2 个字不纠错
        assert_eq!(apply_rules("木匠的世介x", &rules, &["木匠的世介".to_string()]), "木匠的世介x");
        // 2 字热词不做模糊纠错，避免误伤
        assert_eq!(apply_rules("我门走吧", &[], &["我们".to_string()]), "我门走吧");
        // 同音错字（差 2 个字以上，但拼音完全一致）也能纠正
        assert_eq!(apply_rules("这是福瑶雨音", &[], &["扶摇语音".to_string()]), "这是扶摇语音");
        assert_eq!(apply_rules("作者是木将的世戒", &[], &["木匠的世界".to_string()]), "作者是木匠的世界");
        // 拼音不同且不止差 1 个字时不乱改
        assert_eq!(apply_rules("这是福摇语言", &[], &["扶摇语音".to_string()]), "这是福摇语言");
        assert_eq!(apply_rules("今天天气不错", &[], &["扶摇语音".to_string()]), "今天天气不错");
    }

    #[test]
    fn english_term_case() {
        // 内置术语
        assert_eq!(apply_rules("我用 github 和 kicad 画板", &[], &[]), "我用 GitHub 和 KiCad 画板");
        // 自定义英文热词
        let hot = vec!["ESP32-S3".to_string(), "MyTool".to_string()];
        assert_eq!(apply_rules("esp32-s3 和 mytool", &[], &hot), "ESP32-S3 和 MyTool");
        // 词边界：更长的英文单词内部不能被改
        assert_eq!(apply_rules("mygithubclient", &[], &[]), "mygithubclient");
        assert_eq!(apply_rules("ESP32-S3X", &[], &hot), "ESP32-S3X");
        // 已正确的保持原样
        assert_eq!(apply_rules("GitHub 上开 issue", &[], &[]), "GitHub 上开 issue");
    }

    #[test]
    fn parse_disabled_fields() {
        let txt = r#"{"replace":[["甲","乙"]],"disabled_replace":[["丙","丁"]],"hotwords":["扶摇语音"],"disabled_hotwords":["旧词"]}"#;
        let v: Value = serde_json::from_str(txt).unwrap();
        let e = DictEntries {
            rules: parse_rules_field(&v, "replace"),
            disabled_rules: parse_rules_field(&v, "disabled_replace"),
            hotwords: parse_hotwords_field(&v, "hotwords"),
            disabled_hotwords: parse_hotwords_field(&v, "disabled_hotwords"),
        };
        assert_eq!(e.rules, vec![("甲".to_string(), "乙".to_string())]);
        assert_eq!(e.disabled_rules, vec![("丙".to_string(), "丁".to_string())]);
        assert_eq!(e.hotwords, vec!["扶摇语音".to_string()]);
        assert_eq!(e.disabled_hotwords, vec!["旧词".to_string()]);
        let (r, h) = parse_dict(txt).unwrap();
        assert_eq!(r, vec![("甲".to_string(), "乙".to_string())]);
        assert_eq!(h, vec!["扶摇语音".to_string()]);
    }
}