use std::cell::UnsafeCell;
use std::collections::VecDeque;
use std::mem::size_of;
use std::ptr::null_mut;
use std::sync::mpsc::{self, SyncSender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use log::{info, warn};
use windows::Win32::Media::Audio as wasapi;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED,
};
use windows_sys::Win32::Media::Audio::{
    waveOutClose, waveOutGetErrorTextW, waveOutOpen, waveOutPrepareHeader, waveOutReset,
    waveOutUnprepareHeader, waveOutWrite, CALLBACK_NULL, HWAVEOUT, WAVEFORMATEX, WAVEHDR,
    WAVERR_STILLPLAYING, WAVE_FORMAT_PCM, WAVE_MAPPER,
};

const HEADER_SIZE: u32 = size_of::<WAVEHDR>() as u32;
const MAX_PLAYING: usize = 3;
const SAMPLE_RATE: u32 = 48_000;
const FRAME_BYTES: usize = 4;

struct AudioBuffer {
    header: Box<UnsafeCell<WAVEHDR>>,
    _pcm: Vec<u8>,
    submitted: Instant,
}

struct WaveOutput {
    device: HWAVEOUT,
    playing: VecDeque<AudioBuffer>,
    samples: u32,
    played_delay_ms: f64,
    dropped: u32,
}

pub fn start() -> (SyncSender<Vec<u8>>, JoinHandle<()>) {
    let (send, receive) = mpsc::sync_channel::<Vec<u8>>(1);
    let worker = thread::spawn(move || {
        let Ok(first) = receive.recv() else { return };
        let mut announced = false;
        let mut output = match SharedAudio::open() {
            Ok(output) => AudioOutput::Shared(output),
            Err(error) => match WaveOutput::open() {
                Ok(output) => {
                    warn!("WASAPI unavailable: {error}; using Windows wave audio");
                    AudioOutput::Wave(output)
                }
                Err(fallback) => {
                    warn!("Could not open Windows audio output: {error}; {fallback}");
                    return;
                }
            },
        };
        for pcm in std::iter::once(first).chain(receive) {
            let result = match &mut output {
                AudioOutput::Shared(output) => output.submit(&pcm).map_err(|error| error.to_string()),
                AudioOutput::Wave(output) => output.submit(pcm),
            };
            match result {
                Ok(true) if !announced => {
                    info!("Playing device audio through the Windows default output (48 kHz stereo)");
                    announced = true;
                }
                Ok(_) => {}
                Err(error) => {
                    warn!("Windows audio playback ended: {error}");
                    break;
                }
            }
        }
    });
    (send, worker)
}

enum AudioOutput {
    Shared(SharedAudio),
    Wave(WaveOutput),
}

struct AudioCom;

impl Drop for AudioCom {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

struct SharedAudio {
    client: wasapi::IAudioClient,
    render: wasapi::IAudioRenderClient,
    clock: Option<wasapi::IAudioClockAdjustment>,
    capacity: u32,
    started: bool,
    submitted: u32,
    total_padding: u64,
    dropped: u32,
    clock_blocks: u32,
    clock_padding: u32,
    _com: AudioCom,
}

impl SharedAudio {
    fn open() -> windows::core::Result<Self> {
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
            let com = AudioCom;
            let enumerator: wasapi::IMMDeviceEnumerator =
                CoCreateInstance(&wasapi::MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let endpoint = enumerator.GetDefaultAudioEndpoint(wasapi::eRender, wasapi::eConsole)?;
            let mut client: wasapi::IAudioClient = endpoint.Activate(CLSCTX_ALL, None)?;
            let format = wasapi::WAVEFORMATEX {
                wFormatTag: WAVE_FORMAT_PCM as u16,
                nChannels: 2,
                nSamplesPerSec: SAMPLE_RATE,
                nAvgBytesPerSec: SAMPLE_RATE * FRAME_BYTES as u32,
                nBlockAlign: FRAME_BYTES as u16,
                wBitsPerSample: 16,
                cbSize: 0,
            };
            let flags = wasapi::AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | wasapi::AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
            if client.Initialize(
                wasapi::AUDCLNT_SHAREMODE_SHARED,
                flags | wasapi::AUDCLNT_STREAMFLAGS_RATEADJUST,
                400_000,
                0,
                &format,
                None,
            ).is_err() {
                client = endpoint.Activate(CLSCTX_ALL, None)?;
                client.Initialize(wasapi::AUDCLNT_SHAREMODE_SHARED, flags, 400_000, 0, &format, None)?;
            }
            let capacity = client.GetBufferSize()?;
            let render = client.GetService()?;
            let clock = client.GetService::<wasapi::IAudioClockAdjustment>().ok();
            info!("WASAPI audio active ({:.1} ms buffer, clock adjustment={})",
                f64::from(capacity) * 1000.0 / f64::from(SAMPLE_RATE), clock.is_some());
            Ok(Self {
                client, render, clock, capacity, started: false, submitted: 0, total_padding: 0,
                dropped: 0, clock_blocks: 0, clock_padding: 0, _com: com,
            })
        }
    }

    fn submit(&mut self, pcm: &[u8]) -> windows::core::Result<bool> {
        let frames = (pcm.len() / FRAME_BYTES) as u32;
        if frames == 0 {
            return Ok(false);
        }
        let deadline = Instant::now() + Duration::from_millis(20);
        let mut written = 0;
        let mut first_padding = None;
        while written < frames {
            let padding = unsafe { self.client.GetCurrentPadding()? };
            let count = (frames - written).min(self.capacity.saturating_sub(padding));
            if count == 0 {
                if Instant::now() >= deadline {
                    self.dropped += frames - written;
                    break;
                }
                thread::sleep(Duration::from_millis(2));
                continue;
            }
            first_padding.get_or_insert(padding);
            let offset = written as usize * FRAME_BYTES;
            unsafe {
                let buffer = self.render.GetBuffer(count)?;
                std::ptr::copy_nonoverlapping(pcm.as_ptr().add(offset), buffer, count as usize * FRAME_BYTES);
                self.render.ReleaseBuffer(count, 0)?;
                if !self.started {
                    self.client.Start()?;
                    self.started = true;
                }
            }
            written += count;
        }
        if let Some(padding) = first_padding {
            self.total_padding += u64::from(padding);
            self.submitted += 1;
            self.update_clock(padding);
        }
        if self.submitted >= 120 {
            log::debug!(target: "fabric_mirror::timing",
                "WASAPI audio ahead {:.1} ms at submission, {} audio sample frames dropped",
                self.total_padding as f64 * 1000.0 / (f64::from(self.submitted) * f64::from(SAMPLE_RATE)),
                self.dropped);
            self.submitted = 0;
            self.total_padding = 0;
            self.dropped = 0;
        }
        Ok(written > 0)
    }

    fn update_clock(&mut self, padding: u32) {
        let Some(clock) = &self.clock else { return };
        self.clock_blocks += 1;
        self.clock_padding += padding;
        if self.clock_blocks == 24 {
            let mean_ms = self.clock_padding as f32 * 1000.0 / (24.0 * SAMPLE_RATE as f32);
            // Keep the render clock close to the iPhone clock without letting
            // the shared audio queue grow when their nominal rates differ.
            let correction = ((mean_ms - 10.0) * 0.00035).clamp(-0.0025, 0.005);
            if let Err(error) = unsafe { clock.SetSampleRate(SAMPLE_RATE as f32 * (1.0 + correction)) } {
                log::debug!("WASAPI sample clock adjustment unavailable: {error}");
                self.clock = None;
            }
            self.clock_blocks = 0;
            self.clock_padding = 0;
        }
    }
}

impl Drop for SharedAudio {
    fn drop(&mut self) {
        if self.started {
            let _ = unsafe { self.client.Stop() };
        }
    }
}

impl WaveOutput {
    fn open() -> Result<Self, String> {
        let format = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: 2,
            nSamplesPerSec: 48_000,
            nAvgBytesPerSec: 192_000,
            nBlockAlign: 4,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        let mut device = null_mut();
        check(unsafe { waveOutOpen(&mut device, WAVE_MAPPER, &format, 0, 0, CALLBACK_NULL) })?;
        Ok(Self { device, playing: VecDeque::new(), samples: 0, played_delay_ms: 0.0, dropped: 0 })
    }

    fn submit(&mut self, mut pcm: Vec<u8>) -> Result<bool, String> {
        while let Some(buffer) = self.playing.front() {
            let code = unsafe { waveOutUnprepareHeader(self.device, buffer.header.get(), HEADER_SIZE) };
            if code == WAVERR_STILLPLAYING {
                break;
            }
            check(code)?;
            if let Some(played) = self.playing.pop_front() {
                self.played_delay_ms += played.submitted.elapsed().as_secs_f64() * 1000.0;
                self.samples += 1;
            }
        }
        if self.samples >= 120 {
            log::debug!(target: "fabric_mirror::timing", "Audio buffer completion observed after {:.1} ms, {} PCM blocks dropped at Windows output",
                self.played_delay_ms / f64::from(self.samples), self.dropped);
            self.samples = 0;
            self.played_delay_ms = 0.0;
            self.dropped = 0;
        }
        if self.playing.len() == MAX_PLAYING || pcm.is_empty() || pcm.len() % 4 != 0 {
            self.dropped += 1;
            return Ok(false);
        }

        // WinMM holds both pointers until it releases the header.
        let header = Box::new(UnsafeCell::new(WAVEHDR {
            lpData: pcm.as_mut_ptr(),
            dwBufferLength: pcm.len() as u32,
            ..Default::default()
        }));
        let buffer = AudioBuffer { header, _pcm: pcm, submitted: Instant::now() };
        let header = buffer.header.get();
        check(unsafe { waveOutPrepareHeader(self.device, header, HEADER_SIZE) })?;
        self.playing.push_back(buffer);
        check(unsafe { waveOutWrite(self.device, header, HEADER_SIZE) })?;
        Ok(true)
    }
}

impl Drop for WaveOutput {
    fn drop(&mut self) {
        unsafe { waveOutReset(self.device) };
        for buffer in self.playing.drain(..) {
            if unsafe { waveOutUnprepareHeader(self.device, buffer.header.get(), HEADER_SIZE) } != 0 {
                // A failed unprepare leaves ownership of these pointers with WinMM.
                std::mem::forget(buffer);
            }
        }
        unsafe { waveOutClose(self.device) };
    }
}

fn check(result: u32) -> Result<(), String> {
    if result == 0 {
        return Ok(());
    }
    let mut message = [0u16; 256];
    let status = unsafe { waveOutGetErrorTextW(result, message.as_mut_ptr(), message.len() as u32) };
    if status == 0 {
        let end = message.iter().position(|&c| c == 0).unwrap_or(message.len());
        return Err(String::from_utf16_lossy(&message[..end]));
    }
    Err(format!("WinMM error {result}"))
}
