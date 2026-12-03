use super::*;
use crate::device::list_wired_devices;
use crate::windows_setup::{self, driver, DeviceIdentity, DriverBinding, SetupReport};
use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
use windows_sys::Win32::System::Registry::{
    HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ,
};
use windows_sys::Win32::System::SystemInformation::{
    GetLogicalProcessorInformationEx, GlobalMemoryStatusEx, RelationProcessorCore, MEMORYSTATUSEX,
};
use windows_sys::Win32::System::Threading::{GetActiveProcessorCount, ALL_PROCESSOR_GROUPS};

pub(super) const SETTINGS: usize = 1020;
const TABS: usize = 1021;
const ACTIONS: usize = 1024;
const TAB_LABELS: [&str; 3] = ["General", "System Summary", "Drivers"];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Preferences {
    pub play_audio: bool,
    pub limit_to_30_fps: bool,
    pub preview_max_edge: Option<usize>,
}

impl Default for Preferences {
    fn default() -> Self {
        Self { play_audio: true, limit_to_30_fps: false, preview_max_edge: None }
    }
}

impl Preferences {
    pub(super) fn load() -> Self {
        preferences_path().and_then(|path| std::fs::read_to_string(path).ok())
            .map_or_else(Self::default, |text| Self::parse(&text))
    }

    fn parse(text: &str) -> Self {
        let mut preferences = Self::default();
        for line in text.lines() {
            match line.trim() {
                "audio=off" => preferences.play_audio = false,
                "fps=30" => preferences.limit_to_30_fps = true,
                "size=1280" => preferences.preview_max_edge = Some(1280),
                "size=1920" => preferences.preview_max_edge = Some(1920),
                _ => {}
            }
        }
        preferences
    }

    fn save(self) -> io::Result<()> {
        let path = preferences_path().ok_or_else(|| io::Error::other("Windows local app data is unavailable"))?;
        let audio = if self.play_audio { "on" } else { "off" };
        let fps = if self.limit_to_30_fps { "30" } else { "native" };
        let size = self.preview_max_edge.map_or_else(|| "fit".into(), |edge| edge.to_string());
        save_preference_file(&path, &format!("audio={audio}\nfps={fps}\nsize={size}\n"))
    }

    pub(super) fn preview_size(self, (width, height): (usize, usize)) -> (usize, usize) {
        let longest = width.max(height);
        let Some(limit) = self.preview_max_edge.filter(|&limit| longest > limit) else {
            return (width, height);
        };
        let scale = limit as f64 / longest as f64;
        (((width as f64 * scale).round() as usize).max(1), ((height as f64 * scale).round() as usize).max(1))
    }
}

fn preferences_path() -> Option<PathBuf> {
    Some(theme_path()?.with_file_name("preferences.txt"))
}

pub(super) fn save_preference_file(path: &std::path::Path, value: &str) -> io::Result<()> {
    std::fs::create_dir_all(path.parent().unwrap())?;
    let staged = path.with_extension(format!("{}.tmp", std::process::id()));
    let result = std::fs::write(&staged, value).and_then(|()| std::fs::rename(&staged, path));
    if result.is_err() { let _ = std::fs::remove_file(staged); }
    result
}

struct DriverRow {
    device: WiredDevice,
    identity: Option<DeviceIdentity>,
    report: SetupReport,
}

impl DriverRow {
    fn label(&self) -> String {
        format!("{} (USB {})", self.device.product_name.as_deref().unwrap_or("Apple mobile device"), self.device.id)
    }
}

pub(super) struct DriverUpdate {
    rows: Result<Vec<DriverRow>, String>,
    error: Option<String>,
}

fn read_drivers(error: Option<String>) -> DriverUpdate {
    let rows = list_wired_devices().map_err(|error| error.to_string()).map(|devices| {
        devices.into_iter().map(|device| DriverRow {
            identity: windows_setup::device_identity(&device),
            report: windows_setup::diagnose(&device),
            device,
        }).collect()
    });
    DriverUpdate { rows, error }
}

#[derive(Clone, Copy, PartialEq)]
enum Page { General, System, Drivers }

pub(super) struct Settings {
    page: Option<Page>,
    gear: HWND,
    tabs: [HWND; 3],
    actions: [HWND; 4],
    icons: [HICON; 2],
    summary: Vec<(&'static str, String)>,
    drivers: Vec<DriverRow>,
    driver_port: Option<String>,
    scanning: bool,
    driver_error: Option<String>,
    save_error: Option<String>,
}

impl Settings {
    pub(super) fn new() -> Self {
        Self {
            page: None, gear: null_mut(), tabs: [null_mut(); 3], actions: [null_mut(); 4],
            icons: [null_mut(); 2], summary: Vec::new(), drivers: Vec::new(), driver_port: None,
            scanning: false, driver_error: None, save_error: None,
        }
    }

    pub(super) fn is_open(&self) -> bool { self.page.is_some() }

    fn selected_driver(&self) -> Option<&DriverRow> {
        let port = self.driver_port.as_deref()?;
        self.drivers.iter().find(|row| row.device.id.to_string() == port)
    }

    pub(super) unsafe fn update_icons(&mut self, module: HINSTANCE, size: i32) {
        for icon in self.icons {
            if !icon.is_null() { DestroyIcon(icon); }
        }
        self.icons = [load_icon(module, 104, size), load_icon(module, 105, size)];
    }
}

impl Drop for Settings {
    fn drop(&mut self) {
        for icon in self.icons {
            if !icon.is_null() { unsafe { DestroyIcon(icon) }; }
        }
    }
}

impl Ui {
    pub(super) unsafe fn create_settings_controls(&mut self, create: &impl Fn(usize, &str) -> HWND) -> bool {
        self.settings.gear = create(SETTINGS, "Settings");
        for (index, name) in TAB_LABELS.iter().enumerate() {
            self.settings.tabs[index] = create(TABS + index, name);
        }
        for (index, button) in self.settings.actions.iter_mut().enumerate() {
            *button = create(ACTIONS + index, "");
        }
        !self.settings.gear.is_null()
            && self.settings.tabs.iter().chain(&self.settings.actions).all(|button| !button.is_null())
    }

    pub(super) unsafe fn layout_settings(&self, width: i32) {
        let px = |value| self.px(value);
        MoveWindow(self.settings.gear, width - px(20 + 102), px(14), px(102), px(34), 1);
        for (index, button) in self.settings.tabs.iter().enumerate() {
            MoveWindow(*button, px(20), px(81 + index as i32 * 43), px(148), px(35), 1);
        }
        let (left, size, positions) = match self.settings.page {
            Some(Page::General) => (width - px(20 + 174), px(174), [116, 160, 204, 248]),
            Some(Page::Drivers) => (px(193), px(143), [112, 289, 289, 289]),
            _ => (px(193), px(143), [112; 4]),
        };
        for (index, button) in self.settings.actions.iter().enumerate() {
            let (left, size) = if self.settings.page == Some(Page::Drivers) {
                match index {
                    0 => (left, (width - left - px(20)).clamp(px(143), px(396))),
                    _ => (left + px((index as i32 - 1) * 122), px(114)),
                }
            } else { (left, size) };
            MoveWindow(*button, left, px(positions[index]), size, px(32), 1);
        }
    }

    fn settings_action_label(&self, index: usize) -> Option<String> {
        match self.settings.page? {
            Page::General => {
                let prefs = self.feed.preferences();
                Some(match index {
                    0 => if self.dark { "Dark".into() } else { "Light".into() },
                    1 => if prefs.play_audio { "Video + Audio".into() } else { "Video only".into() },
                    2 => prefs.preview_max_edge.map_or_else(|| "Fit monitor".into(), |edge| format!("{edge} px max")),
                    3 => if prefs.limit_to_30_fps { "30 fps".into() } else { "Native".into() },
                    _ => return None,
                })
            }
            Page::System => (index == 0).then(|| "Refresh".into()),
            Page::Drivers => Some(match index {
                0 => self.settings.selected_driver().map(DriverRow::label).unwrap_or_else(|| "Choose a connected device".into()),
                1 => "Refresh".into(),
                2 => "Install driver".into(),
                3 => "Restore Apple".into(),
                _ => return None,
            }),
        }
    }

    pub(super) unsafe fn update_settings_actions(&self) {
        let visible = self.settings.is_open();
        SetWindowTextW(self.settings.gear, wide(if visible { "Back" } else { "Settings" }).as_ptr());
        for button in self.settings.tabs {
            ShowWindow(button, if visible { SW_SHOWNA } else { SW_HIDE });
            InvalidateRect(button, null(), 0);
        }
        for (index, button) in self.settings.actions.iter().enumerate() {
            let label = self.settings_action_label(index);
            if let Some(label) = &label { SetWindowTextW(*button, wide(label).as_ptr()); }
            ShowWindow(*button, if label.is_some() { SW_SHOWNA } else { SW_HIDE });
            let available = if self.settings.page == Some(Page::Drivers) {
                let can_change = !self.feed.session_requested() && !self.settings.scanning
                    && !self.dialog_open.load(Ordering::Acquire);
                let row = self.settings.selected_driver();
                match index {
                    0 => !self.settings.drivers.is_empty() && !self.settings.scanning,
                    1 => !self.settings.scanning,
                    2 => can_change && row.is_some_and(|row| row.identity.is_some()
                        && row.report.driver == DriverBinding::AppleComposite
                        && matches!(row.report.check(), Err(crate::usb::UsbError::DriverRequired))),
                    3 => can_change && row.is_some_and(|row| row.identity.is_some()
                        && matches!(row.report.driver, DriverBinding::Dock | DriverBinding::DockBlocked(_))),
                    _ => false,
                }
            } else { label.is_some() };
            EnableWindow(*button, i32::from(available));
            InvalidateRect(*button, null(), 0);
        }
        InvalidateRect(self.settings.gear, null(), 0);
    }

    pub(super) unsafe fn draw_settings_button(&self, item: &DRAWITEMSTRUCT) -> bool {
        let id = item.CtlID as usize;
        let index = id.wrapping_sub(ACTIONS);
        let tab = id.wrapping_sub(TABS);
        let label = if id == SETTINGS {
            if self.settings.is_open() { "Back".into() } else { "Settings".into() }
        } else if let Some(label) = TAB_LABELS.get(tab) {
            (*label).into()
        } else if index < self.settings.actions.len() {
            self.settings_action_label(index).unwrap_or_default()
        } else { return false };
        let area = item.rcItem;
        let inner = rect(area.left + 1, area.top + 1, area.right - 1, area.bottom - 1);
        let active = self.settings.page.is_some_and(|page| page as usize == tab);
        fill(item.hDC, area, self.palette.line);
        let background = if active || item.itemState & ODS_SELECTED != 0 { self.palette.pressed } else { self.palette.action };
        fill(item.hDC, inner, background);
        let color = if item.itemState & ODS_DISABLED != 0 { self.palette.secondary } else { self.palette.blue };
        let mut bounds = rect(inner.left + self.px(7), inner.top, inner.right - self.px(7), inner.bottom);
        if id == SETTINGS && !self.settings.is_open() {
            let icon = self.settings.icons[usize::from(self.dark)];
            if !icon.is_null() {
                DrawIconEx(item.hDC, self.px(9), self.px(8), icon, self.px(18), self.px(18), 0, null_mut(), DI_NORMAL);
                bounds.left += self.px(17);
            }
        }
        text(item.hDC, self.text_font, color, &label, bounds, DT_SINGLELINE | DT_CENTER | DT_VCENTER | DT_END_ELLIPSIS);
        if item.itemState & ODS_FOCUS != 0 {
            DrawFocusRect(item.hDC, &rect(inner.left + 2, inner.top + 2, inner.right - 2, inner.bottom - 2));
        }
        true
    }

    pub(super) unsafe fn paint_settings(&self, dc: HDC, width: i32, height: i32) {
        let Some(page) = self.settings.page else { return };
        let x = self.px(193);
        let right = width - self.px(20);
        let label = |value: &str, y| text(dc, self.text_font, self.palette.secondary, value,
            rect(x, self.px(y), right, self.px(y + 26)), DT_SINGLELINE | DT_END_ELLIPSIS);
        let detail = |value: &str, y| text(dc, self.text_font, self.palette.secondary, value,
            rect(x, self.px(y), right, height - self.px(12)), DT_WORDBREAK);
        fill(dc, rect(self.px(180), self.px(70), self.px(180) + 1, height - self.px(20)), self.palette.line);
        text(dc, self.heading_font, self.palette.text, TAB_LABELS[page as usize],
            rect(x, self.px(73), right, self.px(108)), DT_SINGLELINE | DT_END_ELLIPSIS);
        match page {
            Page::General => {
                for (name, y) in [("Appearance", 124), ("Casting", 168), ("Preview size", 212), ("Preview frame rate", 256)] {
                    label(name, y);
                }
                detail(self.settings.save_error.as_deref().unwrap_or("Casting and preview changes apply to the next wired connection. Preview size sets the starting window size."), 299);
            }
            Page::System => {
                for (index, (name, value)) in self.settings.summary.iter().enumerate() {
                    let y = 158 + index as i32 * 33;
                    label(name, y);
                    text(dc, self.text_font, self.palette.text, value,
                        rect(x + self.px(103), self.px(y), right, self.px(y + 26)), DT_SINGLELINE | DT_END_ELLIPSIS);
                }
            }
            Page::Drivers => {
                if let Some(row) = self.settings.selected_driver() {
                    label(&format!("USB driver: {}", row.report.driver), 158);
                    label(&format!("Trust: {}", row.report.pairing), 188);
                    let packages = row.report.matching_driver_packages
                        .map_or_else(|| "Unavailable".into(), |count| count.to_string());
                    label(&format!("Matching packages in Windows: {packages}"), 218);
                    let message = if self.feed.session_requested() {
                        "Stop the wired session before changing drivers.".into()
                    } else {
                        row.report.check().err().map_or_else(|| "Ready for wired mirroring.".into(), |error| error.to_string())
                    };
                    label(&message, 248);
                } else {
                    label(if self.settings.scanning { "Checking USB devices…" } else { "Connect an iPhone or iPad by USB." }, 158);
                }
                if self.installing {
                    detail("Waiting for Windows administrator approval or driver setup to finish.", 333);
                } else if let Some(error) = &self.settings.driver_error {
                    detail(error, 333);
                }
            }
        }
    }

    pub(super) unsafe fn settings_command(&mut self, id: usize) -> bool {
        match id {
            SETTINGS => self.settings.page = (!self.settings.is_open()).then_some(Page::General),
            TABS => self.settings.page = Some(Page::General),
            value if value == TABS + 1 => {
                self.settings.page = Some(Page::System);
                self.settings.summary = system_summary(self.hwnd);
            }
            value if value == TABS + 2 => {
                self.settings.page = Some(Page::Drivers);
                self.refresh_drivers();
            }
            ACTIONS..=1027 => self.settings_action(id - ACTIONS),
            _ => return false,
        }
        self.layout();
        self.update_actions();
        true
    }

    unsafe fn settings_action(&mut self, index: usize) {
        match self.settings.page {
            Some(Page::General) => {
                if index == 0 {
                    if let Some(choice) = self.settings_menu(index, &["Light", "Dark"], usize::from(self.dark)) {
                        let dark = choice == 1;
                        self.settings.save_error = match save_theme(dark) {
                            Ok(()) => {
                                self.dark = dark;
                                self.palette = Palette::for_mode(dark);
                                self.apply_theme();
                                None
                            }
                            Err(error) => Some(format!("Could not save appearance: {error}")),
                        };
                    }
                    return;
                }
                let mut prefs = self.feed.preferences();
                match index {
                    1 => {
                        let Some(choice) = self.settings_menu(index, &["Video + Audio", "Video only"], usize::from(!prefs.play_audio)) else { return };
                        prefs.play_audio = choice == 0;
                    }
                    2 => {
                        let limits = [None, Some(1280), Some(1920)];
                        let current = limits.iter().position(|&limit| limit == prefs.preview_max_edge).unwrap_or(0);
                        let Some(choice) = self.settings_menu(index, &["Fit monitor", "1280 px max", "1920 px max"], current) else { return };
                        prefs.preview_max_edge = limits[choice];
                    }
                    3 => {
                        let Some(choice) = self.settings_menu(index, &["Native", "30 fps"], usize::from(prefs.limit_to_30_fps)) else { return };
                        prefs.limit_to_30_fps = choice == 1;
                    }
                    _ => return,
                }
                self.settings.save_error = match prefs.save() {
                    Ok(()) => { self.feed.updates.lock().unwrap().preferences = prefs; None }
                    Err(error) => Some(format!("Could not save settings: {error}")),
                };
            }
            Some(Page::System) if index == 0 => self.settings.summary = system_summary(self.hwnd),
            Some(Page::Drivers) => match index {
                0 => {
                    let labels: Vec<_> = self.settings.drivers.iter().map(DriverRow::label).collect();
                    let labels: Vec<_> = labels.iter().map(String::as_str).collect();
                    let selected = self.settings.drivers.iter().position(|row|
                        self.settings.driver_port.as_ref() == Some(&row.device.id.to_string()));
                    if let Some(choice) = self.settings_menu(index, &labels, selected.unwrap_or(usize::MAX)) {
                        self.settings.driver_port = Some(self.settings.drivers[choice].device.id.to_string());
                    }
                }
                1 => self.refresh_drivers(),
                2 => self.change_driver(driver::TargetDriver::Dock),
                3 => self.change_driver(driver::TargetDriver::Apple),
                _ => {}
            },
            _ => {}
        }
    }

    unsafe fn settings_menu(&self, action: usize, labels: &[&str], selected: usize) -> Option<usize> {
        let menu = CreatePopupMenu();
        if menu.is_null() { return None; }
        for (index, &label) in labels.iter().enumerate() {
            let flags = MF_STRING | if selected == index { MF_CHECKED } else { 0 };
            AppendMenuW(menu, flags, index + 1, wide(label).as_ptr());
        }
        let mut button = RECT::default();
        GetWindowRect(self.settings.actions[action], &mut button);
        let result = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_NONOTIFY,
            button.left, button.bottom, 0, self.hwnd, null());
        DestroyMenu(menu);
        (result as usize).checked_sub(1).filter(|&index| index < labels.len())
    }

    pub(super) fn refresh_drivers_when_visible(&mut self) {
        if self.settings.page == Some(Page::Drivers) { self.refresh_drivers(); }
    }

    fn refresh_drivers(&mut self) {
        if self.settings.scanning { return; }
        self.settings.scanning = true;
        let feed = Arc::clone(&self.feed);
        std::thread::spawn(move || feed.publish_driver_update(read_drivers(None)));
    }

    pub(super) fn update_driver_results(&mut self, update: DriverUpdate) {
        self.settings.scanning = false;
        self.settings.driver_error = update.error;
        match update.rows {
            Ok(rows) => self.settings.drivers = rows,
            Err(error) => {
                self.settings.drivers.clear();
                self.settings.driver_error.get_or_insert(error);
            }
        }
        if self.settings.selected_driver().is_none() {
            let preferred = self.cli_port.clone().or_else(|| self.feed.selected_port());
            self.settings.driver_port = preferred.filter(|port| self.settings.drivers.iter()
                .any(|row| row.device.id.to_string() == *port)).or_else(|| {
                    match self.settings.drivers.as_slice() {
                        [row] => Some(row.device.id.to_string()),
                        _ => None,
                    }
                });
        }
    }

    fn change_driver(&mut self, target: driver::TargetDriver) {
        if self.feed.session_requested() || self.settings.scanning { return; }
        let Some(row) = self.settings.selected_driver() else { return };
        let Some(identity) = row.identity.as_ref().cloned() else { return };
        let port = row.device.id.clone();
        if self.dialog_open.swap(true, Ordering::AcqRel) { return; }
        self.settings.scanning = true;
        let dialog = Arc::clone(&self.dialog_open);
        let feed = Arc::clone(&self.feed);
        std::thread::spawn(move || {
            let result = (|| {
                let devices = list_wired_devices().map_err(|error| error.to_string())?;
                let device = devices.iter().find(|device| device.id == port)
                    .ok_or("The selected device was disconnected. Refresh and choose it again.")?;
                if windows_setup::device_identity(device).as_ref() != Some(&identity) {
                    return Err("A different device is on the selected USB port. Refresh and select it again.".into());
                }
                driver::request_with_progress(device, target, false, &|progress| {
                    feed.publish_driver_progress(progress);
                })
            })();
            dialog.store(false, Ordering::Release);
            feed.publish_driver_update(read_drivers(result.err()));
        });
    }
}

fn system_summary(hwnd: HWND) -> Vec<(&'static str, String)> {
    let unavailable = || "Unavailable".to_owned();
    let windows_version = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";
    let build = registry_string(windows_version, "CurrentBuildNumber");
    let windows = build.as_deref().and_then(|value| value.parse::<u32>().ok()).map(|version| {
        let family = if version >= 22000 { "Windows 11" } else { "Windows 10" };
        let display = registry_string(windows_version, "DisplayVersion").unwrap_or_default();
        let edition = registry_string(windows_version, "EditionID").unwrap_or_default();
        let edition = match edition.as_str() { "Professional" => "Pro", "Core" => "Home", other => other };
        format!("{family} {edition} {display} (build {version})")
    }).unwrap_or_else(unavailable);
    let cpu_key = r"HARDWARE\DESCRIPTION\System\CentralProcessor\0";
    let cpu = registry_string(cpu_key, "ProcessorNameString").unwrap_or_else(unavailable);
    let threads = unsafe { GetActiveProcessorCount(ALL_PROCESSOR_GROUPS) };
    let processors = physical_cores().map_or_else(|| format!("{threads} logical processors"), |cores| format!("{cores} cores / {threads} threads"));
    let mut mem = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    let memory = if unsafe { GlobalMemoryStatusEx(&mut mem) } != 0 {
        format!("{:.1} GiB used / {:.1} GiB total", gib(mem.ullTotalPhys.saturating_sub(mem.ullAvailPhys)), gib(mem.ullTotalPhys))
    } else { unavailable() };
    let drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
    let (mut free, mut total) = (0, 0);
    let storage = if unsafe { GetDiskFreeSpaceExW(wide(&format!(r"{drive}\")).as_ptr(),
        null_mut(), &mut total, &mut free) } != 0
    {
        format!("{drive}  {:.1} GiB free / {:.1} GiB total", gib(free), gib(total))
    } else { unavailable() };
    let (gpu, resolution) = monitor_summary(hwnd);
    vec![("Windows", windows), ("Processor", cpu), ("CPU topology", processors), ("Memory", memory),
        ("System drive", storage), ("Graphics", gpu), ("Display", resolution)]
}

fn registry_string(path: &str, key: &str) -> Option<String> {
    let mut buffer = [0u16; 256];
    let mut length = std::mem::size_of_val(&buffer) as u32;
    let rc = unsafe { RegGetValueW(HKEY_LOCAL_MACHINE, wide(path).as_ptr(), wide(key).as_ptr(),
        RRF_RT_REG_SZ, null_mut(), buffer.as_mut_ptr().cast(), &mut length) };
    (rc == 0).then(|| clean_wide(&buffer)).filter(|value| !value.is_empty())
}

fn clean_wide(value: &[u16]) -> String {
    let end = value.iter().position(|&unit| unit == 0).unwrap_or(value.len());
    String::from_utf16_lossy(&value[..end]).trim().to_owned()
}

fn gib(bytes: u64) -> f64 { bytes as f64 / 1_073_741_824.0 }

fn physical_cores() -> Option<usize> {
    let mut size = 0;
    unsafe { GetLogicalProcessorInformationEx(RelationProcessorCore, null_mut(), &mut size) };
    if size == 0 { return None; }
    let mut buffer = vec![0usize; (size as usize).div_ceil(std::mem::size_of::<usize>())];
    if unsafe { GetLogicalProcessorInformationEx(RelationProcessorCore, buffer.as_mut_ptr().cast(), &mut size) } == 0 {
        return None;
    }
    let bytes = unsafe { std::slice::from_raw_parts(buffer.as_ptr().cast::<u8>(), size as usize) };
    let mut remaining = bytes;
    let mut cores = 0;
    while !remaining.is_empty() {
        let entry_len = u32::from_le_bytes(remaining.get(4..8)?.try_into().ok()?) as usize;
        if entry_len < 8 || entry_len > remaining.len() { return None; }
        cores += 1;
        remaining = &remaining[entry_len..];
    }
    Some(cores)
}

fn monitor_summary(hwnd: HWND) -> (String, String) {
    unsafe {
        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        if GetMonitorInfoW(monitor, &mut info.monitorInfo) == 0 {
            return ("Unavailable".into(), "Unavailable".into());
        }
        let monitor = info.monitorInfo.rcMonitor;
        let resolution = format!("{} × {} pixels", monitor.right - monitor.left, monitor.bottom - monitor.top);
        let mut adapter = DISPLAY_DEVICEW { cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32, ..Default::default() };
        let gpu = (0..).find_map(|index| {
            if EnumDisplayDevicesW(null(), index, &mut adapter, 0) == 0 { return Some("Unavailable".into()); }
            (clean_wide(&adapter.DeviceName) == clean_wide(&info.szDevice)).then(|| clean_wide(&adapter.DeviceString))
        }).unwrap_or_else(|| "Unavailable".into());
        (gpu, resolution)
    }
}

#[cfg(test)]
mod tests {
    use super::Preferences;

    #[test]
    fn wired_preferences_parse_and_size_preserves_orientation() {
        let prefs = Preferences::parse("audio=off\nfps=30\nsize=1280\n");
        assert!(!prefs.play_audio && prefs.limit_to_30_fps);
        assert_eq!(prefs.preview_size((1200, 1600)), (960, 1280));
        assert_eq!(prefs.preview_size((1600, 1200)), (1280, 960));
        assert_eq!(prefs.preview_size((640, 480)), (640, 480));
        assert_eq!(Preferences::parse("fps=bad\nsize=0"), Preferences::default());
    }
}
