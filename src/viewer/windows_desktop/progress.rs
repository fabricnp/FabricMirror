use super::*;

pub(super) const CLASS: &str = "FabricMirrorDriverProgress";
const TIMER: usize = 1;

pub(super) struct ProgressWindow {
    hwnd: HWND,
    icon: HICON,
    phase: DriverProgress,
    started: Instant,
}

impl ProgressWindow {
    pub(super) fn new() -> Self {
        Self { hwnd: null_mut(), icon: null_mut(), phase: DriverProgress::Idle, started: Instant::now() }
    }

    unsafe fn close(&mut self) {
        if !self.hwnd.is_null() {
            let hwnd = self.hwnd;
            self.hwnd = null_mut();
            KillTimer(hwnd, TIMER);
            if IsWindow(hwnd) != 0 { DestroyWindow(hwnd); }
        }
        if !self.icon.is_null() {
            DestroyIcon(self.icon);
            self.icon = null_mut();
        }
    }
}

impl Drop for ProgressWindow {
    fn drop(&mut self) { unsafe { self.close() } }
}

impl Ui {
    pub(super) unsafe fn update_progress(&mut self, phase: DriverProgress) {
        if self.progress.phase == phase { return; }
        self.progress.phase = phase;
        if phase == DriverProgress::Idle {
            self.progress.close();
            return;
        }
        if self.progress.hwnd.is_null() {
            let module = GetModuleHandleW(null());
            let mut anchor = RECT::default();
            GetWindowRect(self.hwnd, &mut anchor);
            let mut work = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
            let monitor = MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST);
            if GetMonitorInfoW(monitor, &mut work) == 0 { work.rcWork = anchor; }
            let bounds = work.rcWork;
            let width = self.px(460).min((bounds.right - bounds.left).max(1));
            let height = self.px(168).min((bounds.bottom - bounds.top).max(1));
            let left = (anchor.left + (anchor.right - anchor.left - width) / 2).clamp(bounds.left, bounds.right - width);
            let top = (anchor.top + (anchor.bottom - anchor.top - height) / 2).clamp(bounds.top, bounds.bottom - height);
            let state = GetWindowLongPtrW(self.hwnd, GWLP_USERDATA) as *const c_void;
            let hwnd = CreateWindowExW(WS_EX_DLGMODALFRAME, wide(CLASS).as_ptr(), wide("FabricMirror USB Setup").as_ptr(),
                WS_OVERLAPPED | WS_CAPTION, left, top, width, height,
                self.hwnd, null_mut(), module, state);
            if hwnd.is_null() {
                log::warn!("Could not show the driver progress window: {}", io::Error::last_os_error());
                return;
            }
            self.progress.hwnd = hwnd;
            apply_window_icons(hwnd);
            self.progress.started = Instant::now();
            self.progress.icon = load_icon(module, APP_ICON_RESOURCE, self.px(34));
            let dark = i32::from(self.dark);
            DwmSetWindowAttribute(hwnd, 20, (&dark as *const i32).cast(), 4);
            SetTimer(hwnd, TIMER, 25, None);
            ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
        InvalidateRect(self.progress.hwnd, null(), 0);
    }

    unsafe fn progress_track(&self, hwnd: HWND) -> RECT {
        let (width, height) = client_size(hwnd);
        rect(self.px(20), height as i32 - self.px(28), width as i32 - self.px(20), height as i32 - self.px(21))
    }

    unsafe fn paint_progress(&self, hwnd: HWND, dc: HDC, damage: RECT) {
        let (width, height) = client_size(hwnd);
        let (width, height) = (width as i32, height as i32);
        let bar = self.progress_track(hwnd);
        if damage.top < bar.top || damage.bottom > bar.bottom
            || damage.left < bar.left || damage.right > bar.right
        {
            self.paint_progress_content(dc, width, height, bar);
        }
        if damage.left < bar.right && damage.right > bar.left
            && damage.top < bar.bottom && damage.bottom > bar.top
        {
            let seconds = self.progress.started.elapsed().as_secs_f32();
            if let Some((from, to)) = marquee_segment(bar.right - bar.left, seconds) {
                let from = bar.left + from;
                let to = bar.left + to;
                // Paint each pixel once so the moving segment never gets cleared between fills.
                fill(dc, rect(bar.left, bar.top, from, bar.bottom), self.palette.line);
                fill(dc, rect(from, bar.top, to, bar.bottom), self.palette.blue);
                fill(dc, rect(to, bar.top, bar.right, bar.bottom), self.palette.line);
            }
        }
    }

    unsafe fn paint_progress_content(&self, dc: HDC, width: i32, height: i32, bar: RECT) {
        fill(dc, rect(0, 0, width, bar.top), self.palette.surface);
        fill(dc, rect(0, bar.bottom, width, height), self.palette.surface);
        fill(dc, rect(0, bar.top, bar.left, bar.bottom), self.palette.surface);
        fill(dc, rect(bar.right, bar.top, width, bar.bottom), self.palette.surface);
        let (heading, hint) = match self.progress.phase {
            DriverProgress::InstallingAppleDevices => ("Installing Apple Devices", "Downloading Apple Devices silently from Microsoft Store for one-time iPhone Trust."),
            DriverProgress::AwaitingApproval => ("Waiting for administrator approval", "Click Yes on the FabricMirror Windows prompt to continue."),
            DriverProgress::Installing => ("Enabling USB mirroring driver", "Closing Apple Devices if needed and configuring USB. Keep your device connected."),
            DriverProgress::Checking => ("Finishing USB setup", "Verifying the updated Windows driver connection."),
            DriverProgress::Idle => return,
        };
        let edge = self.px(20);
        if !self.progress.icon.is_null() {
            DrawIconEx(dc, edge, self.px(19), self.progress.icon, self.px(34), self.px(34), 0, null_mut(), DI_NORMAL);
        }
        let left = self.px(67);
        text(dc, self.title_font, self.palette.text, heading,
            rect(left, self.px(16), width - edge, self.px(49)), DT_SINGLELINE | DT_END_ELLIPSIS);
        text(dc, self.text_font, self.palette.secondary, hint,
            rect(left, self.px(49), width - edge, height - self.px(21)), DT_WORDBREAK);
    }
}

fn marquee_segment(width: i32, seconds: f32) -> Option<(i32, i32)> {
    if width <= 0 { return None; }
    let length = (width / 4).max(1);
    let cycle = (seconds / 1.1).fract();
    let offset = ((width + length) as f32 * cycle) as i32 - length;
    Some((offset.max(0), (offset + length).min(width)))
}

pub(super) unsafe extern "system" fn window_proc(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match message {
        WM_NCCREATE => {
            let create = &*(lparam as *const CREATESTRUCTW);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
        }
        WM_CLOSE => return 0,
        WM_ERASEBKGND => return 1,
        WM_TIMER if wparam == TIMER => {
            let state = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<Ui>;
            if let Some(state) = state.as_ref() {
                if let Ok(ui) = state.try_borrow() {
                    InvalidateRect(hwnd, &ui.progress_track(hwnd), 0);
                }
            }
            return 0;
        }
        WM_PAINT => {
            let mut paint = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut paint);
            let state = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<Ui>;
            if let Some(state) = state.as_ref() {
                if let Ok(ui) = state.try_borrow() { ui.paint_progress(hwnd, dc, paint.rcPaint); }
            }
            EndPaint(hwnd, &paint);
            return 0;
        }
        _ => {}
    }
    DefWindowProcW(hwnd, message, wparam, lparam)
}

#[cfg(test)]
#[test]
fn marquee_stays_inside_the_progress_track() {
    assert_ne!(marquee_segment(380, 0.3), marquee_segment(380, 0.6));
    for tick in 0..100 {
        let (left, right) = marquee_segment(380, tick as f32 * 0.025).unwrap();
        assert!(left >= 0 && right <= 380 && left <= right);
    }
}
