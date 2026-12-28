//! Fast native Windows helpers for seamless clipboard pasting (zero IME garbling),
//! direct HTTP/HTTPS URL launching, and bringing an open window to foreground by title/process.
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::Duration;
use windows::Win32::Foundation::{CloseHandle, GlobalFree, HANDLE, HGLOBAL, HWND, LPARAM, RECT};
use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, SetClipboardData};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Threading::{
    AttachThreadInput, GetCurrentThreadId, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, EnumWindows, GWL_EXSTYLE, GetClassNameW, GetForegroundWindow, GetWindowLongW, GetWindowRect,
    GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindowVisible, SW_RESTORE, SW_SHOW, SW_SHOWNORMAL,
    SetForegroundWindow, ShowWindow, WS_EX_LAYERED, WS_EX_TRANSPARENT,
};
use windows::core::{BOOL, PCWSTR, PWSTR, w};

const CF_UNICODETEXT: u32 = 13;
const MAX_RESTORE_BYTES: usize = 256 * 1024;

fn wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

/// True when `text` benefits from seamless clipboard paste (non-ASCII / Chinese IME safety, multiline, or long text).
pub fn should_paste(text: &str) -> bool {
    !text.is_empty() && (text.chars().any(|c| !c.is_ascii()) || text.chars().count() >= 12 || text.contains('\n'))
}

fn open_clipboard_retry() -> bool {
    for _ in 0..5 {
        if unsafe { OpenClipboard(None) }.is_ok() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(8));
    }
    false
}

unsafe fn read_unicode_locked() -> Option<Vec<u16>> {
    let h = unsafe { GetClipboardData(CF_UNICODETEXT) }.ok()?;
    let hg = HGLOBAL(h.0);
    let size = unsafe { GlobalSize(hg) };
    if size == 0 || size > MAX_RESTORE_BYTES {
        return None;
    }
    let ptr = unsafe { GlobalLock(hg) };
    if ptr.is_null() {
        return None;
    }
    let count = size / 2;
    let slice = unsafe { std::slice::from_raw_parts(ptr.cast::<u16>(), count) };
    let len = slice.iter().position(|&c| c == 0).map_or(count, |p| p + 1);
    let saved = slice[..len].to_vec();
    let _ = unsafe { GlobalUnlock(hg) };
    Some(saved)
}

unsafe fn write_unicode_locked(units: &[u16]) -> bool {
    if unsafe { EmptyClipboard() }.is_err() {
        return false;
    }
    let bytes = units.len() * 2;
    let Ok(hg) = (unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes) }) else { return false };
    let ptr = unsafe { GlobalLock(hg) };
    if ptr.is_null() {
        let _ = unsafe { GlobalFree(Some(hg)) };
        return false;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(units.as_ptr(), ptr.cast::<u16>(), units.len());
        let _ = GlobalUnlock(hg);
        if SetClipboardData(CF_UNICODETEXT, Some(HANDLE(hg.0))).is_err() {
            let _ = GlobalFree(Some(hg));
            return false;
        }
    }
    true
}

/// Place `text` on the Windows clipboard, invoke `send_ctrl_v` to paste instantaneously without IME issues,
/// then restore the user's previous Unicode clipboard text cleanly.
pub fn paste_text(text: &str, send_ctrl_v: impl FnOnce() -> bool) -> bool {
    if !open_clipboard_retry() {
        return false;
    }
    let normalized = text.replace("\r\n", "\n").replace('\n', "\r\n");
    let units = wide(&normalized);
    let prev = unsafe { read_unicode_locked() };
    let written = unsafe { write_unicode_locked(&units) };
    let _ = unsafe { CloseClipboard() };
    if !written {
        return false;
    }

    let pasted = send_ctrl_v();
    if pasted {
        // Give the target application enough time to read CF_UNICODETEXT before restoring.
        std::thread::sleep(Duration::from_millis(95));
    }

    if let Some(old) = prev && open_clipboard_retry() {
        let _ = unsafe { write_unicode_locked(&old) };
        let _ = unsafe { CloseClipboard() };
    }
    pasted
}

/// Validate and open an `http://` or `https://` URL directly in the user's default browser.
pub fn is_safe_http_url(url: &str) -> bool {
    let t = url.trim();
    (t.starts_with("https://") || t.starts_with("http://")) && !t.chars().any(|c| c.is_control())
}

pub fn open_url(url: &str) -> bool {
    let trimmed = url.trim();
    if !is_safe_http_url(trimmed) {
        return false;
    }
    let w = wide(trimmed);
    let res = unsafe { ShellExecuteW(None, w!("open"), PCWSTR(w.as_ptr()), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL) };
    (res.0 as isize) > 32
}

fn exe_name_lower(pid: u32) -> String {
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return String::new() };
        let (mut buf, mut n) = ([0u16; 260], 260u32);
        let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut n).is_ok();
        let _ = CloseHandle(h);
        if !ok {
            return String::new();
        }
        let full = String::from_utf16_lossy(&buf[..n as usize]);
        full.rsplit(['\\', '/']).next().unwrap_or(&full).to_lowercase()
    }
}

struct FindCtx {
    own_pid: u32,
    needle: String,
    found: Option<HWND>,
}

unsafe extern "system" fn find_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let ctx = unsafe { &mut *(lparam.0 as *mut FindCtx) };
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() {
            return BOOL(1);
        }
        let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        if ex & WS_EX_LAYERED.0 != 0 && ex & WS_EX_TRANSPARENT.0 != 0 {
            return BOOL(1);
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 || pid == ctx.own_pid {
            return BOOL(1);
        }
        let mut buf = [0u16; 256];
        let n = GetWindowTextW(hwnd, &mut buf);
        let title = String::from_utf16_lossy(&buf[..n.max(0) as usize]).to_lowercase();
        if title.is_empty() {
            return BOOL(1);
        }
        let exe = exe_name_lower(pid);
        if title.contains(&ctx.needle) || exe.contains(&ctx.needle) {
            ctx.found = Some(hwnd);
            return BOOL(0);
        }
    }
    BOOL(1)
}

fn activate_hwnd(hwnd: HWND) -> bool {
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_SHOW);
        }
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let fg = GetForegroundWindow();
        let fg_tid = if !fg.0.is_null() { GetWindowThreadProcessId(fg, None) } else { 0 };
        let me_tid = GetCurrentThreadId();
        let attached = fg_tid != 0 && fg_tid != me_tid && AttachThreadInput(me_tid, fg_tid, true).as_bool();
        let _ = BringWindowToTop(hwnd);
        let ok = SetForegroundWindow(hwnd).as_bool();
        if attached {
            let _ = AttachThreadInput(me_tid, fg_tid, false);
        }
        ok || GetForegroundWindow() == hwnd
    }
}

fn is_helper_window_class(class_lower: &str) -> bool {
    ["ime", "messagewindow", "trayicon", "tooltip", "shadow", "msctfime"]
        .iter()
        .any(|bad| class_lower.contains(bad))
}

struct AppWinCtx {
    own_pid: u32,
    keys: Vec<String>,
    /// Best (tier, hwnd): 0 = visible matching exe, 1 = tray-hidden main window matching exe, 2 = visible exact title match.
    best: Option<(u8, HWND)>,
}

unsafe extern "system" fn find_app_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let ctx = unsafe { &mut *(lparam.0 as *mut AppWinCtx) };
    unsafe {
        let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        if ex & WS_EX_LAYERED.0 != 0 && ex & WS_EX_TRANSPARENT.0 != 0 {
            return BOOL(1);
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 || pid == ctx.own_pid {
            return BOOL(1);
        }
        let mut cbuf = [0u16; 128];
        let cn = GetClassNameW(hwnd, &mut cbuf);
        let class_lower = String::from_utf16_lossy(&cbuf[..cn.max(0) as usize]).to_lowercase();
        if is_helper_window_class(&class_lower) {
            return BOOL(1);
        }
        let mut tbuf = [0u16; 256];
        let tn = GetWindowTextW(hwnd, &mut tbuf);
        let title_raw = String::from_utf16_lossy(&tbuf[..tn.max(0) as usize]);
        let title_key = norm_app_key(&title_raw);
        if title_key.is_empty() {
            return BOOL(1);
        }
        let vis = IsWindowVisible(hwnd).as_bool();
        let mut rect = RECT::default();
        let has_size = GetWindowRect(hwnd, &mut rect).is_ok()
            && (rect.right - rect.left) >= 160
            && (rect.bottom - rect.top) >= 120;
        if !vis && !has_size {
            return BOOL(1);
        }
        let exe = exe_name_lower(pid);
        let exe_stem = norm_app_key(exe.strip_suffix(".exe").unwrap_or(&exe));
        let exe_match = !exe_stem.is_empty() && ctx.keys.iter().any(|k| exe_stem == *k);
        let title_exact = ctx.keys.iter().any(|k| title_key == *k);

        let tier = if vis && exe_match && (has_size || IsIconic(hwnd).as_bool()) {
            Some(0u8)
        } else if !vis && exe_match && has_size {
            Some(1u8)
        } else if vis && title_exact && (has_size || IsIconic(hwnd).as_bool()) {
            Some(2u8)
        } else {
            None
        };
        if let Some(t) = tier {
            if ctx.best.is_none_or(|(bt, _)| t < bt) {
                ctx.best = Some((t, hwnd));
                if t == 0 {
                    return BOOL(0);
                }
            }
        }
    }
    BOOL(1)
}

/// Bring an already-running app's main window to foreground — including apps minimized to the
/// system tray (such as WeChat 4.x `Weixin.exe`), avoiding spawning duplicate login windows.
pub fn focus_or_restore_app(query: &str) -> bool {
    let q = norm_app_key(query);
    if q.is_empty() {
        return false;
    }
    let mut keys = vec![q.clone()];
    for a in expand_app_aliases(&q) {
        let k = norm_app_key(a);
        if !k.is_empty() && !keys.contains(&k) {
            keys.push(k);
        }
    }
    let mut ctx = AppWinCtx { own_pid: std::process::id(), keys, best: None };
    unsafe {
        let _ = EnumWindows(Some(find_app_proc), LPARAM((&raw mut ctx) as isize));
    }
    ctx.best.is_some_and(|(_, hwnd)| activate_hwnd(hwnd))
}

/// Find a visible top-level window matching `query` (title or executable name) and bring it to foreground.
pub fn focus_window(query: &str) -> bool {
    if focus_or_restore_app(query) {
        return true;
    }
    let needle = query.trim().to_lowercase();
    if needle.is_empty() {
        return false;
    }
    let mut ctx = FindCtx { own_pid: std::process::id(), needle, found: None };
    unsafe {
        let _ = EnumWindows(Some(find_proc), LPARAM((&raw mut ctx) as isize));
    }
    ctx.found.is_some_and(activate_hwnd)
}

fn norm_app_key(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(|c| c.to_lowercase())
        .collect()
}

fn expand_app_aliases(norm_query: &str) -> Vec<&'static str> {
    match norm_query {
        "微信" | "wechat" | "weixin" => vec!["微信", "wechat", "weixin"],
        "谷歌浏览器" | "谷歌" | "chrome" | "googlechrome" | "浏览器" => vec!["googlechrome", "chrome", "microsoftedge", "edge"],
        "edge" | "微软浏览器" | "microsoftedge" => vec!["microsoftedge", "edge"],
        "剪映" | "剪映专业版" | "jianying" | "jianyingpro" => vec!["剪映专业版", "剪映", "jianyingpro", "jianying"],
        "b站" | "哔哩哔哩" | "bilibili" => vec!["哔哩哔哩", "bilibili"],
        "抖音" | "douyin" => vec!["抖音", "douyin"],
        "金铲铲" | "金铲铲之战" => vec!["金铲铲之战", "金铲铲"],
        "英雄联盟" | "lol" => vec!["英雄联盟", "leagueoflegends"],
        "vscode" | "visualstudiocode" => vec!["visualstudiocode", "vscode"],
        "达芬奇" | "davinci" | "davinciresolve" => vec!["davinciresolve", "davinci"],
        "wps" | "wpsoffice" => vec!["wpsoffice", "wps"],
        "网易云" | "网易云音乐" => vec!["网易云音乐", "cloudmusic"],
        "steam" => vec!["steam"],
        "qq" => vec!["qq", "腾讯qq"],
        "百度网盘" | "网盘" => vec!["百度网盘"],
        "迅雷" => vec!["迅雷"],
        "飞书" => vec!["飞书", "feishu", "lark"],
        "钉钉" => vec!["钉钉", "dingtalk"],
        _ => vec![],
    }
}

fn builtin_system_target(norm_query: &str) -> Option<&'static str> {
    match norm_query {
        "记事本" | "notepad" => Some("notepad.exe"),
        "计算器" | "calculator" | "calc" => Some("calc.exe"),
        "画图" | "mspaint" => Some("mspaint.exe"),
        "资源管理器" | "文件资源管理器" | "文件管理器" | "此电脑" | "我的电脑" | "explorer" => Some("explorer.exe"),
        "系统设置" | "设置" | "settings" => Some("ms-settings:"),
        "命令行" | "命令提示符" | "cmd" => Some("cmd.exe"),
        "powershell" => Some("powershell.exe"),
        "终端" | "windowsterminal" | "wt" => Some("wt.exe"),
        _ => None,
    }
}

fn is_noise_shortcut(stem_lower: &str) -> bool {
    ["卸载", "uninstall", "help", "manual", "license", "readme", "tutorial", "配置工具", "update", "updater"]
        .iter()
        .any(|bad| stem_lower.contains(bad))
}

fn collect_lnk_files(dir: &Path, depth: u8, out: &mut Vec<(String, PathBuf)>) {
    if depth == 0 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_lnk_files(&path, depth - 1, out);
        } else if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("lnk"))
            && let Some(stem) = path.file_stem().and_then(|s| s.to_str())
        {
            out.push((stem.to_string(), path));
        }
    }
}

fn best_shortcut_match<'a>(query: &str, candidates: &'a [(String, PathBuf)]) -> Option<&'a PathBuf> {
    let q = norm_app_key(query);
    if q.is_empty() {
        return None;
    }
    let aliases = expand_app_aliases(&q);
    let mut keys: Vec<String> = Vec::with_capacity(1 + aliases.len());
    keys.push(q);
    for a in aliases {
        let k = norm_app_key(a);
        if !k.is_empty() && !keys.contains(&k) {
            keys.push(k);
        }
    }

    let mut best: Option<(u8, usize, &'a PathBuf)> = None;
    for (stem, path) in candidates {
        let stem_lower = stem.to_lowercase();
        if is_noise_shortcut(&stem_lower) {
            continue;
        }
        let s = norm_app_key(stem);
        if s.is_empty() {
            continue;
        }
        let score = if keys.iter().any(|k| s == *k) {
            Some((0u8, s.len()))
        } else if keys.iter().any(|k| k.chars().count() >= 2 && s.starts_with(k.as_str())) {
            Some((1u8, s.len()))
        } else if keys.iter().any(|k| k.chars().count() >= 2 && s.contains(k.as_str())) {
            Some((2u8, s.len()))
        } else {
            None
        };
        if let Some((tier, len)) = score {
            if best.is_none_or(|(bt, bl, _)| (tier, len) < (bt, bl)) {
                best = Some((tier, len, path));
            }
        }
    }
    best.map(|(_, _, p)| p)
}

fn shell_open_target(target: &str) -> bool {
    let w = wide(target);
    let res = unsafe { ShellExecuteW(None, w!("open"), PCWSTR(w.as_ptr()), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL) };
    (res.0 as isize) > 32
}

/// Launch an installed Windows app directly via built-in target, Start Menu `.lnk` shortcut,
/// or existing window focus — completely skipping the slow Windows Start Menu search box.
pub fn launch_installed_app(name: &str) -> bool {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_control()) {
        return false;
    }
    let q = norm_app_key(trimmed);
    if q.is_empty() {
        return false;
    }
    if let Some(sys) = builtin_system_target(&q) && shell_open_target(sys) {
        return true;
    }
    // Always restore/focus an already-running instance first (critical for WeChat 4.x `Weixin.exe`,
    // which otherwise opens a brand-new login window every time the exe is launched again).
    if focus_or_restore_app(trimmed) {
        return true;
    }
    let mut candidates = Vec::new();
    for env_var in ["APPDATA", "ProgramData"] {
        if let Ok(base) = std::env::var(env_var) {
            let root = PathBuf::from(base).join(r"Microsoft\Windows\Start Menu\Programs");
            collect_lnk_files(&root, 4, &mut candidates);
        }
    }
    if let Some(lnk) = best_shortcut_match(trimmed, &candidates)
        && let Some(path_str) = lnk.to_str()
        && shell_open_target(path_str)
    {
        return true;
    }
    focus_window(trimmed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paste_heuristic_catches_chinese_long_and_multiline() {
        assert!(!should_paste(""));
        assert!(!should_paste("hello"));
        assert!(should_paste("你好世界"));
        assert!(should_paste("a very long ascii sentence"));
        assert!(should_paste("line1\nline2"));
    }

    #[test]
    fn url_safety_allows_only_http_and_https() {
        assert!(is_safe_http_url("https://www.bilibili.com/search?keyword=rust"));
        assert!(is_safe_http_url("http://127.0.0.1:8188"));
        assert!(!is_safe_http_url("cmd.exe /c calc"));
        assert!(!is_safe_http_url("file:///C:/Windows/System32/cmd.exe"));
        assert!(!is_safe_http_url("https://example.com\nnewline"));
    }

    #[test]
    fn shortcut_matcher_prefers_real_app_over_uninstaller() {
        let list = vec![
            ("卸载剪映专业版".into(), PathBuf::from("uninst.lnk")),
            ("剪映专业版".into(), PathBuf::from("jianying.lnk")),
            ("微信".into(), PathBuf::from("wechat.lnk")),
            ("Google Chrome".into(), PathBuf::from("chrome.lnk")),
            ("金铲铲之战PC版（BETA测试）".into(), PathBuf::from("jcc.lnk")),
        ];
        assert_eq!(best_shortcut_match("微信", &list), Some(&PathBuf::from("wechat.lnk")));
        assert_eq!(best_shortcut_match("WeChat", &list), Some(&PathBuf::from("wechat.lnk")));
        assert_eq!(best_shortcut_match("剪映", &list), Some(&PathBuf::from("jianying.lnk")));
        assert_eq!(best_shortcut_match("谷歌浏览器", &list), Some(&PathBuf::from("chrome.lnk")));
        assert_eq!(best_shortcut_match("金铲铲", &list), Some(&PathBuf::from("jcc.lnk")));
        assert_eq!(best_shortcut_match("不存在的软件", &list), None);
    }
}
