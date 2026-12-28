//! Hot-reloaded personal long-term memory (`memory.md`) injected as concise user preferences
//! and desktop facts into fresh DeepSeek conversations.
use std::path::PathBuf;
use std::time::SystemTime;

const MAX_MEMORY_CHARS: usize = 1200;

pub const DEFAULT_TEMPLATE: &str = r#"// SayHand 个人长期记忆（修改保存后立即生效，无需重启）
// 以 // 开头的行不会发送给模型；请写简短、明确的个人偏好或常用信息（建议 20 行以内）。
// 例如：
// - 默认浏览器是 Edge，默认聊天软件是微信
// - 视频素材文件夹在 D:\素材
// - 提到“小王”时指微信里的“王小明”
// - 回复尽量简短口语化，不要解释多余步骤
"#;

#[derive(Default)]
pub struct Memory {
    path: Option<PathBuf>,
    mtime: Option<SystemTime>,
    cached: String,
}

impl Memory {
    pub fn load(path: &str) -> Self {
        let trimmed = path.trim();
        if trimmed.is_empty() {
            return Self::default();
        }
        let mut m = Self { path: Some(PathBuf::from(trimmed)), mtime: None, cached: String::new() };
        m.reload_if_changed();
        m
    }

    fn parse(raw: &str) -> String {
        let mut lines = vec![];
        for line in raw.trim_start_matches('\u{feff}').lines() {
            let t = line.trim();
            if t.is_empty() || t.starts_with("//") || t.starts_with("<!--") {
                continue;
            }
            lines.push(t);
        }
        let joined = lines.join("\n");
        match joined.char_indices().nth(MAX_MEMORY_CHARS) {
            Some((i, _)) => format!("{}…", joined[..i].trim_end()),
            None => joined,
        }
    }

    fn reload_if_changed(&mut self) {
        let Some(path) = self.path.clone() else { return };
        let Ok(meta) = std::fs::metadata(&path) else {
            if self.mtime.is_some() {
                self.mtime = None;
                self.cached.clear();
            }
            return;
        };
        let mtime = meta.modified().ok();
        if mtime.is_some() && mtime == self.mtime {
            return;
        }
        if let Ok(raw) = std::fs::read_to_string(&path) {
            self.cached = Self::parse(&raw);
            self.mtime = mtime;
        }
    }

    /// Return formatted prompt block (empty if memory file is missing or comment-only).
    pub fn prompt_block(&mut self) -> String {
        self.reload_if_changed();
        if self.cached.is_empty() {
            String::new()
        } else {
            format!("\nUser's personal preferences and desktop notes (from memory.md):\n{}", self.cached)
        }
    }

    pub fn active_lines(&mut self) -> usize {
        self.reload_if_changed();
        if self.cached.is_empty() { 0 } else { self.cached.lines().count() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_comments_and_truncates_cleanly() {
        assert_eq!(Memory::parse(DEFAULT_TEMPLATE), "");
        let sample = "// comment\n- 默认浏览器是 Edge\n\n<!-- hidden -->\n- 小王 = 王小明\n";
        assert_eq!(Memory::parse(sample), "- 默认浏览器是 Edge\n- 小王 = 王小明");
        let huge = "字".repeat(MAX_MEMORY_CHARS + 50);
        let cut = Memory::parse(&huge);
        assert!(cut.ends_with('…') && cut.chars().count() == MAX_MEMORY_CHARS + 1);
    }
}
