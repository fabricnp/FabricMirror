use std::ffi::c_void;
use std::ptr::{null, null_mut};

use winapi::shared::dxgiformat::DXGI_FORMAT_B8G8R8A8_UNORM;
use winapi::um::d2d1::*;
use winapi::um::dcommon::{D2D1_ALPHA_MODE_IGNORE, D2D1_PIXEL_FORMAT};
use winapi::um::unknwnbase::IUnknown;
use winapi::Interface;

use super::VideoFrame;

struct Com<T>(*mut T);

impl<T> Drop for Com<T> {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { (*self.0.cast::<IUnknown>()).Release() };
        }
    }
}

pub(super) struct Renderer {
    bitmap: Option<(Com<ID2D1Bitmap>, (usize, usize))>,
    target: Com<ID2D1HwndRenderTarget>,
    target_size: (usize, usize),
}

impl Renderer {
    pub fn new(hwnd: *mut c_void, size: (usize, usize)) -> Result<Self, i32> {
        let mut factory = Com::<ID2D1Factory>(null_mut());
        let mut target = Com::<ID2D1HwndRenderTarget>(null_mut());
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            _type: D2D1_RENDER_TARGET_TYPE_HARDWARE,
            pixelFormat: pixel_format(),
            dpiX: 96.0,
            dpiY: 96.0,
            usage: D2D1_RENDER_TARGET_USAGE_NONE,
            minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
        };
        let window = D2D1_HWND_RENDER_TARGET_PROPERTIES {
            hwnd: hwnd.cast(),
            pixelSize: pixel_size(size),
            presentOptions: D2D1_PRESENT_OPTIONS_IMMEDIATELY,
        };
        unsafe {
            check(D2D1CreateFactory(
                D2D1_FACTORY_TYPE_SINGLE_THREADED,
                &ID2D1Factory::uuidof(),
                null(),
                (&mut factory.0 as *mut *mut ID2D1Factory).cast(),
            ))?;
            check((*factory.0).CreateHwndRenderTarget(&props, &window, &mut target.0))?;
        }
        Ok(Self { bitmap: None, target, target_size: size })
    }

    pub fn present(&mut self, size: (usize, usize), frame: Option<&VideoFrame>) -> Result<(), i32> {
        if size.0 == 0 || size.1 == 0 || (frame.is_none() && self.target_size == size) {
            return Ok(());
        }
        if let Some(frame) = frame {
            self.upload(frame)?;
        }
        self.redraw(size)
    }

    pub fn redraw(&mut self, size: (usize, usize)) -> Result<(), i32> {
        if size.0 == 0 || size.1 == 0 {
            return Ok(());
        }
        let target = unsafe { &*self.target.0 };
        if size != self.target_size {
            check(unsafe { target.Resize(&pixel_size(size)) })?;
            self.target_size = size;
        }
        let Some((bitmap, (width, height))) = &self.bitmap else {
            return Ok(());
        };
        let scale = (size.0 as f32 / *width as f32).min(size.1 as f32 / *height as f32);
        let (width, height) = (*width as f32 * scale, *height as f32 * scale);
        let left = (size.0 as f32 - width) * 0.5;
        let top = (size.1 as f32 - height) * 0.5;
        let rect = D2D1_RECT_F { left, top, right: left + width, bottom: top + height };
        let black = D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 1.0 };
        unsafe {
            target.BeginDraw();
            target.Clear(&black);
            target.DrawBitmap(bitmap.0, &rect, 1.0, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, null());
            check(target.EndDraw(null_mut(), null_mut()))
        }
    }

    fn upload(&mut self, frame: &VideoFrame) -> Result<(), i32> {
        let size = (frame.width, frame.height);
        let pitch = frame.width as u32 * 4;
        let data = frame.pixels.as_ptr().cast();
        if let Some((bitmap, current)) = &self.bitmap {
            if *current == size {
                return check(unsafe { (*bitmap.0).CopyFromMemory(null(), data, pitch) });
            }
        }
        let props = D2D1_BITMAP_PROPERTIES { pixelFormat: pixel_format(), dpiX: 96.0, dpiY: 96.0 };
        let mut bitmap = Com::<ID2D1Bitmap>(null_mut());
        unsafe {
            check((*self.target.0).CreateBitmap(pixel_size(size), data, pitch, &props, &mut bitmap.0))?;
        }
        self.bitmap = Some((bitmap, size));
        Ok(())
    }
}

fn pixel_format() -> D2D1_PIXEL_FORMAT {
    D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_IGNORE }
}

fn pixel_size((width, height): (usize, usize)) -> D2D1_SIZE_U {
    D2D1_SIZE_U { width: width as u32, height: height as u32 }
}

fn check(result: i32) -> Result<(), i32> {
    if result < 0 { Err(result) } else { Ok(()) }
}
