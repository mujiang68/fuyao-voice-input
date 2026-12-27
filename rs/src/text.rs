//! SenseVoice 输出清理：去掉 <|zh|> 之类标签、清理中文字符间多余空格

fn is_cjk(c: char) -> bool {
    matches!(c, '\u{3400}'..='\u{9fff}' | '\u{3000}'..='\u{303f}' | '\u{ff00}'..='\u{ffef}')
}

fn strip_tags(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let n = chars.len();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < n {
        if chars[i] == '<' && i + 1 < n && chars[i + 1] == '|' {
            // 找第一个 '|' ，后面紧跟 '>' 才算一个标签
            let mut j = i + 2;
            let mut matched = false;
            while j < n {
                if chars[j] == '|' {
                    if j + 1 < n && chars[j + 1] == '>' {
                        matched = true;
                        i = j + 2;
                    }
                    break;
                }
                j += 1;
            }
            if matched {
                continue;
            }
            out.push(chars[i]);
            i += 1;
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    out
}

pub fn clean_text(text: &str) -> String {
    if text.is_empty() {
        return String::new();
    }
    let t = strip_tags(text).replace('\u{3000}', " ");
    let chars: Vec<char> = t.chars().collect();
    let n = chars.len();
    // 去掉 CJK 字符之间的空白
    let mut step1 = String::with_capacity(t.len());
    let mut i = 0;
    while i < n {
        let c = chars[i];
        if c.is_whitespace() {
            let mut j = i;
            while j < n && chars[j].is_whitespace() {
                j += 1;
            }
            let prev = if i > 0 { Some(chars[i - 1]) } else { None };
            let next = if j < n { Some(chars[j]) } else { None };
            if !(matches!(prev, Some(p) if is_cjk(p)) && matches!(next, Some(x) if is_cjk(x))) {
                for ch in &chars[i..j] {
                    step1.push(*ch);
                }
            }
            i = j;
        } else {
            step1.push(c);
            i += 1;
        }
    }
    // 折叠 [ \t]+ 为单个空格
    let s2: Vec<char> = step1.chars().collect();
    let mut step2 = String::with_capacity(step1.len());
    let mut k = 0;
    let m = s2.len();
    while k < m {
        let c = s2[k];
        if c == ' ' || c == '\t' {
            step2.push(' ');
            while k < m && (s2[k] == ' ' || s2[k] == '\t') {
                k += 1;
            }
        } else {
            step2.push(c);
            k += 1;
        }
    }
    step2.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tags_and_spaces() {
        assert_eq!(clean_text("<|zh|><|NEUTRAL|>今天 天气 不错， 我们 去 打 篮球。"), "今天天气不错，我们去打篮球。");
        assert_eq!(clean_text("  hello   world  "), "hello world");
        assert_eq!(clean_text("下午 3 点 见"), "下午 3 点见");
        assert_eq!(clean_text("I like it"), "I like it");
    }
}