use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use log::{debug, info, warn};
use minifb::{Key, ScaleMode, Window, WindowOptions};
#[cfg(windows)]
use minifb::KeyRepeat;
use openh264::decoder::Decoder;
use openh264::formats::YUVSource;

use crate::device::WiredStatus;
#[cfg(windows)]
mod windows_renderer;
#[cfg(windows)]
pub mod windows_desktop;
#[cfg(windows)]
pub(crate) mod windows_decode;
#[cfg(windows)]
mod low_delay_h264;

const VALERIA_MATRIX: [i32; 4] = [403, 48, 120, 475];

pub struct VideoFrame {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<u32>,
}

pub struct TimedVideoFrame {
    pub frame: VideoFrame,
    pub captured: Option<Instant>,
}

impl From<VideoFrame> for TimedVideoFrame {
    fn from(frame: VideoFrame) -> Self {
        Self { frame, captured: None }
    }
}

/// Decodes incoming Annex-B H.264 NALUs and converts YUV420p frames to `0x00RRGGBB`.
pub struct H264Decoder {
    decoder: Decoder,
    matrix: [i32; 4],
}

impl H264Decoder {
    pub fn new() -> Result<Self, openh264::Error> {
        Ok(Self {
            decoder: Decoder::new()?,
            matrix: [359, 88, 183, 454], // Full-range BT.601.
        })
    }

    pub(crate) fn new_valeria() -> Result<Self, openh264::Error> {
        Ok(Self {
            decoder: Decoder::new()?,
            matrix: VALERIA_MATRIX, // Full-range BT.709, signaled by the Dock H.264 stream.
        })
    }

    pub fn decode_annex_b(&mut self, annex_b: &[u8]) -> Option<VideoFrame> {
        let yuv = match self.decoder.decode(annex_b) {
            Ok(Some(y)) => y,
            Ok(None) => {
                warn!("OpenH264 decode returned Ok(None) for {} bytes (head={:02x?})", annex_b.len(), &annex_b[..annex_b.len().min(16)]);
                return None;
            }
            Err(e) => {
                warn!("OpenH264 decode error for {} bytes: {e} (head={:02x?})", annex_b.len(), &annex_b[..annex_b.len().min(16)]);
                return None;
            }
        };
        let (width, height) = yuv.dimensions();
        if width == 0 || height == 0 {
            return None;
        }
        let pixels = pack_rgb(&yuv, self.matrix);
        Some(VideoFrame {
            width,
            height,
            pixels,
        })
    }
}

fn pack_rgb(yuv: &impl YUVSource, matrix: [i32; 4]) -> Vec<u32> {
    let (width, height) = yuv.dimensions();
    let (y_stride, u_stride, v_stride) = yuv.strides();
    let (luma, cb, cr) = (yuv.y(), yuv.u(), yuv.v());
    let mut rgb = vec![0; width * height];
    for (row, pixels) in rgb.chunks_exact_mut(width).enumerate() {
        let y = &luma[row * y_stride..][..width];
        let u = &cb[(row / 2) * u_stride..];
        let v = &cr[(row / 2) * v_stride..];
        for (col, (pair, luma)) in pixels.chunks_mut(2).zip(y.chunks(2)).enumerate() {
            pack_rgb_pair(pair, luma, u[col], v[col], matrix);
        }
    }
    rgb
}

#[inline]
fn pack_rgb_pair(pixels: &mut [u32], luma: &[u8], cb: u8, cr: u8, matrix: [i32; 4]) {
    let [red_cr, green_cb, green_cr, blue_cb] = matrix;
    let cb = i32::from(cb) - 128;
    let cr = i32::from(cr) - 128;
    let r = red_cr * cr;
    let g = -green_cb * cb - green_cr * cr;
    let b = blue_cb * cb;
    for (pixel, &y) in pixels.iter_mut().zip(luma) {
        let y = i32::from(y) * 256 + 128;
        let r = ((y + r) >> 8).clamp(0, 255) as u32;
        let g = ((y + g) >> 8).clamp(0, 255) as u32;
        let b = ((y + b) >> 8).clamp(0, 255) as u32;
        *pixel = (r << 16) | (g << 8) | b;
    }
}

#[cfg(windows)]
fn fit_windows_viewer(window: &Window, width: usize, height: usize) {
    use std::{mem::size_of, ptr::null_mut};
    use windows_sys::Win32::Foundation::RECT;
    use windows_sys::Win32::Graphics::Gdi::{
        GetDC, GetMonitorInfoW, MonitorFromWindow, ReleaseDC, SetBrushOrgEx, SetStretchBltMode,
        HALFTONE, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetClientRect, GetWindowRect, SetWindowPos, SWP_NOACTIVATE, SWP_NOZORDER,
    };

    let hwnd = window.get_window_handle();
    // minifb gives this window a private DC, so its StretchDIBits calls use this mode.
    unsafe {
        let dc = GetDC(hwnd);
        if !dc.is_null() {
            SetStretchBltMode(dc, HALFTONE);
            SetBrushOrgEx(dc, 0, 0, null_mut());
            ReleaseDC(hwnd, dc);
        }
        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let mut client = RECT::default();
        let mut outer = RECT::default();
        if GetMonitorInfoW(monitor, &mut info) == 0
            || GetClientRect(hwnd, &mut client) == 0
            || GetWindowRect(hwnd, &mut outer) == 0
        {
            return;
        }
        let work = info.rcWork;
        let (work_w, work_h) = (work.right - work.left, work.bottom - work.top);
        let frame_w = outer.right - outer.left - client.right;
        let frame_h = outer.bottom - outer.top - client.bottom;
        let max_w = (work_w * 9 / 10 - frame_w).max(1);
        let max_h = (work_h * 9 / 10 - frame_h).max(1);
        let scale = (f64::from(max_w) / width as f64).min(f64::from(max_h) / height as f64).min(1.0);
        let w = (width as f64 * scale).round() as i32 + frame_w;
        let h = (height as f64 * scale).round() as i32 + frame_h;
        SetWindowPos(hwnd, null_mut(), work.left + (work_w - w) / 2, work.top + (work_h - h) / 2, w, h, SWP_NOACTIVATE | SWP_NOZORDER);
    }
}

/// Runs the native Windows window loop on the main thread until closed or `Esc` is pressed.
pub fn run_window_loop<T: Into<TimedVideoFrame>>(rx: Receiver<T>, running: Arc<AtomicBool>) {
    run_window_loop_inner(rx, running, None, #[cfg(windows)] None);
}

pub fn run_window_loop_with_status<T: Into<TimedVideoFrame>>(
    rx: Receiver<T>,
    running: Arc<AtomicBool>,
    status: Receiver<WiredStatus>,
) {
    run_window_loop_inner(rx, running, Some(status), #[cfg(windows)] None);
}

#[cfg(windows)]
pub fn run_window_loop_with_onboarding<T: Into<TimedVideoFrame>>(
    rx: Receiver<T>,
    running: Arc<AtomicBool>,
    status: Receiver<WiredStatus>,
    port: Option<String>,
) {
    run_window_loop_inner(rx, running, Some(status), Some(SetupShortcut::new(port)));
}

#[cfg(windows)]
struct SetupShortcut {
    port: Option<String>,
    action: Option<WiredStatus>,
    dialog_open: Arc<AtomicBool>,
}

#[cfg(windows)]
impl SetupShortcut {
    fn new(port: Option<String>) -> Self {
        Self { port, action: None, dialog_open: Arc::new(AtomicBool::new(false)) }
    }

    fn update(&mut self, status: &WiredStatus) -> bool {
        self.action = matches!(status, WiredStatus::NeedsTrust | WiredStatus::NeedsDriver
            | WiredStatus::TrustBeforeDriver | WiredStatus::TrustRejected | WiredStatus::DockDriverBlocked(_)).then(|| status.clone());
        self.action.is_some()
    }

    fn show(&self) {
        let Some(status) = self.action.clone() else { return };
        if self.dialog_open.swap(true, Ordering::AcqRel) {
            return;
        }
        let port = self.port.clone();
        let dialog_open = Arc::clone(&self.dialog_open);
        std::thread::spawn(move || {
            crate::windows_setup::driver::show_setup(&status, port.as_deref());
            dialog_open.store(false, Ordering::Release);
        });
    }
}

fn run_window_loop_inner<T: Into<TimedVideoFrame>>(
    rx: Receiver<T>,
    running: Arc<AtomicBool>,
    status: Option<Receiver<WiredStatus>>,
    #[cfg(windows)] mut setup: Option<SetupShortcut>,
) {
    let mut cur_w = 540usize;
    let mut cur_h = 720usize;
    let mut fb = vec![0x001E1E24u32; cur_w * cur_h];

    let mut window = match Window::new(
        "FabricMirror (iPad/iPhone)",
        cur_w,
        cur_h,
        WindowOptions {
            resize: true,
            scale_mode: ScaleMode::AspectRatioStretch,
            ..WindowOptions::default()
        },
    ) {
        Ok(w) => w,
        Err(e) => {
            warn!("Failed to create mirror window: {e}");
            running.store(false, Ordering::Relaxed);
            return;
        }
    };
    window.set_target_fps(if cfg!(windows) { 0 } else { 60 });
    #[cfg(windows)]
    let mut renderer = match windows_renderer::Renderer::new(window.get_window_handle(), window.get_size()) {
        Ok(renderer) => {
            info!("Direct2D hardware rendering active");
            Some(renderer)
        }
        Err(error) => {
            warn!("Direct2D unavailable ({error:#010x}), using Windows bitmap rendering");
            None
        }
    };
    let mut landscape = None;
    let mut updates = 0;
    let mut skipped = 0;
    let mut interval = Instant::now();
    let mut age_ms = (0u32, 0.0f64, 0.0f64);
    let mut was_streaming = false;
    #[cfg(windows)]
    let mut restart_notice_shown = false;

    while running.load(Ordering::Relaxed) && window.is_open() && !window.is_key_down(Key::Escape) {
        let mut latest = match rx.recv_timeout(Duration::from_millis(5)) {
            Ok(frame) => Some(frame),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => break,
        };
        while let Ok(frame) = rx.try_recv() {
            latest = Some(frame);
            skipped += 1;
        }

        let mut clear = false;
        if let Some(status) = &status {
            for status in status.try_iter() {
                let streaming = matches!(status, WiredStatus::Streaming(_));
                clear |= was_streaming && !streaming;
                was_streaming = streaming;
                #[cfg(windows)]
                if !restart_notice_shown && status == WiredStatus::NeedsRestart {
                    restart_notice_shown = true;
                    std::thread::spawn(crate::windows_setup::show_restart_notice);
                }
                #[cfg(windows)]
                if setup.as_mut().is_some_and(|setup| setup.update(&status)) {
                    window.set_title(&format!("FabricMirror   {status}   (F2 for setup)"));
                    continue;
                }
                window.set_title(&format!("FabricMirror   {status}"));
            }
        }
        #[cfg(windows)]
        if window.is_key_pressed(Key::F2, KeyRepeat::No) {
            if let Some(setup) = &setup {
                setup.show();
            }
        }
        let next_frame = if clear && !was_streaming {
            Some(TimedVideoFrame {
                frame: VideoFrame { width: cur_w, height: cur_h, pixels: vec![0x001E1E24; cur_w * cur_h] },
                captured: None,
            })
        } else {
            latest.map(Into::into)
        };
        if let Some(TimedVideoFrame { frame, captured }) = next_frame {
            if frame.width != cur_w || frame.height != cur_h {
                cur_w = frame.width;
                cur_h = frame.height;
                info!("Video resolution: {cur_w}x{cur_h}");
            }
            let is_landscape = cur_w > cur_h;
            if landscape != Some(is_landscape) {
                #[cfg(windows)]
                fit_windows_viewer(&window, cur_w, cur_h);
                landscape = Some(is_landscape);
            }
            #[allow(unused_mut)]
            let mut presented = false;
            #[cfg(windows)]
            if let Some(gpu) = renderer.as_mut() {
                window.update();
                match gpu.present(window.get_size(), Some(&frame)) {
                    Ok(()) => presented = true,
                    Err(error) => {
                        warn!("Direct2D presentation failed ({error:#010x}), using Windows bitmap rendering");
                        renderer = None;
                    }
                }
            }
            if let Err(e) = if presented { Ok(()) } else { window.update_with_buffer(&frame.pixels, cur_w, cur_h) } {
                warn!("Window update error: {e}");
                break;
            }
            // The Windows backend also uses the last framebuffer on a resize or repaint.
            fb = frame.pixels;
            updates += u32::from(!clear || was_streaming);
            if let Some(captured) = captured {
                let age = Instant::now().saturating_duration_since(captured).as_secs_f64() * 1000.0;
                age_ms.0 += 1;
                age_ms.1 += age;
                age_ms.2 = age_ms.2.max(age);
            }
        } else if cfg!(windows) {
            window.update();
            #[cfg(windows)]
            if let Some(gpu) = renderer.as_mut() {
                if let Err(error) = gpu.present(window.get_size(), None) {
                    warn!("Direct2D resize failed ({error:#010x}), using Windows bitmap rendering");
                    renderer = None;
                }
            }
        } else if let Err(e) = window.update_with_buffer(&fb, cur_w, cur_h) {
            warn!("Window update error: {e}");
            break;
        }
        let elapsed = interval.elapsed();
        if elapsed >= Duration::from_secs(3) {
            let (w, h) = window.get_size();
            debug!("Window submitted {:.1} fps ({} skipped before drawing, client {w}x{h})", f64::from(updates) / elapsed.as_secs_f64(), skipped);
            if age_ms.0 > 0 {
                debug!(target: "fabric_mirror::timing", "Video timestamp to window submission: mean {:.1} ms, max {:.1} ms",
                    age_ms.1 / f64::from(age_ms.0), age_ms.2);
            }
            age_ms = (0, 0.0, 0.0);
            interval = Instant::now();
            updates = 0;
            skipped = 0;
        }
    }

    #[cfg(windows)]
    drop(renderer);
    drop(window); // Keep its last framebuffer alive until the window closes.
    running.store(false, Ordering::Relaxed);
}
