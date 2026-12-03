pub mod device;
pub mod imux;
#[cfg(target_os = "windows")]
pub mod libusb0;
#[cfg(target_os = "windows")]
pub mod libusbk;
pub mod protocol;
pub mod session;
pub mod usb;
pub mod viewer;
#[cfg(windows)]
pub mod windows_setup;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use log::warn;
use rusb::UsbContext;

#[cfg(target_os = "windows")]
use crate::libusb0::Libusb0Transport;
#[cfg(target_os = "windows")]
use crate::libusbk::LibusbKTransport;
use crate::session::{run_session, SessionSink};
use crate::usb::{BulkTransport, UsbError, ValeriaTransport, APPLE_VID};
use crate::viewer::{H264Decoder, VideoFrame};

/// Opens the specifically selected device for wired mirroring.
pub fn open_wired_device(device: &device::WiredDevice, timeout: Duration) -> Result<Box<dyn BulkTransport>, UsbError> {
    #[cfg(windows)]
    {
        windows_setup::inspect(device).check()?;
        Libusb0Transport::open_device(device, timeout).map(|transport| Box::new(transport) as Box<dyn BulkTransport>)
    }
    #[cfg(not(windows))]
    {
        ValeriaTransport::open_device(device, timeout).map(|transport| Box::new(transport) as Box<dyn BulkTransport>)
    }
}

/// High-level callbacks for embedding `FabricMirror` into a host application.
pub trait FrameCallback: Send {
    /// Called for every decoded RGB video frame (`0x00RRGGBB`).
    fn on_frame(&mut self, frame: VideoFrame);
    /// Includes the phone's presentation timestamp on the negotiated host clock.
    fn on_timed_frame(&mut self, frame: VideoFrame, _captured: Option<Instant>) {
        self.on_frame(frame);
    }
    /// Called for each raw H.264 Annex-B chunk (optional, for recording).
    fn on_h264(&mut self, _annex_b: &[u8]) {}
    /// Called for each 48kHz LPCM audio chunk (optional).
    fn on_audio_pcm(&mut self, _lpcm: &[u8]) {}
}

/// Checks if an Apple iOS USB device (VID `0x05AC`) is currently attached.
/// Returns `Ok(Some((vid, pid)))` if present, or `Ok(None)` if not attached.
pub fn find_attached_apple_device() -> Result<Option<(u16, u16)>, UsbError> {
    let ctx = rusb::Context::new()?;
    for dev in ctx.devices()?.iter() {
        if let Ok(desc) = dev.device_descriptor() {
            if desc.vendor_id() == APPLE_VID {
                return Ok(Some((desc.vendor_id(), desc.product_id())));
            }
        }
    }
    Ok(None)
}

/// Opens the best available USB transport for Apple Valeria mirroring.
pub fn open_transport(timeout: Duration) -> Result<Box<dyn BulkTransport>, UsbError> {
    #[cfg(target_os = "windows")]
    {
        match Libusb0Transport::open_first(timeout) {
            Ok(t) => return Ok(Box::new(t)),
            Err(e @ (UsbError::DockStartup(_) | UsbError::PairingRequired | UsbError::PairingRejected | UsbError::DeviceLocked)) => return Err(e),
            Err(e) => {
                warn!("libusb0.dll backend unavailable ({e}); trying libusb...");
            }
        }
    }
    match ValeriaTransport::open_first(timeout) {
        Ok(t) => Ok(Box::new(t)),
        Err(e) => {
            #[cfg(target_os = "windows")]
            {
                warn!("libusb backend unavailable ({e}); trying libusbK...");
                return Ok(Box::new(LibusbKTransport::open_first(timeout)?));
            }
            #[cfg(not(target_os = "windows"))]
            Err(e)
        }
    }
}

enum MediaSample {
    Video(Vec<u8>, Option<Instant>),
    Audio(Vec<u8>),
}

struct MediaSink<'a> {
    send: SyncSender<MediaSample>,
    audio: Option<&'a mut dyn FnMut(&[u8])>,
}

impl SessionSink for MediaSink<'_> {
    fn on_video_h264(&mut self, annex_b: &[u8]) -> bool {
        self.on_timed_video_h264(annex_b, None)
    }

    fn on_timed_video_h264(&mut self, annex_b: &[u8], captured: Option<Instant>) -> bool {
        self.send.send(MediaSample::Video(annex_b.to_vec(), captured)).is_ok()
    }

    fn on_audio_pcm(&mut self, lpcm: &[u8]) -> bool {
        if let Some(audio) = self.audio.as_mut() {
            audio(lpcm);
            return true;
        }
        self.send.send(MediaSample::Audio(lpcm.to_vec())).is_ok()
    }
}

/// Starts a blocking mirror session on the given transport, delivering decoded frames and audio
/// to `callback` on a worker thread until `running` becomes `false` or the USB session ends.
pub fn run_mirror_with_callback<C: FrameCallback>(
    transport: &dyn BulkTransport,
    callback: C,
    running: Arc<AtomicBool>,
) -> Result<(), String> {
    run_callback(transport, callback, None, running)
}

/// Delivers PCM immediately on the transport thread while video is decoded on a worker.
pub fn run_mirror_with_audio_callback<C: FrameCallback>(
    transport: &dyn BulkTransport,
    callback: C,
    mut audio: impl FnMut(&[u8]),
    running: Arc<AtomicBool>,
) -> Result<(), String> {
    run_callback(transport, callback, Some(&mut audio), running)
}

fn run_callback<C: FrameCallback>(
    transport: &dyn BulkTransport,
    mut callback: C,
    audio: Option<&mut dyn FnMut(&[u8])>,
    running: Arc<AtomicBool>,
) -> Result<(), String> {
    let mut decoder = H264Decoder::new_valeria().map_err(|e| format!("OpenH264 init failed: {e}"))?;
    let (send, receive) = mpsc::sync_channel(6);
    let decoding = Arc::clone(&running);
    std::thread::scope(|scope| {
        let worker = scope.spawn(move || {
            #[cfg(windows)]
            let mut hardware = viewer::windows_decode::NativeDecoder::new()
                .inspect_err(|error| warn!("D3D11 H.264 decoder unavailable: {error}; using OpenH264"))
                .ok();
            while let Ok(sample) = receive.recv() {
                if !decoding.load(Ordering::Relaxed) {
                    break;
                }
                match sample {
                    MediaSample::Video(annex_b, captured) => {
                        callback.on_h264(&annex_b);
                        #[cfg(windows)]
                        if let Some(native) = hardware.as_mut() {
                            match native.decode(&annex_b, captured) {
                                Ok(frame) => {
                                    if let Some(frame) = frame {
                                        callback.on_timed_frame(frame.frame, frame.captured);
                                    }
                                    continue;
                                }
                                Err(error) => {
                                    warn!("D3D11 H.264 decode failed: {error}; using OpenH264");
                                    hardware = None;
                                }
                            }
                        }
                        if let Some(frame) = decoder.decode_annex_b(&annex_b) {
                            callback.on_timed_frame(frame, captured);
                        }
                    }
                    MediaSample::Audio(lpcm) => callback.on_audio_pcm(&lpcm),
                }
            }
        });
        let result = run_session(transport, MediaSink { send, audio }, running);
        worker.join().map_err(|_| "video worker panicked".to_owned())?;
        result.map_err(|e| e.to_string())
    })
}
