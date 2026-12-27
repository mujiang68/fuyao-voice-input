//! 听写历史（本地 history.json，最多保存最近 20 条，最新在前）
use std::fs;

use crate::common;

pub const MAX_ITEMS: usize = 20;

#[derive(Clone, Debug)]
pub struct History {
    items: Vec<String>,
}

impl History {
    pub fn load() -> History {
        let mut items: Vec<String> = Vec::new();
        if let Ok(text) = fs::read_to_string(common::history_path()) {
            if let Ok(v) = serde_json::from_str::<Vec<String>>(&text) {
                for s in v {
                    let t = s.trim().to_string();
                    if !t.is_empty() && !items.contains(&t) {
                        items.push(t);
                        if items.len() >= MAX_ITEMS {
                            break;
                        }
                    }
                }
            }
        }
        History { items }
    }

    pub fn save(&self) {
        match serde_json::to_string_pretty(&self.items) {
            Ok(text) => {
                if let Err(e) = fs::write(common::history_path(), text) {
                    common::log(format!("[history] save failed: {}", e));
                }
            }
            Err(e) => common::log(format!("[history] serialize failed: {}", e)),
        }
    }

    pub fn push(&mut self, text: &str) {
        let t = text.trim();
        if t.is_empty() {
            return;
        }
        // 重复的旧记录挪到最前，避免连续说同一句时占满列表
        self.items.retain(|x| x != t);
        self.items.insert(0, t.to_string());
        if self.items.len() > MAX_ITEMS {
            self.items.truncate(MAX_ITEMS);
        }
        self.save();
    }

    pub fn items(&self) -> &[String] {
        &self.items
    }

    pub fn get(&self, idx: usize) -> Option<&str> {
        self.items.get(idx).map(|s| s.as_str())
    }
}