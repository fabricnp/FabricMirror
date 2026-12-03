use std::collections::VecDeque;
use std::mem::ManuallyDrop;
use std::ptr::{copy_nonoverlapping, null_mut};
use std::slice;
use std::time::Instant;

use windows::core::{Error, Interface, Result, GUID, HRESULT, VARIANT};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_NV12, DXGI_SAMPLE_DESC};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};

use super::{pack_rgb_pair, TimedVideoFrame, VideoFrame, VALERIA_MATRIX};
use super::low_delay_h264::{constrain_reordering, has_b_picture};

const H264_DECODER: GUID = GUID::from_u128(0x62ce7e72_4c71_4d20_b15d_452831a87d9d);
const E_FAIL: HRESULT = HRESULT(0x80004005u32 as i32);

struct MediaFoundation;

impl MediaFoundation {
    fn start() -> Result<Self> {
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
            if let Err(error) = MFStartup(MF_VERSION, MFSTARTUP_LITE) {
                CoUninitialize();
                return Err(error);
            }
        }
        Ok(Self)
    }
}

impl Drop for MediaFoundation {
    fn drop(&mut self) {
        unsafe {
            let _ = MFShutdown();
            CoUninitialize();
        }
    }
}

pub(crate) struct NativeDecoder {
    decoder: IMFTransform,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    _manager: IMFDXGIDeviceManager,
    staging: Option<(ID3D11Texture2D, (u32, u32))>,
    dimensions: (usize, usize),
    next_timestamp: i64,
    timestamps: VecDeque<(i64, Option<Instant>)>,
    announced: bool,
    reordering_constrained: bool,
    _foundation: MediaFoundation,
}

impl NativeDecoder {
    pub(crate) fn new() -> Result<Self> {
        let foundation = MediaFoundation::start()?;
        let mut device = None;
        let mut context = None;
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                None,
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )?;
            let device = device.ok_or_else(failed)?;
            let context = context.ok_or_else(failed)?;
            let _ = device.cast::<ID3D11Multithread>()?.SetMultithreadProtected(true);
            let mut token = 0;
            let mut manager = None;
            MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
            let manager = manager.ok_or_else(failed)?;
            manager.ResetDevice(&device, token)?;
            let decoder: IMFTransform = CoCreateInstance(&H264_DECODER, None, CLSCTX_INPROC_SERVER)?;
            let attributes = decoder.GetAttributes()?;
            attributes.SetUINT32(&MF_LOW_LATENCY, 1)?;
            if let Ok(codec) = decoder.cast::<ICodecAPI>() {
                match codec.SetValue(&CODECAPI_AVLowLatencyMode, &VARIANT::from(1u32)) {
                    Ok(()) => log::debug!("Media Foundation decoder accepted low-latency mode"),
                    Err(error) => log::debug!("Media Foundation low-latency codec setting: {error}"),
                }
            }
            decoder.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize)?;
            let input = MFCreateMediaType()?;
            input.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            input.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
            input.SetUINT64(&MF_MT_FRAME_RATE, (60u64 << 32) | 1)?;
            decoder.SetInputType(0, &input, 0)?;
            let mut output = Self {
                decoder,
                device,
                context,
                _manager: manager,
                staging: None,
                dimensions: (0, 0),
                next_timestamp: 0,
                timestamps: VecDeque::new(),
                announced: false,
                reordering_constrained: false,
                _foundation: foundation,
            };
            output.select_nv12()?;
            output.decoder.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            output.decoder.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            Ok(output)
        }
    }

    fn select_nv12(&mut self) -> Result<()> {
        unsafe {
            for index in 0..16 {
                let media = self.decoder.GetOutputAvailableType(0, index)?;
                if media.GetGUID(&MF_MT_SUBTYPE)? != MFVideoFormat_NV12 {
                    continue;
                }
                self.decoder.SetOutputType(0, &media, 0)?;
                self.dimensions = visible_size(&media).unwrap_or_default();
                return Ok(());
            }
        }
        Err(failed())
    }

    pub(crate) fn decode(&mut self, annex_b: &[u8], captured: Option<Instant>) -> Result<Option<TimedVideoFrame>> {
        let normalized = constrain_reordering(annex_b);
        self.reordering_constrained |= normalized.is_some();
        if self.reordering_constrained && has_b_picture(annex_b) {
            return Err(Error::new(E_FAIL, "Unexpected B-picture in the low-delay Dock stream"));
        }
        let annex_b = normalized.as_deref().unwrap_or(annex_b);
        unsafe {
            let input = MFCreateSample()?;
            let buffer = MFCreateMemoryBuffer(annex_b.len() as u32)?;
            let mut data = null_mut();
            buffer.Lock(&mut data, None, None)?;
            copy_nonoverlapping(annex_b.as_ptr(), data, annex_b.len());
            buffer.Unlock()?;
            buffer.SetCurrentLength(annex_b.len() as u32)?;
            input.AddBuffer(&buffer)?;
            let time = self.next_timestamp;
            input.SetSampleTime(time)?;
            input.SetSampleDuration(166_667)?;
            self.next_timestamp += 166_667;
            if let Err(error) = self.decoder.ProcessInput(0, &input, 0) {
                if error.code() != MF_E_NOTACCEPTING {
                    return Err(error);
                }
                let pending = self.take_output()?;
                self.decoder.ProcessInput(0, &input, 0)?;
                self.record_timestamp(time, captured);
                return Ok(self.take_output()?.or(pending));
            }
            self.record_timestamp(time, captured);
        }
        self.take_output()
    }

    fn record_timestamp(&mut self, time: i64, captured: Option<Instant>) {
        if self.timestamps.len() >= 32 {
            self.timestamps.pop_front();
        }
        self.timestamps.push_back((time, captured));
    }

    fn take_output(&mut self) -> Result<Option<TimedVideoFrame>> {
        for _ in 0..3 {
            let mut output = MFT_OUTPUT_DATA_BUFFER::default();
            let mut status = 0;
            let result = unsafe { self.decoder.ProcessOutput(0, slice::from_mut(&mut output), &mut status) };
            let sample = unsafe { ManuallyDrop::take(&mut output.pSample) };
            unsafe { ManuallyDrop::drop(&mut output.pEvents) };
            match result {
                Ok(()) => return sample.map(|sample| {
                    let captured = unsafe { sample.GetSampleTime() }.ok().and_then(|time| {
                        let index = self.timestamps.iter().position(|(record, _)| *record == time)?;
                        self.timestamps.remove(index)?.1
                    });
                    let frame = self.readback(&sample)?;
                    Ok(TimedVideoFrame { frame, captured })
                }).transpose(),
                Err(error) if error.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(None),
                Err(error) if error.code() == MF_E_TRANSFORM_STREAM_CHANGE => self.select_nv12()?,
                Err(error) => return Err(error),
            }
        }
        Ok(None)
    }

    fn readback(&mut self, sample: &IMFSample) -> Result<VideoFrame> {
        unsafe {
            let buffer: IMFDXGIBuffer = sample.GetBufferByIndex(0)?.cast()?;
            let mut raw = null_mut();
            buffer.GetResource(&ID3D11Texture2D::IID, &mut raw)?;
            let texture = ID3D11Texture2D::from_raw(raw);
            let index = buffer.GetSubresourceIndex()?;
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            texture.GetDesc(&mut desc);
            if desc.Format != DXGI_FORMAT_NV12 {
                return Err(failed());
            }
            let size = (desc.Width, desc.Height);
            if self.staging.as_ref().map(|(_, size)| *size) != Some(size) {
                desc.Usage = D3D11_USAGE_STAGING;
                desc.ArraySize = 1;
                desc.MipLevels = 1;
                desc.BindFlags = 0;
                desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
                desc.MiscFlags = 0;
                desc.SampleDesc = DXGI_SAMPLE_DESC { Count: 1, Quality: 0 };
                let mut staging = None;
                self.device.CreateTexture2D(&desc, None, Some(&mut staging))?;
                self.staging = Some((staging.ok_or_else(failed)?, size));
            }
            let (staging, _) = self.staging.as_ref().unwrap();
            self.context.CopySubresourceRegion(staging, 0, 0, 0, 0, &texture, index, None);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
            let pitch = mapped.RowPitch as usize;
            let coded_height = size.1 as usize;
            let (mut width, mut height) = self.dimensions;
            if width == 0 || height == 0 {
                width = size.0 as usize;
                height = coded_height;
            }
            width = width.min(size.0 as usize);
            height = height.min(coded_height);
            let bytes = slice::from_raw_parts(mapped.pData.cast::<u8>(), pitch * (coded_height + coded_height / 2));
            let (luma, chroma) = bytes.split_at(pitch * coded_height);
            let mut pixels = vec![0; width * height];
            for (row, pixels) in pixels.chunks_exact_mut(width).enumerate() {
                let y = &luma[row * pitch..][..width];
                let uv = &chroma[(row / 2) * pitch..];
                pack_nv12_row(pixels, y, uv);
            }
            self.context.Unmap(staging, 0);
            if !self.announced {
                log::info!("Media Foundation D3D11 H.264 decoding active");
                self.announced = true;
            }
            Ok(VideoFrame { width, height, pixels })
        }
    }
}

fn pack_nv12_row(pixels: &mut [u32], y: &[u8], uv: &[u8]) {
    let mut offset = 0;
    #[cfg(target_arch = "x86_64")]
    {
        let vector_end = y.len() / 16 * 16;
        while offset < vector_end {
            // Every vector reads 16 bytes from each input and writes 16 pixels. SSE2 is baseline on x86-64.
            unsafe { pack_nv12_sse2(&mut pixels[offset..][..16], &y[offset..][..16], &uv[offset..][..16]) };
            offset += 16;
        }
    }
    for (col, (pair, luma)) in pixels[offset..].chunks_mut(2).zip(y[offset..].chunks(2)).enumerate() {
        let chroma = offset + col * 2;
        pack_rgb_pair(pair, luma, uv[chroma], uv[chroma + 1], VALERIA_MATRIX);
    }
}

#[cfg(target_arch = "x86_64")]
#[inline]
unsafe fn pack_nv12_sse2(pixels: &mut [u32], y: &[u8], uv: &[u8]) {
    use std::arch::x86_64::*;

    let zero = _mm_setzero_si128();
    let bias = _mm_set1_epi16(128);
    let chroma = _mm_loadu_si128(uv.as_ptr().cast());
    let cb = _mm_sub_epi16(_mm_and_si128(chroma, _mm_set1_epi16(255)), bias);
    let cr = _mm_sub_epi16(_mm_srli_epi16::<8>(chroma), bias);
    // Split the coefficients above 256 so the products fit in signed 16-bit lanes.
    let red = _mm_add_epi16(cr, _mm_srai_epi16::<8>(_mm_add_epi16(_mm_mullo_epi16(cr, _mm_set1_epi16(147)), bias)));
    let green = _mm_add_epi16(_mm_mullo_epi16(cb, _mm_set1_epi16(-48)), _mm_mullo_epi16(cr, _mm_set1_epi16(-120)));
    let green = _mm_srai_epi16::<8>(_mm_add_epi16(green, bias));
    let blue = _mm_add_epi16(cb, _mm_srai_epi16::<8>(_mm_add_epi16(_mm_mullo_epi16(cb, _mm_set1_epi16(219)), bias)));

    let luma = _mm_loadu_si128(y.as_ptr().cast());
    let low = _mm_unpacklo_epi8(luma, zero);
    let high = _mm_unpackhi_epi8(luma, zero);
    let channel = |offset| _mm_packus_epi16(
        _mm_add_epi16(low, _mm_unpacklo_epi16(offset, offset)),
        _mm_add_epi16(high, _mm_unpackhi_epi16(offset, offset)),
    );
    let (red, green, blue) = (channel(red), channel(green), channel(blue));
    let bg_lo = _mm_unpacklo_epi8(blue, green);
    let bg_hi = _mm_unpackhi_epi8(blue, green);
    let r_lo = _mm_unpacklo_epi8(red, zero);
    let r_hi = _mm_unpackhi_epi8(red, zero);
    for (offset, packed) in [
        _mm_unpacklo_epi16(bg_lo, r_lo), _mm_unpackhi_epi16(bg_lo, r_lo),
        _mm_unpacklo_epi16(bg_hi, r_hi), _mm_unpackhi_epi16(bg_hi, r_hi),
    ].into_iter().enumerate() {
        _mm_storeu_si128(pixels[offset * 4..].as_mut_ptr().cast(), packed);
    }
}

#[cfg(test)]
#[test]
fn nv12_row_matches_scalar_bt709() {
    let mut state = 1u32;
    let mut bytes = || {
        state = state.wrapping_mul(1664525).wrapping_add(1013904223);
        (state >> 24) as u8
    };
    for width in [2usize, 16, 17, 20, 35, 1200] {
        for _ in 0..32 {
            let luma: Vec<_> = (0..width).map(|_| bytes()).collect();
            let chroma: Vec<_> = (0..width.next_multiple_of(2)).map(|_| bytes()).collect();
            let mut expected = vec![0; width];
            for (index, (pair, luma)) in expected.chunks_mut(2).zip(luma.chunks(2)).enumerate() {
                pack_rgb_pair(pair, luma, chroma[index * 2], chroma[index * 2 + 1], VALERIA_MATRIX);
            }
            let mut actual = vec![0; width];
            pack_nv12_row(&mut actual, &luma, &chroma);
            assert_eq!(actual, expected);
        }
    }
}

fn visible_size(media: &IMFMediaType) -> Option<(usize, usize)> {
    let mut area = MFVideoArea::default();
    let bytes = unsafe {
        slice::from_raw_parts_mut((&mut area as *mut MFVideoArea).cast::<u8>(), size_of::<MFVideoArea>())
    };
    if unsafe { media.GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, bytes, None) }.is_ok()
        && area.Area.cx > 0 && area.Area.cy > 0
    {
        return Some((area.Area.cx as usize, area.Area.cy as usize));
    }
    let encoded = unsafe { media.GetUINT64(&MF_MT_FRAME_SIZE) }.ok()?;
    Some(((encoded >> 32) as usize, encoded as u32 as usize))
}

fn failed() -> Error {
    Error::from_hresult(E_FAIL)
}
