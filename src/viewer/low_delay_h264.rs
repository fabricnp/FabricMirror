// The observed Valeria encoder uses one reference and sends frames in display
// order, but omits num_reorder_frames. Supply it for Media Foundation only.
pub(super) fn constrain_reordering(annex_b: &[u8]) -> Option<Vec<u8>> {
    let mut nals = annex_b.strip_prefix(&[0, 0, 0, 1])?;
    let mut offset = 4;
    while !nals.is_empty() {
        let end = nals.windows(4).position(|bytes| bytes == [0, 0, 0, 1]).unwrap_or(nals.len());
        let nal = &nals[..end];
        if nal.first().is_some_and(|head| head & 31 == 7) {
            if let Some(sps) = constrained_sps(nal) {
                let mut output = Vec::with_capacity(annex_b.len() + 8);
                output.extend_from_slice(&annex_b[..offset]);
                output.extend_from_slice(&sps);
                output.extend_from_slice(&annex_b[offset + end..]);
                return Some(output);
            }
        }
        if end == nals.len() {
            break;
        }
        nals = &nals[end + 4..];
        offset += end + 4;
    }
    None
}

pub(super) fn has_b_picture(annex_b: &[u8]) -> bool {
    annex_b.windows(5).enumerate().any(|(index, head)| {
        if head[..4] != [0, 0, 0, 1] || !matches!(head[4] & 31, 1 | 5) {
            return false;
        }
        let mut bits = Bits { bytes: &annex_b[index + 5..], pos: 0 };
        bits.ue().and_then(|_| bits.ue()).is_some_and(|kind| kind % 5 == 1)
    })
}

fn constrained_sps(nal: &[u8]) -> Option<Vec<u8>> {
    let bytes = unescape(&nal[1..]);
    let mut sps = Bits { bytes: &bytes, pos: 0 };
    if sps.take(8)? != 100 {
        return None;
    }
    sps.take(16)?; // Constraint flags and level.
    sps.ue()?; // Sequence parameter set ID.
    if sps.ue()? != 1 || sps.ue()? != 0 || sps.ue()? != 0 || sps.take(2)? != 0 {
        return None;
    }
    sps.ue()?; // log2_max_frame_num_minus4.
    match sps.ue()? {
        0 => { sps.ue()?; }
        2 => {}
        _ => return None,
    }
    if sps.ue()? != 1 || sps.bit()? {
        return None;
    }
    sps.ue()?;
    sps.ue()?;
    if !sps.bit()? { // Progressive samples only.
        return None;
    }
    sps.bit()?; // direct_8x8_inference_flag.
    if sps.bit()? {
        for _ in 0..4 {
            sps.ue()?;
        }
    }
    if !sps.bit()? {
        return None;
    }
    if sps.bit()? && sps.take(8)? == 255 {
        sps.take(32)?;
    }
    if sps.bit()? {
        sps.bit()?;
    }
    if sps.bit()? {
        sps.take(4)?;
        if sps.bit()? {
            sps.take(24)?;
        }
    }
    if sps.bit()? {
        sps.ue()?;
        sps.ue()?;
    }
    if sps.bit()? {
        sps.take(32)?;
        sps.take(32)?;
        sps.bit()?;
    }
    if sps.bit()? || sps.bit()? {
        return None; // The observed Dock stream has no HRD parameters.
    }
    sps.bit()?; // pic_struct_present_flag.
    let restriction = sps.pos;
    if sps.bit()? || !sps.bit()? {
        return None; // Existing restrictions, or missing rbsp_stop_one_bit.
    }
    if (sps.pos..bytes.len() * 8).any(|pos| bit_at(&bytes, pos)) {
        return None;
    }

    let mut bits: Vec<bool> = (0..restriction).map(|pos| bit_at(&bytes, pos)).collect();
    bits.extend([true, true]); // Restrictions present; allow vectors outside picture boundaries.
    for value in [2u32, 1, 16, 16, 0, 1] {
        append_ue(&mut bits, value);
    }
    bits.push(true); // rbsp_stop_one_bit.
    bits.resize(bits.len().next_multiple_of(8), false);
    let rbsp = bits.chunks_exact(8).map(|bits| {
        bits.iter().fold(0u8, |result, &bit| (result << 1) | u8::from(bit))
    });
    let mut output = vec![nal[0]];
    let mut zeros = 0;
    for byte in rbsp {
        if zeros == 2 && byte <= 3 {
            output.push(3);
            zeros = 0;
        }
        output.push(byte);
        zeros = if byte == 0 { zeros + 1 } else { 0 };
    }
    Some(output)
}

fn unescape(nal: &[u8]) -> Vec<u8> {
    let mut output = Vec::with_capacity(nal.len());
    let mut zeros = 0;
    for &byte in nal {
        if zeros == 2 && byte == 3 {
            zeros = 0;
            continue;
        }
        output.push(byte);
        zeros = if byte == 0 { zeros + 1 } else { 0 };
    }
    output
}

fn append_ue(bits: &mut Vec<bool>, value: u32) {
    let code = value + 1;
    let width = u32::BITS - code.leading_zeros();
    bits.extend(std::iter::repeat_n(false, (width - 1) as usize));
    bits.extend((0..width).rev().map(|shift| (code >> shift) & 1 == 1));
}

struct Bits<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl Bits<'_> {
    fn bit(&mut self) -> Option<bool> {
        if self.pos >= self.bytes.len() * 8 {
            return None;
        }
        let bit = bit_at(self.bytes, self.pos);
        self.pos += 1;
        Some(bit)
    }

    fn take(&mut self, count: u32) -> Option<u32> {
        (0..count).try_fold(0u32, |value, _| Some((value << 1) | u32::from(self.bit()?)))
    }

    fn ue(&mut self) -> Option<u32> {
        let zeros = (0..32).find_map(|zeros| self.bit().filter(|&one| one).map(|_| zeros))?;
        Some((1u32 << zeros) - 1 + self.take(zeros)?)
    }
}

fn bit_at(bytes: &[u8], pos: usize) -> bool {
    bytes[pos / 8] & (1 << (7 - pos % 8)) != 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_only_the_sequence_header() {
        let data = [
            0, 0, 0, 1, 0x27, 0x64, 0, 0x2a, 0xac, 0x56, 0x80, 0xd0, 0x0e,
            0x1e, 0xf9, 0xb8, 8, 0x68, 8, 0x10, 0, 0, 0, 1, 0x28, 0xee, 0x3c, 0xb0,
        ];
        let patched = constrain_reordering(&data).unwrap();
        assert!(patched.ends_with(&data[20..]));
        assert!(constrain_reordering(&patched).is_none());
    }
}
