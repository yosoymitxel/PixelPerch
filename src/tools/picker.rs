//! Picking what a screenshot shows: the screen stands still and dark, and
//! the part under the pointer (a window, or the area dragged) is bright.
//! Or the words on it are read, to mark and copy some.

use std::sync::{Arc, Once};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, SetFocus, VK_A, VK_C, VK_CONTROL, VK_ESCAPE, VK_RETURN, VK_T};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GCLP_HCURSOR, GWLP_USERDATA, GetCursorPos, GetForegroundWindow, GetWindowLongPtrW, HWND_TOPMOST, IDC_CROSS, IDC_IBEAM, LoadCursorW,
    PostMessageW, RegisterClassExW, SWP_SHOWWINDOW, SetClassLongPtrW, SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, WA_INACTIVE, WM_ACTIVATE, WM_KEYDOWN, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MOUSEMOVE, WM_RBUTTONUP, WNDCLASSEXW, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{PCWSTR, Result, w};

use super::capture::{Shot, windows as open_windows};
use super::shade::{Hint, Look, Shade, switch};
use super::words::{self, Word, Words};
use crate::config::Theme;
use crate::events::WM_APP_PICKER;
use crate::layout::{RectF, RectI};
use crate::monitors::{self, MonitorInfo};
use crate::render::device::RenderDevice;
use crate::ui::painter::TextCache;

const CLASS: PCWSTR = w!("PixelPerchPicker");

/// Less movement than this (px) is a click, not an area.
const CLICK: i32 = 4;

/// What the picker's window tells the island's.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Signal {
    Move = 1,
    Down,
    Up,
    Everything,
    Cancel,
    /// Between a picture and its words.
    Switch,
    Copy,
    MarkAll,
}

impl Signal {
    pub fn from_id(id: usize) -> Option<Signal> {
        use Signal::*;
        [Move, Down, Up, Everything, Cancel, Switch, Copy, MarkAll].into_iter().find(|s| *s as usize == id)
    }
}

/// How picking ended.
pub enum Picked {
    Nothing,
    Part(Shot),
    Text(String),
}

/// The words of the picture.
enum Page {
    Unread,
    Asked,
    Read(Words),
    Failed,
}

/// What was pressed and does something once let go.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Button {
    /// To a picture (false) or its words.
    Switch(bool),
    Menu(words::Press),
}

/// What would be taken with the pointer at `at`, pressed at `from`.
fn part(from: Option<(i32, i32)>, at: (i32, i32), windows: &[RectI], screens: &[RectI], all: RectI) -> RectI {
    if let Some(f) = from.filter(|f| (f.0 - at.0).abs() >= CLICK || (f.1 - at.1).abs() >= CLICK) {
        // Both ends are in it: the last row and column can be reached.
        return RectI { left: f.0.min(at.0), top: f.1.min(at.1), right: f.0.max(at.0) + 1, bottom: f.1.max(at.1) + 1 };
    }
    windows.iter().chain(screens).find(|r| r.contains(at.0, at.1)).copied().unwrap_or(all)
}

fn register_class() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| unsafe {
        let Ok(instance) = GetModuleHandleW(None) else { return };
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_CROSS).unwrap_or_default(),
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassExW(&wc);
    });
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let signal = match msg {
        WM_MOUSEMOVE => Some(Signal::Move),
        WM_LBUTTONDOWN => Some(Signal::Down),
        WM_LBUTTONUP => Some(Signal::Up),
        WM_RBUTTONUP => Some(Signal::Cancel),
        WM_KEYDOWN if wp.0 as u16 == VK_ESCAPE.0 => Some(Signal::Cancel),
        WM_KEYDOWN if wp.0 as u16 == VK_RETURN.0 => Some(Signal::Everything),
        WM_KEYDOWN if wp.0 as u16 == VK_T.0 => Some(Signal::Switch),
        WM_KEYDOWN if unsafe { GetKeyState(VK_CONTROL.0.into()) } < 0 => match wp.0 as u16 {
            c if c == VK_C.0 => Some(Signal::Copy),
            a if a == VK_A.0 => Some(Signal::MarkAll),
            _ => None,
        },
        // Another window came to the front.
        WM_ACTIVATE if wp.0 as u32 & 0xFFFF == WA_INACTIVE => Some(Signal::Cancel),
        _ => None,
    };
    unsafe {
        let Some(s) = signal else { return DefWindowProcW(hwnd, msg, wp, lp) };
        let island = GetWindowLongPtrW(hwnd, GWLP_USERDATA);
        if island != 0 {
            let _ = PostMessageW(Some(HWND(island as *mut _)), WM_APP_PICKER, WPARAM(s as usize), lp);
        }
    }
    LRESULT(0)
}

pub struct Picker {
    hwnd: HWND,
    shade: Shade,
    shot: Arc<Shot>,
    windows: Vec<RectI>,
    screens: Vec<MonitorInfo>,
    from: Option<(i32, i32)>,
    at: (i32, i32),
    shown: Option<Look>,
    /// Its words are marked, not an area.
    of_words: bool,
    page: Page,
    /// The words have to be drawn again.
    stale: bool,
    pressed: Option<Button>,
    /// The window that had the keyboard before.
    prev: HWND,
}

impl Picker {
    pub fn open(shot: Shot, island: HWND, dev: &RenderDevice, text: &TextCache, theme: &Theme) -> Result<Picker> {
        register_class();
        let all = shot.at;
        let windows = open_windows();
        let screens = monitors::enumerate();
        let scale = screens.iter().map(|m| m.scale).fold(1.0, f32::max);
        let (w, h) = (all.width(), all.height());
        unsafe {
            let mut pt = POINT::default();
            GetCursorPos(&mut pt)?;
            let ex = WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOREDIRECTIONBITMAP;
            let instance = GetModuleHandleW(None)?.into();
            let hwnd = CreateWindowExW(ex, CLASS, w!("PixelPerch screenshot"), WS_POPUP, all.left, all.top, w, h, None, None, Some(instance), None)?;
            let shade = Shade::new(dev, hwnd, &shot, scale, text, theme).inspect_err(|_| {
                let _ = DestroyWindow(hwnd);
            })?;
            let prev = GetForegroundWindow();
            // From here on dropping it destroys the window.
            let mut p =
                Picker { hwnd, shade, shot: Arc::new(shot), windows, screens, from: None, at: (pt.x, pt.y), shown: None, of_words: false, page: Page::Unread, stale: false, pressed: None, prev };
            p.point_with(false);
            p.draw(dev, text, theme)?;
            SetWindowPos(hwnd, Some(HWND_TOPMOST), all.left, all.top, w, h, SWP_SHOWWINDOW)?;
            let _ = SetForegroundWindow(hwnd);
            let _ = SetFocus(Some(hwnd));
            // Last: what happened while it opened doesn't count.
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, island.0 as isize);
            Ok(p)
        }
    }

    fn part(&self) -> RectI {
        let screens: Vec<RectI> = self.screens.iter().map(|m| m.rect).collect();
        part(self.from, self.at, &self.windows, &screens, self.shot.at)
    }

    /// `Some` once something (or nothing) was picked.
    pub fn on_signal(&mut self, s: Signal, lp: LPARAM, dev: &RenderDevice, text: &TextCache, theme: &Theme) -> Option<Picked> {
        let (x, y) = ((lp.0 & 0xFFFF) as i16 as i32, ((lp.0 >> 16) & 0xFFFF) as i16 as i32);
        let here = (x + self.shot.at.left, y + self.shot.at.top);
        let (x, y) = (x as f32, y as f32);
        match s {
            Signal::Cancel => return Some(Picked::Nothing),
            Signal::Switch => self.switch(),
            Signal::Everything | Signal::Copy if self.of_words => {
                if let Some(t) = self.copied() {
                    return Some(t);
                }
            }
            Signal::Copy => {}
            Signal::MarkAll => self.mark_all(),
            Signal::Everything => return self.take(self.shot.at),
            Signal::Down => {
                self.at = here;
                self.pressed = self.button_at(x, y);
                let scale = self.screen().1;
                match &mut self.page {
                    _ if self.pressed.is_some() => {}
                    Page::Read(words) if self.of_words => {
                        words.down(x, y, scale);
                        self.stale = true;
                    }
                    _ if self.of_words => {}
                    _ => self.from = Some(here),
                }
            }
            Signal::Up if self.pressed.is_some() => {
                let pressed = self.pressed.take();
                match pressed.filter(|b| self.button_at(x, y) == Some(*b)) {
                    Some(Button::Switch(to)) if to != self.of_words => self.switch(),
                    Some(Button::Menu(words::Press::All)) => self.mark_all(),
                    Some(Button::Menu(words::Press::Copy)) => return self.copied(),
                    Some(Button::Switch(_)) | None => {}
                }
            }
            Signal::Up if self.of_words => {
                if let Page::Read(words) = &mut self.page {
                    words.up();
                    self.stale = true;
                }
            }
            // Pressed before the picker was there: not meant for it.
            Signal::Up if self.from.is_none() => {}
            Signal::Up => {
                self.at = here;
                return self.take(self.part());
            }
            Signal::Move => {
                // Where it is by now: moves that waited are skipped.
                let mut pt = POINT::default();
                if unsafe { GetCursorPos(&mut pt) }.is_ok() {
                    self.at = (pt.x, pt.y);
                }
                let (x, y) = ((self.at.0 - self.shot.at.left) as f32, (self.at.1 - self.shot.at.top) as f32);
                if let Page::Read(words) = &mut self.page {
                    self.stale |= self.of_words && words.moved(x, y);
                }
            }
        }
        if let Err(e) = self.draw(dev, text, theme) {
            crate::log::debug(&format!("picker redraw failed: {e}"));
        }
        None
    }

    /// The picture and its screens, once, when its words are wanted.
    pub fn wants_reading(&mut self) -> Option<(Arc<Shot>, Vec<RectI>)> {
        if !self.of_words || !matches!(self.page, Page::Unread) {
            return None;
        }
        self.page = Page::Asked;
        Some((self.shot.clone(), self.screens.iter().map(|m| m.rect).collect()))
    }

    pub fn on_read(&mut self, lines: std::result::Result<Vec<Vec<Word>>, String>, dev: &RenderDevice, text: &TextCache, theme: &Theme) {
        self.page = lines.map_or_else(
            |e| {
                crate::log::debug(&format!("text not read: {e}"));
                Page::Failed
            },
            |l| Page::Read(Words::new(l)),
        );
        self.stale = true;
        if let Err(e) = self.draw(dev, text, theme) {
            crate::log::debug(&format!("picker redraw failed: {e}"));
        }
    }

    fn switch(&mut self) {
        self.of_words = !self.of_words;
        (self.from, self.stale) = (None, true);
        self.point_with(self.of_words);
    }

    /// A cross for areas, a bar for text.
    fn point_with(&self, bar: bool) {
        unsafe {
            let cursor = LoadCursorW(None, if bar { IDC_IBEAM } else { IDC_CROSS }).unwrap_or_default();
            SetClassLongPtrW(self.hwnd, GCLP_HCURSOR, cursor.0 as isize);
        }
    }

    fn mark_all(&mut self) {
        if let Page::Read(words) = &mut self.page {
            words.mark_all();
            self.stale = true;
        }
    }

    fn copied(&self) -> Option<Picked> {
        match &self.page {
            Page::Read(words) if !words.is_empty() => Some(Picked::Text(words.text())),
            _ => None,
        }
    }

    /// The button at a point of the window.
    fn button_at(&self, x: f32, y: f32) -> Option<Button> {
        if let Page::Read(words) = &self.page
            && self.of_words
            && let Some(p) = words.press_at(x, y)
        {
            return Some(Button::Menu(p));
        }
        self.hint()?;
        let (screen, scale) = self.screen();
        switch(screen, scale).iter().position(|r| r.contains(x, y)).map(|half| Button::Switch(half == 1))
    }

    fn hint(&self) -> Option<Hint> {
        match &self.page {
            _ if !self.of_words => self.from.is_none().then_some(Hint::Area),
            Page::Unread | Page::Asked => Some(Hint::Reading),
            Page::Failed => Some(Hint::NoReader),
            Page::Read(words) if words.is_empty() => Some(Hint::NoWords),
            Page::Read(words) => (!words.is_marked()).then_some(Hint::Words),
        }
    }

    fn local(&self, r: RectI) -> RectF {
        let all = self.shot.at;
        RectF { x: (r.left - all.left) as f32, y: (r.top - all.top) as f32, w: r.width() as f32, h: r.height() as f32 }
    }

    /// The screen the pointer is on, and its scale.
    fn screen(&self) -> (RectF, f32) {
        let on = self.screens.iter().find(|m| m.rect.contains(self.at.0, self.at.1));
        on.map_or((self.local(self.shot.at), 1.0), |m| (self.local(m.rect), m.scale))
    }

    fn take(&self, r: RectI) -> Option<Picked> {
        Some(self.shot.cut(r).map_or(Picked::Nothing, Picked::Part))
    }

    fn draw(&mut self, dev: &RenderDevice, text: &TextCache, theme: &Theme) -> Result<()> {
        let (screen, scale) = self.screen();
        let part = if self.of_words { self.shot.at } else { self.part() };
        let look = Look { part: self.local(part), screen, scale, words: self.of_words, hint: self.hint() };
        if std::mem::take(&mut self.stale) && self.of_words {
            let screens: Vec<(RectF, f32)> = self.screens.iter().map(|m| (self.local(m.rect), m.scale)).collect();
            if let Page::Read(words) = &mut self.page {
                self.shade.show_words(words, &screens, dev, text, theme)?;
            }
        }
        if self.shown != Some(look) {
            self.shown = None;
            self.shade.show(&look, dev, text, theme)?;
            self.shown = Some(look);
        }
        Ok(())
    }
}

impl Drop for Picker {
    fn drop(&mut self) {
        unsafe {
            // Nothing it says from now on counts.
            SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
            // The keyboard goes back, unless the user has moved on.
            if GetForegroundWindow() == self.hwnd && !self.prev.is_invalid() {
                let _ = SetForegroundWindow(self.prev);
            }
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn r(left: i32, top: i32, right: i32, bottom: i32) -> RectI {
        RectI { left, top, right, bottom }
    }
    const SCREEN: RectI = r(0, 0, 1920, 1080);

    #[test]
    fn a_click_takes_the_front_window_or_the_screen() {
        let windows = [r(100, 100, 500, 400), r(0, 0, 900, 900)];
        let at = |x, y| part(Some((x, y)), (x + 1, y), &windows, &[SCREEN], SCREEN);
        assert_eq!(at(200, 200), windows[0]);
        assert_eq!(at(50, 50), windows[1]);
        assert_eq!(at(1500, 50), SCREEN);
    }

    #[test]
    fn a_drag_takes_the_area_in_any_direction() {
        let drag = |a, b| part(Some(a), b, &[SCREEN], &[SCREEN], SCREEN);
        assert_eq!(drag((10, 20), (110, 70)), r(10, 20, 111, 71));
        assert_eq!(drag((110, 70), (10, 20)), r(10, 20, 111, 71));
        // To the very last pixel.
        assert_eq!(drag((0, 0), (1919, 1079)), SCREEN);
    }

    #[test]
    fn signals_come_back_from_their_numbers() {
        assert_eq!(Signal::from_id(Signal::Up as usize), Some(Signal::Up));
        assert_eq!(Signal::from_id(Signal::MarkAll as usize), Some(Signal::MarkAll));
        assert_eq!(Signal::from_id(0), None);
    }

    /// New pictures the first screen showed in `secs`.
    fn frames_shown(secs: u64) -> u32 {
        use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
        use windows::Win32::Graphics::Direct3D11::{D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice};
        use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, DXGI_OUTDUPL_FRAME_INFO, IDXGIFactory1, IDXGIOutput1};
        use windows::core::Interface;
        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1().unwrap();
            let (adapter, output) = (0..).map_while(|i| factory.EnumAdapters1(i).ok()).find_map(|a| a.EnumOutputs(0).ok().map(|o| (a, o))).unwrap();
            let mut d3d = None;
            D3D11CreateDevice(&adapter, D3D_DRIVER_TYPE_UNKNOWN, Default::default(), D3D11_CREATE_DEVICE_BGRA_SUPPORT, None, D3D11_SDK_VERSION, Some(&mut d3d), None, None).unwrap();
            let screen = output.cast::<IDXGIOutput1>().unwrap().DuplicateOutput(&d3d.unwrap()).unwrap();
            let (end, mut n) = (std::time::Instant::now() + std::time::Duration::from_secs(secs), 0);
            while std::time::Instant::now() < end {
                let (mut info, mut got) = (DXGI_OUTDUPL_FRAME_INFO::default(), None);
                if screen.AcquireNextFrame(100, &mut info, &mut got).is_ok() {
                    n += if info.LastPresentTime != 0 { info.AccumulatedFrames } else { 0 };
                    drop(got);
                    let _ = screen.ReleaseFrame();
                }
            }
            n
        }
    }

    /// How smoothly the area follows a quick mouse (#263). Run:
    /// cargo test live_the_area_follows -- --ignored --nocapture
    #[test]
    #[ignore = "covers the screen and moves the pointer for a few seconds"]
    fn live_the_area_follows_the_pointer() {
        use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
        use windows::Win32::UI::WindowsAndMessaging::{DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, SetCursorPos};
        let _queue = crate::ui_thread().unwrap();
        let (dev, text, theme) = (RenderDevice::new().unwrap(), TextCache::default(), Theme::default());
        let mut before = POINT::default();
        unsafe { GetCursorPos(&mut before).unwrap() };
        let island = unsafe { CreateWindowExW(Default::default(), w!("Static"), w!("PixelPerch test"), WS_POPUP, 0, 0, 1, 1, None, None, None, None).unwrap() };
        // NP_SIZE: as if the screens together were this large ("7680x2160").
        let all = std::env::var("NP_SIZE").ok().and_then(|s| s.split_once('x').map(|(w, h)| RectI { left: 0, top: 0, right: w.parse().unwrap(), bottom: h.parse().unwrap() }));
        let shot = crate::tools::capture::grab(all.unwrap_or_else(crate::tools::capture::whole)).unwrap();
        let mut p = Picker::open(shot, island, &dev, &text, &theme).unwrap();
        p.on_signal(Signal::Down, LPARAM(200 | 200 << 16), &dev, &text, &theme);
        let stop = AtomicBool::new(false);
        let (mut asked, mut took) = (0, std::time::Duration::ZERO);
        let shown = std::thread::scope(|s| {
            // A mouse that reports a thousand times a second.
            s.spawn(|| {
                let start = std::time::Instant::now();
                while !stop.load(Relaxed) {
                    let a = start.elapsed().as_secs_f32() * 4.0;
                    let _ = unsafe { SetCursorPos(900 + (a.cos() * 500.0) as i32, 600 + (a.sin() * 300.0) as i32) };
                    let next = std::time::Instant::now() + std::time::Duration::from_millis(1);
                    while std::time::Instant::now() < next {
                        std::hint::spin_loop();
                    }
                }
            });
            let count = s.spawn(|| frames_shown(4));
            while !count.is_finished() {
                let mut m = MSG::default();
                while unsafe { PeekMessageW(&mut m, None, 0, 0, PM_REMOVE) }.as_bool() {
                    if m.hwnd == island && m.message == WM_APP_PICKER {
                        if let Some(sig @ Signal::Move) = Signal::from_id(m.wParam.0) {
                            let t = std::time::Instant::now();
                            p.on_signal(sig, m.lParam, &dev, &text, &theme);
                            (asked, took) = (asked + 1, took + t.elapsed());
                        }
                    } else {
                        unsafe { DispatchMessageW(&m) };
                    }
                    if count.is_finished() {
                        break;
                    }
                }
                std::thread::yield_now();
            }
            stop.store(true, Relaxed);
            count.join().unwrap()
        });
        let end = std::time::Instant::now() + std::time::Duration::from_millis(300);
        while std::time::Instant::now() < end {
            let mut m = MSG::default();
            while unsafe { PeekMessageW(&mut m, None, 0, 0, PM_REMOVE) }.as_bool() {
                unsafe { DispatchMessageW(&m) };
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        // The part as it was, the rest darker. The line and the size lie near the part's edge.
        let (seen, look) = (crate::tools::capture::grab(crate::tools::capture::whole()).unwrap(), p.shown.unwrap());
        let (near, inner) = (RectF { x: look.part.x - 60.0, y: look.part.y - 60.0, w: look.part.w + 120.0, h: look.part.h + 120.0 }, look.part.inset(60.0));
        let (mut wrong, mut checked) = (0, 0);
        for y in 0..seen.at.height().min(p.shot.at.height()) {
            for x in 0..seen.at.width().min(p.shot.at.width()) {
                let (fx, fy) = (x as f32, y as f32);
                let bright = inner.contains(fx, fy);
                if bright || !near.contains(fx, fy) {
                    let px = |s: &Shot| s.px[((y * s.at.width() + x) * 4) as usize..][..3].iter().map(|b| i32::from(*b)).collect::<Vec<_>>();
                    let dark = |v: i32| if bright { v } else { v * (255 - 0x73) / 255 };
                    checked += 1;
                    wrong += u32::from(px(&p.shot).iter().zip(px(&seen)).any(|(a, b)| (dark(*a) - b).abs() > 2));
                }
            }
        }
        drop(p);
        unsafe {
            let _ = SetCursorPos(before.x, before.y);
            let _ = DestroyWindow(island);
        }
        println!("{} frames a second shown, {} a second drawn, {:.2} ms each", shown / 4, asked / 4, took.as_secs_f64() * 1000.0 / f64::from(asked.max(1)));
        println!("{wrong} of {checked} pixels differ from what they should be");
        assert_eq!(wrong, 0);
    }}
