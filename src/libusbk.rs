use std::ffi::{c_char, c_int, c_void, CStr};
use std::ptr;
use std::time::{Duration, Instant};

use libloading::Library;
use log::{debug, info, warn};

use crate::usb::{BulkTransport, UsbError, APPLE_VID, VALERIA_CLASS, VALERIA_PROTOCOL, VALERIA_SUBCLASS};

const KLST_STRING_MAX_LEN: usize = 256;

#[repr(C)]
#[derive(Clone, Copy)]
struct KlstDevCommonInfo {
    vid: c_int,
    pid: c_int,
    mi: c_int,
    instance_id: [c_char; KLST_STRING_MAX_LEN],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct KlstDevInfo {
    common: KlstDevCommonInfo,
    driver_id: c_int,
    device_interface_guid: [c_char; KLST_STRING_MAX_LEN],
    symbolic_link: [c_char; KLST_STRING_MAX_LEN],
    device_path: [c_char; KLST_STRING_MAX_LEN],
    lusbo_filter_index: c_int,
    connected: i32,
    sync_flags: c_int,
    bus_number: c_int,
    device_address: c_int,
    serial_number: [c_char; KLST_STRING_MAX_LEN],
}

#[repr(C, packed)]
#[derive(Clone, Copy)]
struct WinusbSetupPacket {
    request_type: u8,
    request: u8,
    value: u16,
    index: u16,
    length: u16,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct UsbInterfaceDescriptor {
    b_length: u8,
    b_descriptor_type: u8,
    b_interface_number: u8,
    b_alternate_setting: u8,
    b_num_endpoints: u8,
    b_interface_class: u8,
    b_interface_sub_class: u8,
    b_interface_protocol: u8,
    i_interface: u8,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct WinusbPipeInformation {
    pipe_type: c_int,
    pipe_id: u8,
    maximum_packet_size: u16,
    interval: u8,
}

type FnLstKInit = unsafe extern "system" fn(*mut *mut c_void, c_int, c_int) -> i32;
type FnLstKFree = unsafe extern "system" fn(*mut c_void) -> i32;
type FnLstKMoveNext = unsafe extern "system" fn(*mut c_void, *mut *const KlstDevInfo) -> i32;
type FnUsbKInit = unsafe extern "system" fn(*mut *mut c_void, *const KlstDevInfo) -> i32;
type FnUsbKFree = unsafe extern "system" fn(*mut c_void) -> i32;
type FnUsbKControlTransfer = unsafe extern "system" fn(
    *mut c_void,
    WinusbSetupPacket,
    *mut u8,
    u32,
    *mut u32,
    *mut c_void,
) -> i32;
type FnUsbKQueryInterfaceSettings =
    unsafe extern "system" fn(*mut c_void, u8, *mut UsbInterfaceDescriptor) -> i32;
type FnUsbKQueryPipe =
    unsafe extern "system" fn(*mut c_void, u8, u8, *mut WinusbPipeInformation) -> i32;
type FnUsbKSetConfiguration = unsafe extern "system" fn(*mut c_void, u8) -> i32;
type FnUsbKClaimInterface = unsafe extern "system" fn(*mut c_void, u8, i32) -> i32;
type FnUsbKGetAssociatedInterface =
    unsafe extern "system" fn(*mut c_void, u8, *mut *mut c_void) -> i32;
type FnUsbKReadPipe =
    unsafe extern "system" fn(*mut c_void, u8, *mut u8, u32, *mut u32, *mut c_void) -> i32;
type FnUsbKWritePipe =
    unsafe extern "system" fn(*mut c_void, u8, *const u8, u32, *mut u32, *mut c_void) -> i32;
type FnUsbKSetPipePolicy =
    unsafe extern "system" fn(*mut c_void, u8, u32, u32, *const c_void) -> i32;
type FnUsbKResetPipe = unsafe extern "system" fn(*mut c_void, u8) -> i32;

const PIPE_TRANSFER_TIMEOUT: u32 = 0x03;

pub struct LibusbKTransport {
    _lib: Library,
    handle: *mut c_void,
    ep_in: u8,
    ep_out: u8,
    usb_free: FnUsbKFree,
    usb_read_pipe: FnUsbKReadPipe,
    usb_write_pipe: FnUsbKWritePipe,
    usb_set_pipe_policy: FnUsbKSetPipePolicy,
}

unsafe impl Send for LibusbKTransport {}

impl LibusbKTransport {
    pub fn open_first(timeout: Duration) -> Result<Self, UsbError> {
        unsafe {
            let lib = Library::new("libusbK.dll").map_err(|e| {
                warn!("Failed to load libusbK.dll: {e}");
                UsbError::NoValeriaInterface
            })?;

            let lst_init: FnLstKInit = *lib.get(b"LstK_Init\0").map_err(|_| UsbError::NoValeriaInterface)?;
            let lst_free: FnLstKFree = *lib.get(b"LstK_Free\0").map_err(|_| UsbError::NoValeriaInterface)?;
            let lst_next: FnLstKMoveNext = *lib.get(b"LstK_MoveNext\0").map_err(|_| UsbError::NoValeriaInterface)?;
            let usb_init: FnUsbKInit = *lib.get(b"UsbK_Init\0").map_err(|_| UsbError::NoValeriaInterface)?;
            let usb_free: FnUsbKFree = *lib.get(b"UsbK_Free\0").map_err(|_| UsbError::NoValeriaInterface)?;
            let usb_ctrl: FnUsbKControlTransfer =
                *lib.get(b"UsbK_ControlTransfer\0").map_err(|_| UsbError::NoValeriaInterface)?;
            let usb_query_iface: FnUsbKQueryInterfaceSettings =
                *lib.get(b"UsbK_QueryInterfaceSettings\0").map_err(|_| UsbError::NoValeriaInterface)?;
            let usb_query_pipe: FnUsbKQueryPipe =
                *lib.get(b"UsbK_QueryPipe\0").map_err(|_| UsbError::NoValeriaInterface)?;
            let usb_set_config: FnUsbKSetConfiguration =
                *lib.get(b"UsbK_SetConfiguration\0").map_err(|_| UsbError::NoValeriaInterface)?;
            let usb_claim_iface: FnUsbKClaimInterface =
                *lib.get(b"UsbK_ClaimInterface\0").map_err(|_| UsbError::NoValeriaInterface)?;
            let usb_get_assoc: FnUsbKGetAssociatedInterface =
                *lib.get(b"UsbK_GetAssociatedInterface\0").map_err(|_| UsbError::NoValeriaInterface)?;
            let usb_read_pipe: FnUsbKReadPipe =
                *lib.get(b"UsbK_ReadPipe\0").map_err(|_| UsbError::NoValeriaInterface)?;
            let usb_write_pipe: FnUsbKWritePipe =
                *lib.get(b"UsbK_WritePipe\0").map_err(|_| UsbError::NoValeriaInterface)?;
            let usb_set_pipe_policy: FnUsbKSetPipePolicy =
                *lib.get(b"UsbK_SetPipePolicy\0").map_err(|_| UsbError::NoValeriaInterface)?;
            let usb_reset_pipe: FnUsbKResetPipe =
                *lib.get(b"UsbK_ResetPipe\0").map_err(|_| UsbError::NoValeriaInterface)?;

            // Always send Valeria switch control transfer on any openable Apple interface
            // so the iPad starts a fresh Valeria session (sends PING).
            let mut switched = false;
            let mut lst: *mut c_void = ptr::null_mut();
            if lst_init(&mut lst, 0, 0) != 0 && !lst.is_null() {
                let mut dev_info: *const KlstDevInfo = ptr::null();
                while lst_next(lst, &mut dev_info) != 0 && !dev_info.is_null() {
                    let di = &*dev_info;
                    if di.common.vid as u16 == APPLE_VID {
                        let inst = CStr::from_ptr(di.common.instance_id.as_ptr()).to_string_lossy();
                        debug!(
                            "libusbK candidate {:04x}:{:04x} MI={} driver={} ({})",
                            di.common.vid, di.common.pid, di.common.mi, di.driver_id, inst
                        );
                        let mut h: *mut c_void = ptr::null_mut();
                        if usb_init(&mut h, dev_info) != 0 && !h.is_null() {
                            info!(
                                "libusbK: Opened {:04x}:{:04x} MI={}, sending Valeria switch (0x40, 0x52, 0, 2)...",
                                di.common.vid, di.common.pid, di.common.mi
                            );
                            let pkt = WinusbSetupPacket {
                                request_type: 0x40,
                                request: 0x52,
                                value: 0,
                                index: 2,
                                length: 0,
                            };
                            let mut xfer = 0u32;
                            let ok = usb_ctrl(h, pkt, ptr::null_mut(), 0, &mut xfer, ptr::null_mut());
                            usb_free(h);
                            if ok != 0 {
                                info!("libusbK: Valeria switch succeeded; waiting for re-enumeration...");
                                switched = true;
                                break;
                            } else {
                                warn!("libusbK: UsbK_ControlTransfer failed (GetLastError={})", std::io::Error::last_os_error());
                            }
                        }
                    }
                }
                lst_free(lst);
            }

            if !switched {
                return Err(UsbError::NoAppleDevice);
            }

            let deadline = Instant::now() + timeout;
            while Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(300));
                if let Some((handle, ep_in, ep_out)) = Self::find_valeria(
                    &lst_init,
                    &lst_free,
                    &lst_next,
                    &usb_init,
                    &usb_free,
                    &usb_query_iface,
                    &usb_query_pipe,
                    &usb_set_config,
                    &usb_claim_iface,
                    &usb_get_assoc,
                ) {
                    info!("libusbK: Valeria interface ready (in=0x{ep_in:02x}, out=0x{ep_out:02x})");
                    let _ = usb_reset_pipe(handle, ep_in);
                    let _ = usb_reset_pipe(handle, ep_out);
                    let pkt_start = WinusbSetupPacket {
                        request_type: 0x40,
                        request: 0x40,
                        value: 0x6400,
                        index: 0x6400,
                        length: 0,
                    };
                    let mut xfer = 0u32;
                    let _ = usb_ctrl(handle, pkt_start, ptr::null_mut(), 0, &mut xfer, ptr::null_mut());
                    return Ok(Self {
                        _lib: lib,
                        handle,
                        ep_in,
                        ep_out,
                        usb_free,
                        usb_read_pipe,
                        usb_write_pipe,
                        usb_set_pipe_policy,
                    });
                }
            }

            Err(UsbError::NoValeriaInterface)
        }
    }

    unsafe fn find_valeria(
        lst_init: &FnLstKInit,
        lst_free: &FnLstKFree,
        lst_next: &FnLstKMoveNext,
        usb_init: &FnUsbKInit,
        usb_free: &FnUsbKFree,
        usb_query_iface: &FnUsbKQueryInterfaceSettings,
        usb_query_pipe: &FnUsbKQueryPipe,
        usb_set_config: &FnUsbKSetConfiguration,
        usb_claim_iface: &FnUsbKClaimInterface,
        usb_get_assoc: &FnUsbKGetAssociatedInterface,
    ) -> Option<(*mut c_void, u8, u8)> {
        let mut lst: *mut c_void = ptr::null_mut();
        if lst_init(&mut lst, 0, 0) == 0 || lst.is_null() {
            return None;
        }
        let mut dev_info: *const KlstDevInfo = ptr::null();
        while lst_next(lst, &mut dev_info) != 0 && !dev_info.is_null() {
            let di = &*dev_info;
            if di.common.vid as u16 != APPLE_VID {
                continue;
            }
            let mut h: *mut c_void = ptr::null_mut();
            if usb_init(&mut h, dev_info) == 0 || h.is_null() {
                debug!("find_valeria: UsbK_Init failed for MI={} err={}", di.common.mi, std::io::Error::last_os_error());
                continue;
            }
            if di.common.mi == -1 {
                let sc_ok = usb_set_config(h, 5);
                debug!("find_valeria: UsbK_SetConfiguration(5) -> {sc_ok} (err={})", std::io::Error::last_os_error());
                let cl_ok = usb_claim_iface(h, 2, 0);
                debug!("find_valeria: UsbK_ClaimInterface(2, FALSE) -> {cl_ok} (err={})", std::io::Error::last_os_error());
            }

            // Check interface 0 on `h`, plus associated interfaces 0..4 (for composite parent handles).
            let mut candidates: Vec<*mut c_void> = vec![h];
            if di.common.mi == -1 {
                for idx in 0..4u8 {
                    let mut assoc: *mut c_void = ptr::null_mut();
                    if usb_get_assoc(h, idx, &mut assoc) != 0 && !assoc.is_null() {
                        candidates.push(assoc);
                    }
                }
            }

            for &iface_h in &candidates {
                let mut idesc = UsbInterfaceDescriptor::default();
                let q_ok = usb_query_iface(iface_h, 0, &mut idesc);
                debug!(
                    "find_valeria: MI={} q_ok={} class=0x{:02x} sub=0x{:02x} proto=0x{:02x} eps={}",
                    di.common.mi,
                    q_ok,
                    idesc.b_interface_class,
                    idesc.b_interface_sub_class,
                    idesc.b_interface_protocol,
                    idesc.b_num_endpoints
                );
                if q_ok != 0
                    && idesc.b_interface_class == VALERIA_CLASS
                    && idesc.b_interface_sub_class == VALERIA_SUBCLASS
                    && idesc.b_interface_protocol == VALERIA_PROTOCOL
                {
                    let mut ep_in = None;
                    let mut ep_out = None;
                    for idx in 0..idesc.b_num_endpoints {
                        let mut pipe = WinusbPipeInformation::default();
                        if usb_query_pipe(iface_h, 0, idx, &mut pipe) != 0 && pipe.pipe_type == 2 {
                            if (pipe.pipe_id & 0x80) != 0 {
                                ep_in = Some(pipe.pipe_id);
                            } else {
                                ep_out = Some(pipe.pipe_id);
                            }
                        }
                    }
                    if let (Some(i), Some(o)) = (ep_in, ep_out) {
                        for &other in &candidates {
                            if other != iface_h && other != h {
                                usb_free(other);
                            }
                        }
                        if iface_h != h {
                            usb_free(h);
                        }
                        lst_free(lst);
                        return Some((iface_h, i, o));
                    }
                }
            }
            for &other in &candidates {
                if other != h {
                    usb_free(other);
                }
            }
            usb_free(h);
        }
        lst_free(lst);
        None
    }

}

impl BulkTransport for LibusbKTransport {
    fn read_bulk(&self, buf: &mut [u8], timeout: Duration) -> Result<usize, UsbError> {
        unsafe {
            let ms = timeout.as_millis().max(1) as u32;
            let _ = (self.usb_set_pipe_policy)(
                self.handle,
                self.ep_in,
                PIPE_TRANSFER_TIMEOUT,
                4,
                &ms as *const u32 as *const c_void,
            );
            let mut read = 0u32;
            let ok = (self.usb_read_pipe)(
                self.handle,
                self.ep_in,
                buf.as_mut_ptr(),
                buf.len() as u32,
                &mut read,
                ptr::null_mut(),
            );
            if ok == 0 {
                let err = std::io::Error::last_os_error();
                if err.raw_os_error() == Some(121) {
                    return Err(UsbError::Rusb(rusb::Error::Timeout));
                }
                return Err(UsbError::Rusb(rusb::Error::Io));
            }
            Ok(read as usize)
        }
    }

    fn write_bulk(&self, data: &[u8], timeout: Duration) -> Result<(), UsbError> {
        unsafe {
            let ms = timeout.as_millis().max(1) as u32;
            let _ = (self.usb_set_pipe_policy)(
                self.handle,
                self.ep_out,
                PIPE_TRANSFER_TIMEOUT,
                4,
                &ms as *const u32 as *const c_void,
            );
            let mut wrote = 0u32;
            let ok = (self.usb_write_pipe)(
                self.handle,
                self.ep_out,
                data.as_ptr(),
                data.len() as u32,
                &mut wrote,
                ptr::null_mut(),
            );
            if ok == 0 {
                return Err(UsbError::Rusb(rusb::Error::Io));
            }
            if wrote as usize != data.len() {
                return Err(UsbError::ShortWrite {
                    wrote: wrote as usize,
                    expected: data.len(),
                });
            }
            Ok(())
        }
    }
}

impl Drop for LibusbKTransport {
    fn drop(&mut self) {
        unsafe {
            (self.usb_free)(self.handle);
        }
    }
}

#[repr(C)]
struct Usb0DeviceDescriptor {
    b_length: u8,
    b_descriptor_type: u8,
    bcd_usb: u16,
    b_device_class: u8,
    b_device_sub_class: u8,
    b_device_protocol: u8,
    b_max_packet_size0: u8,
    id_vendor: u16,
    id_product: u16,
    bcd_device: u16,
    i_manufacturer: u8,
    i_product: u8,
    i_serial_number: u8,
    b_num_configurations: u8,
}

#[repr(C)]
struct Usb0Device {
    next: *mut Usb0Device,
    prev: *mut Usb0Device,
    filename: [u8; 512],
    bus: *mut Usb0Bus,
    descriptor: Usb0DeviceDescriptor,
}

#[repr(C)]
struct Usb0Bus {
    next: *mut Usb0Bus,
    prev: *mut Usb0Bus,
    dirname: [u8; 512],
    devices: *mut Usb0Device,
}

/// Sends a vendor control transfer directly via `libusb0.dll` (`usb_control_msg`),
/// bypassing `libusbK.dll`'s `ERROR_INVALID_PARAMETER (87)` on `wLength = 0` transfers.
pub fn send_control_via_libusb0(
    vid: u16,
    bm_request_type: i32,
    b_request: i32,
    w_value: i32,
    w_index: i32,
) -> bool {
    unsafe {
        let Ok(lib) = Library::new("libusb0.dll") else {
            return false;
        };
        let Ok(usb_init) = lib.get::<unsafe extern "C" fn()>(b"usb_init\0") else {
            return false;
        };
        let Ok(usb_find_busses) = lib.get::<unsafe extern "C" fn() -> c_int>(b"usb_find_busses\0") else {
            return false;
        };
        let Ok(usb_find_devices) = lib.get::<unsafe extern "C" fn() -> c_int>(b"usb_find_devices\0") else {
            return false;
        };
        let Ok(usb_get_busses) = lib.get::<unsafe extern "C" fn() -> *mut Usb0Bus>(b"usb_get_busses\0") else {
            return false;
        };
        let Ok(usb_open) = lib.get::<unsafe extern "C" fn(*mut Usb0Device) -> *mut c_void>(b"usb_open\0") else {
            return false;
        };
        let Ok(usb_control_msg) = lib.get::<unsafe extern "C" fn(*mut c_void, c_int, c_int, c_int, c_int, *mut c_char, c_int, c_int) -> c_int>(b"usb_control_msg\0") else {
            return false;
        };
        let Ok(usb_close) = lib.get::<unsafe extern "C" fn(*mut c_void) -> c_int>(b"usb_close\0") else {
            return false;
        };

        usb_init();
        usb_find_busses();
        usb_find_devices();
        let mut bus = usb_get_busses();
        while !bus.is_null() {
            let mut dev = (*bus).devices;
            while !dev.is_null() {
                if (*dev).descriptor.id_vendor == vid {
                    let h = usb_open(dev);
                    if !h.is_null() {
                        let rc = usb_control_msg(
                            h,
                            bm_request_type,
                            b_request,
                            w_value,
                            w_index,
                            ptr::null_mut(),
                            0,
                            1000,
                        );
                        usb_close(h);
                        info!(
                            "libusb0.dll usb_control_msg(0x{:02x}, 0x{:02x}, 0x{:04x}, 0x{:04x}) -> rc={rc}",
                            bm_request_type, b_request, w_value, w_index
                        );
                        return rc >= 0;
                    }
                }
                dev = (*dev).next;
            }
            bus = (*bus).next;
        }
        false
    }
}
