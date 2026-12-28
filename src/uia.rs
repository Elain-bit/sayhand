//! Fast, bounded Windows UI Automation (UIA) foreground control extractor.
//! Runs on a dedicated MTA COM thread with a strict 50 ms timeout so a slow app can never stall screenshots.
//! Respects privacy_mask regions so masked sensitive windows never leak control text.
use crate::frame::{Frame, Rect};
use std::collections::VecDeque;
use std::sync::mpsc::{self, SyncSender};
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize};
use windows::Win32::UI::Accessibility::{CUIAutomation, IUIAutomation, IUIAutomationElement};
use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

const MAX_CONTROLS: usize = 42;
const MAX_VISITED: usize = 240;
const MAX_DEPTH: usize = 7;
const WALK_BUDGET: Duration = Duration::from_millis(35);
const CALL_TIMEOUT: Duration = Duration::from_millis(55);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ControlHint {
    pub kind: &'static str,
    pub name: String,
    pub center: (i32, i32),
}

struct Query {
    hwnd_raw: isize,
    frame_rect: Rect,
    masked: Vec<Rect>,
    reply: mpsc::SyncSender<Vec<ControlHint>>,
}

static WORKER: OnceLock<SyncSender<Query>> = OnceLock::new();

fn control_kind(id: i32) -> Option<&'static str> {
    match id {
        50000 => Some("Button"),
        50002 => Some("CheckBox"),
        50003 => Some("ComboBox"),
        50004 => Some("Edit"),
        50005 => Some("Link"),
        50007 => Some("ListItem"),
        50011 => Some("MenuItem"),
        50013 => Some("Radio"),
        50019 => Some("Tab"),
        50024 => Some("TreeItem"),
        50031 => Some("SplitButton"),
        _ => None,
    }
}

fn clean_name(raw: &str) -> String {
    let compact: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = compact.trim();
    match trimmed.char_indices().nth(32) {
        Some((i, _)) => format!("{}…", trimmed[..i].trim_end()),
        None => trimmed.to_string(),
    }
}

fn walk_foreground(auto: &IUIAutomation, hwnd: HWND, frame_rect: Rect, masked: &[Rect]) -> Vec<ControlHint> {
    let mut out: Vec<ControlHint> = Vec::with_capacity(MAX_CONTROLS);
    let Ok(root) = (unsafe { auto.ElementFromHandle(hwnd) }) else { return out };
    let Ok(walker) = (unsafe { auto.ControlViewWalker() }) else { return out };

    let deadline = Instant::now() + WALK_BUDGET;
    let mut queue: VecDeque<(IUIAutomationElement, usize)> = VecDeque::new();
    queue.push_back((root, 0));
    let mut visited = 0usize;

    while let Some((elem, depth)) = queue.pop_front() {
        if out.len() >= MAX_CONTROLS || visited >= MAX_VISITED || Instant::now() >= deadline {
            break;
        }
        visited += 1;

        if depth > 0 {
            let ct = unsafe { elem.CurrentControlType() }.map(|c| c.0).unwrap_or(0);
            if let Some(kind) = control_kind(ct) {
                let offscreen = unsafe { elem.CurrentIsOffscreen() }.map(|b| b.as_bool()).unwrap_or(false);
                let enabled = unsafe { elem.CurrentIsEnabled() }.map(|b| b.as_bool()).unwrap_or(true);
                if !offscreen && enabled && let Ok(r) = unsafe { elem.CurrentBoundingRectangle() } {
                    let (w, h) = (r.right - r.left, r.bottom - r.top);
                    let cx = (r.left + r.right) / 2;
                    let cy = (r.top + r.bottom) / 2;
                    let inside = frame_rect.contains(cx, cy) && !masked.iter().any(|m| m.contains(cx, cy));
                    let sane_size = (8..=1600).contains(&w) && (8..=400).contains(&h);
                    if inside && sane_size {
                        let raw_name = unsafe { elem.CurrentName() }.map(|b| String::from_utf16_lossy(&b)).unwrap_or_default();
                        let mut name = clean_name(&raw_name);
                        if name.is_empty() && matches!(kind, "Edit" | "ComboBox") {
                            name = "input".into();
                        }
                        if !name.is_empty() {
                            let dup = out.iter().any(|c| {
                                c.name == name && (c.center.0 - cx).abs() <= 6 && (c.center.1 - cy).abs() <= 6
                            });
                            if !dup {
                                out.push(ControlHint { kind, name, center: (cx, cy) });
                            }
                        }
                    }
                }
            }
        }

        if depth < MAX_DEPTH && let Ok(mut child) = unsafe { walker.GetFirstChildElement(&elem) } {
            let mut siblings = 0usize;
            loop {
                queue.push_back((child.clone(), depth + 1));
                siblings += 1;
                if siblings >= 40 || Instant::now() >= deadline {
                    break;
                }
                match unsafe { walker.GetNextSiblingElement(&child) } {
                    Ok(next) => child = next,
                    Err(_) => break,
                }
            }
        }
    }
    out
}

fn worker_tx() -> &'static SyncSender<Query> {
    WORKER.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel::<Query>(2);
        let _ = std::thread::Builder::new().name("sayhand-uia".into()).spawn(move || unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let auto: Option<IUIAutomation> = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok();
            while let Ok(q) = rx.recv() {
                let controls = if let Some(a) = &auto {
                    walk_foreground(a, HWND(q.hwnd_raw as *mut _), q.frame_rect, &q.masked)
                } else {
                    vec![]
                };
                let _ = q.reply.try_send(controls);
            }
            CoUninitialize();
        });
        tx
    })
}

/// Format extracted controls in the model's screenshot coordinate space.
pub fn format_hints(controls: &[ControlHint], frame: &Frame, sent: (u32, u32)) -> String {
    if controls.is_empty() {
        return String::new();
    }
    let mut s = String::from("\nForeground window UI controls (exact clickable centers on this screenshot; prefer these coordinates when matching your target):");
    for c in controls {
        let (sx, sy) = frame.from_desktop(c.center.0 as f32, c.center.1 as f32, sent);
        s += &format!("\n- {} {:?} @({sx}, {sy})", c.kind, c.name);
    }
    s
}

/// Collect foreground UIA control hints for `frame`, skipping any control inside `masked_rects`.
/// Returns an empty string immediately if disabled, privacy-blocked, or if UIA takes longer than 55 ms.
pub fn foreground_hints(frame: &Frame, sent: (u32, u32), masked_rects: &[Rect]) -> (String, usize) {
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.0.is_null() {
        return (String::new(), 0);
    }
    let frame_rect = Rect { x0: frame.x, y0: frame.y, x1: frame.x + frame.w as i32, y1: frame.y + frame.h as i32 };
    let (rtx, rrx) = mpsc::sync_channel(1);
    let q = Query { hwnd_raw: hwnd.0 as isize, frame_rect, masked: masked_rects.to_vec(), reply: rtx };
    if worker_tx().try_send(q).is_err() {
        return (String::new(), 0);
    }
    match rrx.recv_timeout(CALL_TIMEOUT) {
        Ok(controls) if !controls.is_empty() => {
            let n = controls.len();
            (format_hints(&controls, frame, sent), n)
        }
        _ => (String::new(), 0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_controls_into_screenshot_coordinates() {
        let f = Frame::new(2560, 1440, vec![0; 4]);
        let controls = vec![
            ControlHint { kind: "Button", name: "发送".into(), center: (1280, 720) },
            ControlHint { kind: "Edit", name: "搜索".into(), center: (640, 360) },
        ];
        let text = format_hints(&controls, &f, (1280, 720));
        assert!(text.contains("Button \"发送\" @(640, 360)"), "{text}");
        assert!(text.contains("Edit \"搜索\" @(320, 180)"), "{text}");
    }

    #[test]
    fn cleans_and_truncates_control_names() {
        assert_eq!(clean_name("  打开   设置\n菜单  "), "打开 设置 菜单");
        let long = "a".repeat(50);
        let c = clean_name(&long);
        assert!(c.ends_with('…') && c.chars().count() <= 33, "{c}");
    }
}
