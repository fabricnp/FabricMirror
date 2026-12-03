use thiserror::Error;

// Valeria wire FourCCs are little-endian u32s (reversed byte order on the wire).
pub const MAGIC_PING: [u8; 4] = *b"gnip";
pub const STARTUP_PING: [u8; 16] = *b"\x10\0\0\0gnip\x01\0\0\0\x01\0\0\0";
pub const MAGIC_SYNC: [u8; 4] = *b"cnys";
pub const MAGIC_ASYN: [u8; 4] = *b"nysa";
pub const MAGIC_RPLY: [u8; 4] = *b"ylpr";

// SYNC subtypes
pub const SYNC_CWPA: [u8; 4] = *b"apwc";
pub const SYNC_AFMT: [u8; 4] = *b"tmfa";
pub const SYNC_CVRP: [u8; 4] = *b"prvc";
pub const SYNC_CLOK: [u8; 4] = *b"kolc";
pub const SYNC_TIME: [u8; 4] = *b"emit";
pub const SYNC_OG: [u8; 4] = *b" !og";
pub const SYNC_SKEW: [u8; 4] = *b"weks";
pub const SYNC_STOP: [u8; 4] = *b"pots";

// ASYN subtypes
pub const ASYN_HPA1: [u8; 4] = *b"1aph";
pub const ASYN_HPA0: [u8; 4] = *b"0aph";
pub const ASYN_HPD1: [u8; 4] = *b"1dph";
pub const ASYN_HPD0: [u8; 4] = *b"0dph";
pub const ASYN_NEED: [u8; 4] = *b"deen";
pub const ASYN_FEED: [u8; 4] = *b"deef";
pub const ASYN_EAT: [u8; 4] = *b"!tae";

#[derive(Debug, Error)]
pub enum ProtoError {
    #[error("packet too short ({0} bytes)")]
    TooShort(usize),
    #[error("unknown packet magic: {0:?}")]
    UnknownMagic([u8; 4]),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ValeriaPacket {
    Ping {
        raw: Vec<u8>,
    },
    Sync {
        clock_ref: u64,
        subtype: [u8; 4],
        correlation_id: u64,
        payload: Vec<u8>,
    },
    Asyn {
        clock_ref: u64,
        subtype: [u8; 4],
        payload: Vec<u8>,
    },
    Reply {
        correlation_id: u64,
        status: u32,
        payload: Vec<u8>,
    },
}

impl ValeriaPacket {
    /// Parses a complete frame (including the 4-byte LE length prefix).
    pub fn parse(frame: &[u8]) -> Result<Self, ProtoError> {
        if frame.len() < 8 {
            return Err(ProtoError::TooShort(frame.len()));
        }
        let magic: [u8; 4] = frame[4..8].try_into().unwrap();
        match magic {
            MAGIC_PING => Ok(Self::Ping {
                raw: frame.to_vec(),
            }),
            MAGIC_SYNC => {
                if frame.len() < 28 {
                    return Err(ProtoError::TooShort(frame.len()));
                }
                let clock_ref = u64::from_le_bytes(frame[8..16].try_into().unwrap());
                let subtype: [u8; 4] = frame[16..20].try_into().unwrap();
                let correlation_id = u64::from_le_bytes(frame[20..28].try_into().unwrap());
                Ok(Self::Sync {
                    clock_ref,
                    subtype,
                    correlation_id,
                    payload: frame[28..].to_vec(),
                })
            }
            MAGIC_ASYN => {
                if frame.len() < 20 {
                    return Err(ProtoError::TooShort(frame.len()));
                }
                let clock_ref = u64::from_le_bytes(frame[8..16].try_into().unwrap());
                let subtype: [u8; 4] = frame[16..20].try_into().unwrap();
                Ok(Self::Asyn {
                    clock_ref,
                    subtype,
                    payload: frame[20..].to_vec(),
                })
            }
            MAGIC_RPLY => {
                if frame.len() < 20 {
                    return Err(ProtoError::TooShort(frame.len()));
                }
                let correlation_id = u64::from_le_bytes(frame[8..16].try_into().unwrap());
                let status = u32::from_le_bytes(frame[16..20].try_into().unwrap());
                Ok(Self::Reply {
                    correlation_id,
                    status,
                    payload: frame[20..].to_vec(),
                })
            }
            other => Err(ProtoError::UnknownMagic(other)),
        }
    }
}

/// Encodes a `RPLY` packet: `[len:u32 LE][rply][correlation_id:u64 LE][status:u32 LE][payload]`.
pub fn encode_reply(correlation_id: u64, status: u32, payload: &[u8]) -> Vec<u8> {
    let total_len = (20 + payload.len()) as u32;
    let mut buf = Vec::with_capacity(total_len as usize);
    buf.extend_from_slice(&total_len.to_le_bytes());
    buf.extend_from_slice(&MAGIC_RPLY);
    buf.extend_from_slice(&correlation_id.to_le_bytes());
    buf.extend_from_slice(&status.to_le_bytes());
    buf.extend_from_slice(payload);
    buf
}

/// Encodes an `ASYN` packet: `[len:u32 LE][asyn][clock_ref:u64 LE][subtype:4][payload]`.
pub fn encode_asyn(clock_ref: u64, subtype: [u8; 4], payload: &[u8]) -> Vec<u8> {
    let total_len = (20 + payload.len()) as u32;
    let mut buf = Vec::with_capacity(total_len as usize);
    buf.extend_from_slice(&total_len.to_le_bytes());
    buf.extend_from_slice(&MAGIC_ASYN);
    buf.extend_from_slice(&clock_ref.to_le_bytes());
    buf.extend_from_slice(&subtype);
    buf.extend_from_slice(payload);
    buf
}

fn media_value(tag: [u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut value = Vec::with_capacity(8 + payload.len());
    value.extend_from_slice(&((8 + payload.len()) as u32).to_le_bytes());
    value.extend_from_slice(&tag);
    value.extend_from_slice(payload);
    value
}

fn media_dict(entries: &[(&str, Vec<u8>)]) -> Vec<u8> {
    let mut body = Vec::new();
    for (key, value) in entries {
        let mut entry = media_value(*b"krts", key.as_bytes());
        entry.extend_from_slice(value);
        body.extend(media_value(*b"vyek", &entry));
    }
    media_value(*b"tcid", &body)
}

fn media_number(kind: u8, bytes: &[u8]) -> Vec<u8> {
    let mut payload = vec![kind];
    payload.extend_from_slice(bytes);
    media_value(*b"vbmn", &payload)
}

fn media_float(value: f64) -> Vec<u8> {
    media_number(6, &value.to_le_bytes())
}

/// Announces the H.264 display capabilities used by the wired Dock session.
pub fn encode_hpd1_start() -> Vec<u8> {
    let size = media_dict(&[("Width", media_float(1024.0)), ("Height", media_float(720.0))]);
    let capabilities = media_dict(&[("Valeria", media_value(*b"vlub", &[1])), ("DisplaySize", size)]);
    encode_asyn(1, ASYN_HPD1, &capabilities)
}

/// Announces stereo 48 kHz LPCM for the wired Dock session.
pub fn encode_hpa1(clock_ref: u64) -> Vec<u8> {
    let rate = 48_000f64.to_le_bytes();
    let mut format = Vec::with_capacity(56);
    format.extend_from_slice(&rate);
    format.extend_from_slice(b"mcpl");
    for field in [12u32, 4, 1, 4, 2, 16, 0] {
        format.extend_from_slice(&field.to_le_bytes());
    }
    format.extend_from_slice(&rate);
    format.extend_from_slice(&rate);

    let payload = media_dict(&[
        ("BufferAheadInterval", media_float(0.073)),
        ("deviceUID", media_value(*b"vrts", b"Valeria")),
        ("ScreenLatency", media_float(0.04)),
        ("formats", media_value(*b"vtad", &format)),
        ("EDIDAC3Support", media_number(3, &0u32.to_le_bytes())),
        ("deviceName", media_value(*b"vrts", b"Valeria")),
    ]);
    encode_asyn(clock_ref, ASYN_HPA1, &payload)
}

/// Acknowledges AFMT and advertises the preferred and default stereo layout.
pub fn encode_afmt_success(correlation_id: u64) -> Vec<u8> {
    let mut layout = [0; 52];
    layout[8] = 2; // Two channel descriptions, left then right.
    layout[12] = 1;
    layout[32] = 2;
    let payload = media_dict(&[
        ("Error", media_number(3, &0u32.to_le_bytes())),
        ("PreferredAudioChannelLayout", media_value(*b"vtad", &layout)),
        ("DefaultAudioChannelLayout", media_value(*b"vtad", &layout)),
    ]);
    encode_reply(correlation_id, 0, &payload)
}

/// A CoreMedia CMTime in the monotonic nanosecond timebase.
pub fn encode_cmtime_nanoseconds(value: u64) -> [u8; 24] {
    let mut out = [0u8; 24];
    out[0..8].copy_from_slice(&value.to_le_bytes());
    out[8..12].copy_from_slice(&1_000_000_000u32.to_le_bytes());
    out[12..16].copy_from_slice(&1u32.to_le_bytes());
    out
}

/// Accumulates USB bulk chunks into complete length-prefixed Valeria frames.
#[derive(Default)]
pub struct FrameAccumulator {
    buf: Vec<u8>,
}

impl FrameAccumulator {
    pub fn push(&mut self, chunk: &[u8]) {
        self.buf.extend_from_slice(chunk);
    }

    pub fn next_frame(&mut self) -> Option<Vec<u8>> {
        if self.buf.len() < 4 {
            return None;
        }
        let len = u32::from_le_bytes(self.buf[0..4].try_into().unwrap()) as usize;
        if len < 8 || self.buf.len() < len {
            return None;
        }
        let frame: Vec<u8> = self.buf.drain(..len).collect();
        Some(frame)
    }
}

fn media_atoms(mut body: &[u8]) -> impl Iterator<Item = ([u8; 4], &[u8])> {
    std::iter::from_fn(move || {
        let length = u32::from_le_bytes(body.get(..4)?.try_into().unwrap()) as usize;
        if !(8..=body.len()).contains(&length) {
            return None;
        }
        let (atom, rest) = body.split_at(length);
        body = rest;
        Some((atom[4..8].try_into().unwrap(), &atom[8..]))
    })
}

fn media_child(body: &[u8], wanted: [u8; 4]) -> Option<&[u8]> {
    media_atoms(body).find_map(|(tag, value)| (tag == wanted).then_some(value))
}

pub(crate) fn video_presentation_time(payload: &[u8]) -> Option<u64> {
    let sample = media_child(payload, *b"fubs")?;
    let time = media_child(sample, *b"stpo")?;
    let scale = u32::from_le_bytes(time.get(8..12)?.try_into().unwrap());
    (scale == 1_000_000_000).then(|| u64::from_le_bytes(time[..8].try_into().unwrap()))
}

fn media_index(body: &[u8], index: u16) -> Option<([u8; 4], &[u8])> {
    media_atoms(body).filter(|(tag, _)| tag == b"vyek").find_map(|(_, entry)| {
        let mut parts = media_atoms(entry);
        let (tag, key) = parts.next()?;
        if tag == *b"kxdi" && key == index.to_le_bytes() {
            return parts.next();
        }
        None
    })
}

fn dock_avc_config(sample: &[u8]) -> Option<&[u8]> {
    let format = media_child(sample, *b"csdf")?;
    if media_child(format, *b"cdoc")? != b"1cva" {
        return None;
    }
    let extensions = media_child(format, *b"ntxe")?;
    let (tag, atoms) = media_index(extensions, 0x31)?;
    if tag != *b"tcid" {
        return None;
    }
    let (tag, config) = media_index(atoms, 0x69)?;
    (tag == *b"vtad").then_some(config)
}

fn append_nal_set<'a>(out: &mut Vec<u8>, mut data: &'a [u8], count: u8, nal_type: u8) -> Option<&'a [u8]> {
    for _ in 0..count {
        let length = u16::from_be_bytes(data.get(..2)?.try_into().unwrap()) as usize;
        let nal = data.get(2..2 + length)?;
        if nal.first()? & 0x1f != nal_type {
            return None;
        }
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(nal);
        data = &data[2 + length..];
    }
    Some(data)
}

fn append_avc_parameter_sets(out: &mut Vec<u8>, config: &[u8]) -> Option<()> {
    if config.first() != Some(&1) {
        return None;
    }
    let num_sps = config.get(5)? & 0x1f;
    let mut sets = Vec::new();
    let rest = append_nal_set(&mut sets, &config[6..], num_sps, 7)?;
    let (&num_pps, rest) = rest.split_first()?;
    append_nal_set(&mut sets, rest, num_pps, 8)?;
    out.extend_from_slice(&sets);
    Some(())
}

/// Extracts Annex-B H.264 from a Valeria sample, including SPS and PPS when present.
pub fn extract_h264_annex_b(feed_payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let (config, data) = if let Some(sample) = media_child(feed_payload, *b"fubs") {
        (
            dock_avc_config(sample),
            media_child(sample, *b"tads").or_else(|| media_child(sample, *b"sdat")),
        )
    } else {
        let config = find_subslice(feed_payload, b"avcC").map(|pos| &feed_payload[pos + 4..]);
        let data = find_subslice(feed_payload, b"tads")
            .or_else(|| find_subslice(feed_payload, b"sdat"))
            .and_then(|pos| media_atoms(feed_payload.get(pos.checked_sub(4)?..)?).next())
            .map(|(_, data)| data);
        (config, data)
    };
    if let Some(config) = config {
        append_avc_parameter_sets(&mut out, config);
    }
    if let Some(mut data) = data {
        while data.len() >= 4 {
            let length = u32::from_be_bytes(data[..4].try_into().unwrap()) as usize;
            data = &data[4..];
            if length == 0 || length > data.len() {
                break;
            }
            out.extend_from_slice(&[0, 0, 0, 1]);
            out.extend_from_slice(&data[..length]);
            data = &data[length..];
        }
    }
    out
}

/// Extracts raw LPCM audio bytes from a Valeria `asyn/eat!` payload (`tads`/`sdat` atom).
pub fn extract_lpcm_audio(eat_payload: &[u8]) -> Vec<u8> {
    let sdat_pos = find_subslice(eat_payload, b"tads").or_else(|| find_subslice(eat_payload, b"sdat"));
    let Some(sdat_pos) = sdat_pos else {
        return Vec::new();
    };
    if sdat_pos < 4 {
        return Vec::new();
    }
    let box_len = u32::from_le_bytes(eat_payload[sdat_pos - 4..sdat_pos].try_into().unwrap()) as usize;
    let data_start = sdat_pos + 4;
    let data_end = (sdat_pos - 4).saturating_add(box_len).min(eat_payload.len());
    if data_start >= data_end {
        return Vec::new();
    }
    eat_payload[data_start..data_end].to_vec()
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_reply_and_asyn() {
        let rply = encode_reply(0x1122334455667788, 0, &[1, 2, 3, 4]);
        let parsed = ValeriaPacket::parse(&rply).unwrap();
        assert_eq!(
            parsed,
            ValeriaPacket::Reply {
                correlation_id: 0x1122334455667788,
                status: 0,
                payload: vec![1, 2, 3, 4],
            }
        );

        let need = encode_asyn(0xCAFEBABE, ASYN_NEED, &[]);
        assert_eq!(need.len(), 20);
        let parsed_need = ValeriaPacket::parse(&need).unwrap();
        assert_eq!(
            parsed_need,
            ValeriaPacket::Asyn {
                clock_ref: 0xCAFEBABE,
                subtype: ASYN_NEED,
                payload: vec![],
            }
        );
    }

    #[test]
    fn accumulator_splits_and_merges() {
        let p1 = encode_asyn(1, ASYN_NEED, &[]);
        let p2 = encode_reply(2, 0, &[9, 8]);
        let mut combined = Vec::new();
        combined.extend_from_slice(&p1);
        combined.extend_from_slice(&p2);

        let mut acc = FrameAccumulator::default();
        acc.push(&combined[..10]);
        assert!(acc.next_frame().is_none());
        acc.push(&combined[10..]);
        assert_eq!(acc.next_frame().unwrap(), p1);
        assert_eq!(acc.next_frame().unwrap(), p2);
        assert!(acc.next_frame().is_none());
    }

    #[test]
    fn extract_avcc_and_sdat_to_annex_b() {
        let mut payload = Vec::new();
        // Fake avcC box with 1 SPS (0x67, 0x42) and 1 PPS (0x68, 0xCE)
        payload.extend_from_slice(b"avcC");
        payload.extend_from_slice(&[1, 0x42, 0, 0x1E, 0xFF, 0xE1]);
        payload.extend_from_slice(&2u16.to_be_bytes());
        payload.extend_from_slice(&[0x67, 0x42]);
        payload.push(1);
        payload.extend_from_slice(&2u16.to_be_bytes());
        payload.extend_from_slice(&[0x68, 0xCE]);

        // sdat box: total len = 4 (len) + 4 ("sdat") + 4 (nal_len) + 3 (nal) = 15
        payload.extend_from_slice(&15u32.to_le_bytes());
        payload.extend_from_slice(b"sdat");
        payload.extend_from_slice(&3u32.to_be_bytes());
        payload.extend_from_slice(&[0x65, 0x88, 0x84]);

        let annex_b = extract_h264_annex_b(&payload);
        assert_eq!(
            annex_b,
            vec![
                0, 0, 0, 1, 0x67, 0x42,
                0, 0, 0, 1, 0x68, 0xCE,
                0, 0, 0, 1, 0x65, 0x88, 0x84,
            ]
        );
    }

    #[test]
    fn extract_lpcm_from_tads() {
        let mut payload = Vec::new();
        // 4 (len) + 4 ("tads") + 4 (pcm) = 12
        payload.extend_from_slice(&12u32.to_le_bytes());
        payload.extend_from_slice(b"tads");
        payload.extend_from_slice(&[0x10, 0x20, 0x30, 0x40]);
        assert_eq!(extract_lpcm_audio(&payload), vec![0x10, 0x20, 0x30, 0x40]);
    }

    #[test]
    fn prepends_sps_and_pps_from_the_dock_sample_format() {
        let config = [
            0x01, 0x64, 0x00, 0x2a, 0xff, 0xe1, 0x00, 0x02, 0x27, 0x64,
            0x01, 0x00, 0x02, 0x28, 0xee,
        ];
        let mut avc_entry = media_value(*b"kxdi", &0x69u16.to_le_bytes());
        avc_entry.extend(media_value(*b"vtad", &config));
        let mut format_entry = media_value(*b"kxdi", &0x31u16.to_le_bytes());
        format_entry.extend(media_value(*b"tcid", &media_value(*b"vyek", &avc_entry)));
        let mut format = media_value(*b"cdoc", b"1cva");
        format.extend(media_value(*b"ntxe", &media_value(*b"vyek", &format_entry)));
        let mut sample = media_value(*b"tads", &[0, 0, 0, 2, 0x25, 0x88]);
        sample.extend(media_value(*b"csdf", &format));
        let payload = media_value(*b"fubs", &sample);
        assert_eq!(
            extract_h264_annex_b(&payload),
            [0, 0, 0, 1, 0x27, 0x64, 0, 0, 0, 1, 0x28, 0xee, 0, 0, 0, 1, 0x25, 0x88],
        );
    }

    #[test]
    fn encodes_required_negotiation_payloads() {
        let hpd1 = encode_hpd1_start();
        assert_eq!(hpd1.len(), 172);
        assert_eq!(ValeriaPacket::parse(&hpd1).unwrap(), ValeriaPacket::Asyn {
            clock_ref: 1,
            subtype: ASYN_HPD1,
            payload: hpd1[20..].to_vec(),
        });
        assert!(hpd1.windows(b"Valeria".len()).any(|bytes| bytes == b"Valeria"));

        let afmt = encode_afmt_success(7);
        assert_eq!(afmt.len(), 266);
        assert!(afmt.windows(b"Error".len()).any(|bytes| bytes == b"Error"));
        assert_eq!(encode_hpa1(9).len(), 337);

        let time = encode_cmtime_nanoseconds(123);
        assert_eq!(u64::from_le_bytes(time[0..8].try_into().unwrap()), 123);
        assert_eq!(u32::from_le_bytes(time[8..12].try_into().unwrap()), 1_000_000_000);
        assert_eq!(u32::from_le_bytes(time[12..16].try_into().unwrap()), 1);
    }
}
