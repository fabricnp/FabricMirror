use std::cell::RefCell;
use std::ffi::c_void;
use std::io;
use std::path::PathBuf;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
use windows_sys::Win32::System::Threading::{CreateEventW, SetEvent, INFINITE};
use windows_sys::Win32::UI::Controls::{DRAWITEMSTRUCT, ODS_DISABLED, ODS_FOCUS, ODS_SELECTED};
use windows_sys::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use super::{windows_renderer::Renderer, TimedVideoFrame, VideoFrame};
use crate::device::{WiredDevice, WiredStatus};
use crate::windows_setup::{driver::DriverProgress, APP_ICON_RESOURCE};

mod progress;
mod settings;
pub use settings::Preferences;
use settings::{DriverUpdate, Settings};

#[derive(Default)]
struct Updates {
    frame: Option<TimedVideoFrame>,
    status: Option<WiredStatus>,
    devices: Option<Vec<DeviceItem>>,
    known_devices: Vec<DeviceItem>,
    selected: Option<String>,
    preferences: Preferences,
    active_preferences: Preferences,
    driver_update: Option<DriverUpdate>,
    driver_progress: DriverProgress,
}

#[derive(Clone, Eq, PartialEq)]
struct DeviceItem {
    port: String,
    name: String,
}

/// Publishes only the newest decoded frame, then wakes the Windows message loop.
pub struct DesktopFeed {
    updates: Mutex<Updates>,
    wake: usize,
    device_change: AtomicBool,
    session: AtomicBool,
}

impl DesktopFeed {
    pub fn new() -> io::Result<Self> {
        let wake = unsafe { CreateEventW(null(), 0, 0, null()) };
        if wake.is_null() {
            return Err(io::Error::last_os_error());
        }
        let updates = Updates { preferences: Preferences::load(), ..Updates::default() };
        Ok(Self { updates: Mutex::new(updates), wake: wake as usize, device_change: AtomicBool::new(false),
            session: AtomicBool::new(false) })
    }

    pub fn publish_frame(&self, frame: TimedVideoFrame) {
        let replaced = self.updates.lock().unwrap().frame.replace(frame);
        drop(replaced);
        self.wake();
    }

    pub fn publish_status(&self, status: WiredStatus) {
        let mut updates = self.updates.lock().unwrap();
        if !matches!(status, WiredStatus::Streaming(_)) {
            updates.frame = None;
        }
        updates.status = Some(status);
        drop(updates);
        self.wake();
    }

    pub fn publish_devices(&self, devices: &[WiredDevice]) {
        let devices: Vec<_> = devices.iter().map(|device| DeviceItem {
            port: device.id.to_string(),
            name: device.product_name.clone().unwrap_or_else(|| "Apple mobile device".into()),
        }).collect();
        let mut updates = self.updates.lock().unwrap();
        if updates.known_devices != devices {
            updates.known_devices = devices.clone();
            updates.devices = Some(devices);
            drop(updates);
            self.wake();
        }
    }

    pub fn selected_port(&self) -> Option<String> {
        self.updates.lock().unwrap().selected.clone()
    }

    pub fn begin_session(&self) -> Preferences {
        let mut updates = self.updates.lock().unwrap();
        updates.active_preferences = updates.preferences;
        updates.active_preferences
    }

    fn preferences(&self) -> Preferences { self.updates.lock().unwrap().preferences }

    fn active_preferences(&self) -> Preferences { self.updates.lock().unwrap().active_preferences }

    fn publish_driver_update(&self, update: DriverUpdate) {
        self.updates.lock().unwrap().driver_update = Some(update);
        self.wake();
    }

    fn publish_driver_progress(&self, progress: DriverProgress) {
        self.updates.lock().unwrap().driver_progress = progress;
        self.wake();
    }

    pub fn take_device_change(&self) -> bool {
        self.device_change.swap(false, Ordering::AcqRel)
    }

    pub fn session_requested(&self) -> bool { self.session.load(Ordering::Acquire) }

    pub fn request_session(&self, start: bool) {
        self.session.store(start, Ordering::Release);
        self.wake();
    }

    pub fn wake(&self) {
        unsafe { SetEvent(self.wake as HANDLE) };
    }
}

impl Drop for DesktopFeed {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.wake as HANDLE) };
    }
}

const DEVICE: usize = 1011;
const SETUP: usize = 1012;
const WIRED: usize = 1013;
const MAIN_CLASS: &str = "FabricMirrorWindow";
const VIDEO_CLASS: &str = "FabricMirrorViewport";
const VIDEO_TITLE: &str = "FabricMirror iOS Wired";
const VIDEO_STYLE: WINDOW_STYLE = WS_OVERLAPPEDWINDOW;
const VIDEO_EXT_STYLE: WINDOW_EX_STYLE = WS_EX_APPWINDOW;

#[derive(Copy, Clone)]
struct Palette {
    surface: u32,
    panel: u32,
    line: u32,
    text: u32,
    secondary: u32,
    blue: u32,
    action: u32,
    pressed: u32,
}

impl Palette {
    fn for_mode(dark: bool) -> Self {
        if dark {
            Self { surface: 0x151B24, panel: 0x10151D, line: 0x2A3544, text: 0xF3F7FB,
                secondary: 0xA8B8CB, blue: 0x53C7FF, action: 0x212E40, pressed: 0x263B55 }
        } else {
            Self { surface: 0xFFFFFF, panel: 0xF5F8FC, line: 0xDCE4ED, text: 0x182230,
                secondary: 0x506077, blue: 0x065DCE, action: 0xEEF5FF, pressed: 0xDAE9FF }
        }
    }
}

struct Ui {
    hwnd: HWND,
    video: HWND,
    choose: HWND,
    setup: HWND,
    wired: HWND,
    apple_icons: [HICON; 2],
    title_font: HFONT,
    heading_font: HFONT,
    text_font: HFONT,
    renderer: Option<Renderer>,
    fallback: Option<VideoFrame>,
    feed: Arc<DesktopFeed>,
    cli_port: Option<String>,
    devices: Vec<DeviceItem>,
    status: WiredStatus,
    resolution: Option<(usize, usize)>,
    refit_when_restored: bool,
    fps: Option<f64>,
    frame_count: u32,
    frame_interval: Option<Instant>,
    frame_age: (u32, f64, f64),
    dark: bool,
    palette: Palette,
    dpi: i32,
    dialog_open: Arc<AtomicBool>,
    restart_shown: bool,
    setup_prompted: Option<WiredStatus>,
    waiting_since: Option<Instant>,
    installing: bool,
    progress: progress::ProgressWindow,
    settings: Settings,
}

impl Ui {
    fn new(feed: Arc<DesktopFeed>, cli_port: Option<String>) -> Self {
        let dark = load_theme();
        Self {
            hwnd: null_mut(), video: null_mut(), choose: null_mut(), setup: null_mut(), wired: null_mut(),
            apple_icons: [null_mut(); 2], title_font: null_mut(), heading_font: null_mut(), text_font: null_mut(),
            renderer: None, fallback: None, feed, cli_port, devices: Vec::new(), status: WiredStatus::Standby,
            resolution: None, refit_when_restored: false, fps: None, frame_count: 0, frame_interval: None, frame_age: (0, 0.0, 0.0), dark,
            palette: Palette::for_mode(dark), dpi: 96, dialog_open: Arc::new(AtomicBool::new(false)),
            restart_shown: false, setup_prompted: None, waiting_since: None, installing: false,
            progress: progress::ProgressWindow::new(), settings: Settings::new(),
        }
    }

    fn px(&self, value: i32) -> i32 {
        (value * self.dpi + 48) / 96
    }

    unsafe fn init(&mut self, hwnd: HWND, instance: HINSTANCE) -> io::Result<()> {
        self.hwnd = hwnd;
        let create_button = |id, label: &str| CreateWindowExW(0, wide("BUTTON").as_ptr(), wide(label).as_ptr(),
            WS_CHILD | WS_TABSTOP | WS_VISIBLE | BS_OWNERDRAW as u32, 0, 0, 0, 0,
            hwnd, id as HMENU, instance, null());
        self.choose = create_button(DEVICE, "Choose device");
        self.setup = create_button(SETUP, "USB setup");
        self.wired = create_button(WIRED, "iOS Wired");
        if !self.create_settings_controls(&create_button)
            || [self.choose, self.setup, self.wired].iter().any(|handle| handle.is_null())
        {
            return Err(io::Error::last_os_error());
        }
        self.update_dpi();
        self.apply_theme();
        self.layout();
        self.update_actions();
        Ok(())
    }

    unsafe fn open_video(&mut self, size: (usize, usize)) {
        if !self.video.is_null() { return; }
        let monitor = MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST);
        let dpi = GetDpiForWindow(self.hwnd).max(96);
        let Some(bounds) = video_bounds(monitor, dpi, self.preview_size(size), None) else {
            log::error!("Could not fit the FabricMirror video window to the display");
            self.feed.request_session(false);
            return;
        };
        self.video = CreateWindowExW(VIDEO_EXT_STYLE, wide(VIDEO_CLASS).as_ptr(),
            wide(VIDEO_TITLE).as_ptr(), VIDEO_STYLE, bounds.left, bounds.top,
            bounds.right - bounds.left, bounds.bottom - bounds.top, null_mut(), null_mut(), GetModuleHandleW(null()),
            GetWindowLongPtrW(self.hwnd, GWLP_USERDATA) as *const c_void);
        if self.video.is_null() {
            log::error!("Could not open the FabricMirror video window: {}", io::Error::last_os_error());
            self.feed.request_session(false);
            return;
        }
        apply_window_icons(self.video);
        let dark = i32::from(self.dark);
        DwmSetWindowAttribute(self.video, 20, (&dark as *const i32).cast(), 4);
        self.renderer = Renderer::new(self.video, client_size(self.video))
            .inspect_err(|error| log::warn!("Direct2D unavailable ({error:#010x}), using Windows bitmap rendering"))
            .ok();
        ShowWindow(self.video, SW_SHOWNORMAL);
    }

    unsafe fn close_video(&mut self) {
        self.renderer = None;
        self.fallback = None;
        self.refit_when_restored = false;
        if !self.video.is_null() {
            let video = self.video;
            self.video = null_mut();
            DestroyWindow(video);
        }
    }

    fn pending_video_fit(&mut self) -> Option<(usize, usize)> {
        if std::mem::take(&mut self.refit_when_restored) { self.resolution.map(|size| self.preview_size(size)) } else { None }
    }

    fn preview_size(&self, size: (usize, usize)) -> (usize, usize) { self.feed.active_preferences().preview_size(size) }

    unsafe fn update_dpi(&mut self) {
        self.dpi = GetDpiForWindow(self.hwnd).max(96) as i32;
        for font in [self.title_font, self.heading_font, self.text_font] {
            if !font.is_null() { DeleteObject(font); }
        }
        self.title_font = font(self.px(21), 600);
        self.heading_font = font(self.px(26), 600);
        self.text_font = font(self.px(14), 400);
        for icon in self.apple_icons {
            if !icon.is_null() { DestroyIcon(icon); }
        }
        let module = GetModuleHandleW(null());
        self.apple_icons = [load_icon(module, 102, self.px(32)), load_icon(module, 103, self.px(32))];
        self.settings.update_icons(module, self.px(18));
    }

    unsafe fn apply_theme(&self) {
        let dark: i32 = self.dark.into();
        DwmSetWindowAttribute(self.hwnd, 20, (&dark as *const i32).cast(), 4);
        InvalidateRect(self.hwnd, null(), 0);
        if !self.video.is_null() { DwmSetWindowAttribute(self.video, 20, (&dark as *const i32).cast(), 4); }
        for button in [self.choose, self.setup, self.wired] {
            InvalidateRect(button, null(), 0);
        }
        self.update_settings_actions();
    }

    unsafe fn layout(&self) {
        let (w, h) = client_size(self.hwnd);
        let (w, h) = (w as i32, h as i32);
        let edge = self.px(20);
        MoveWindow(self.wired, edge, self.px(69), (w - 2 * edge).clamp(1, self.px(410)), self.px(88), 1);
        let height = self.px(34);
        let appearance = self.px(102);
        let choose = self.px(128);
        MoveWindow(self.choose, (w - edge - appearance - self.px(10) - choose).max(edge),
            self.px(14), choose, height, 1);
        MoveWindow(self.setup, (w - edge - self.px(116)).max(edge), (h - self.px(43)).max(0),
            self.px(116), self.px(32), 1);
        self.layout_settings(w);
        InvalidateRect(self.hwnd, null(), 0);
    }

    unsafe fn update_actions(&self) {
        let launcher = !self.settings.is_open();
        let can_choose = launcher && self.cli_port.is_none()
            && (self.devices.len() > 1 || self.feed.selected_port().is_some());
        ShowWindow(self.choose, if can_choose { SW_SHOWNA } else { SW_HIDE });
        ShowWindow(self.setup, if launcher && setup_available(&self.status) { SW_SHOWNA } else { SW_HIDE });
        ShowWindow(self.wired, if launcher { SW_SHOWNA } else { SW_HIDE });
        EnableWindow(self.setup, i32::from(!self.installing));
        self.update_settings_actions();
    }

    unsafe fn apply_updates(&mut self) {
        let (frame, status, devices, driver_update, driver_progress) = {
            let mut updates = self.feed.updates.lock().unwrap();
            (updates.frame.take(), updates.status.take(), updates.devices.take(), updates.driver_update.take(), updates.driver_progress)
        };
        self.update_progress(driver_progress);
        let installing = driver_progress != DriverProgress::Idle;
        let mut changed = self.installing != installing;
        self.installing = installing;
        if let Some(update) = driver_update {
            self.update_driver_results(update);
            changed = true;
        }
        if let Some(devices) = devices {
            self.devices = devices;
            changed = true;
        }
        if let Some(status) = status {
            if !matches!(status, WiredStatus::Streaming(_)) {
                self.resolution = None;
                self.fps = None;
                self.frame_count = 0;
                self.frame_interval = None;
                self.frame_age = (0, 0.0, 0.0);
                self.close_video();
            }
            if status == WiredStatus::NeedsRestart && !self.restart_shown {
                self.restart_shown = true;
                std::thread::spawn(crate::windows_setup::show_restart_notice);
            }
            match status {
                WiredStatus::Standby => {
                    self.setup_prompted = None;
                    self.waiting_since = None;
                    self.restart_shown = false;
                }
                WiredStatus::WaitingForDevice | WiredStatus::WaitingForPort(_) => {
                    let since = self.waiting_since.get_or_insert_with(Instant::now);
                    if since.elapsed() >= std::time::Duration::from_secs(5) {
                        self.setup_prompted = None;
                    }
                }
                _ => {
                    self.waiting_since = None;
                }
            }
            self.status = status;
            changed = true;
        }
        if matches!(self.status, WiredStatus::NeedsTrust | WiredStatus::NeedsDriver)
            && self.setup_prompted.as_ref() != Some(&self.status)
            && self.open_setup()
        {
            self.setup_prompted = Some(self.status.clone());
        }
        if let Some(TimedVideoFrame { frame, captured }) = frame.filter(|_| self.feed.session_requested() && matches!(self.status, WiredStatus::Streaming(_))) {
            let size = (frame.width, frame.height);
            let was_open = !self.video.is_null();
            self.open_video(size);
            if self.video.is_null() { return; }
            if self.resolution != Some(size) {
                if was_open && self.resolution.is_some_and(|(width, height)| {
                    width as u64 * size.1 as u64 != height as u64 * size.0 as u64
                }) {
                    self.refit_when_restored = IsZoomed(self.video) != 0 || IsIconic(self.video) != 0;
                    if !self.refit_when_restored {
                        refit_video(self.video, self.preview_size(size), None);
                    }
                }
                self.resolution = Some(size);
                changed = true;
                log::info!("Video resolution: {}x{}", size.0, size.1);
            }
            if let Some(renderer) = self.renderer.as_mut() {
                if let Err(error) = renderer.present(client_size(self.video), Some(&frame)) {
                    log::warn!("Direct2D presentation failed ({error:#010x}), using Windows bitmap rendering");
                    self.renderer = None;
                }
            }
            if self.renderer.is_none() {
                self.fallback = Some(frame);
                InvalidateRect(self.video, null(), 0);
            }
            self.frame_count += 1;
            if let Some(captured) = captured.filter(|_| log::log_enabled!(target: "fabric_mirror::timing", log::Level::Debug)) {
                let age = captured.elapsed().as_secs_f64() * 1000.0;
                self.frame_age.0 += 1;
                self.frame_age.1 += age;
                self.frame_age.2 = self.frame_age.2.max(age);
            }
            let elapsed = self.frame_interval.get_or_insert_with(Instant::now).elapsed();
            if elapsed.as_secs_f64() >= 1.0 {
                let fps = f64::from(self.frame_count) / elapsed.as_secs_f64();
                self.fps = Some(fps);
                let (samples, sum, peak) = self.frame_age;
                if samples != 0 {
                    log::debug!(target: "fabric_mirror::timing", "Window submitted {fps:.1} fps, video age mean {:.1} ms, max {peak:.1} ms", sum / f64::from(samples));
                }
                self.frame_age = (0, 0.0, 0.0);
                self.frame_count = 0;
                self.frame_interval = Some(Instant::now());
                if !self.settings.is_open() { invalidate_footer(self.hwnd, self.px(53)); }
            }
        }
        if changed {
            self.update_actions();
            InvalidateRect(self.hwnd, null(), 0);
        }
    }

    unsafe fn paint(&self, dc: HDC) {
        let (w, h) = client_size(self.hwnd);
        let (w, h) = (w as i32, h as i32);
        let edge = self.px(20);
        fill(dc, rect(0, 0, w, h), self.palette.surface);
        fill(dc, rect(edge, self.px(56), w - edge, self.px(56) + 1), self.palette.line);
        if self.settings.is_open() {
            self.paint_settings(dc, w, h);
            return;
        }
        let footer_right = w - edge - if setup_available(&self.status) { self.px(126) } else { 0 };
        if self.feed.session_requested() {
            let (heading, message) = if self.installing {
            ("Setting up the USB driver", "Follow the Windows administrator prompt. FabricMirror will check the device again when setup finishes.".to_owned())
            } else { status_text(&self.status) };
            text(dc, self.heading_font, self.palette.text, heading,
                rect(edge, self.px(187), w - edge, self.px(226)), DT_SINGLELINE | DT_END_ELLIPSIS);
            text(dc, self.text_font, self.palette.secondary, &message,
                rect(edge, self.px(232), w - edge, (h - self.px(55)).max(self.px(272))), DT_WORDBREAK);
        }
        let mut status = match &self.status {
            WiredStatus::Streaming(id) => {
                let port = id.to_string();
                let name = self.devices.iter().find(|device| device.port == port)
                    .map(|device| device.name.as_str()).unwrap_or("Apple device");
                format!("{name}  ·  USB {port}")
            }
            WiredStatus::ChooseDevice => "Multiple devices connected".into(),
            _ => self.status.to_string(),
        };
        if let Some((width, height)) = self.resolution {
            status.push_str(&format!("  ·  {width} × {height}"));
        }
        if let Some(fps) = self.fps {
            status.push_str(&format!("  ·  {:.0} fps", fps));
        }
        let color = if matches!(self.status, WiredStatus::Streaming(_)) { self.palette.blue } else { self.palette.secondary };
        text(dc, self.text_font, color, &status, rect(edge, h - self.px(45), footer_right, h - self.px(9)),
            DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS);
    }

    unsafe fn paint_video(&mut self, dc: HDC) {
        let (w, h) = client_size(self.video);
        if w == 0 || h == 0 { return; }
        if self.resolution.is_some() {
            if let Some(renderer) = self.renderer.as_mut() {
                if renderer.redraw((w, h)).is_ok() { return; }
                self.renderer = None;
            }
            if let Some(frame) = &self.fallback {
                paint_bitmap(dc, (w, h), frame);
                return;
            }
        }
        fill(dc, rect(0, 0, w as i32, h as i32), 0);
    }

    unsafe fn draw_button(&self, item: &DRAWITEMSTRUCT) {
        if self.draw_settings_button(item) { return; }
        let label = match item.CtlID as usize {
            DEVICE => "Choose device",
            SETUP => "USB setup",
            WIRED => "iOS Wired",
            _ => return,
        };
        let outer = item.rcItem;
        let inner = rect(outer.left + 1, outer.top + 1, outer.right - 1, outer.bottom - 1);
        fill(item.hDC, outer, self.palette.line);
        let wired = item.CtlID as usize == WIRED;
        let pressed = item.itemState & ODS_SELECTED != 0 || (wired && self.feed.session_requested());
        fill(item.hDC, inner, if pressed { self.palette.pressed } else if wired { self.palette.panel } else { self.palette.action });
        let color = if item.itemState & ODS_DISABLED != 0 { self.palette.secondary } else { self.palette.blue };
        if wired {
            let icon = self.apple_icons[usize::from(self.dark)];
            if !icon.is_null() {
                DrawIconEx(item.hDC, self.px(20), self.px(28), icon, self.px(32), self.px(32), 0, null_mut(), DI_NORMAL);
            }
            let left = self.px(if icon.is_null() { 20 } else { 66 });
            text(item.hDC, self.title_font, self.palette.text, label,
                rect(left, self.px(16), inner.right - self.px(16), self.px(47)), DT_SINGLELINE | DT_END_ELLIPSIS);
            text(item.hDC, self.text_font, self.palette.secondary, "Mirror an iPhone or iPad over USB",
                rect(left, self.px(52), inner.right - self.px(16), self.px(75)), DT_SINGLELINE | DT_END_ELLIPSIS);
        } else {
            text(item.hDC, self.text_font, color, label, inner, DT_SINGLELINE | DT_CENTER | DT_VCENTER);
        }
        if item.itemState & ODS_FOCUS != 0 {
            let focus = rect(inner.left + 2, inner.top + 2, inner.right - 2, inner.bottom - 2);
            DrawFocusRect(item.hDC, &focus);
        }
    }

    unsafe fn choose_device(&mut self) {
        let menu = CreatePopupMenu();
        if menu.is_null() { return; }
        let current = self.feed.selected_port();
        AppendMenuW(menu, MF_STRING | if current.is_none() { MF_CHECKED } else { 0 }, 1, wide("Choose automatically").as_ptr());
        for (index, device) in self.devices.iter().enumerate() {
            let label = format!("{} (USB {})", device.name, device.port);
            let selected = current.as_ref() == Some(&device.port);
            AppendMenuW(menu, MF_STRING | if selected { MF_CHECKED } else { 0 }, index + 2, wide(&label).as_ptr());
        }
        let mut position = RECT::default();
        GetWindowRect(self.choose, &mut position);
        let item = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTALIGN,
            position.right, position.bottom + self.px(3), 0, self.hwnd, null());
        DestroyMenu(menu);
        if item == 0 { return; }
        let selected = if item == 1 { None } else { self.devices.get(item as usize - 2).map(|device| device.port.clone()) };
        if selected == current { return; }
        let mut updates = self.feed.updates.lock().unwrap();
        updates.selected = selected;
        updates.frame = None;
        drop(updates);
        self.status = WiredStatus::WaitingForDevice;
        self.setup_prompted = None;
        self.resolution = None;
        self.fallback = None;
        self.fps = None;
        self.frame_count = 0;
        self.frame_interval = None;
        self.frame_age = (0, 0.0, 0.0);
        self.update_actions();
        InvalidateRect(self.hwnd, null(), 0);
        self.close_video();
    }

    fn open_setup(&self) -> bool {
        if !setup_available(&self.status) || self.dialog_open.swap(true, Ordering::AcqRel) { return false; }
        let status = self.status.clone();
        let port = self.cli_port.clone().or_else(|| self.feed.selected_port());
        let dialog_open = Arc::clone(&self.dialog_open);
        let feed = Arc::clone(&self.feed);
        std::thread::spawn(move || {
            crate::windows_setup::driver::show_setup_with_progress(&status, port.as_deref(), |progress| {
                feed.publish_driver_progress(progress);
            });
            dialog_open.store(false, Ordering::Release);
            feed.wake();
        });
        true
    }
}

impl Drop for Ui {
    fn drop(&mut self) {
        unsafe {
            for font in [self.title_font, self.heading_font, self.text_font] {
                if !font.is_null() { DeleteObject(font); }
            }
            for icon in self.apple_icons {
                if !icon.is_null() { DestroyIcon(icon); }
            }
        }
    }
}

pub fn run_desktop(feed: Arc<DesktopFeed>, running: Arc<AtomicBool>, cli_port: Option<String>) -> io::Result<()> {
    let result = unsafe { run(feed, &running, cli_port) };
    running.store(false, Ordering::Relaxed);
    result
}

unsafe fn run(feed: Arc<DesktopFeed>, running: &AtomicBool, cli_port: Option<String>) -> io::Result<()> {
    let instance = GetModuleHandleW(null());
    let (large, small) = app_window_icons(instance);
    let cursor = LoadCursorW(null_mut(), IDC_ARROW);
    let classes: [(&str, WNDPROC, HICON, HICON); 3] = [
        (MAIN_CLASS, Some(window_proc), large, small),
        (VIDEO_CLASS, Some(video_proc), large, small),
        (progress::CLASS, Some(progress::window_proc), large, small),
    ];
    for (name, proc, icon, small) in classes {
        let name = wide(name);
        let class = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32, hInstance: instance,
            lpfnWndProc: proc, hCursor: cursor, hIcon: icon, hIconSm: small, lpszClassName: name.as_ptr(),
            ..Default::default()
        };
        if RegisterClassExW(&class) == 0 { return Err(io::Error::last_os_error()); }
    }
    let state = RefCell::new(Ui::new(Arc::clone(&feed), cli_port));
    let initial_dpi = windows_sys::Win32::UI::HiDpi::GetDpiForSystem() as i32;
    let hwnd = CreateWindowExW(0, wide(MAIN_CLASS).as_ptr(), wide("FabricMirror").as_ptr(),
        WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN, CW_USEDEFAULT, CW_USEDEFAULT,
        760 * initial_dpi / 96, 480 * initial_dpi / 96, null_mut(), null_mut(), instance,
        (&state as *const RefCell<Ui>).cast::<c_void>());
    if hwnd.is_null() { return Err(io::Error::last_os_error()); }
    apply_window_icons(hwnd);
    let result = state.borrow_mut().init(hwnd, instance);
    if let Err(error) = result {
        DestroyWindow(hwnd);
        return Err(error);
    }
    ShowWindow(hwnd, SW_SHOWNORMAL);
    UpdateWindow(hwnd);
    let wake = feed.wake as HANDLE;
    let mut message = MSG::default();
    while running.load(Ordering::Relaxed) {
        let wait = MsgWaitForMultipleObjectsEx(1, &wake, INFINITE, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
        if wait == WAIT_FAILED {
            let error = io::Error::last_os_error();
            state.borrow_mut().close_video();
            DestroyWindow(hwnd);
            return Err(error);
        }
        while PeekMessageW(&mut message, null_mut(), 0, 0, PM_REMOVE) != 0 {
            if message.message == WM_QUIT {
                state.borrow_mut().close_video();
                return Ok(());
            }
            let launcher = message.hwnd == hwnd || IsChild(hwnd, message.hwnd) != 0;
            if !launcher || IsDialogMessageW(hwnd, &message) == 0 {
                TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
        state.borrow_mut().apply_updates();
    }
    state.borrow_mut().close_video();
    DestroyWindow(hwnd);
    Ok(())
}

unsafe extern "system" fn window_proc(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if message == WM_NCCREATE {
        let create = &*(lparam as *const CREATESTRUCTW);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
    }
    if message == WM_DESTROY {
        PostQuitMessage(0);
        return 0;
    }
    let state = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<Ui>;
    if let Some(state) = state.as_ref() {
        if let Ok(mut ui) = state.try_borrow_mut() {
            match message {
                WM_PAINT => {
                    let mut paint = PAINTSTRUCT::default();
                    let dc = BeginPaint(hwnd, &mut paint);
                    if !ui.hwnd.is_null() { ui.paint(dc); }
                    EndPaint(hwnd, &paint);
                    return 0;
                }
                WM_ERASEBKGND => return 1,
                WM_DEVICECHANGE => {
                    ui.feed.device_change.store(true, Ordering::Release);
                    ui.refresh_drivers_when_visible();
                }
                WM_SIZE if !ui.wired.is_null() => { ui.layout(); return 0; }
                WM_GETMINMAXINFO => {
                    let info = &mut *(lparam as *mut MINMAXINFO);
                    info.ptMinTrackSize.x = ui.px(610);
                    info.ptMinTrackSize.y = ui.px(430);
                    return 0;
                }
                WM_DPICHANGED if !ui.wired.is_null() => {
                    ui.update_dpi();
                    let r = &*(lparam as *const RECT);
                    SetWindowPos(hwnd, null_mut(), r.left, r.top, r.right - r.left, r.bottom - r.top,
                        SWP_NOZORDER | SWP_NOACTIVATE);
                    ui.layout();
                    return 0;
                }
                WM_DRAWITEM if lparam != 0 => { ui.draw_button(&*(lparam as *const DRAWITEMSTRUCT)); return 1; }
                WM_COMMAND if (wparam >> 16) == BN_CLICKED as usize => match wparam & 0xffff {
                    DEVICE => { ui.choose_device(); return 0; }
                    SETUP => { ui.open_setup(); return 0; }
                    WIRED => {
                        if !ui.video.is_null() {
                            if IsIconic(ui.video) != 0 {
                                ShowWindow(ui.video, SW_RESTORE);
                                if let Some(size) = ui.pending_video_fit() {
                                    refit_video(ui.video, size, None);
                                }
                            }
                            SetForegroundWindow(ui.video);
                        } else if !ui.dialog_open.load(Ordering::Acquire) {
                            let start = !ui.feed.session_requested();
                            ui.feed.request_session(start);
                            ui.status = if start { WiredStatus::WaitingForDevice } else { WiredStatus::Standby };
                            InvalidateRect(hwnd, null(), 0);
                            InvalidateRect(ui.wired, null(), 0);
                        }
                        return 0;
                    }
                    id if ui.settings_command(id) => return 0,
                    _ => {}
                },
                WM_KEYDOWN if wparam == 0x71 => { ui.open_setup(); return 0; }
                _ => {}
            }
        }
    }
    DefWindowProcW(hwnd, message, wparam, lparam)
}

unsafe extern "system" fn video_proc(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if message == WM_NCCREATE {
        let create = &*(lparam as *const CREATESTRUCTW);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
    }
    if message == WM_ERASEBKGND { return 1; }
    let state = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<Ui>;
    if message == WM_CLOSE {
        if let Some(state) = state.as_ref() {
            if let Ok(mut ui) = state.try_borrow_mut() {
                ui.feed.request_session(false);
                ui.status = WiredStatus::Standby;
                ui.resolution = None;
                ui.fps = None;
                ui.close_video();
                InvalidateRect(ui.hwnd, null(), 0);
                InvalidateRect(ui.wired, null(), 0);
                return 0;
            }
        }
    }
    if message == WM_PAINT {
        let mut paint = PAINTSTRUCT::default();
        let dc = BeginPaint(hwnd, &mut paint);
        if let Some(state) = state.as_ref() {
            if let Ok(mut ui) = state.try_borrow_mut() { ui.paint_video(dc); }
        }
        EndPaint(hwnd, &paint);
        return 0;
    }
    if message == WM_SIZE {
        if wparam == SIZE_RESTORED as usize {
            let pending = state.as_ref().and_then(|state| state.try_borrow_mut().ok()?.pending_video_fit());
            if let Some(size) = pending { refit_video(hwnd, size, None); }
        }
        InvalidateRect(hwnd, null(), 0);
    }
    if message == WM_DPICHANGED || message == WM_DISPLAYCHANGE
        || (message == WM_SETTINGCHANGE && wparam == SPI_SETWORKAREA as usize)
    {
        if let Some(state) = state.as_ref() {
            // Release the borrow before SetWindowPos dispatches more window messages.
            let size = state.try_borrow_mut().ok().and_then(|mut ui| {
                if IsZoomed(hwnd) != 0 || IsIconic(hwnd) != 0 {
                    ui.refit_when_restored = true;
                    None
                } else {
                    ui.resolution.map(|size| ui.preview_size(size))
                }
            });
            if let Some(size) = size {
                let suggested = (message == WM_DPICHANGED && lparam != 0)
                    .then(|| (*(lparam as *const RECT), (wparam & 0xffff) as u32));
                refit_video(hwnd, size, suggested);
            }
        }
    }
    DefWindowProcW(hwnd, message, wparam, lparam)
}

unsafe fn refit_video(hwnd: HWND, size: (usize, usize), suggested: Option<(RECT, u32)>) {
    if IsZoomed(hwnd) != 0 || IsIconic(hwnd) != 0 { return; }
    let (monitor, dpi, anchor) = if let Some((bounds, dpi)) = suggested {
        (MonitorFromRect(&bounds, MONITOR_DEFAULTTONEAREST), dpi.max(96), Some(bounds))
    } else {
        let mut bounds = RECT::default();
        let anchor = (GetWindowRect(hwnd, &mut bounds) != 0).then_some(bounds);
        (MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), GetDpiForWindow(hwnd).max(96), anchor)
    };
    if let Some(bounds) = video_bounds(monitor, dpi, size, anchor) {
        SetWindowPos(hwnd, null_mut(), bounds.left, bounds.top,
            bounds.right - bounds.left, bounds.bottom - bounds.top, SWP_NOZORDER | SWP_NOACTIVATE);
    }
}

unsafe fn video_bounds(monitor: HMONITOR, dpi: u32, size: (usize, usize), anchor: Option<RECT>) -> Option<RECT> {
    let mut monitor_info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    if GetMonitorInfoW(monitor, &mut monitor_info) == 0 { return None; }
    let mut border = RECT::default();
    if AdjustWindowRectExForDpi(&mut border, VIDEO_STYLE, 0, VIDEO_EXT_STYLE, dpi) == 0 { return None; }
    let chrome = (border.right - border.left, border.bottom - border.top);
    let margin = (12 * dpi / 96) as i32;
    fit_video_bounds(monitor_info.rcWork, chrome, margin, size, anchor)
}

fn fit_video_bounds(work: RECT, chrome: (i32, i32), margin: i32, (width, height): (usize, usize), anchor: Option<RECT>) -> Option<RECT> {
    let available_width = work.right - work.left - 2 * margin - chrome.0;
    let available_height = work.bottom - work.top - 2 * margin - chrome.1;
    if width == 0 || height == 0 || available_width <= 0 || available_height <= 0 { return None; }
    let scale = (f64::from(available_width) / width as f64)
        .min(f64::from(available_height) / height as f64)
        .min(1.0);
    let outer_width = (width as f64 * scale).round().max(1.0) as i32 + chrome.0;
    let outer_height = (height as f64 * scale).round().max(1.0) as i32 + chrome.1;
    let anchor = anchor.unwrap_or(work);
    let left = (anchor.left + (anchor.right - anchor.left - outer_width) / 2)
        .clamp(work.left + margin, work.right - margin - outer_width);
    let top = (anchor.top + (anchor.bottom - anchor.top - outer_height) / 2)
        .clamp(work.top + margin, work.bottom - margin - outer_height);
    Some(rect(left, top, left + outer_width, top + outer_height))
}

#[cfg(test)]
mod tests {
    use super::{fit_video_bounds, rect};

    #[test]
    fn preview_fits_phone_and_tablet_in_both_orientations() {
        let margin = 18;
        let chrome = (24, 59);
        // Secondary monitor to the left, with the taskbar excluded from its work area.
        let work = rect(-1920, 0, 0, 1032);
        let anchor = rect(-270, 780, 700, 1700);
        for (width, height) in [(828, 1792), (1792, 828), (1200, 1600), (1600, 1200)] {
            let bounds = fit_video_bounds(work, chrome, margin, (width, height), Some(anchor)).unwrap();
            assert!(bounds.left >= work.left + margin && bounds.right <= work.right - margin);
            assert!(bounds.top >= work.top + margin && bounds.bottom <= work.bottom - margin);
            let client_width = bounds.right - bounds.left - chrome.0;
            let client_height = bounds.bottom - bounds.top - chrome.1;
            let expected_width = f64::from(client_height) * width as f64 / height as f64;
            assert!((f64::from(client_width) - expected_width).abs() <= 1.1);
        }
    }

    #[test]
    fn small_frames_keep_native_size_and_center_when_opened() {
        let bounds = fit_video_bounds(rect(0, 0, 1920, 1032), (16, 39), 12, (480, 640), None).unwrap();
        assert_eq!(bounds.right - bounds.left, 496);
        assert_eq!(bounds.bottom - bounds.top, 679);
        assert_eq!(bounds.left, 712);
        assert_eq!(bounds.top, 176);
    }
}

fn status_text(status: &WiredStatus) -> (&'static str, String) {
    match status {
        WiredStatus::WaitingForDevice => ("Connect your device", "Connect an unlocked iPhone or iPad with a USB data cable.".into()),
        WiredStatus::ChooseDevice => ("Choose a device", "Use Choose device to select the iPhone or iPad to mirror.".into()),
        WiredStatus::Connecting(_) => ("Connecting", "Keep your device connected and unlocked.".into()),
        WiredStatus::Streaming(_) => ("Mirroring", format!("Select {VIDEO_TITLE} in OBS Window Capture.")),
        WiredStatus::NeedsUnlock => ("Unlock your device", "Unlock your iPhone or iPad screen to continue.".into()),
        WiredStatus::NeedsTrust | WiredStatus::TrustBeforeDriver | WiredStatus::TrustRejected => ("Trust this computer", "Unlock your iPhone or iPad and tap Trust when prompted. Open USB setup if Apple Devices needs to be opened.".into()),
        WiredStatus::NeedsDriver => ("USB driver setup needed", "Click USB setup (or press F2) to enable wired video mirroring.".into()),
        WiredStatus::DockDriverBlocked(_) => ("USB driver blocked", "Windows blocked the USB driver. Click USB setup (or press F2) to restore your standard Apple connection.".into()),
        WiredStatus::NeedsRestart => ("Restart Windows once", "Windows finished staging the USB driver and needs one restart. Restart Windows once, then reopen FabricMirror.".into()),
        _ => ("Waiting for video", status.to_string()),
    }
}

fn setup_available(status: &WiredStatus) -> bool {
    matches!(status, WiredStatus::NeedsTrust | WiredStatus::NeedsDriver | WiredStatus::TrustBeforeDriver
        | WiredStatus::TrustRejected | WiredStatus::DockDriverBlocked(_))
}

fn theme_path() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("FabricMirror").join("appearance.txt"))
}

fn load_theme() -> bool {
    if let Some(saved) = theme_path().and_then(|path| std::fs::read_to_string(path).ok()) {
        match saved.trim() {
            "light" => return false,
            "dark" => return true,
            _ => {}
        }
    }
    let mut light = 1u32;
    let mut len = 4;
    unsafe {
        RegGetValueW(HKEY_CURRENT_USER, wide(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize").as_ptr(),
            wide("AppsUseLightTheme").as_ptr(), RRF_RT_REG_DWORD, null_mut(), (&mut light as *mut u32).cast(), &mut len);
    }
    light == 0
}

fn save_theme(dark: bool) -> io::Result<()> {
    let path = theme_path().ok_or_else(|| io::Error::other("Windows local app data is unavailable"))?;
    settings::save_preference_file(&path, if dark { "dark" } else { "light" })
}

unsafe fn load_icon(instance: HINSTANCE, resource: usize, size: i32) -> HICON {
    LoadImageW(instance, resource as *const u16, IMAGE_ICON, size, size, LR_DEFAULTCOLOR)
}

unsafe fn load_shared_app_icon(instance: HINSTANCE, size: i32) -> HICON {
    let icon = LoadImageW(instance, APP_ICON_RESOURCE as *const u16, IMAGE_ICON, size, size, LR_DEFAULTCOLOR | LR_SHARED);
    if !icon.is_null() {
        return icon;
    }
    LoadImageW(instance, APP_ICON_RESOURCE as *const u16, IMAGE_ICON, 0, 0, LR_DEFAULTSIZE | LR_SHARED)
}

unsafe fn app_window_icons(instance: HINSTANCE) -> (HICON, HICON) {
    let big_px = GetSystemMetrics(SM_CXICON).max(32);
    let small_px = GetSystemMetrics(SM_CXSMICON).max(16);
    (
        load_shared_app_icon(instance, big_px),
        load_shared_app_icon(instance, small_px),
    )
}

pub(super) unsafe fn apply_window_icons(hwnd: HWND) {
    let (large, small) = app_window_icons(GetModuleHandleW(null()));
    if !large.is_null() {
        SendMessageW(hwnd, WM_SETICON, ICON_BIG as usize, large as isize);
    }
    if !small.is_null() {
        SendMessageW(hwnd, WM_SETICON, ICON_SMALL as usize, small as isize);
    }
}

unsafe fn font(height: i32, weight: i32) -> HFONT {
    CreateFontW(-height, 0, 0, 0, weight, 0, 0, 0, DEFAULT_CHARSET as u32, OUT_DEFAULT_PRECIS as u32,
        CLIP_DEFAULT_PRECIS as u32, CLEARTYPE_QUALITY as u32, DEFAULT_PITCH as u32, wide("Segoe UI").as_ptr())
}

unsafe fn client_size(hwnd: HWND) -> (usize, usize) {
    let mut bounds = RECT::default();
    GetClientRect(hwnd, &mut bounds);
    (bounds.right.max(0) as usize, bounds.bottom.max(0) as usize)
}

unsafe fn invalidate_footer(hwnd: HWND, height: i32) {
    let (w, h) = client_size(hwnd);
    InvalidateRect(hwnd, &rect(0, (h as i32 - height).max(0), w as i32, h as i32), 0);
}

unsafe fn fill(dc: HDC, bounds: RECT, color: u32) {
    let brush = CreateSolidBrush(color_ref(color));
    if !brush.is_null() {
        FillRect(dc, &bounds, brush);
        DeleteObject(brush);
    }
}

unsafe fn text(dc: HDC, font: HFONT, color: u32, value: &str, mut bounds: RECT, flags: u32) {
    let old = if font.is_null() { null_mut() } else { SelectObject(dc, font) };
    SetBkMode(dc, TRANSPARENT as i32);
    SetTextColor(dc, color_ref(color));
    let words: Vec<u16> = value.encode_utf16().collect();
    DrawTextW(dc, words.as_ptr(), words.len() as i32, &mut bounds, flags | DT_NOPREFIX);
    if !old.is_null() { SelectObject(dc, old); }
}

unsafe fn paint_bitmap(dc: HDC, (width, height): (usize, usize), frame: &VideoFrame) {
    fill(dc, rect(0, 0, width as i32, height as i32), 0);
    let scale = (width as f64 / frame.width as f64).min(height as f64 / frame.height as f64);
    let w = (frame.width as f64 * scale) as i32;
    let h = (frame.height as f64 * scale) as i32;
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: frame.width as i32, biHeight: -(frame.height as i32), biPlanes: 1,
            biBitCount: 32, biCompression: BI_RGB, ..Default::default()
        },
        ..Default::default()
    };
    SetStretchBltMode(dc, COLORONCOLOR as i32);
    StretchDIBits(dc, (width as i32 - w) / 2, (height as i32 - h) / 2, w, h, 0, 0,
        frame.width as i32, frame.height as i32, frame.pixels.as_ptr().cast(), &info, DIB_RGB_COLORS, SRCCOPY);
}

fn rect(left: i32, top: i32, right: i32, bottom: i32) -> RECT { RECT { left, top, right, bottom } }

fn color_ref(rgb: u32) -> u32 { ((rgb & 0xff) << 16) | (rgb & 0xff00) | ((rgb >> 16) & 0xff) }

fn wide(value: &str) -> Vec<u16> { value.encode_utf16().chain([0]).collect() }
