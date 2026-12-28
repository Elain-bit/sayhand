//! Native Win32 dark floating text input bar for silent typing commands (works even when muted).
//! Excluded from screen capture (`WDA_EXCLUDEFROMCAPTURE`), auto-focused, Enter submits, Esc or blur dismisses.
use std::cell::RefCell;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{SetFocus, VK_ESCAPE, VK_RETURN};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;

const EM_SETCUEBANNER: u32 = 0x1501;
const ID_EDIT: isize = 101;
const BG_COLOR: COLORREF = COLORREF(0x0028_211E); // #1E2128 in 0x00BBGGRR
const BORDER_COLOR: COLORREF = COLORREF(0x0052_433A); // #3A4352
const TEXT_COLOR: COLORREF = COLORREF(0x00F8_F5F3); // #F3F5F8

static OPEN_FLAG: AtomicBool = AtomicBool::new(false);
static ACTIVE_HWND: AtomicIsize = AtomicIsize::new(0);

struct PopupState {
    bg_brush: HBRUSH,
    font: HFONT,
    orig_edit_proc: isize,
    on_submit: Option<Box<dyn FnOnce(String) + Send>>,
}

thread_local! {
    static POPUP: RefCell<Option<PopupState>> = const { RefCell::new(None) };
}

fn wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

fn monitor_work_and_dpi(anchor: Option<(i32, i32)>) -> (RECT, f32) {
    unsafe {
        let pt = match anchor {
            Some((x, y)) => POINT { x, y },
            None => {
                let mut p = POINT::default();
                let _ = GetCursorPos(&mut p);
                p
            }
        };
        let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(mon, &mut mi);
        let (mut dx, mut dy) = (96u32, 96u32);
        let _ = GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        (mi.rcWork, (dx as f32 / 96.0).max(1.0))
    }
}

fn read_edit_text(edit: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(edit);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; (len + 1) as usize];
        let got = GetWindowTextW(edit, &mut buf);
        String::from_utf16_lossy(&buf[..got.max(0) as usize]).trim().to_string()
    }
}

unsafe extern "system" fn edit_sub_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_KEYDOWN {
        let vk = wparam.0 as u16;
        if vk == VK_RETURN.0 {
            let text = read_edit_text(hwnd);
            POPUP.with_borrow_mut(|slot| {
                if let Some(st) = slot.as_mut() {
                    if !text.is_empty() && let Some(cb) = st.on_submit.take() {
                        cb(text);
                    }
                }
            });
            if let Ok(parent) = unsafe { GetParent(hwnd) } {
                let _ = unsafe { PostMessageW(Some(parent), WM_CLOSE, WPARAM(0), LPARAM(0)) };
            }
            return LRESULT(0);
        }
        if vk == VK_ESCAPE.0 {
            if let Ok(parent) = unsafe { GetParent(hwnd) } {
                let _ = unsafe { PostMessageW(Some(parent), WM_CLOSE, WPARAM(0), LPARAM(0)) };
            }
            return LRESULT(0);
        }
    }
    if msg == WM_CHAR && (wparam.0 == 13 || wparam.0 == 27) {
        // Suppress system beep on Enter/Esc in a single-line edit control.
        return LRESULT(0);
    }
    let orig = POPUP.with_borrow(|slot| slot.as_ref().map(|s| s.orig_edit_proc).unwrap_or(0));
    if orig != 0 {
        let proc: WNDPROC = unsafe { std::mem::transmute(orig) };
        unsafe { CallWindowProcW(proc, hwnd, msg, wparam, lparam) }
    } else {
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }
}

unsafe extern "system" fn popup_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_PAINT => {
            unsafe {
                let mut ps = PAINTSTRUCT::default();
                let dc = BeginPaint(hwnd, &mut ps);
                let mut rc = RECT::default();
                let _ = GetClientRect(hwnd, &mut rc);
                POPUP.with_borrow(|slot| {
                    if let Some(st) = slot {
                        let _ = FillRect(dc, &rc, st.bg_brush);
                    }
                });
                let border = CreateSolidBrush(BORDER_COLOR);
                let _ = FrameRect(dc, &rc, border);
                let _ = DeleteObject(border.into());
                let _ = EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        WM_CTLCOLOREDIT => {
            let hdc = HDC(wparam.0 as *mut _);
            unsafe {
                SetTextColor(hdc, TEXT_COLOR);
                SetBkColor(hdc, BG_COLOR);
            }
            let brush = POPUP.with_borrow(|slot| slot.as_ref().map(|s| s.bg_brush.0 as isize).unwrap_or(0));
            LRESULT(brush)
        }
        WM_ACTIVATE => {
            if (wparam.0 & 0xFFFF) == WA_INACTIVE as usize {
                let _ = unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            POPUP.with_borrow_mut(|slot| {
                if let Some(st) = slot.take() {
                    unsafe {
                        let _ = DeleteObject(st.bg_brush.into());
                        let _ = DeleteObject(st.font.into());
                    }
                }
            });
            ACTIVE_HWND.store(0, Ordering::Release);
            OPEN_FLAG.store(false, Ordering::Release);
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// Open the silent floating input bar near `anchor` (desktop coords) and invoke `on_submit` if the user presses Enter.
/// If already open, brings the existing input box to the foreground instead of creating a duplicate.
pub fn open(anchor: Option<(i32, i32)>, on_submit: impl FnOnce(String) + Send + 'static) {
    if OPEN_FLAG.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_err() {
        let raw = ACTIVE_HWND.load(Ordering::Acquire);
        if raw != 0 {
            unsafe {
                let _ = SetForegroundWindow(HWND(raw as *mut _));
            }
        }
        return;
    }

    let spawn = std::thread::Builder::new().name("sayhand-input".into()).spawn(move || unsafe {
        let Ok(module) = GetModuleHandleW(None) else {
            OPEN_FLAG.store(false, Ordering::Release);
            return;
        };
        let class = w!("sayhand silent input");
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(popup_proc),
            hInstance: module.into(),
            lpszClassName: class,
            ..Default::default()
        });

        let (work, scale) = monitor_work_and_dpi(anchor);
        let width = (440.0 * scale).round() as i32;
        let height = (46.0 * scale).round() as i32;
        let (cx, top_y) = match anchor {
            Some((ax, ay)) => (ax, ay + (54.0 * scale).round() as i32),
            None => ((work.left + work.right) / 2, work.top + (110.0 * scale).round() as i32),
        };
        let x = (cx - width / 2).clamp(work.left + 8, (work.right - width - 8).max(work.left + 8));
        let y = top_y.clamp(work.top + 8, (work.bottom - height - 8).max(work.top + 8));

        let ex = WS_EX_TOPMOST | WS_EX_TOOLWINDOW;
        let Ok(hwnd) = CreateWindowExW(ex, class, w!("SayHand 输入指令"), WS_POPUP, x, y, width, height, None, None, Some(module.into()), None) else {
            OPEN_FLAG.store(false, Ordering::Release);
            return;
        };
        let _ = crate::overlay::apply_capture_affinity(hwnd);

        let pad_x = (14.0 * scale).round() as i32;
        let pad_y = (11.0 * scale).round() as i32;
        let Ok(edit) = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("EDIT"),
            w!(""),
            WS_CHILD | WS_VISIBLE | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
            pad_x,
            pad_y,
            (width - pad_x * 2).max(40),
            (height - pad_y * 2).max(20),
            Some(hwnd),
            Some(HMENU(ID_EDIT as *mut _)),
            Some(module.into()),
            None,
        ) else {
            let _ = DestroyWindow(hwnd);
            OPEN_FLAG.store(false, Ordering::Release);
            return;
        };

        let font_h = -(16.0 * scale).round() as i32;
        let font = CreateFontW(
            font_h,
            0,
            0,
            0,
            FW_NORMAL.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            FF_DONTCARE.0 as u32,
            w!("Microsoft YaHei UI"),
        );
        let _ = SendMessageW(edit, WM_SETFONT, Some(WPARAM(font.0 as usize)), Some(LPARAM(1)));
        let cue = wide("输入指令（回车发送，Esc 取消）...");
        let _ = SendMessageW(edit, EM_SETCUEBANNER, Some(WPARAM(1)), Some(LPARAM(cue.as_ptr() as isize)));

        let bg_brush = CreateSolidBrush(BG_COLOR);
        let orig_edit_proc = SetWindowLongPtrW(edit, GWLP_WNDPROC, edit_sub_proc as *const () as usize as isize);

        POPUP.set(Some(PopupState {
            bg_brush,
            font,
            orig_edit_proc,
            on_submit: Some(Box::new(on_submit)),
        }));
        ACTIVE_HWND.store(hwnd.0 as isize, Ordering::Release);

        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(Some(edit));

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    });

    if spawn.is_err() {
        OPEN_FLAG.store(false, Ordering::Release);
    }
}
