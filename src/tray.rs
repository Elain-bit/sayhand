//! Native Windows system tray icon, right-click menu, single-instance guard, and HKCU autostart toggle.
//! Used by the windowless `sayhand-app.exe` so SayHand runs silently in the background with zero console window.
use crate::overlay::HudMood;
use crate::skydive_hud::render_tray_icon;
use anyhow::{Context, Result, anyhow};
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, OnceLock};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::*;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

const WM_TRAY: u32 = WM_APP + 1;
const WM_SYNC_STATE: u32 = WM_APP + 2;
const WM_VOICE_SAVED: u32 = WM_APP + 3;

/// Only a notification. Read settings from this instance's own local file.
pub(crate) fn preferences_saved() {
    unsafe {
        if let Ok(hwnd) = FindWindowW(w!("sayhand tray"), PCWSTR::null()) {
            let _ = PostMessageW(Some(hwnd), WM_VOICE_SAVED, WPARAM(0), LPARAM(0));
        }
    }
}
const TRAY_ID: u32 = 1;

const ID_TOGGLE: usize = 1001;
const ID_MUTE: usize = 1002;
const ID_OPEN_SETTINGS: usize = 1003;
const ID_OPEN_ENV: usize = 1004;
const ID_OPEN_LOGS: usize = 1005;
const ID_AUTOSTART: usize = 1006;
const ID_QUIT: usize = 1007;
const ID_VOICE: usize = 1008;
const ID_RESET_HUD: usize = 1009;
const ID_OPEN_INPUT: usize = 1010;
const ID_TOGGLE_EXECUTE: usize = 1011;
const ID_TOGGLE_WAKE: usize = 1012;
const ID_OPEN_HOTWORDS: usize = 1013;
const ID_OPEN_SHORTCUTS: usize = 1014;
const ID_TOGGLE_SKIN: usize = 1015;
const ID_TOGGLE_SOUND: usize = 1016;
const ID_TOGGLE_TTS: usize = 1017;
const ID_OPEN_MEMORY: usize = 1018;

const RUN_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const RUN_VALUE: PCWSTR = w!("SayHand");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum TrayState {
    Standby = 0,
    Connecting = 1,
    Active = 2,
    Muted = 3,
    Reconnecting = 4,
}

impl TrayState {
    fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Connecting,
            2 => Self::Active,
            3 => Self::Muted,
            4 => Self::Reconnecting,
            _ => Self::Standby,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayCmd {
    Toggle,
    Mute,
    OpenInput,
    ToggleExecute,
    ToggleWake,
    ToggleSkin,
    ReloadVoice,
    ToggleSound,
    ToggleTts,
    Quit,
}

pub struct TrayConfig {
    pub settings_path: PathBuf,
    pub log_dir: PathBuf,
    pub toggle_hint: String,
    pub mute_hint: String,
    pub type_in_hint: String,
    pub hotwords_path: Option<PathBuf>,
    pub shortcuts_path: Option<PathBuf>,
    pub memory_path: Option<PathBuf>,
    pub execute: Arc<AtomicBool>,
    pub wake_enabled: Arc<AtomicBool>,
    pub hud_skin: Arc<AtomicU8>,
    pub sound_effects: Arc<AtomicBool>,
    pub tts_reply: Arc<AtomicBool>,
    pub has_local_voice: bool,
    pub wake_words_label: String,
    pub voice_setup: bool,
    pub(crate) hud: Option<crate::overlay::StopButton>,
}

/// Cloneable handle to update tray icon/tooltip state from the agent loop.
#[derive(Clone)]
pub struct TrayHandle {
    hwnd_raw: isize,
    state: Arc<AtomicU8>,
    mode: Arc<AtomicU8>,
}

impl TrayHandle {
    pub fn set_voice_mode(&self, mode: crate::voice_prefs::Mode) {
        if self.mode.swap(mode as u8, Ordering::Relaxed) != mode as u8 { self.refresh(); }
    }

    pub fn set_state(&self, s: TrayState) {
        if self.state.swap(s as u8, Ordering::Relaxed) != s as u8 && self.hwnd_raw != 0 {
            self.refresh();
        }
    }

    pub fn refresh(&self) {
        if self.hwnd_raw != 0 {
            unsafe {
                let _ = PostMessageW(Some(HWND(self.hwnd_raw as *mut _)), WM_SYNC_STATE, WPARAM(0), LPARAM(0));
            }
        }
    }

    pub fn close(&self) {
        if self.hwnd_raw != 0 {
            unsafe {
                let _ = PostMessageW(Some(HWND(self.hwnd_raw as *mut _)), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
    }
}

fn wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

/// Prevent running two instances of `sayhand-app.exe` simultaneously.
pub struct SingleInstance(HANDLE);

impl Drop for SingleInstance {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

pub fn acquire_single_instance() -> Result<Option<SingleInstance>> {
    acquire(w!("Local\\sayhand-app-single-instance"))
}

/// Avoid running enrollment and command recognition at the same time.
pub(crate) fn acquire_voice() -> Result<SingleInstance> {
    acquire(w!("Local\\sayhand-local-voice"))?
        .ok_or_else(|| anyhow!("麦克风正在使用中，请先结束语音会话或其他窗口的试音、录入。"))
}

fn acquire(name: PCWSTR) -> Result<Option<SingleInstance>> {
    unsafe {
        let h = CreateMutexW(None, false, name)?;
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let _ = CloseHandle(h);
            return Ok(None);
        }
        Ok(Some(SingleInstance(h)))
    }
}

pub fn alert_error(title: &str, msg: &str) {
    let t = wide(title);
    let m = wide(msg);
    unsafe {
        let _ = MessageBoxW(None, PCWSTR(m.as_ptr()), PCWSTR(t.as_ptr()), MB_OK | MB_ICONERROR | MB_SETFOREGROUND);
    }
}

pub fn alert_info(title: &str, msg: &str) {
    let t = wide(title);
    let m = wide(msg);
    unsafe {
        let _ = MessageBoxW(None, PCWSTR(m.as_ptr()), PCWSTR(t.as_ptr()), MB_OK | MB_ICONINFORMATION | MB_SETFOREGROUND);
    }
}

/// Check whether `SayHand` is currently registered in HKCU Windows Startup.
pub fn is_autostart() -> bool {
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, RUN_KEY, Some(0), KEY_READ, &mut hkey).is_err() {
            return false;
        }
        let ok = RegQueryValueExW(hkey, RUN_VALUE, None, None, None, None).is_ok();
        let _ = RegCloseKey(hkey);
        ok
    }
}

/// Enable or disable Windows startup for the current executable (`HKCU\...\Run\SayHand`).
pub fn set_autostart(enable: bool) -> Result<()> {
    unsafe {
        let mut hkey = HKEY::default();
        RegOpenKeyExW(HKEY_CURRENT_USER, RUN_KEY, Some(0), KEY_WRITE, &mut hkey).ok().context("无法打开开机自启注册表项")?;
        let r = if enable {
            let exe = std::env::current_exe().context("无法获取程序路径")?;
            let cmd = format!("\"{}\"", exe.display());
            let w = wide(&cmd);
            let bytes = std::slice::from_raw_parts(w.as_ptr().cast::<u8>(), w.len() * 2);
            RegSetValueExW(hkey, RUN_VALUE, Some(0), REG_SZ, Some(bytes)).ok().context("写入开机自启失败")
        } else {
            let status = RegDeleteValueW(hkey, RUN_VALUE);
            if status.is_ok() || status == ERROR_FILE_NOT_FOUND { Ok(()) } else { Err(anyhow!("移除开机自启失败")) }
        };
        let _ = RegCloseKey(hkey);
        r
    }
}

fn open_path(path: &Path) {
    let p = wide(&path.to_string_lossy());
    unsafe {
        ShellExecuteW(None, w!("open"), PCWSTR(p.as_ptr()), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL);
    }
}

/// Build a 32x32 Win32 HICON from premultiplied BGRA waveform pixels.
fn make_hicon(mood: HudMood) -> Result<HICON> {
    const SZ: i32 = 32;
    let px = render_tray_icon(SZ as usize, mood);
    unsafe {
        let head = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: SZ,
            biHeight: -SZ,
            biPlanes: 1,
            biBitCount: 32,
            ..Default::default()
        };
        let dc = CreateCompatibleDC(None);
        let mut bits = std::ptr::null_mut();
        let color = CreateDIBSection(Some(dc), &BITMAPINFO { bmiHeader: head, ..Default::default() }, DIB_RGB_COLORS, &mut bits, None, 0)?;
        std::ptr::copy_nonoverlapping(px.as_ptr(), bits.cast::<u8>(), px.len());
        let mask_bytes = vec![0u8; (SZ * SZ / 8) as usize];
        let mask = CreateBitmap(SZ, SZ, 1, 1, Some(mask_bytes.as_ptr().cast()));
        let info = ICONINFO { fIcon: TRUE, xHotspot: 0, yHotspot: 0, hbmMask: mask, hbmColor: color };
        let icon = CreateIconIndirect(&info)?;
        let _ = DeleteObject(color.into());
        let _ = DeleteObject(mask.into());
        let _ = DeleteDC(dc);
        Ok(icon)
    }
}

struct TrayData {
    cfg: TrayConfig,
    state: Arc<AtomicU8>,
    mode: Arc<AtomicU8>,
    on: Box<dyn Fn(TrayCmd) + Send + Sync>,
    icon_standby: HICON,
    icon_active: HICON,
    icon_muted: HICON,
}

unsafe impl Send for TrayData {}
unsafe impl Sync for TrayData {}

impl Drop for TrayData {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyIcon(self.icon_standby);
            let _ = DestroyIcon(self.icon_active);
            let _ = DestroyIcon(self.icon_muted);
        }
    }
}

static TRAY_CTX: OnceLock<Arc<TrayData>> = OnceLock::new();

fn fill_tip(dst: &mut [u16; 128], text: &str) {
    dst.fill(0);
    for (i, u) in text.encode_utf16().take(127).enumerate() {
        dst[i] = u;
    }
}

fn update_notify_icon(hwnd: HWND, data: &TrayData, add: bool) {
    let st = TrayState::from_u8(data.state.load(Ordering::Relaxed));
    let exec_tag = if data.cfg.execute.load(Ordering::Relaxed) { "执行" } else { "仅演练" };
    let wake_tag = if data.cfg.has_local_voice {
        let mode = crate::voice_prefs::Mode::from_u8(data.mode.load(Ordering::Relaxed));
        if mode == crate::voice_prefs::Mode::Noisy {
            format!("嘈杂 · 声纹和唤醒词 {}", data.cfg.wake_words_label)
        } else if data.cfg.wake_enabled.load(Ordering::Relaxed) {
            format!("{} · 唤醒词 {}", mode.label(), data.cfg.wake_words_label)
        } else {
            format!("{} · 免唤醒", mode.label())
        }
    } else {
        data.cfg.wake_words_label.clone()
    };
    let (icon, tip) = match st {
        TrayState::Standby => (data.icon_standby, format!("SayHand（待机 · {exec_tag}）- 点击或按 {} 唤醒", data.cfg.toggle_hint)),
        TrayState::Connecting => (data.icon_active, "SayHand（正在加载本地语音...）".into()),
        TrayState::Reconnecting => (data.icon_muted, "SayHand（麦克风重连中…）".into()),
        TrayState::Active => (data.icon_active, format!("SayHand（聆听中 · {exec_tag} · {wake_tag}）")),
        TrayState::Muted => (data.icon_muted, format!("SayHand（已闭麦 · {exec_tag}）- 按 {} 恢复", data.cfg.mute_hint)),
    };
    let mut nid = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_ID,
        uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
        uCallbackMessage: WM_TRAY,
        hIcon: icon,
        ..Default::default()
    };
    fill_tip(&mut nid.szTip, &tip);
    unsafe {
        let _ = Shell_NotifyIconW(if add { NIM_ADD } else { NIM_MODIFY }, &nid);
    }
}

fn show_menu(hwnd: HWND, data: &TrayData) {
    let st = TrayState::from_u8(data.state.load(Ordering::Relaxed));
    let active = st != TrayState::Standby;
    let muted = st == TrayState::Muted;
    let autostart = is_autostart();
    let exec_on = data.cfg.execute.load(Ordering::Relaxed);
    let mode = crate::voice_prefs::Mode::from_u8(data.mode.load(Ordering::Relaxed));
    let always_on = !data.cfg.wake_enabled.load(Ordering::Relaxed);
    let aurora_skin = data.cfg.hud_skin.load(Ordering::Relaxed) == crate::overlay::HudSkin::Aurora as u8;
    let sound_on = data.cfg.sound_effects.load(Ordering::Relaxed);
    let tts_on = data.cfg.tts_reply.load(Ordering::Relaxed);

    let toggle_label = if active {
        format!("○ 结束会话 ({})", data.cfg.toggle_hint)
    } else {
        format!("● 开始会话 ({})", data.cfg.toggle_hint)
    };
    let input_label = if data.cfg.type_in_hint.is_empty() {
        "⌨ 打字输入指令".into()
    } else {
        format!("⌨ 打字输入指令 ({})", data.cfg.type_in_hint)
    };
    let mute_label = if muted {
        format!("🎤 恢复监听 ({})", data.cfg.mute_hint)
    } else {
        format!("🔇 闭麦 ({})", data.cfg.mute_hint)
    };

    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        let add = |id: usize, text: &str, flags: MENU_ITEM_FLAGS| {
            let w = wide(text);
            let _ = AppendMenuW(menu, flags, id, PCWSTR(w.as_ptr()));
        };
        add(ID_TOGGLE, &toggle_label, MF_STRING);
        add(ID_OPEN_INPUT, &input_label, MF_STRING);
        add(ID_MUTE, &mute_label, if active { MF_STRING } else { MF_STRING | MF_GRAYED });
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        add(
            ID_TOGGLE_EXECUTE,
            "执行模式（允许操作键鼠）",
            if exec_on { MF_STRING | MF_CHECKED } else { MF_STRING },
        );
        if data.cfg.has_local_voice {
            if mode == crate::voice_prefs::Mode::Noisy {
                add(ID_TOGGLE_WAKE, "嘈杂模式需要逐句唤醒", MF_STRING | MF_GRAYED);
            } else {
                add(ID_TOGGLE_WAKE, &format!("免唤醒（关闭后说“{}”）", data.cfg.wake_words_label),
                    if always_on { MF_STRING | MF_CHECKED } else { MF_STRING });
            }
        }
        if data.cfg.voice_setup {
            add(ID_VOICE, &format!("语音与悬浮图标设置…   ·   {}", mode.label()), MF_STRING);
        }
        if data.cfg.hud.is_some() {
            add(ID_TOGGLE_SKIN, "使用灵动星芒图标（SayHand 原创）", if aurora_skin { MF_STRING | MF_CHECKED } else { MF_STRING });
            add(ID_RESET_HUD, "恢复悬浮图标位置", MF_STRING);
        }
        add(ID_TOGGLE_SOUND, "提示音（唤醒/完成/快捷指令）", if sound_on { MF_STRING | MF_CHECKED } else { MF_STRING });
        add(ID_TOGGLE_TTS, "语音播报 AI 回复 (本地 TTS)", if tts_on { MF_STRING | MF_CHECKED } else { MF_STRING });
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        if data.cfg.shortcuts_path.is_some() {
            add(ID_OPEN_SHORTCUTS, "打开快捷启动 & 场景宏 (shortcuts.toml)", MF_STRING);
        }
        if data.cfg.memory_path.is_some() {
            add(ID_OPEN_MEMORY, "打开个人长期记忆 (memory.md)", MF_STRING);
        }
        if data.cfg.hotwords_path.is_some() {
            add(ID_OPEN_HOTWORDS, "打开热词表 (hotwords.txt)", MF_STRING);
        }
        add(ID_OPEN_SETTINGS, "打开配置文件 (settings.toml)", MF_STRING);
        add(ID_OPEN_ENV, "打开 DeepSeek 密钥 (.env)", MF_STRING);
        add(ID_OPEN_LOGS, "打开日志文件夹 (logs)", MF_STRING);
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        add(ID_AUTOSTART, "开机自动启动", if autostart { MF_STRING | MF_CHECKED } else { MF_STRING });
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        add(ID_QUIT, "退出 SayHand", MF_STRING);

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenu(menu, TPM_RIGHTBUTTON | TPM_BOTTOMALIGN | TPM_RETURNCMD | TPM_NONOTIFY, pt.x, pt.y, Some(0), hwnd, None);
        let _ = DestroyMenu(menu);

        match cmd.0 as usize {
            ID_TOGGLE => (data.on)(TrayCmd::Toggle),
            ID_OPEN_INPUT => (data.on)(TrayCmd::OpenInput),
            ID_MUTE => (data.on)(TrayCmd::Mute),
            ID_TOGGLE_EXECUTE => (data.on)(TrayCmd::ToggleExecute),
            ID_TOGGLE_WAKE => (data.on)(TrayCmd::ToggleWake),
            ID_TOGGLE_SKIN => (data.on)(TrayCmd::ToggleSkin),
            ID_TOGGLE_SOUND => (data.on)(TrayCmd::ToggleSound),
            ID_TOGGLE_TTS => (data.on)(TrayCmd::ToggleTts),
            ID_RESET_HUD => {
                if let Some(hud) = &data.cfg.hud { hud.reset_position(); }
            }
            ID_OPEN_MEMORY => {
                if let Some(p) = &data.cfg.memory_path {
                    if !p.exists() {
                        let _ = std::fs::write(p, crate::memory::DEFAULT_TEMPLATE);
                    }
                    open_path(p);
                }
            }
            ID_OPEN_SHORTCUTS => {
                if let Some(p) = &data.cfg.shortcuts_path {
                    if !p.exists() {
                        let _ = std::fs::write(p, crate::shortcuts::DEFAULT_TEMPLATE);
                    }
                    open_path(p);
                }
            }
            ID_OPEN_HOTWORDS => {
                if let Some(p) = &data.cfg.hotwords_path {
                    if !p.exists() {
                        let _ = std::fs::write(p, "# 每行一个热词（支持权重如：剪映 :2.0）\n小手 :2.5\n");
                    }
                    open_path(p);
                }
            }
            ID_VOICE => {
                use std::os::windows::process::CommandExt;
                use windows::Win32::System::Threading::CREATE_NEW_CONSOLE;
                let result = std::env::current_exe().and_then(|exe| {
                    let panel = exe.with_file_name("sayhand-settings.exe");
                    let mut command = if panel.is_file() {
                        let mut cmd = std::process::Command::new(panel);
                        cmd.arg(&data.cfg.settings_path);
                        cmd
                    } else {
                        let mut cmd = std::process::Command::new(exe.with_file_name("sayhand.exe"));
                        cmd.args(["voice", "--config"]).arg(&data.cfg.settings_path).creation_flags(CREATE_NEW_CONSOLE.0);
                        cmd
                    };
                    command.current_dir(data.cfg.settings_path.parent().unwrap_or(Path::new("."))).spawn()
                });
                if let Err(e) = result { alert_error("无法打开语音设置", &e.to_string()); }
            }
            ID_OPEN_SETTINGS => open_path(&data.cfg.settings_path),
            ID_OPEN_ENV => open_path(&data.cfg.settings_path.with_file_name(".env")),
            ID_OPEN_LOGS => {
                let _ = std::fs::create_dir_all(&data.cfg.log_dir);
                open_path(&data.cfg.log_dir);
            }
            ID_AUTOSTART => {
                if let Err(e) = set_autostart(!autostart) {
                    alert_error("SayHand", &format!("{e:#}"));
                }
            }
            ID_QUIT => (data.on)(TrayCmd::Quit),
            _ => {}
        }
    }
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_TRAY => {
            let ev = (lparam.0 & 0xffff) as u32;
            if let Some(data) = TRAY_CTX.get() {
                match ev {
                    WM_LBUTTONUP => (data.on)(TrayCmd::Toggle),
                    WM_RBUTTONUP | WM_CONTEXTMENU => show_menu(hwnd, data),
                    _ => {}
                }
            }
            LRESULT(0)
        }
        WM_VOICE_SAVED => {
            if let Some(data) = TRAY_CTX.get() { (data.on)(TrayCmd::ReloadVoice); }
            LRESULT(0)
        }
        WM_SYNC_STATE => {
            if let Some(data) = TRAY_CTX.get() {
                update_notify_icon(hwnd, data, false);
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            let nid = NOTIFYICONDATAW { cbSize: size_of::<NOTIFYICONDATAW>() as u32, hWnd: hwnd, uID: TRAY_ID, ..Default::default() };
            unsafe {
                let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// Start the Windows system tray icon on its own message-pump thread.
pub fn start(cfg: TrayConfig, on: impl Fn(TrayCmd) + Send + Sync + 'static) -> Result<TrayHandle> {
    let state = Arc::new(AtomicU8::new(TrayState::Standby as u8));
    let mode = Arc::new(AtomicU8::new(crate::voice_prefs::Mode::Office as u8));
    let data = Arc::new(TrayData {
        mode: mode.clone(),
        cfg,
        state: state.clone(),
        on: Box::new(on),
        icon_standby: make_hicon(HudMood::Paused)?,
        icon_active: make_hicon(HudMood::Listening)?,
        icon_muted: make_hicon(HudMood::Muted)?,
    });
    let _ = TRAY_CTX.set(data.clone());
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new().name("sayhand-tray".into()).spawn(move || unsafe {
        let Ok(module) = GetModuleHandleW(None) else {
            let _ = tx.send(Err(anyhow!("GetModuleHandleW 失败")));
            return;
        };
        let class = w!("sayhand tray");
        RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(wnd_proc), hInstance: module.into(), lpszClassName: class, ..Default::default() });
        let hwnd = match CreateWindowExW(WINDOW_EX_STYLE(0), class, w!("sayhand tray"), WINDOW_STYLE(0), 0, 0, 0, 0, None, None, Some(module.into()), None) {
            Ok(h) => h,
            Err(e) => {
                let _ = tx.send(Err(anyhow!("创建托盘窗口失败：{e}")));
                return;
            }
        };
        update_notify_icon(hwnd, &data, true);
        let _ = tx.send(Ok(hwnd.0 as isize));
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    })?;
    let hwnd_raw = rx.recv().context("托盘线程意外退出")??;
    Ok(TrayHandle { hwnd_raw, state, mode })
}
