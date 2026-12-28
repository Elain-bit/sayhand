//! Local privacy auto-masking: blacks out sensitive desktop windows (password managers, payment dialogs,
//! banking apps) in BGRA frames before JPEG encoding so sensitive content never leaves the machine.
use crate::frame::{Frame, Rect};
use std::sync::Arc;
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, RECT};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GWL_EXSTYLE, GetWindowLongW, GetWindowRect, GetWindowTextW, GetWindowThreadProcessId,
    IsIconic, IsWindowVisible, WS_EX_LAYERED, WS_EX_TRANSPARENT,
};
use windows::core::{BOOL, PWSTR};

const FILL_BGRA: [u8; 4] = [22, 18, 18, 255];
const BORDER_BGRA: [u8; 4] = [96, 90, 90, 255];
const BORDER_PX: usize = 2;

fn matches_any(title_lower: &str, exe_lower: &str, patterns: &[String]) -> bool {
    patterns.iter().any(|p| (!title_lower.is_empty() && title_lower.contains(p.as_str())) || (!exe_lower.is_empty() && exe_lower.contains(p.as_str())))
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

struct EnumCtx<'a> {
    own_pid: u32,
    patterns: &'a [String],
    rects: Vec<Rect>,
}

unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let ctx = unsafe { &mut *(lparam.0 as *mut EnumCtx<'_>) };
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return BOOL(1);
        }
        let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        // Skip click-through layered overlays (such as our own HUD / annotations).
        if ex & WS_EX_LAYERED.0 != 0 && ex & WS_EX_TRANSPARENT.0 != 0 {
            return BOOL(1);
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 || pid == ctx.own_pid {
            return BOOL(1);
        }
        let mut r = RECT::default();
        if GetWindowRect(hwnd, &mut r).is_err() || r.right - r.left < 16 || r.bottom - r.top < 16 {
            return BOOL(1);
        }
        let mut title_buf = [0u16; 256];
        let n = GetWindowTextW(hwnd, &mut title_buf);
        let title = String::from_utf16_lossy(&title_buf[..n.max(0) as usize]).to_lowercase();
        let exe = exe_name_lower(pid);
        if matches_any(&title, &exe, ctx.patterns) {
            ctx.rects.push(Rect { x0: r.left, y0: r.top, x1: r.right, y1: r.bottom });
        }
    }
    BOOL(1)
}

fn find_sensitive_rects(patterns: &[String]) -> Vec<Rect> {
    let lowered: Vec<String> = patterns.iter().map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty()).collect();
    if lowered.is_empty() {
        return vec![];
    }
    let mut ctx = EnumCtx { own_pid: std::process::id(), patterns: &lowered, rects: vec![] };
    unsafe {
        let _ = EnumWindows(Some(enum_proc), LPARAM((&raw mut ctx) as isize));
    }
    ctx.rects
}

/// Apply black privacy boxes to any desktop `rects` intersecting `frame`.
/// Zero-copy when nothing intersects.
pub fn apply_masks(frame: &Arc<Frame>, rects: &[Rect]) -> (Arc<Frame>, usize) {
    let (fx0, fy0) = (frame.x, frame.y);
    let (fw, fh) = (frame.w as i32, frame.h as i32);
    let (fx1, fy1) = (fx0 + fw, fy0 + fh);

    let local: Vec<(usize, usize, usize, usize)> = rects
        .iter()
        .filter_map(|r| {
            let x0 = r.x0.max(fx0) - fx0;
            let y0 = r.y0.max(fy0) - fy0;
            let x1 = r.x1.min(fx1) - fx0;
            let y1 = r.y1.min(fy1) - fy0;
            (x1 > x0 && y1 > y0).then_some((x0 as usize, y0 as usize, x1 as usize, y1 as usize))
        })
        .collect();

    if local.is_empty() {
        return (frame.clone(), 0);
    }

    let stride = frame.w as usize;
    let mut bgra = frame.bgra.clone();
    for &(x0, y0, x1, y1) in &local {
        for y in y0..y1 {
            let row = y * stride;
            let is_y_border = y < y0 + BORDER_PX || y + BORDER_PX >= y1;
            for x in x0..x1 {
                let is_border = is_y_border || x < x0 + BORDER_PX || x + BORDER_PX >= x1;
                let px = &mut bgra[(row + x) * 4..][..4];
                px.copy_from_slice(if is_border { &BORDER_BGRA } else { &FILL_BGRA });
            }
        }
    }

    let masked = Frame { w: frame.w, h: frame.h, bgra, x: frame.x, y: frame.y, display: frame.display, at: frame.at };
    (Arc::new(masked), local.len())
}

/// Scan visible Windows top-level windows against `patterns` and mask any matching regions out of `frame`.
/// Returns `(frame_for_upload, matched_desktop_rects)`.
pub fn mask_frame_rects(frame: &Arc<Frame>, patterns: &[String]) -> (Arc<Frame>, Vec<Rect>) {
    if patterns.is_empty() {
        return (frame.clone(), vec![]);
    }
    let rects = find_sensitive_rects(patterns);
    let (out, count) = apply_masks(frame, &rects);
    if count == 0 { (out, vec![]) } else { (out, rects) }
}

/// Scan visible Windows top-level windows against `patterns` and mask any matching regions out of `frame`.
/// Returns `(frame_for_upload, masked_window_count)`.
#[allow(dead_code)]
pub fn mask_frame(frame: &Arc<Frame>, patterns: &[String]) -> (Arc<Frame>, usize) {
    let (out, rects) = mask_frame_rects(frame, patterns);
    (out, rects.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn sample_frame(x: i32, y: i32, w: u32, h: u32, fill: [u8; 4]) -> Arc<Frame> {
        let mut bgra = vec![0u8; (w * h * 4) as usize];
        for px in bgra.chunks_exact_mut(4) {
            px.copy_from_slice(&fill);
        }
        Arc::new(Frame { w, h, bgra, x, y, display: 0, at: Instant::now() })
    }

    #[test]
    fn matches_title_and_exe_case_insensitively() {
        let pats = vec!["1password".into(), "支付宝".into(), "keepass".into()];
        assert!(matches_any("1password - vault", "1password.exe", &pats));
        assert!(matches_any("我的支付宝收银台", "chrome.exe", &pats));
        assert!(matches_any("untitled", "keepassxc.exe", &pats));
        assert!(!matches_any("记事本", "notepad.exe", &pats));
    }

    #[test]
    fn masks_only_overlapping_region_and_leaves_outside_intact() {
        let orig = [200, 150, 100, 255];
        let frame = sample_frame(100, 50, 40, 30, orig);
        // Partially overlapping top-left + fully outside rect on another monitor.
        let rects = [
            Rect { x0: 90, y0: 40, x1: 120, y1: 65 },
            Rect { x0: 500, y0: 500, x1: 600, y1: 600 },
        ];
        let (masked, count) = apply_masks(&frame, &rects);
        assert_eq!(count, 1);
        assert!(!Arc::ptr_eq(&frame, &masked));
        let px = |x: usize, y: usize| -> [u8; 4] { masked.bgra[(y * 40 + x) * 4..][..4].try_into().unwrap() };
        assert_eq!(px(0, 0), BORDER_BGRA, "border pixel");
        assert_eq!(px(5, 5), FILL_BGRA, "masked interior");
        assert_eq!(px(25, 20), orig, "outside masked rect stays untouched");
    }

    #[test]
    fn returns_original_arc_when_no_overlap() {
        let frame = sample_frame(0, 0, 20, 20, [10, 20, 30, 255]);
        let (out, count) = apply_masks(&frame, &[Rect { x0: 100, y0: 100, x1: 200, y1: 200 }]);
        assert_eq!(count, 0);
        assert!(Arc::ptr_eq(&frame, &out));
    }
}
