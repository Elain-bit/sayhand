//! The assistant's own mouse pointer: a small window that clicks pass through, that never takes the focus,
//! and that is left out of screen captures so neither the model nor our own comparisons see it. It is there only while there is something
//! to click, and leaves the screen over its edge. At the top of the screen a bar says what is going on, with a button that stops it.
use crate::skydive_hud::SkydivePill;
use anyhow::{Context, Result};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;

static ALLOW_RECORDING: AtomicBool = AtomicBool::new(false);

pub fn set_allow_recording(allow: bool) {
    ALLOW_RECORDING.store(allow, Ordering::Relaxed);
}

pub fn allow_recording() -> bool {
    ALLOW_RECORDING.load(Ordering::Relaxed)
}

/// Apply `WDA_EXCLUDEFROMCAPTURE` unless `allow_recording` is enabled (which avoids
/// triggering NVIDIA App / ShadowPlay's "protected application is blocking recording" guard).
pub fn apply_capture_affinity(hwnd: HWND) -> Result<()> {
    let flag = if allow_recording() { WDA_NONE } else { WDA_EXCLUDEFROMCAPTURE };
    unsafe { SetWindowDisplayAffinity(hwnd, flag)? };
    Ok(())
}

pub trait Pointer: Send + Sync {
    fn at(&self, x: i32, y: i32);
    /// Show that something is being clicked here.
    fn press(&self);
    /// Nothing to do for now: it goes.
    fn leave(&self) {}
    /// What stands at the top of the screen; None: nothing.
    fn bar(&self, _: Option<Bar>) {}
    /// Live microphone amplitude (0.0 to 1.0) for the waveform.
    fn level(&self, _: f32) {}
}

/// Visual state of the floating waveform.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum HudMood {
    Connecting,
    #[default]
    Listening,
    Working,
    Confirm,
    Paused,
    Muted,
}

/// Visual skin of the floating HUD icon.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
#[repr(u8)]
pub enum HudSkin {
    #[default]
    Wave = 0,
    #[serde(alias = "cloud")]
    Aurora = 1,
}

impl HudSkin {
    pub fn from_u8(v: u8) -> Self {
        if v == 1 { Self::Aurora } else { Self::Wave }
    }

    pub fn from_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "aurora" | "cloud" => Self::Aurora,
            _ => Self::Wave,
        }
    }
}

/// Expandable hover status card data shown beneath the floating HUD pill.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HudCard {
    pub heard: String,
    pub steps: Vec<String>,
    pub stats: String,
}

/// What stands in the middle of the upper edge of a screen.
#[derive(Clone, Debug, PartialEq)]
pub struct Bar {
    pub text: String,
    /// With a button that stops everything.
    pub stop: bool,
    /// The screen: x, y, width, height; and its scaling.
    pub screen: [i32; 4],
    pub scale: f32,
    pub mood: HudMood,
    pub idle: bool,
    pub hud: crate::voice_prefs::Hud,
    pub skin: HudSkin,
    pub card: HudCard,
}

/// Where the stop button is (x0, y0, x1, y1 on the desktop) while there is one. The bar lets clicks through,
/// so it is the mouse hook that finds out whether the user means it.
#[derive(Clone, Default)]
pub struct StopButton(Arc<Mutex<HudInput>>);

#[derive(Default)]
struct HudInput {
    stop: Option<[i32; 4]>,
    confirm: Option<[i32; 4]>,
    icon: Option<(i32, i32, i32)>,
    bounds: Option<[i32; 4]>,
    offset: Option<(i32, i32)>,
    grab_origin: Option<(i32, i32)>,
    dragged: bool,
    center: Option<(i32, i32)>,
    relative: Option<[f64; 2]>,
    position_file: Option<PathBuf>,
}

impl StopButton {
    pub fn with_position(path: PathBuf) -> Self {
        let relative = match std::fs::read(&path) {
            Ok(bytes) => match serde_json::from_slice::<Option<[f64; 2]>>(&bytes) {
                Ok(value) => value.filter(|p| p.iter().all(|v| (0.0..=1.0).contains(v))),
                // Leave unrecognized files alone. Dragging still works in memory.
                Err(_) => return Self::default(),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(_) => return Self::default(),
        };
        Self(Arc::new(Mutex::new(HudInput { relative, position_file: Some(path), ..Default::default() })))
    }

    /// Restore top center even if the overlay is currently hidden.
    pub fn reset_position(&self) {
        let mut s = self.0.lock().unwrap();
        s.center = None;
        s.offset = None;
        s.relative = None;
        let path = s.position_file.clone();
        drop(s);
        if let Some(path) = path && path.is_file() {
            let _ = std::fs::write(path, "null");
        }
    }

    pub fn dragging(&self) -> bool {
        self.0.lock().unwrap().offset.is_some()
    }

    pub fn icon(&self, icon: Option<(i32, i32, i32)>) {
        self.icon_on(icon, None);
    }

    pub fn icon_on(&self, icon: Option<(i32, i32, i32)>, bounds: Option<[i32; 4]>) {
        let mut state = self.0.lock().unwrap();
        state.icon = icon;
        state.bounds = bounds;
        if icon.is_none() {
            state.offset = None;
            state.grab_origin = None;
            state.dragged = false;
        }
    }

    /// Called by the renderer, never the mouse hook. Save just once when
    /// released, relative to the active display so a monitor change is safe.
    pub fn center_on(&self, [x, y, w, h]: [i32; 4]) -> Option<(i32, i32)> {
        if w <= 0 || h <= 0 { return None; }
        let mut s = self.0.lock().unwrap();
        if s.offset.is_some() && s.center.is_some() {
            return s.center;
        }
        if let Some((cx, cy)) = s.center.take() {
            let px = ((f64::from(cx) - f64::from(x)) / f64::from(w)).clamp(0., 1.);
            let py = ((f64::from(cy) - f64::from(y)) / f64::from(h)).clamp(0., 1.);
            s.relative = Some([px, py]);
            let path = s.position_file.clone();
            drop(s);
            if let Some(path) = path {
                let _ = std::fs::write(path, format!("[{px},{py}]"));
            }
            return Some((cx, cy));
        }
        s.relative.map(|[px, py]| (x + (px * f64::from(w)).round() as i32, y + (py * f64::from(h)).round() as i32))
    }

    fn hit_icon(state: &HudInput, (x, y): (i32, i32)) -> Option<(i32, i32)> {
        let (cx, cy, r) = state.icon?;
        if state.bounds.is_some_and(|[l, t, w, h]| !(l..l + w).contains(&x) || !(t..t + h).contains(&y)) {
            return None;
        }
        let (dx, dy) = (x - cx, y - cy);
        if dx.abs() > r || dy.abs() > r {
            return None;
        }
        let corner = r / 2;
        if ((dx.abs() - corner).max(0) as f32).hypot((dy.abs() - corner).max(0) as f32) > (r - corner) as f32 {
            return None;
        }
        Some((dx, dy))
    }

    /// True if `(x, y)` lies on the visible floating HUD icon (used for right-click silent input).
    pub fn over_icon(&self, pt: (i32, i32)) -> bool {
        let state = self.0.lock().unwrap();
        Self::hit_icon(&state, pt).is_some()
    }

    /// Current desktop center of the floating HUD icon, if visible.
    pub fn icon_center(&self) -> Option<(i32, i32)> {
        self.0.lock().unwrap().icon.map(|(cx, cy, _)| (cx, cy))
    }

    pub fn grab(&self, pt: (i32, i32)) -> bool {
        let mut state = self.0.lock().unwrap();
        let Some(offset) = Self::hit_icon(&state, pt) else { return false };
        state.offset = Some(offset);
        state.grab_origin = Some(pt);
        state.dragged = false;
        true
    }

    /// Update an in-progress drag. When `release` is true, returns `true` if the gesture was a clean tap (moved <= 4px).
    pub fn drag(&self, (x, y): (i32, i32), release: bool) -> bool {
        let mut state = self.0.lock().unwrap();
        let Some((dx, dy)) = state.offset else { return false };
        if let Some((ox, oy)) = state.grab_origin
            && ((x - ox).abs() > 4 || (y - oy).abs() > 4)
        {
            state.dragged = true;
        }
        if state.dragged {
            state.center = Some((x - dx, y - dy));
        }
        if release {
            let was_tap = !state.dragged;
            state.offset = None;
            state.grab_origin = None;
            state.dragged = false;
            return was_tap;
        }
        false
    }

    pub fn set(&self, area: Option<[i32; 4]>) {
        self.0.lock().unwrap().stop = area;
    }

    pub fn at(&self, x: i32, y: i32) -> bool {
        self.0.lock().unwrap().stop.is_some_and(|[x0, y0, x1, y1]| (x0..x1).contains(&x) && (y0..y1).contains(&y))
    }

    pub fn set_confirm(&self, area: Option<[i32; 4]>) {
        self.0.lock().unwrap().confirm = area;
    }

    pub fn confirm_at(&self, x: i32, y: i32) -> bool {
        self.0.lock().unwrap().confirm.is_some_and(|[x0, y0, x1, y1]| (x0..x1).contains(&x) && (y0..y1).contains(&y))
    }
}

/// For the pretend desktop.
pub struct NoPointer;

impl Pointer for NoPointer {
    fn at(&self, _: i32, _: i32) {}
    fn press(&self) {}
}

/// Our pointer and where it is, shared by the executor and by the drawing thread, which carries marks around with it.
#[derive(Clone)]
pub struct Tip {
    pointer: Arc<dyn Pointer>,
    /// So long after the last thing it did it goes by itself.
    rest: Duration,
    now: Arc<Mutex<Place>>,
}

#[derive(Default)]
struct Place {
    at: Option<(i32, i32)>,
    since: Option<Instant>,
}

impl Default for Tip {
    fn default() -> Self {
        Self::new(NoPointer, Duration::MAX)
    }
}

impl Tip {
    pub fn new(p: impl Pointer + 'static, rest: Duration) -> Self {
        Self { pointer: Arc::new(p), rest, now: Arc::default() }
    }

    /// None while it is not on the screen.
    pub fn get(&self) -> Option<(i32, i32)> {
        let n = self.now.lock().unwrap();
        n.at.filter(|_| n.since.is_some_and(|t| t.elapsed() < self.rest))
    }

    /// Where it was last, also if it has left the screen since.
    pub fn last(&self) -> Option<(i32, i32)> {
        self.now.lock().unwrap().at
    }

    pub fn at(&self, x: i32, y: i32) {
        *self.now.lock().unwrap() = Place { at: Some((x, y)), since: Some(Instant::now()) };
        self.pointer.at(x, y);
    }

    pub fn press(&self) {
        self.pointer.press();
    }

    pub fn leave(&self) {
        self.now.lock().unwrap().since = None;
        self.pointer.leave();
    }

    pub fn bar(&self, b: Option<Bar>) {
        self.pointer.bar(b);
    }

    pub fn level(&self, v: f32) {
        self.pointer.level(v);
    }
}

/// Where the pointer comes in from on its way to a point of a screen (x0, y0, x1, y1): over the nearest edge, but from no further than this,
/// or a click would take longer.
pub fn way_in(to: (i32, i32), on: [i32; 4]) -> (i32, i32) {
    const FAR: i32 = 420;
    let (edge, d) = nearest_edge(to, on);
    let d = d.min(FAR);
    (to.0 + edge.0 * d, to.1 + edge.1 * d)
}

/// The direction of the nearest edge, and how far it is.
fn nearest_edge(at: (i32, i32), on: [i32; 4]) -> ((i32, i32), i32) {
    let all = [((-1, 0), at.0 - on[0]), ((0, -1), at.1 - on[1]), ((1, 0), on[2] - at.0), ((0, 1), on[3] - at.1)];
    let (e, d) = all.into_iter().min_by_key(|e| e.1).expect("four of them");
    (e, d.max(0))
}

enum Cmd {
    At(i32, i32),
    Press,
    Leave,
    Bar(Option<Bar>),
}

pub struct Overlay {
    tx: Sender<Cmd>,
    level: Arc<AtomicU32>,
}

impl Pointer for Overlay {
    fn at(&self, x: i32, y: i32) {
        let _ = self.tx.send(Cmd::At(x, y));
    }
    fn press(&self) {
        let _ = self.tx.send(Cmd::Press);
    }
    fn leave(&self) {
        let _ = self.tx.send(Cmd::Leave);
    }
    fn bar(&self, b: Option<Bar>) {
        let _ = self.tx.send(Cmd::Bar(b));
    }
    fn level(&self, v: f32) {
        self.level.store(v.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
    }
}

const RIPPLE: Duration = Duration::from_millis(260);
/// So long it takes to the edge of the screen.
const LEAVING: Duration = Duration::from_millis(380);

/// The arrow in a square of 1 by 1, its tip at 0, 0.
const ARROW: [(f32, f32); 4] = [(0.0, 0.0), (0.94, 0.4), (0.53, 0.53), (0.4, 0.94)];
/// One quiet color, dark with a light edge: the user's own pointer is the other way round.
const FILL: [f32; 3] = [58.0, 48.0, 44.0]; // as B G R

/// Free space around the arrow for the ring of a click, as a part of its size.
const AROUND: f32 = 0.7;

/// Distance from `p` to the edge of a polygon, negative inside.
fn distance(p: (f32, f32), poly: &[(f32, f32)]) -> f32 {
    let (mut d, mut inside) = (f32::MAX, false);
    for i in 0..poly.len() {
        let (a, b) = (poly[i], poly[(i + 1) % poly.len()]);
        let (e, v) = ((b.0 - a.0, b.1 - a.1), (p.0 - a.0, p.1 - a.1));
        let t = ((v.0 * e.0 + v.1 * e.1) / (e.0 * e.0 + e.1 * e.1)).clamp(0.0, 1.0);
        d = d.min((v.0 - e.0 * t).hypot(v.1 - e.1 * t));
        if (a.1 > p.1) != (b.1 > p.1) && p.0 < (b.0 - a.0) * (p.1 - a.1) / (b.1 - a.1) + a.0 {
            inside = !inside;
        }
    }
    if inside { -d } else { d }
}

/// Side of the picture for an arrow of this size, and where its tip is.
fn sides(size: f32) -> (usize, f32) {
    let tip = (size * AROUND).ceil() + 2.0;
    ((tip * 2.0 + size).ceil() as usize, tip)
}

/// Premultiplied BGRA picture of an arrow so many pixels high. `ripple` runs from 0 to 1 after a click.
fn draw(size: f32, ripple: Option<f32>) -> Vec<u8> {
    let (side, tip) = sides(size);
    let grow = size * if ripple.is_some_and(|r| r < 0.5) { 0.88 } else { 1.0 };
    let arrow = ARROW.map(|(x, y)| (x * grow, y * grow));
    let line = (size / 16.0).max(1.0);
    let mut out = vec![0; side * side * 4];
    for (i, px) in out.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let p = ((i % side) as f32 + 0.5 - tip, (i / side) as f32 + 0.5 - tip);
        // one pixel wide soft edges
        let cover = |d: f32| (0.5 - d).clamp(0.0, 1.0);
        let d = distance(p, &arrow);
        let (fill, edge) = (cover(d), cover(d - line));
        let ring = ripple.map_or(0.0, |r| cover((p.0.hypot(p.1) - size * (0.15 + 0.5 * r)).abs() - line * 0.6) * (1.0 - r) * 0.7);
        for (c, v) in FILL.iter().enumerate() {
            let arrow = 255.0 * (edge - edge * fill) + v * fill;
            px[c] = (arrow + v * ring * (1.0 - edge)).round() as u8;
        }
        px[3] = (255.0 * (edge + ring * (1.0 - edge))).round() as u8;
    }
    out
}

extern "system" fn proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe { DefWindowProcW(h, m, w, l) }
}

struct Window {
    hwnd: HWND,
    dc: HDC,
    bitmap: HBITMAP,
    bits: *mut u8,
    /// Of the arrow at 100 % scaling, and the scaling it is drawn for.
    base: u32,
    scale: f32,
    /// Of the arrow in pixels; of the whole picture; and where the tip is in it.
    size: f32,
    side: usize,
    tip: f32,
    at: (i32, i32),
}

impl Window {
    fn new(base: u32, scale: f32) -> Result<Self> {
        unsafe {
            let module = GetModuleHandleW(None)?;
            let class = w!("sayhand pointer");
            // registering twice is harmless
            RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(proc), hInstance: module.into(), lpszClassName: class, ..Default::default() });
            let ex = WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW;
            let hwnd = CreateWindowExW(ex, class, w!("sayhand pointer"), WS_POPUP, 0, 0, 0, 0, None, None, Some(module.into()), None)?;
            // without this the pointer would only be a small visible object in our screenshots, so a refusal is no problem
            let _ = apply_capture_affinity(hwnd);
            let size = base as f32 * scale;
            let (side, tip) = sides(size);
            let head = BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: side as i32,
                biHeight: -(side as i32),
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            };
            let dc = CreateCompatibleDC(None);
            let mut bits = std::ptr::null_mut();
            let bitmap = CreateDIBSection(Some(dc), &BITMAPINFO { bmiHeader: head, ..Default::default() }, DIB_RGB_COLORS, &mut bits, None, 0)?;
            SelectObject(dc, bitmap.into());
            Ok(Self { hwnd, dc, bitmap, bits: bits.cast(), base, scale, size, side, tip, at: (0, 0) })
        }
    }

    fn corner(&self) -> POINT {
        POINT { x: self.at.0 - self.tip as i32, y: self.at.1 - self.tip as i32 }
    }

    /// `alpha`: 0 to 1, how much of it is to be seen.
    fn paint(&self, ripple: Option<f32>, alpha: f32) -> Result<()> {
        let px = draw(self.size, ripple);
        let size = SIZE { cx: self.side as i32, cy: self.side as i32 };
        let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: (255.0 * alpha.clamp(0.0, 1.0)) as u8, AlphaFormat: AC_SRC_ALPHA as u8 };
        unsafe {
            std::ptr::copy_nonoverlapping(px.as_ptr(), self.bits, px.len());
            UpdateLayeredWindow(self.hwnd, None, Some(&self.corner()), Some(&size), Some(self.dc), Some(&POINT::default()), COLORREF(0), Some(&blend), ULW_ALPHA)?;
        }
        Ok(())
    }

    fn place(&self, show: bool) {
        let p = self.corner();
        let f = SWP_NOSIZE | SWP_NOACTIVATE | if show { SWP_SHOWWINDOW } else { SWP_NOZORDER };
        let _ = unsafe { SetWindowPos(self.hwnd, Some(HWND_TOPMOST), p.x, p.y, 0, 0, f) };
    }

    fn hide(&self) {
        let _ = unsafe { ShowWindow(self.hwnd, SW_HIDE) };
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
            let _ = DeleteDC(self.dc);
            let _ = DeleteObject(self.bitmap.into());
        }
    }
}

/// The display with this point on it.
fn display(at: (i32, i32)) -> [i32; 4] {
    let mut i = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    let _ = unsafe { GetMonitorInfoW(MonitorFromPoint(POINT { x: at.0, y: at.1 }, MONITOR_DEFAULTTONEAREST), &mut i) };
    [i.rcMonitor.left, i.rcMonitor.top, i.rcMonitor.right, i.rcMonitor.bottom]
}

/// The scaling of the display with this point on it.
fn scaling(at: (i32, i32)) -> f32 {
    let (mut x, mut y) = (96, 96);
    let _ = unsafe { GetDpiForMonitor(MonitorFromPoint(POINT { x: at.0, y: at.1 }, MONITOR_DEFAULTTONEAREST), MDT_EFFECTIVE_DPI, &mut x, &mut y) };
    x as f32 / 96.0
}

/// On its way out: since when, from where, and to where.
struct Leaving(Instant, (i32, i32), (i32, i32));

impl Leaving {
    fn new(at: (i32, i32), size: f32) -> Self {
        let (e, d) = nearest_edge(at, display(at));
        let d = d + size.ceil() as i32 + 4;
        Self(Instant::now(), at, (at.0 + e.0 * d, at.1 + e.1 * d))
    }

    /// How far along, 0 to 1, and where that is. It starts slowly, as if it were let go.
    fn now(&self) -> (f32, (i32, i32)) {
        let t = (self.0.elapsed().as_secs_f32() / LEAVING.as_secs_f32()).min(1.0);
        let (s, a, b) = (t * t, self.1, self.2);
        (t, (a.0 + ((b.0 - a.0) as f32 * s) as i32, a.1 + ((b.1 - a.1) as f32 * s) as i32))
    }
}

fn serve(mut w: Window, mut pill: Option<SkydivePill>, stop: StopButton, rest: Duration, rx: Receiver<Cmd>, level_bits: Arc<AtomicU32>) {
    let (mut shown, mut busy, mut ripple, mut leaving) = (false, Instant::now(), None::<Instant>, None::<Leaving>);
    let (mut cur_bar, mut phase, mut smooth_lvl, mut last_anim) = (None::<Bar>, 0.35f32, 0.0f32, Instant::now());
    loop {
        let wait = if ripple.is_some() || leaving.is_some() {
            10
        } else if cur_bar.is_some() {
            33
        } else if shown {
            100
        } else {
            400
        };
        let mut next = match rx.recv_timeout(Duration::from_millis(wait)) {
            Ok(c) => Some(c),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        let (mut moved, mut leave, mut bar_changed) = (false, false, false);
        while let Some(c) = next {
            match c {
                Cmd::At(x, y) => {
                    busy = Instant::now();
                    if leaving.take().is_some() {
                        shown = false; // it may be half gone already
                    }
                    (w.at, moved, leave) = ((x, y), true, false);
                }
                Cmd::Press => {
                    busy = Instant::now();
                    ripple = Some(busy);
                }
                Cmd::Leave => leave = true,
                Cmd::Bar(b) => {
                    cur_bar = b;
                    bar_changed = true;
                }
            }
            next = rx.try_recv().ok();
        }
        let mut m = MSG::default();
        while unsafe { PeekMessageW(&mut m, None, 0, 0, PM_REMOVE) }.as_bool() {
            unsafe { DispatchMessageW(&m) };
        }
        if let Some(p) = &mut pill {
            if cur_bar.is_some() {
                let dt = last_anim.elapsed().as_secs_f32().min(0.1);
                if bar_changed || dt >= 0.03 {
                    last_anim = Instant::now();
                    let raw = f32::from_bits(level_bits.load(Ordering::Relaxed));
                    // Keep the waveform visible for quiet voices.
                    let target = (raw * 4.5).clamp(0.0, 1.0);
                    smooth_lvl = smooth_lvl * 0.72 + target * 0.28;
                    let speed = match cur_bar.as_ref().map(|b| b.mood) {
                        Some(HudMood::Working | HudMood::Connecting) => 1.5,
                        Some(HudMood::Paused | HudMood::Muted) => 0.25,
                        _ => 0.65 + smooth_lvl * 1.1,
                    };
                    phase = (phase + dt * speed) % std::f32::consts::TAU;
                    stop.set(p.put(cur_bar.as_ref(), phase, smooth_lvl));
                }
            } else if bar_changed {
                stop.set(p.put(None, phase, 0.0));
            }
        }
        if moved {
            // displays may have different scalings
            let scale = scaling(w.at);
            if scale != w.scale && let Ok(new) = Window::new(w.base, scale) {
                (w, shown) = (Window { at: w.at, ..new }, false);
            }
            if !shown {
                let _ = w.paint(None, 1.0);
            }
            w.place(!shown);
            shown = true;
        }
        let r = ripple.map(|t| t.elapsed().as_secs_f32() / RIPPLE.as_secs_f32());
        if let Some(r) = r {
            ripple = ripple.filter(|_| r < 1.0);
        }
        if shown && leaving.is_none() && (leave || busy.elapsed() > rest) {
            leaving = Some(Leaving::new(w.at, w.size));
        }
        if let Some(l) = &leaving {
            let (t, at) = l.now();
            w.at = at;
            // gone for the eye before it is over the edge, where another screen may begin
            let _ = w.paint(r.filter(|r| *r < 1.0), (1.0 - t) * 2.5);
            if t >= 1.0 {
                w.hide();
                (shown, leaving) = (false, None);
            }
        } else if let Some(r) = r {
            let _ = w.paint((r < 1.0).then_some(r), 1.0);
        }
    }
}

impl Overlay {
    /// The window lives on its own thread until this value is dropped.
    /// `size`: of the pointer in pixels at 100 % scaling. `rest`: so long after the last thing it did it goes by itself.
    pub fn start(stop: StopButton, size: u32, rest: Duration) -> Result<Self> {
        let ((tx, rx), (up_tx, up)) = (channel(), channel());
        let level = Arc::new(AtomicU32::new(0));
        let l2 = level.clone();
        std::thread::spawn(move || match Window::new(size, scaling((0, 0))) {
            Ok(w) => {
                let _ = up_tx.send(Ok(()));
                serve(w, SkydivePill::new(stop.clone()).ok(), stop, rest, rx, l2)
            }
            Err(e) => drop(up_tx.send(Err(e))),
        });
        up.recv().context("光标窗口线程退出")??;
        Ok(Self { tx, level })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::StationsAndDesktops::*;

    #[test]
    fn waveform_position_follows_the_display_and_survives_restart() {
        let file = std::env::temp_dir().join(format!("sayhand-{}-position.json", u64::from_le_bytes(crate::wincrypt::random())));
        let s = StopButton::with_position(file.clone());
        let left = [-1920, 200, 1920, 1080];
        assert_eq!(s.center_on(left), None);
        s.icon(Some((-960, 240, 20)));
        assert!(s.grab((-955, 238)));
        s.drag((-475, 468), false);
        assert_eq!(s.center_on(left), Some((-480, 470)));
        assert!(!file.exists(), "no disk writes during a drag");
        s.drag((-475, 468), true);
        assert_eq!(s.center_on(left), Some((-480, 470)));
        let restored = StopButton::with_position(file.clone());
        assert_eq!(restored.center_on(left), Some((-480, 470)));
        assert_eq!(restored.center_on([0, 0, 2560, 1440]), Some((1920, 360)));
        restored.reset_position();
        assert_eq!(restored.center_on(left), None);
        assert_eq!(StopButton::with_position(file.clone()).center_on(left), None);
        std::fs::write(&file, "[1.2, 0.4]").unwrap();
        assert_eq!(StopButton::with_position(file.clone()).center_on(left), None);
        std::fs::write(&file, "unrecognized").unwrap();
        StopButton::with_position(file.clone()).reset_position();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "unrecognized");
        std::fs::remove_file(file).unwrap();
    }

    /// Runs on a desktop of its own, which is never shown, so nothing appears on the user's screen.
    #[test]
    fn window_floats_without_getting_in_the_way() {
        std::thread::spawn(|| unsafe {
            let d = CreateDesktopW(w!("sayhand-test"), None, None, DESKTOP_CONTROL_FLAGS(0), GENERIC_ALL.0, None).unwrap();
            SetThreadDesktop(d).unwrap();
            let mut w = Window::new(20, 1.0).unwrap();
            w.at = (300, 200);
            w.paint(None, 1.0).unwrap();
            w.place(true);
            let ex = GetWindowLongW(w.hwnd, GWL_EXSTYLE) as u32;
            for s in [WS_EX_LAYERED, WS_EX_TRANSPARENT, WS_EX_TOPMOST, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW] {
                assert_ne!(ex & s.0, 0, "{s:?}");
            }
            let mut r = RECT::default();
            GetWindowRect(w.hwnd, &mut r).unwrap();
            let c = w.corner();
            assert_eq!((r.left, r.top, r.right - r.left), (c.x, c.y, w.side as i32));
            assert!(IsWindowVisible(w.hwnd).as_bool());
            let mut a = 0;
            GetWindowDisplayAffinity(w.hwnd, &mut a).unwrap();
            assert_eq!(a, WDA_EXCLUDEFROMCAPTURE.0, "left out of screen captures");
            // clicks go through: the window under the tip is never ours
            assert_ne!(WindowFromPoint(POINT { x: 302, y: 202 }), w.hwnd);
            w.at = (900, 500);
            w.place(false);
            GetWindowRect(w.hwnd, &mut r).unwrap();
            assert_eq!(r.left, w.corner().x);
            w.hide();
            assert!(!IsWindowVisible(w.hwnd).as_bool());
        })
        .join()
        .unwrap();
    }

    #[test]
    fn it_leaves_over_the_nearest_edge_and_comes_back_from_there() {
        let on = [0, 0, 1920, 1080];
        assert_eq!(nearest_edge((1800, 500), on), ((1, 0), 120));
        assert_eq!(way_in((1800, 500), on), (1920, 500));
        assert_eq!(way_in((900, 60), on), (900, 0));
        assert_eq!(way_in((960, 540), on), (960, 120), "from the middle it is not brought in from far away");
        assert_eq!(way_in((-1000, 500), [-1920, 0, 0, 1080]), (-1000, 80), "a screen to the left");
        let tip = Tip::default();
        tip.at(5, 6);
        assert_eq!(tip.get(), Some((5, 6)));
        tip.leave();
        assert_eq!((tip.get(), tip.last()), (None, Some((5, 6))));
        let l = Leaving(Instant::now() - LEAVING, (10, 10), (-20, 10));
        assert_eq!(l.now(), (1.0, (-20, 10)));
    }

    #[test]
    fn picture() {
        let size = 40.0;
        let ((side, tip), p) = (sides(size), draw(size, None));
        let at = |x: f32, y: f32| p.as_chunks::<4>().0[(tip + y) as usize * side + (tip + x) as usize];
        let c = at(12.0, 12.0);
        assert!(c[3] == 255 && c[..3].iter().max().unwrap() - c[..3].iter().min().unwrap() < 20, "solid, and without a loud color: {c:?}");
        assert!(at(-1.0, 3.0)[..3].iter().all(|&v| v > 100), "light edge");
        assert_eq!(at(-12.0, -12.0), [0; 4], "clear around it");
        assert!(sides(20.0).0 < 56, "small");
        assert!(p.as_chunks::<4>().0.iter().all(|c| c[..3].iter().all(|&v| v <= c[3])), "premultiplied");
        assert!(draw(size, Some(0.5)).as_chunks::<4>().0.iter().all(|c| c[..3].iter().all(|&v| v <= c[3])));
        if let Ok(dir) = std::env::var("SAYHAND_PICTURES") {
            for (n, r) in [("rest", None), ("press", Some(0.15)), ("ripple", Some(0.6))] {
                let mut c = draw(80.0, r);
                let side = sides(80.0).0 as u32;
                // over middle grey, the way Windows blends it
                c.as_chunks_mut::<4>().0.iter_mut().for_each(|p| {
                    let g = 150 * (255 - p[3] as u32) / 255;
                    *p = [(p[2] as u32 + g).min(255) as u8, (p[1] as u32 + g).min(255) as u8, (p[0] as u32 + g).min(255) as u8, 255];
                });
                image::save_buffer(format!("{dir}/{n}.png"), &c, side, side, image::ColorType::Rgba8).unwrap();
            }
        }
    }
}
