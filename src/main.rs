#![cfg_attr(windows, windows_subsystem = "windows")]

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
#[cfg(not(windows))]
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::time::{Duration, Instant};

use clap::Parser;
use log::{error, info};

use fabric_mirror::device::{list_wired_devices, select_wired_device, WiredStatus};
use fabric_mirror::usb::UsbError;
#[cfg(not(windows))]
use fabric_mirror::viewer::run_window_loop_with_status;
#[cfg(windows)]
use fabric_mirror::viewer::windows_desktop::{run_desktop, DesktopFeed};
use fabric_mirror::viewer::{TimedVideoFrame, VideoFrame};
use fabric_mirror::{open_wired_device, run_mirror_with_audio_callback, FrameCallback};

#[cfg(windows)]
mod windows_audio;

#[derive(Debug, Parser)]
#[command(name = "FabricMirror")]
#[command(about = "FabricMirror wired mirroring for iPhone and iPad")]
struct Args {
    /// List attached Apple mobile USB devices and their port selectors, then exit
    #[arg(long)]
    list_devices: bool,

    /// Report USB driver and Trust readiness without opening a mirroring session
    #[cfg(windows)]
    #[arg(long)]
    diagnose: bool,

    /// Open FabricMirror directly in iOS Wired setup
    #[cfg(windows)]
    #[arg(long, conflicts_with_all = ["list_devices", "diagnose", "check_driver", "setup_driver", "restore_apple_driver", "driver_helper"])]
    start_wired: bool,

    /// Check the staged Dock driver package and Windows catalog trust without changing anything
    #[cfg(windows)]
    #[arg(long, conflicts_with_all = ["setup_driver", "restore_apple_driver", "list_devices", "diagnose"])]
    check_driver: bool,

    /// Review and apply a matching Windows-trusted Dock driver for the selected device
    #[cfg(windows)]
    #[arg(long, conflicts_with_all = ["restore_apple_driver", "list_devices", "diagnose"])]
    setup_driver: bool,

    /// Review and restore a matching Windows-trusted Apple USB driver
    #[cfg(windows)]
    #[arg(long, conflicts_with_all = ["list_devices", "diagnose"])]
    restore_apple_driver: bool,

    #[cfg(windows)]
    #[arg(long, hide = true, num_args = 4)]
    driver_helper: Option<Vec<String>>,

    /// Select the USB port shown by --list-devices
    #[arg(long)]
    device: Option<String>,

    /// Optional path to also save the raw Annex-B H.264 video stream
    #[arg(short, long)]
    out: Option<PathBuf>,

    /// Optional path to save raw 48kHz LPCM audio
    #[arg(long)]
    audio_out: Option<PathBuf>,

    /// Timeout in seconds while waiting for the iOS device to re-enumerate in Valeria mode
    #[arg(long, default_value_t = 10)]
    timeout_secs: u64,

    /// Optional duration in seconds before exiting cleanly (0 = run until window closed)
    #[arg(long, default_value_t = 0)]
    duration_secs: u64,
}

struct CliCallback<'a> {
    #[cfg(not(windows))]
    tx: SyncSender<TimedVideoFrame>,
    video_file: Option<&'a mut BufWriter<File>>,
    status: &'a mut ConnectionStatus,
    ready: Option<WiredStatus>,
    start: Instant,
    last_frame_ms: &'a AtomicU64,
    #[cfg(windows)]
    preview_limit: Option<PreviewLimit>,
}

#[cfg(windows)]
#[derive(Default)]
struct PreviewLimit {
    next_frame: Option<Instant>,
}

#[cfg(windows)]
impl PreviewLimit {
    fn accept(&mut self, now: Instant) -> bool {
        const PERIOD: Duration = Duration::from_nanos(1_000_000_000 / 30);
        let deadline = self.next_frame.unwrap_or(now);
        if now < deadline { return false; }
        let base = if now.duration_since(deadline) >= PERIOD { now } else { deadline };
        self.next_frame = Some(base + PERIOD);
        true
    }
}

#[cfg(all(windows, test))]
#[test]
fn preview_limit_caps_regular_input_and_resumes_after_a_stall() {
    let start = Instant::now();
    let frame_time = |index: u64| start + Duration::from_millis(index * 25);
    let mut limit = PreviewLimit::default();
    let shown = (0..40).filter(|index| limit.accept(frame_time(*index))).count();
    assert_eq!(shown, 30);
    assert!(limit.accept(start + Duration::from_secs(4)));
    assert!(!limit.accept(start + Duration::from_millis(4001)));
}

impl FrameCallback for CliCallback<'_> {
    fn on_frame(&mut self, frame: VideoFrame) {
        self.on_timed_frame(frame, None);
    }

    fn on_timed_frame(&mut self, frame: VideoFrame, captured: Option<Instant>) {
        self.last_frame_ms.store(elapsed_ms(self.start) + 1, Ordering::Relaxed);
        if let Some(status) = self.ready.take() {
            self.status.report(status);
        }
        #[cfg(windows)]
        if self.preview_limit.as_mut().is_some_and(|limit| !limit.accept(Instant::now())) { return; }
        let frame = TimedVideoFrame { frame, captured };
        #[cfg(windows)]
        self.status.feed.publish_frame(frame);
        #[cfg(not(windows))]
        let _ = self.tx.try_send(frame);
    }

    fn on_h264(&mut self, annex_b: &[u8]) {
        if let Some(ref mut w) = self.video_file {
            let _ = w.write_all(annex_b);
        }
    }
}

struct ConnectionStatus {
    #[cfg(not(windows))]
    send: Sender<WiredStatus>,
    #[cfg(windows)]
    feed: Arc<DesktopFeed>,
    current: Option<WiredStatus>,
}

impl ConnectionStatus {
    fn report(&mut self, status: WiredStatus) {
        if self.current.as_ref() != Some(&status) {
            info!("{status}");
            #[cfg(windows)]
            self.feed.publish_status(status.clone());
            #[cfg(not(windows))]
            let _ = self.send.send(status.clone());
            self.current = Some(status);
        }
    }
}

fn list_devices(#[cfg(windows)] diagnose: bool, selected: Option<&str>) -> Result<(), String> {
    let devices = list_wired_devices().map_err(|error| error.to_string())?;
    if devices.is_empty() {
        println!("No Apple mobile USB devices found.");
    }
    for device in devices {
        if selected.is_some_and(|id| device.id.to_string() != id) {
            continue;
        }
        let dock = if device.dock_advertised { "Dock advertised" } else { "Dock negotiation required" };
        let name = device.product_name.as_deref().unwrap_or("Apple mobile device");
        println!("{}\t05AC:{:04X}\t{name}\t{dock}", device.id, device.product_id);
        #[cfg(windows)]
        if diagnose {
            let setup = fabric_mirror::windows_setup::diagnose(&device);
            println!("  USB driver: {}", setup.driver);
            if let Some(count) = setup.matching_driver_packages {
                println!("  Matching libusb-win32 packages in Windows Driver Store: {count}");
            }
            println!("  Trust: {}", setup.pairing);
            if let Err(error) = setup.check() {
                println!("  Next step: {error}");
            } else {
                println!("  Next step: open the device and validate Dock and Trust");
            }
        }
    }
    Ok(())
}

fn mirror_devices(
    args: Args,
    #[cfg(not(windows))]
    tx: SyncSender<TimedVideoFrame>,
    #[cfg(not(windows))]
    status_tx: Sender<WiredStatus>,
    #[cfg(windows)] feed: Arc<DesktopFeed>,
    running: Arc<AtomicBool>,
    #[cfg(windows)] speaker: SyncSender<Vec<u8>>,
) -> Result<(), String> {
    let timeout = Duration::from_secs(args.timeout_secs);
    let bounded = args.duration_secs != 0;
    let startup = Instant::now();
    let mut status = ConnectionStatus {
        #[cfg(not(windows))]
        send: status_tx,
        #[cfg(windows)]
        feed: Arc::clone(&feed),
        current: None,
    };
    let mut last_attempt = None;
    let mut last_single = None;
    let mut blocked = None;
    #[cfg(windows)]
    let mut pinned_identity = None;
    let mut pinned_model = None;
    #[cfg(windows)]
    let mut previous_port = None;
    let mut video_path = args.out;
    let mut audio_path = args.audio_out;
    let mut video_file = None;
    let mut audio_file = None;

    while running.load(Ordering::Relaxed) {
        #[cfg(windows)]
        if !feed.session_requested() {
            status.report(WiredStatus::Standby);
            last_attempt = None;
            last_single = None;
            blocked = None;
            std::thread::sleep(Duration::from_millis(150));
            continue;
        }
        #[cfg(windows)]
        let port = args.device.clone().or_else(|| feed.selected_port());
        #[cfg(not(windows))]
        let port = args.device.clone();
        #[cfg(windows)]
        if port != previous_port {
            previous_port.clone_from(&port);
            pinned_identity = None;
            pinned_model = None;
            last_attempt = None;
            last_single = None;
            blocked = None;
        }
        let devices = list_wired_devices();
        #[cfg(windows)]
        if let Ok(devices) = &devices {
            feed.publish_devices(devices);
        }
        let selection = devices.as_ref().map_err(|error| WiredStatus::ConnectionError(error.to_string()))
            .and_then(|devices| select_wired_device(devices, port.as_deref()).map_err(WiredStatus::from));
        let device = match selection {
            Ok(Some(device)) => device,
            other => {
                let waiting = match other {
                    Err(error) => error,
                    _ => port.as_ref().map_or(WiredStatus::WaitingForDevice, |port| WiredStatus::WaitingForPort(port.clone())),
                };
                if bounded && startup.elapsed() >= timeout {
                    return Err(waiting.to_string());
                }
                status.report(waiting);
                last_attempt = None;
                last_single = None;
                blocked = None;
                std::thread::sleep(Duration::from_millis(350));
                continue;
            }
        };
        if let Some(port) = &port {
            #[cfg(windows)]
            let identity_changed = {
                let identity = fabric_mirror::windows_setup::device_identity(device);
                let changed = pinned_identity.as_ref().is_some_and(|pinned| identity.as_ref() != Some(pinned));
                if pinned_identity.is_none() {
                    pinned_identity = identity;
                }
                changed
            };
            #[cfg(not(windows))]
            let identity_changed = false;
            if identity_changed || pinned_model.is_some_and(|pid| pid != device.product_id) {
                let changed = WiredStatus::PortDeviceChanged(port.clone());
                if bounded {
                    return Err(changed.to_string());
                }
                status.report(changed);
                std::thread::sleep(Duration::from_millis(350));
                continue;
            }
            pinned_model = Some(device.product_id);
        }
        let candidate = (device.id.clone(), device.product_id);
        if blocked.as_ref() == Some(&candidate) {
            #[cfg(windows)]
            let binding_changed = matches!(
                fabric_mirror::windows_setup::inspect(device).driver,
                fabric_mirror::windows_setup::DriverBinding::AppleComposite
                    | fabric_mirror::windows_setup::DriverBinding::RestartRequired
            );
            #[cfg(not(windows))]
            let binding_changed = false;
            if !binding_changed {
                std::thread::sleep(Duration::from_millis(350));
                continue;
            }
        }
        blocked = None;
        if port.is_none() && last_single.as_ref() != Some(&candidate) {
            last_single = Some(candidate.clone());
            // Give separately enumerated devices a chance to appear in the same attach batch.
            std::thread::sleep(Duration::from_millis(350));
            continue;
        }
        if last_attempt.as_ref() != Some(&candidate) {
            status.report(WiredStatus::Connecting(device.id.clone()));
            last_attempt = Some(candidate.clone());
        }
        let transport = match open_wired_device(device, timeout) {
            Ok(transport) => transport,
            Err(error) => {
                if bounded {
                    return Err(error.to_string());
                }
                if matches!(error, UsbError::PairingRejected | UsbError::NoValeriaInterface) {
                    blocked = Some(candidate);
                }
                status.report(error.into());
                std::thread::sleep(Duration::from_secs(2));
                continue;
            }
        };
        if video_path.is_some() {
            video_file = open_output(video_path.take(), "H.264 Annex-B")?;
        }
        if audio_path.is_some() {
            audio_file = open_output(audio_path.take(), "LPCM audio")?;
        }
        let start = Instant::now();
        let stream_running = Arc::new(AtomicBool::new(true));
        let last_frame_ms = AtomicU64::new(0);
        let (finish, finished) = mpsc::channel();
        #[cfg(windows)]
        let preferences = feed.begin_session();
        let (result, decode_stall) = std::thread::scope(|threads| {
            let watch_running = Arc::clone(&stream_running);
            let app_running = &*running;
            let heartbeat = &last_frame_ms;
            let duration = Duration::from_secs(args.duration_secs);
            #[cfg(windows)]
            let selected = feed.selected_port();
            #[cfg(windows)]
            let watch_feed = &feed;
            let watchdog = threads.spawn(move || {
                watch_stream(finished, app_running, &watch_running, heartbeat, start, duration,
                    #[cfg(windows)]
                    (watch_feed, selected),
                )
            });
            let callback = CliCallback {
                #[cfg(not(windows))]
                tx: tx.clone(),
                video_file: video_file.as_mut(),
                status: &mut status,
                ready: Some(WiredStatus::Streaming(device.id.clone())),
                start,
                last_frame_ms: &last_frame_ms,
                #[cfg(windows)]
                preview_limit: preferences.limit_to_30_fps.then(PreviewLimit::default),
            };
            let result = run_mirror_with_audio_callback(transport.as_ref(), callback, |lpcm: &[u8]| {
                #[cfg(windows)]
                if preferences.play_audio { let _ = speaker.try_send(lpcm.to_vec()); }
                if let Some(writer) = audio_file.as_mut() {
                    let _ = writer.write_all(lpcm);
                }
            }, Arc::clone(&stream_running));
            let _ = finish.send(());
            (result, watchdog.join().unwrap_or(false))
        });
        drop(transport);
        #[cfg(windows)]
        if !feed.session_requested() || (args.device.is_none() && port != feed.selected_port()) {
            continue;
        }
        if decode_stall {
            if bounded {
                return Err(UsbError::NoDecodedVideo.to_string());
            }
            blocked = Some(candidate);
            status.report(WiredStatus::VideoUnavailable);
            continue;
        }
        if bounded && result.is_ok() && !matches!(status.current, Some(WiredStatus::Streaming(_))) {
            return Err("the wired session ended before a decoded frame".to_owned());
        }
        if bounded || !running.load(Ordering::Relaxed) {
            return result;
        }
        let still_attached = list_wired_devices().is_ok_and(|devices| devices.iter().any(|d| d.id == device.id));
        let next = if still_attached {
            WiredStatus::ConnectionError(result.err().unwrap_or_else(|| "Dock session ended".to_owned()))
        } else {
            port.as_ref().map_or(WiredStatus::WaitingForDevice, |port| WiredStatus::WaitingForPort(port.clone()))
        };
        status.report(next);
        std::thread::sleep(Duration::from_millis(500));
    }
    Ok(())
}

fn elapsed_ms(start: Instant) -> u64 {
    start.elapsed().as_millis() as u64
}

fn watch_stream(
    finished: Receiver<()>,
    app_running: &AtomicBool,
    stream_running: &AtomicBool,
    last_frame_ms: &AtomicU64,
    start: Instant,
    duration: Duration,
    #[cfg(windows)] desktop: (&DesktopFeed, Option<String>),
) -> bool {
    let mut first_frame = None;
    #[cfg(windows)]
    let mut last_discovery = start;
    while let Err(RecvTimeoutError::Timeout) = finished.recv_timeout(Duration::from_millis(100)) {
        if !app_running.load(Ordering::Relaxed) {
            stream_running.store(false, Ordering::Relaxed);
            return false;
        }
        #[cfg(windows)]
        {
            if !desktop.0.session_requested() || desktop.0.selected_port() != desktop.1 {
                stream_running.store(false, Ordering::Relaxed);
                return false;
            }
            if last_discovery.elapsed() >= Duration::from_secs(1) && desktop.0.take_device_change() {
                last_discovery = Instant::now();
                if let Ok(devices) = list_wired_devices() {
                    desktop.0.publish_devices(&devices);
                }
            }
        }
        let heartbeat = last_frame_ms.load(Ordering::Relaxed);
        if heartbeat != 0 && !duration.is_zero() {
            let first = first_frame.get_or_insert_with(Instant::now);
            if first.elapsed() >= duration {
                stream_running.store(false, Ordering::Relaxed);
                return false;
            }
        }
        if elapsed_ms(start).saturating_sub(heartbeat.saturating_sub(1)) >= 10_000 {
            stream_running.store(false, Ordering::Relaxed);
            return true;
        }
    }
    false
}

fn open_output(path: Option<PathBuf>, format: &str) -> Result<Option<BufWriter<File>>, String> {
    path.map(|path| {
        let file = File::create(&path).map_err(|error| format!("could not open {}: {error}", path.display()))?;
        info!("Recording {format} to {}", path.display());
        Ok(BufWriter::new(file))
    }).transpose()
}

fn main() {
    #[cfg(windows)]
    unsafe {
        if std::env::args_os().nth(1).is_some() {
            use windows_sys::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
            AttachConsole(ATTACH_PARENT_PROCESS);
        }
        use windows_sys::Win32::UI::HiDpi::{
            SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        };
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"))
        .format_timestamp_millis()
        .init();
    let args = Args::parse();
    #[cfg(windows)]
    {
        use fabric_mirror::windows_setup::driver::{self, TargetDriver};
        if let Some(request) = &args.driver_helper {
            std::process::exit(driver::run_helper(request) as i32);
        }
        if args.check_driver || args.setup_driver || args.restore_apple_driver {
            let result = (|| {
                let devices = list_wired_devices().map_err(|error| error.to_string())?;
                let device = select_wired_device(&devices, args.device.as_deref())
                    .map_err(|error| error.to_string())?
                    .ok_or_else(|| "Connect the device or choose a connected port using --list-devices.".to_owned())?;
                let target = if args.restore_apple_driver { TargetDriver::Apple } else { TargetDriver::Dock };
                driver::request(device, target, args.check_driver)
            })();
            if let Err(error) = result {
                error!("{error}");
                std::process::exit(1);
            }
            return;
        }
    }
    #[cfg(windows)]
    let listing = args.list_devices || args.diagnose;
    #[cfg(not(windows))]
    let listing = args.list_devices;
    if listing {
        if let Err(error) = list_devices(
            #[cfg(windows)]
            args.diagnose,
            args.device.as_deref(),
        ) {
            error!("{error}");
            std::process::exit(1);
        }
        return;
    }

    #[cfg(windows)]
    let (speaker, audio_thread) = windows_audio::start();

    #[cfg(not(windows))]
    let (tx, rx) = mpsc::sync_channel(2);
    #[cfg(not(windows))]
    let (status_tx, status_rx) = mpsc::channel();
    #[cfg(windows)]
    let feed = Arc::new(DesktopFeed::new().expect("create the FabricMirror desktop event"));
    #[cfg(windows)]
    if args.start_wired || args.duration_secs != 0 || args.device.is_some() || args.out.is_some() || args.audio_out.is_some() {
        feed.request_session(true);
    }
    #[cfg(windows)]
    let worker_feed = Arc::clone(&feed);
    let running = Arc::new(AtomicBool::new(true));
    let usb_running = Arc::clone(&running);
    #[cfg(windows)]
    let setup_port = args.device.clone();

    let usb_thread = std::thread::spawn(move || {
        let result = mirror_devices(args,
            #[cfg(not(windows))]
            tx,
            #[cfg(not(windows))]
            status_tx,
            #[cfg(windows)]
            Arc::clone(&worker_feed),
            Arc::clone(&usb_running),
            #[cfg(windows)]
            speaker,
        );
        usb_running.store(false, Ordering::Relaxed);
        #[cfg(windows)]
        worker_feed.wake();
        result
    });

    #[cfg(windows)]
    if let Err(error) = run_desktop(feed, running, setup_port) {
        error!("FabricMirror could not open its window: {error}");
    }
    #[cfg(not(windows))]
    run_window_loop_with_status(rx, running, status_rx);
    let result = usb_thread.join().unwrap_or_else(|_| Err("USB session worker panicked".to_owned()));
    #[cfg(windows)]
    let _ = audio_thread.join();
    if let Err(error) = result {
        error!("{error}");
        std::process::exit(1);
    }
}
