use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use log::{debug, info, warn};

use crate::protocol::{
    encode_afmt_success, encode_asyn, encode_cmtime_nanoseconds, encode_hpa1, encode_hpd1_start, encode_reply,
    extract_h264_annex_b, extract_lpcm_audio, FrameAccumulator,
    video_presentation_time,
    ValeriaPacket, ASYN_EAT, ASYN_FEED, ASYN_HPA0, ASYN_HPD0, ASYN_NEED,
    STARTUP_PING, SYNC_AFMT, SYNC_CLOK, SYNC_CVRP, SYNC_CWPA, SYNC_OG, SYNC_SKEW, SYNC_STOP, SYNC_TIME,
};
use crate::usb::{BulkTransport, UsbError};

const LOCAL_AUDIO_CLOCK: u64 = 0x0001_0000_0000_0001;
const LOCAL_VIDEO_CLOCK: u64 = 0x0001_0000_0000_0002;

/// Callbacks for receiving raw H.264 Annex-B video and 48kHz LPCM audio from a Valeria session.
pub trait SessionSink {
    /// Called for each H.264 Annex-B video chunk. Return `false` to stop the session.
    fn on_video_h264(&mut self, annex_b: &[u8]) -> bool;

    fn on_timed_video_h264(&mut self, annex_b: &[u8], _captured: Option<Instant>) -> bool {
        self.on_video_h264(annex_b)
    }
    /// Called for each LPCM audio chunk. Return `false` to stop the session.
    fn on_audio_pcm(&mut self, _lpcm: &[u8]) -> bool {
        true
    }
}

impl<F: FnMut(&[u8]) -> bool> SessionSink for F {
    fn on_video_h264(&mut self, annex_b: &[u8]) -> bool {
        (self)(annex_b)
    }
}

pub fn run_session<T: BulkTransport + ?Sized, S: SessionSink>(
    transport: &T,
    mut sink: S,
    running: Arc<AtomicBool>,
) -> Result<(), UsbError> {
    let mut acc = FrameAccumulator::default();
    let mut buf = vec![0u8; 16 * 1024];
    let mut video_clock_ref: Option<u64> = None;
    let mut audio_clock_ref: Option<u64> = None;
    let mut ping_received = false;
    let mut received_dock_packet = false;
    let mut video_announced = false;
    let mut frame_count: u64 = 0;
    let monotonic_origin = Instant::now();
    let mut last_video = monotonic_origin;
    let mut startup_ping_at = Some(monotonic_origin + Duration::from_millis(350));
    let mut startup_ping_sent = false;
    let mut startup_recovery_tried = false;
    let mut announce_at: Option<Instant> = None;
    let measure = log::log_enabled!(target: "fabric_mirror::timing", log::Level::Debug);
    let mut sample_stats = (0u64, 0i64, i64::MIN);
    let mut submit_delay_ns = 0;

    let io_timeout = Duration::from_millis(1000);
    let write_timeout = Duration::from_millis(2000);

    while running.load(Ordering::Relaxed) {
        if last_video.elapsed() >= Duration::from_secs(8) {
            if !received_dock_packet && transport.developer_mode_status() == Some(true) {
                return Err(UsbError::NoVideoWithDeveloperMode);
            }
            return Err(UsbError::NoVideo);
        }
        let mut next_read_timeout = io_timeout;
        if let Some(deadline) = startup_ping_at {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                startup_ping_at = None;
                match transport.write_bulk(&STARTUP_PING, Duration::from_millis(500)) {
                    Ok(()) => {
                        startup_ping_sent = true;
                        info!("Sent Dock PING after a quiet startup");
                    }
                    Err(UsbError::Rusb(rusb::Error::Timeout)) => {
                        debug!("Dock startup PING write timed out");
                        if !startup_recovery_tried {
                            startup_recovery_tried = true;
                            if transport.request_video_start() {
                                startup_ping_at = Some(Instant::now() + Duration::from_millis(250));
                            }
                        }
                    }
                    Err(error) => return Err(error),
                }
            } else {
                next_read_timeout = next_read_timeout.min(remaining);
            }
        }
        if let Some(deadline) = announce_at {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                transport.write_bulk(&encode_hpd1_start(), write_timeout)?;
                info!("Announced Dock video capabilities");
                video_announced = true;
                announce_at = None;
            } else {
                next_read_timeout = next_read_timeout.min(remaining);
            }
        }
        match transport.read_bulk(&mut buf, next_read_timeout.max(Duration::from_millis(1))) {
            Ok(0) => continue,
            Ok(n) => {
                debug!("read_bulk {n} bytes");
                acc.push(&buf[..n]);
                while let Some(raw_frame) = acc.next_frame() {
                    let pkt = match ValeriaPacket::parse(&raw_frame) {
                        Ok(p) => p,
                        Err(e) => {
                            warn!("Skipping malformed Valeria frame ({} bytes): {e}", raw_frame.len());
                            continue;
                        }
                    };
                    received_dock_packet = true;
                    startup_ping_at = None;

                    match pkt {
                        ValeriaPacket::Ping { .. } => {
                            if !ping_received {
                                if !startup_ping_sent {
                                    transport.write_bulk(&STARTUP_PING, write_timeout)?;
                                }
                                info!("Received device PING");
                                ping_received = true;
                            }
                        }
                        ValeriaPacket::Sync {
                            clock_ref,
                            subtype,
                            correlation_id,
                            payload,
                        } => {
                            let tag = String::from_utf8_lossy(&subtype);
                            match subtype {
                                SYNC_CWPA => {
                                    info!("SYNC cwpa (audio clock=0x{clock_ref:016x})");
                                    let Some(reference) = payload.get(..8) else {
                                        warn!("CWPA is missing its audio reference");
                                        continue;
                                    };
                                    let reference = u64::from_le_bytes(reference.try_into().unwrap());
                                    audio_clock_ref = Some(reference);
                                    let rply = encode_reply(
                                        correlation_id,
                                        0,
                                        &LOCAL_AUDIO_CLOCK.to_le_bytes(),
                                    );
                                    transport.write_bulk(&rply, write_timeout)?;
                                    transport.write_bulk(&encode_hpa1(reference), write_timeout)?;
                                    transport.write_bulk(&encode_asyn(0, ASYN_NEED, &[]), write_timeout)?;
                                }
                                SYNC_AFMT => {
                                    info!("SYNC afmt (audio format)");
                                    let rply = encode_afmt_success(correlation_id);
                                    transport.write_bulk(&rply, write_timeout)?;
                                    if !video_announced && announce_at.is_none() {
                                        announce_at = Some(Instant::now() + Duration::from_millis(100));
                                    }
                                }
                                SYNC_CVRP => {
                                    info!("SYNC cvrp (video clock=0x{clock_ref:016x})");
                                    let Some(reference) = payload.get(..8) else {
                                        warn!("CVRP is missing its video reference");
                                        continue;
                                    };
                                    video_clock_ref = Some(u64::from_le_bytes(reference.try_into().unwrap()));
                                    let rply = encode_reply(
                                        correlation_id,
                                        0,
                                        &LOCAL_VIDEO_CLOCK.to_le_bytes(),
                                    );
                                    transport.write_bulk(&rply, write_timeout)?;

                                }
                                SYNC_CLOK => {
                                    debug!("SYNC clok");
                                    let rply = encode_reply(
                                        correlation_id,
                                        0,
                                        &0u64.to_le_bytes(),
                                    );
                                    transport.write_bulk(&rply, write_timeout)?;
                                }
                                SYNC_TIME => {
                                    let elapsed = monotonic_origin.elapsed().as_nanos() as u64;
                                    let rply = encode_reply(
                                        correlation_id,
                                        0,
                                        &encode_cmtime_nanoseconds(elapsed),
                                    );
                                    transport.write_bulk(&rply, write_timeout)?;
                                }
                                SYNC_SKEW => {
                                    let rply = encode_reply(correlation_id, 0, &48_000f64.to_le_bytes());
                                    transport.write_bulk(&rply, write_timeout)?;
                                }
                                SYNC_OG => {
                                    debug!("SYNC {tag}");
                                    let rply = encode_reply(correlation_id, 0, &[0; 4]);
                                    transport.write_bulk(&rply, write_timeout)?;
                                }
                                SYNC_STOP => {
                                    debug!("SYNC {tag}");
                                    let rply = encode_reply(correlation_id, 0, &[0; 4]);
                                    transport.write_bulk(&rply, write_timeout)?;
                                }
                                _ => {
                                    debug!("SYNC unknown subtype '{tag}'");
                                    let rply = encode_reply(correlation_id, 0, &[]);
                                    transport.write_bulk(&rply, write_timeout)?;
                                }
                            }
                        }
                        ValeriaPacket::Asyn {
                            clock_ref: _,
                            subtype,
                            payload,
                        } => match subtype {
                            ASYN_FEED => {
                                let captured = video_presentation_time(&payload)
                                    .and_then(|pts| monotonic_origin.checked_add(Duration::from_nanos(pts)));
                                if measure {
                                    if let Some(pts) = video_presentation_time(&payload) {
                                        let age = monotonic_origin.elapsed().as_nanos() as i64 - pts as i64;
                                        sample_stats.0 += 1;
                                        sample_stats.1 = sample_stats.1.saturating_add(age);
                                        sample_stats.2 = sample_stats.2.max(age);
                                    }
                                }
                                if let Some(vclk) = video_clock_ref {
                                    let need = encode_asyn(vclk, ASYN_NEED, &[]);
                                    transport.write_bulk(&need, write_timeout)?;
                                }
                                let nalus = extract_h264_annex_b(&payload);
                                if !nalus.is_empty() {
                                    last_video = Instant::now();
                                    let submitted = Instant::now();
                                    let accepted = sink.on_timed_video_h264(&nalus, captured);
                                    if measure {
                                        submit_delay_ns += submitted.elapsed().as_nanos();
                                    }
                                    if !accepted {
                                        return Ok(());
                                    }
                                    frame_count += 1;
                                    if frame_count == 1 || frame_count % 120 == 0 {
                                        info!("Streamed {frame_count} H.264 frames (last={} bytes)", nalus.len());
                                    }
                                    if measure && frame_count % 120 == 0 {
                                        if sample_stats.0 > 0 {
                                            let mean = sample_stats.1 / sample_stats.0 as i64;
                                            debug!(target: "fabric_mirror::timing", "Video sample age at USB receive: mean {:.1} ms, max {:.1} ms; decode queue send {:.2} ms/frame",
                                                mean as f64 / 1e6, sample_stats.2 as f64 / 1e6,
                                                submit_delay_ns as f64 / 120e6);
                                        }
                                        sample_stats = (0, 0, i64::MIN);
                                        submit_delay_ns = 0;
                                    }
                                }
                            }
                            ASYN_EAT => {
                                let pcm = extract_lpcm_audio(&payload);
                                if !pcm.is_empty() && !sink.on_audio_pcm(&pcm) {
                                    return Ok(());
                                }
                            }
                            _ => {
                                debug!(
                                    "ASYN '{}' ({} bytes)",
                                    String::from_utf8_lossy(&subtype),
                                    payload.len()
                                );
                            }
                        },
                        ValeriaPacket::Reply {
                            correlation_id,
                            status,
                            ..
                        } => {
                            debug!("RPLY corr=0x{correlation_id:016x} status={status}");
                        }
                    }
                }
            }
            Err(UsbError::Rusb(rusb::Error::Timeout)) => continue,
            Err(e) => return Err(e),
        }
    }

    if video_clock_ref.is_some() {
        let _ = transport.write_bulk(&encode_asyn(1, ASYN_HPD0, &[]), io_timeout);
    }
    if let Some(aclk) = audio_clock_ref {
        let _ = transport.write_bulk(&encode_asyn(aclk, ASYN_HPA0, &[]), io_timeout);
    }
    Ok(())
}
