//! Instant local system commands executed in <30 ms via Win32 without calling the cloud LLM.
//! Strictly matches standalone whole utterances so compound tasks (e.g. "打开B站然后把声音调大")
//! are never intercepted and still go to DeepSeek.
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::core::{PCSTR, w};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FastCmd {
    VolumeUp,
    VolumeDown,
    VolumeMute,
    MediaNext,
    MediaPrev,
    MediaPlayPause,
    ShowDesktop,
    SwitchWindow,
    Screenshot,
    LockScreen,
}

impl FastCmd {
    pub fn label(self) -> &'static str {
        match self {
            Self::VolumeUp => "音量调大",
            Self::VolumeDown => "音量调小",
            Self::VolumeMute => "静音切换",
            Self::MediaNext => "下一首",
            Self::MediaPrev => "上一首",
            Self::MediaPlayPause => "播放 / 暂停",
            Self::ShowDesktop => "回到桌面",
            Self::SwitchWindow => "切换窗口",
            Self::Screenshot => "区域截图",
            Self::LockScreen => "锁定屏幕",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::VolumeUp => "volume_up",
            Self::VolumeDown => "volume_down",
            Self::VolumeMute => "volume_mute",
            Self::MediaNext => "media_next",
            Self::MediaPrev => "media_prev",
            Self::MediaPlayPause => "media_play_pause",
            Self::ShowDesktop => "show_desktop",
            Self::SwitchWindow => "switch_window",
            Self::Screenshot => "screenshot",
            Self::LockScreen => "lock_screen",
        }
    }
}

/// Normalize a short utterance by stripping whitespace, punctuation, and optional polite wrappers.
fn clean_phrase(raw: &str) -> String {
    let mut s: String = raw
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(|c| c.to_lowercase())
        .collect();
    for prefix in ["麻烦你", "麻烦", "请你", "请", "帮我", "给我", "替我", "把", "将"] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest.to_string();
        }
    }
    for suffix in ["一下吧", "一下啊", "一下", "一点吧", "一点", "吧", "啊", "呀", "呗", "好吗"] {
        if let Some(rest) = s.strip_suffix(suffix) {
            if !rest.is_empty() {
                s = rest.to_string();
            }
        }
    }
    s
}

/// Match a standalone utterance against local zero-latency system commands.
/// Returns `None` for any compound or ambiguous sentence so it goes to the LLM normally.
pub fn match_command(raw: &str) -> Option<FastCmd> {
    let s = clean_phrase(raw);
    if s.is_empty() || s.chars().count() > 14 {
        return None;
    }
    match s.as_str() {
        "音量调大" | "调大音量" | "声音调大" | "调大声音" | "音量加大" | "加大音量" | "声音加大" | "大声" | "大声点"
        | "音量大" | "声音大" | "音量加" | "加音量" | "调高音量" | "音量调高" | "声音调高" | "volumeup" => {
            Some(FastCmd::VolumeUp)
        }
        "音量调小" | "调小音量" | "声音调小" | "调小声音" | "音量减小" | "减小音量" | "声音减小" | "小声" | "小声点"
        | "音量小" | "声音小" | "音量减" | "减音量" | "调低音量" | "音量调低" | "声音调低" | "volumedown" => {
            Some(FastCmd::VolumeDown)
        }
        "静音" | "系统静音" | "取消静音" | "关闭声音" | "打开声音" | "声音静音" | "电脑静音" | "mute" | "unmute" => {
            Some(FastCmd::VolumeMute)
        }
        "下一首" | "切歌" | "下一曲" | "换一首歌" | "换首歌" | "nextsong" | "nexttrack" => Some(FastCmd::MediaNext),
        "上一首" | "上一曲" | "前一首" | "prevsong" | "prevtrack" | "previoussong" => Some(FastCmd::MediaPrev),
        "暂停播放" | "继续播放" | "播放暂停" | "暂停音乐" | "播放音乐" | "playpause" => Some(FastCmd::MediaPlayPause),
        "回到桌面" | "返回桌面" | "显示桌面" | "最小化所有窗口" | "showdesktop" => Some(FastCmd::ShowDesktop),
        "切换窗口" | "换个窗口" | "切个窗口" | "切窗口" | "switchwindow" => Some(FastCmd::SwitchWindow),
        "截个图" | "截屏" | "区域截图" | "截图工具" | "开始截图" | "screenshot" => Some(FastCmd::Screenshot),
        "锁屏" | "锁定屏幕" | "锁定电脑" | "lockscreen" => Some(FastCmd::LockScreen),
        _ => None,
    }
}

fn key_input(vk: VIRTUAL_KEY, up: bool) -> INPUT {
    let mut flags = if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) };
    if matches!(
        vk,
        VK_LWIN | VK_RWIN | VK_VOLUME_UP | VK_VOLUME_DOWN | VK_VOLUME_MUTE | VK_MEDIA_NEXT_TRACK | VK_MEDIA_PREV_TRACK | VK_MEDIA_PLAY_PAUSE
    ) {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT { wVk: vk, wScan: 0, dwFlags: flags, time: 0, dwExtraInfo: 0 },
        },
    }
}

fn tap(vk: VIRTUAL_KEY) -> bool {
    let inputs = [key_input(vk, false), key_input(vk, true)];
    unsafe { SendInput(&inputs, size_of::<INPUT>() as i32) == inputs.len() as u32 }
}

fn chord(keys: &[VIRTUAL_KEY]) -> bool {
    let mut inputs = Vec::with_capacity(keys.len() * 2);
    for &k in keys {
        inputs.push(key_input(k, false));
    }
    for &k in keys.iter().rev() {
        inputs.push(key_input(k, true));
    }
    unsafe { SendInput(&inputs, size_of::<INPUT>() as i32) == inputs.len() as u32 }
}

fn lock_workstation() -> bool {
    unsafe {
        let Ok(h) = GetModuleHandleW(w!("user32.dll")) else { return false };
        let Some(p) = GetProcAddress(h, PCSTR(b"LockWorkStation\0".as_ptr())) else { return false };
        let func: unsafe extern "system" fn() -> i32 = std::mem::transmute(p);
        func() != 0
    }
}

/// Execute the matched command immediately on Windows.
pub fn execute(cmd: FastCmd) -> bool {
    match cmd {
        // Each VK_VOLUME_UP/DOWN step is 2% on Windows; 4 steps (~8%) feels responsive and clear.
        FastCmd::VolumeUp => (0..4).all(|_| tap(VK_VOLUME_UP)),
        FastCmd::VolumeDown => (0..4).all(|_| tap(VK_VOLUME_DOWN)),
        FastCmd::VolumeMute => tap(VK_VOLUME_MUTE),
        FastCmd::MediaNext => tap(VK_MEDIA_NEXT_TRACK),
        FastCmd::MediaPrev => tap(VK_MEDIA_PREV_TRACK),
        FastCmd::MediaPlayPause => tap(VK_MEDIA_PLAY_PAUSE),
        FastCmd::ShowDesktop => chord(&[VK_LWIN, VIRTUAL_KEY(b'D' as u16)]),
        FastCmd::SwitchWindow => chord(&[VK_MENU, VK_TAB]),
        FastCmd::Screenshot => chord(&[VK_LWIN, VK_SHIFT, VIRTUAL_KEY(b'S' as u16)]),
        FastCmd::LockScreen => lock_workstation(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_standalone_commands_with_polite_wrappers() {
        assert_eq!(match_command("音量调大"), Some(FastCmd::VolumeUp));
        assert_eq!(match_command("帮我把声音调大一点吧。"), Some(FastCmd::VolumeUp));
        assert_eq!(match_command("小声点！"), Some(FastCmd::VolumeDown));
        assert_eq!(match_command("静音"), Some(FastCmd::VolumeMute));
        assert_eq!(match_command("请下一首"), Some(FastCmd::MediaNext));
        assert_eq!(match_command("上一首"), Some(FastCmd::MediaPrev));
        assert_eq!(match_command("暂停音乐"), Some(FastCmd::MediaPlayPause));
        assert_eq!(match_command("帮我回到桌面"), Some(FastCmd::ShowDesktop));
        assert_eq!(match_command("切换窗口"), Some(FastCmd::SwitchWindow));
        assert_eq!(match_command("截个图"), Some(FastCmd::Screenshot));
        assert_eq!(match_command("锁屏"), Some(FastCmd::LockScreen));
        assert_eq!(match_command("Volume Up"), Some(FastCmd::VolumeUp));
    }

    #[test]
    fn never_intercepts_compound_or_unrelated_sentences() {
        for s in [
            "帮我打开B站然后把声音调大",
            "打开浏览器并静音",
            "回到桌面点开第一个图标",
            "截图发给微信里的小明",
            "打开记事本",
            "把音量调到百分之五十",
            "现在几点了",
            "暂停", // ambiguous with agent pause / general UI
            "截",
            "",
        ] {
            assert_eq!(match_command(s), None, "should not intercept: {s}");
        }
    }
}
