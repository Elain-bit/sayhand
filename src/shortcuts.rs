//! Zero-ms local shortcut launcher and multi-step scene macros (`shortcuts.toml`).
//! Opens apps/URLs, focuses windows, runs fast system commands, or executes multi-step routines
//! locally with 0 DeepSeek API calls. Hot-reloads automatically whenever `shortcuts.toml` is saved.
use crate::fast_cmd::{self, FastCmd};
use serde::Deserialize;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{PCWSTR, w};

#[derive(Clone, Debug, Deserialize)]
struct FileSpec {
    #[serde(default)]
    entry: Vec<Entry>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
pub struct MacroStep {
    #[serde(default)]
    pub open: String,
    #[serde(default)]
    pub fallback: String,
    #[serde(default)]
    pub focus: String,
    #[serde(default)]
    pub cmd: String,
    #[serde(default)]
    pub mute: Option<bool>,
    #[serde(default)]
    pub pause_ms: u64,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Entry {
    pub names: Vec<String>,
    #[serde(default)]
    pub focus: String,
    #[serde(default)]
    pub target: String,
    #[serde(default)]
    pub fallback: String,
    #[serde(default)]
    pub steps: Vec<MacroStep>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hit {
    pub display_name: String,
    pub steps: Vec<MacroStep>,
}

impl Hit {
    pub fn summary(&self) -> String {
        if self.steps.len() > 1 {
            format!("{} ({} 步)", self.display_name, self.steps.len())
        } else if self.steps.first().is_some_and(|s| !s.open.is_empty()) {
            format!("打开 {}", self.display_name)
        } else {
            self.display_name.clone()
        }
    }

    pub fn mute_change(&self) -> Option<bool> {
        self.steps.iter().rev().find_map(|s| s.mute)
    }
}

pub struct Shortcuts {
    path: Option<PathBuf>,
    mtime: Option<SystemTime>,
    entries: Vec<(Vec<String>, bool, Entry)>,
}

impl Default for Shortcuts {
    fn default() -> Self {
        Self { path: None, mtime: None, entries: vec![] }
    }
}

fn norm(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(|c| c.to_lowercase())
        .collect()
}

fn strip_wrappers(raw: &str) -> String {
    let mut s = norm(raw);
    for prefix in ["麻烦你", "麻烦", "请你", "请", "帮我", "给我", "替我", "现在", "直接"] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest.to_string();
        }
    }
    for suffix in ["一下吧", "一下啊", "一下", "吧", "啊", "呀", "呗", "好吗"] {
        if let Some(rest) = s.strip_suffix(suffix) {
            if !rest.is_empty() {
                s = rest.to_string();
            }
        }
    }
    s
}

/// Extract the standalone launch target alias when `raw` starts with a launch verb.
fn extract_open_alias(cleaned: &str) -> Option<&str> {
    let verbs = ["打开", "启动", "运行", "开一下", "开个", "进入", "切换到", "开启", "open", "launch", "start"];
    for verb in verbs {
        if let Some(rest) = cleaned.strip_prefix(verb) {
            if !rest.is_empty() {
                return Some(rest);
            }
        }
    }
    None
}

impl Shortcuts {
    pub fn load(path: &str) -> Self {
        let trimmed = path.trim();
        if trimmed.is_empty() {
            return Self::default();
        }
        let mut s = Self { path: Some(PathBuf::from(trimmed)), mtime: None, entries: vec![] };
        s.reload_if_changed();
        s
    }

    #[cfg(test)]
    pub fn from_toml(text: &str) -> Self {
        let mut s = Self::default();
        s.parse(text);
        s
    }

    fn parse(&mut self, text: &str) {
        self.entries.clear();
        let Ok(spec) = toml::from_str::<FileSpec>(text.trim_start_matches('\u{feff}')) else {
            return;
        };
        for e in spec.entry {
            let is_macro = !e.steps.is_empty();
            if !is_macro && e.target.trim().is_empty() {
                continue;
            }
            let keys: Vec<String> = e.names.iter().map(|n| norm(n)).filter(|k| !k.is_empty()).collect();
            if !keys.is_empty() {
                self.entries.push((keys, is_macro, e));
            }
        }
    }

    fn reload_if_changed(&mut self) {
        let Some(path) = self.path.clone() else { return };
        let Ok(meta) = std::fs::metadata(&path) else {
            if self.mtime.is_some() {
                self.mtime = None;
                self.entries.clear();
            }
            return;
        };
        let mtime = meta.modified().ok();
        if mtime.is_some() && mtime == self.mtime {
            return;
        }
        if let Ok(text) = std::fs::read_to_string(&path) {
            self.parse(&text);
            self.mtime = mtime;
        }
    }

    pub fn count(&self) -> usize {
        self.entries.len()
    }

    /// Match a standalone utterance against loaded shortcuts and multi-step scene macros.
    pub fn match_utterance(&mut self, raw: &str) -> Option<Hit> {
        self.reload_if_changed();
        if self.entries.is_empty() {
            return None;
        }
        let cleaned = strip_wrappers(raw);
        if cleaned.is_empty() || cleaned.chars().count() > 24 {
            return None;
        }
        let opened = extract_open_alias(&cleaned);

        for (keys, is_macro, entry) in &self.entries {
            let matched = if *is_macro {
                keys.iter().any(|k| k == &cleaned || opened.is_some_and(|a| k == a))
            } else {
                opened.is_some_and(|a| keys.iter().any(|k| k == a))
            };
            if matched {
                let display_name = entry.names.first().cloned().unwrap_or_else(|| cleaned.clone());
                let steps = if *is_macro {
                    entry.steps.clone()
                } else {
                    vec![MacroStep {
                        open: entry.target.trim().to_string(),
                        fallback: entry.fallback.trim().to_string(),
                        focus: entry.focus.trim().to_string(),
                        ..Default::default()
                    }]
                };
                return Some(Hit { display_name, steps });
            }
        }
        None
    }
}

fn wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

fn shell_open(target: &str) -> bool {
    let w = wide(target);
    let res = unsafe { ShellExecuteW(None, w!("open"), PCWSTR(w.as_ptr()), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL) };
    (res.0 as isize) > 32
}

fn parse_cmd(name: &str) -> Option<FastCmd> {
    match name.trim().to_lowercase().as_str() {
        "volume_up" => Some(FastCmd::VolumeUp),
        "volume_down" => Some(FastCmd::VolumeDown),
        "volume_mute" => Some(FastCmd::VolumeMute),
        "media_next" => Some(FastCmd::MediaNext),
        "media_prev" => Some(FastCmd::MediaPrev),
        "media_play_pause" => Some(FastCmd::MediaPlayPause),
        "show_desktop" => Some(FastCmd::ShowDesktop),
        "switch_window" => Some(FastCmd::SwitchWindow),
        "screenshot" => Some(FastCmd::Screenshot),
        "lock_screen" => Some(FastCmd::LockScreen),
        other => fast_cmd::match_command(other),
    }
}

fn run_step(step: &MacroStep) -> bool {
    let mut any = false;
    let mut ok = true;
    let has_focus = !step.focus.trim().is_empty();
    let has_open = !step.open.trim().is_empty();
    if has_focus && has_open {
        // Focus/restore an already-running instance first (e.g. logged-in WeChat) before launching a new process.
        any = true;
        if !crate::direct_tools::focus_or_restore_app(&step.focus) {
            let t = step.open.trim();
            let looks_like_path = t.contains(['\\', '/']) && !t.contains("://");
            let primary = (!looks_like_path || Path::new(t).exists()) && shell_open(t);
            if !primary {
                let fb = step.fallback.trim();
                ok &= !fb.is_empty() && shell_open(fb);
            }
        }
    } else {
        if has_open {
            any = true;
            let t = step.open.trim();
            let looks_like_path = t.contains(['\\', '/']) && !t.contains("://");
            let primary = (!looks_like_path || Path::new(t).exists()) && shell_open(t);
            if !primary {
                let fb = step.fallback.trim();
                ok &= !fb.is_empty() && shell_open(fb);
            }
        }
        if has_focus {
            any = true;
            ok &= crate::direct_tools::focus_window(&step.focus);
        }
    }
    if !step.cmd.trim().is_empty() {
        any = true;
        if let Some(c) = parse_cmd(&step.cmd) {
            ok &= fast_cmd::execute(c);
        } else {
            ok = false;
        }
    }
    if step.pause_ms > 0 {
        std::thread::sleep(Duration::from_millis(step.pause_ms.min(3000)));
    }
    if !any && step.mute.is_some() { true } else { ok }
}

/// Launch a matched shortcut or multi-step scene macro locally.
/// Multi-step macros run on a background worker thread so the HUD/agent loop stays instant.
pub fn execute(hit: &Hit) -> bool {
    if hit.steps.len() <= 1 {
        return hit.steps.first().is_none_or(run_step);
    }
    let steps = hit.steps.clone();
    std::thread::Builder::new()
        .name("sayhand-macro".into())
        .spawn(move || {
            for s in &steps {
                let _ = run_step(s);
            }
        })
        .is_ok()
}

/// Default template written when user opens `shortcuts.toml` from the tray and it doesn't exist yet.
pub const DEFAULT_TEMPLATE: &str = r#"# SayHand 本地快捷启动 & 一键场景宏（修改保存后立即生效，无需重启）
# 1) 单项启动：说“打开 <别名>”直接 0ms 本地拉起（不调用 DeepSeek API）
# 2) 多步场景宏：说触发词（如“进入工作模式”“准备打游戏”）一次执行多步组合动作
# steps 支持字段：open（网址/程序/文件夹）、fallback（备选）、focus（切到已开窗口）、
#                 cmd（volume_up/volume_down/volume_mute/show_desktop/lock_screen 等）、
#                 mute（true=自动闭麦 / false=恢复监听）、pause_ms（间隔毫秒）

[[entry]]
names = ["B站", "哔哩哔哩", "bilibili"]
target = "https://www.bilibili.com"

[[entry]]
names = ["抖音", "douyin"]
target = "https://www.douyin.com"

[[entry]]
names = ["知乎"]
target = "https://www.zhihu.com"

[[entry]]
names = ["GitHub", "github"]
target = "https://github.com"

[[entry]]
names = ["DeepSeek", "深度求索"]
target = "https://chat.deepseek.com"

[[entry]]
names = ["记事本", "notepad"]
target = "notepad.exe"

[[entry]]
names = ["计算器", "calculator"]
target = "calc.exe"

[[entry]]
names = ["画图", "mspaint"]
target = "mspaint.exe"

[[entry]]
names = ["资源管理器", "文件管理器", "我的电脑", "此电脑"]
target = "explorer.exe"

[[entry]]
names = ["系统设置", "设置"]
target = "ms-settings:"

[[entry]]
names = ["终端", "命令行", "PowerShell"]
target = "wt.exe"
fallback = "powershell.exe"

# ---- 一键多步场景宏 ----

[[entry]]
names = ["工作模式", "进入工作模式", "开始工作"]
steps = [
  { open = "https://chat.deepseek.com" },
  { pause_ms = 200 },
  { open = "wt.exe", fallback = "powershell.exe" },
]

[[entry]]
names = ["准备打游戏", "打游戏模式", "游戏模式"]
steps = [
  { mute = true },
  { cmd = "show_desktop" },
]

# 下面可按你电脑实际安装路径取消注释添加本机软件或剪辑场景宏：
# [[entry]]
# names = ["微信", "WeChat"]
# target = "C:\\Program Files\\Tencent\\WeChat\\WeChat.exe"
#
# [[entry]]
# names = ["剪映", "Jianying"]
# target = "C:\\Users\\你的用户名\\AppData\\Local\\JianyingPro\\Apps\\JianyingPro.exe"
#
# [[entry]]
# names = ["ComfyUI"]
# target = "http://127.0.0.1:8188"
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_standalone_open_utterances_and_scene_macros() {
        let mut s = Shortcuts::from_toml(DEFAULT_TEMPLATE);
        assert!(s.count() >= 12);
        let hit = s.match_utterance("帮我打开B站吧。").unwrap();
        assert_eq!(hit.steps[0].open, "https://www.bilibili.com");
        assert_eq!(s.match_utterance("请启动计算器").unwrap().steps[0].open, "calc.exe");
        assert_eq!(s.match_utterance("open github").unwrap().steps[0].open, "https://github.com");

        // Multi-step scene macro matches directly or with lead-in verbs.
        let work = s.match_utterance("帮我进入工作模式吧").unwrap();
        assert_eq!(work.steps.len(), 3);
        let game = s.match_utterance("准备打游戏").unwrap();
        assert_eq!(game.mute_change(), Some(true));

        // Compound tasks or unrelated phrases must NOT be intercepted.
        for other in [
            "帮我打开B站搜一下猫视频",
            "打开记事本写上你好",
            "B站",
            "关闭计算器",
            "音量调大",
            "",
        ] {
            assert_eq!(s.match_utterance(other), None, "must not intercept: {other}");
        }
    }

    #[test]
    fn hot_reloads_when_file_changes() {
        let path = std::env::temp_dir().join(format!("sayhand-shortcuts-{}.toml", std::process::id()));
        std::fs::write(&path, "[[entry]]\nnames = [\"测试应用\"]\ntarget = \"notepad.exe\"\n").unwrap();
        let mut s = Shortcuts::load(path.to_str().unwrap());
        assert_eq!(s.match_utterance("打开测试应用").unwrap().steps[0].open, "notepad.exe");
        assert!(s.match_utterance("打开新应用").is_none());
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(&path, "[[entry]]\nnames = [\"新应用\"]\ntarget = \"calc.exe\"\n").unwrap();
        s.mtime = None;
        assert_eq!(s.match_utterance("打开新应用").unwrap().steps[0].open, "calc.exe");
        let _ = std::fs::remove_file(&path);
    }
}
