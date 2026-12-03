use std::ffi::{c_char, c_int, c_void};
use std::io;
use std::ptr;
use std::time::{Duration, Instant};

use libloading::Library;
use log::{debug, info, warn};
use rusb::{ConfigDescriptor, Context, Direction, TransferType, UsbContext};
use windows_sys::Win32::System::LibraryLoader::{
    LOAD_LIBRARY_SEARCH_APPLICATION_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32,
};

use crate::device::{WiredDevice, WiredDeviceId};
use crate::imux::{ensure_pairing_record, start_screen_capture, LockdownSession, TrustError};
use crate::usb::{
    BulkTransport, UsbError, APPLE_VID, VALERIA_CLASS, VALERIA_PROTOCOL, VALERIA_SUBCLASS,
};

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

type FnUsbInit = unsafe extern "C" fn();
type FnUsbFindBusses = unsafe extern "C" fn() -> c_int;
type FnUsbFindDevices = unsafe extern "C" fn() -> c_int;
type FnUsbGetBusses = unsafe extern "C" fn() -> *mut Usb0Bus;
type FnUsbOpen = unsafe extern "C" fn(*mut Usb0Device) -> *mut c_void;
type FnUsbClose = unsafe extern "C" fn(*mut c_void) -> c_int;
type FnUsbSetConfig = unsafe extern "C" fn(*mut c_void, c_int) -> c_int;
type FnUsbClaimIface = unsafe extern "C" fn(*mut c_void, c_int) -> c_int;
type FnUsbReleaseIface = unsafe extern "C" fn(*mut c_void, c_int) -> c_int;
type FnUsbStrerror = unsafe extern "C" fn() -> *const c_char;
type FnUsbGetStringSimple =
    unsafe extern "C" fn(*mut c_void, c_int, *mut c_char, usize) -> c_int;
type FnUsbGetDescriptor = unsafe extern "C" fn(*mut c_void, u8, u8, *mut c_void, c_int) -> c_int;
type FnUsbClearHalt = unsafe extern "C" fn(*mut c_void, u32) -> c_int;
type FnUsbControlMsg =
    unsafe extern "C" fn(*mut c_void, c_int, c_int, c_int, c_int, *mut c_char, c_int, c_int) -> c_int;
type FnUsbBulkRead =
    unsafe extern "C" fn(*mut c_void, c_int, *mut c_char, c_int, c_int) -> c_int;
type FnUsbBulkWrite =
    unsafe extern "C" fn(*mut c_void, c_int, *const c_char, c_int, c_int) -> c_int;

unsafe fn read_serial(handle: *mut c_void, index: u8, get_string: FnUsbGetStringSimple) -> Option<String> {
    let mut bytes = [0; 256];
    let length = get_string(handle, c_int::from(index), bytes.as_mut_ptr().cast(), bytes.len());
    let serial = std::str::from_utf8(bytes.get(..usize::try_from(length).ok()?)?).ok()?.trim_matches('\0').trim();
    if serial.is_empty() || !serial.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-') {
        return None;
    }
    Some(serial.to_owned())
}

fn same_serial(a: &str, b: &str) -> bool {
    a.bytes().filter(|&ch| ch != b'-').map(|ch| ch.to_ascii_lowercase())
        .eq(b.bytes().filter(|&ch| ch != b'-').map(|ch| ch.to_ascii_lowercase()))
}

fn resolve_usb_error(code: Option<c_int>, fallback: UsbError) -> UsbError {
    match code {
        Some(-16) => UsbError::DeviceBusy,
        Some(-13) => UsbError::SetupAccessDenied,
        _ => fallback,
    }
}

fn resolve_windows_open_error(error: io::Error, fallback: UsbError) -> UsbError {
    match error.raw_os_error() {
        Some(32 | 33 | 170) => UsbError::DeviceBusy,
        Some(5) => UsbError::SetupAccessDenied,
        _ => fallback,
    }
}

unsafe fn restore_normal_configuration(
    handle: *mut c_void,
    normal_config: Option<u8>,
    control: FnUsbControlMsg,
    set_config: FnUsbSetConfig,
) {
    let _ = control(handle, 0x40, 0x52, 0, 0, ptr::null_mut(), 0, 1000);
    if let Some(number) = normal_config {
        let _ = set_config(handle, c_int::from(number));
    }
}

unsafe fn read_active_configuration(handle: *mut c_void, control: FnUsbControlMsg) -> Option<u8> {
    let mut active = 0u8;
    let rc = control(handle, 0x80, 0x08, 0, 0, (&mut active as *mut u8).cast(), 1, 1000);
    (rc == 1).then_some(active)
}

unsafe fn configuration_values(
    handle: *mut c_void,
    count: u8,
    get_descriptor: FnUsbGetDescriptor,
) -> impl Iterator<Item = u8> {
    (0..count).filter_map(move |index| {
        let mut header = [0u8; 9];
        let length = get_descriptor(handle, 2, index, header.as_mut_ptr().cast(), 9);
        (length == 9 && header[1] == 2).then_some(header[5])
    })
}

struct Libusb0MuxIo {
    handle: *mut c_void,
    ep_in: c_int,
    ep_out: c_int,
    usb_bulk_read: FnUsbBulkRead,
    usb_bulk_write: FnUsbBulkWrite,
}

impl crate::imux::ImuxBulkIo for Libusb0MuxIo {
    fn read_bulk(&self, buf: &mut [u8], timeout: Duration) -> io::Result<usize> {
        unsafe {
            let ms = timeout.as_millis().max(1) as c_int;
            let rc = (self.usb_bulk_read)(
                self.handle,
                self.ep_in,
                buf.as_mut_ptr() as *mut c_char,
                buf.len() as c_int,
                ms,
            );
            if rc < 0 {
                return Err(io::Error::new(io::ErrorKind::TimedOut, format!("libusb0 read {rc}")));
            }
            Ok(rc as usize)
        }
    }

    fn write_bulk(&self, data: &[u8], timeout: Duration) -> io::Result<()> {
        unsafe {
            let ms = timeout.as_millis().max(1) as c_int;
            let rc = (self.usb_bulk_write)(
                self.handle,
                self.ep_out,
                data.as_ptr() as *const c_char,
                data.len() as c_int,
                ms,
            );
            if rc < 0 {
                return Err(io::Error::new(io::ErrorKind::Other, format!("libusb0 write {rc}")));
            }
            if rc as usize != data.len() {
                return Err(io::Error::new(io::ErrorKind::WriteZero, "short libusb0 mux write"));
            }
            Ok(())
        }
    }
}

struct BulkInterface {
    number: u8,
    ep_in: u8,
    ep_out: u8,
}

struct ValeriaConfiguration {
    number: u8,
    video: BulkInterface,
    mux: Option<BulkInterface>,
}

/// Native `libusb0.dll` (`libusb-win32`) transport for the Apple wired Dock session.
pub struct Libusb0Transport {
    _lib: Library,
    handle: *mut c_void,
    iface_num: c_int,
    normal_config: Option<u8>,
    mux_handle: *mut c_void,
    mux_iface_num: c_int,
    ep_in: c_int,
    ep_out: c_int,
    lockdown: Option<LockdownSession<Libusb0MuxIo>>,
    developer_mode: Option<bool>,
    usb_close: FnUsbClose,
    usb_set_config: FnUsbSetConfig,
    usb_release_iface: FnUsbReleaseIface,
    usb_control_msg: FnUsbControlMsg,
    usb_bulk_read: FnUsbBulkRead,
    usb_bulk_write: FnUsbBulkWrite,
    usb_strerror: FnUsbStrerror,
}

unsafe impl Send for Libusb0Transport {}

impl Libusb0Transport {
    pub fn open_first(timeout: Duration) -> Result<Self, UsbError> {
        Self::open_matching(None, timeout)
    }

    pub(crate) fn open_device(device: &WiredDevice, timeout: Duration) -> Result<Self, UsbError> {
        if device.needs_serial_match && device.serial.is_none() {
            return Err(UsbError::AmbiguousDevice);
        }
        Self::open_matching(Some(device), timeout)
    }

    fn open_matching(selected: Option<&WiredDevice>, timeout: Duration) -> Result<Self, UsbError> {
        unsafe {
            let lib: Library = libloading::os::windows::Library::load_with_flags(
                "libusb0.dll", LOAD_LIBRARY_SEARCH_APPLICATION_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
            ).map_err(|error| {
                debug!("Could not load the trusted-path libusb0 component: {error}");
                UsbError::DriverComponentMissing
            })?.into();
            let usb_init: FnUsbInit = *lib.get(b"usb_init\0").map_err(|_| UsbError::NoValeriaInterface)?;
            let usb_find_busses: FnUsbFindBusses =
                *lib.get(b"usb_find_busses\0").map_err(|_| UsbError::NoValeriaInterface)?;
            let usb_find_devices: FnUsbFindDevices =
                *lib.get(b"usb_find_devices\0").map_err(|_| UsbError::NoValeriaInterface)?;
            let usb_get_busses: FnUsbGetBusses =
                *lib.get(b"usb_get_busses\0").map_err(|_| UsbError::NoValeriaInterface)?;
            let usb_open: FnUsbOpen = *lib.get(b"usb_open\0").map_err(|_| UsbError::NoValeriaInterface)?;
            let usb_close: FnUsbClose = *lib.get(b"usb_close\0").map_err(|_| UsbError::NoValeriaInterface)?;
            let usb_set_config: FnUsbSetConfig =
                *lib.get(b"usb_set_configuration\0").map_err(|_| UsbError::NoValeriaInterface)?;
            let usb_claim_iface: FnUsbClaimIface =
                *lib.get(b"usb_claim_interface\0").map_err(|_| UsbError::NoValeriaInterface)?;
            let usb_release_iface: FnUsbReleaseIface =
                *lib.get(b"usb_release_interface\0").map_err(|_| UsbError::NoValeriaInterface)?;
            let usb_strerror: FnUsbStrerror =
                *lib.get(b"usb_strerror\0").map_err(|_| UsbError::NoValeriaInterface)?;
            let usb_get_string_simple: FnUsbGetStringSimple =
                *lib.get(b"usb_get_string_simple\0").map_err(|_| UsbError::NoValeriaInterface)?;
            let usb_get_descriptor: FnUsbGetDescriptor =
                *lib.get(b"usb_get_descriptor\0").map_err(|_| UsbError::NoValeriaInterface)?;
            let usb_clear_halt: FnUsbClearHalt =
                *lib.get(b"usb_clear_halt\0").map_err(|_| UsbError::NoValeriaInterface)?;
            let usb_control_msg: FnUsbControlMsg =
                *lib.get(b"usb_control_msg\0").map_err(|_| UsbError::NoValeriaInterface)?;
            let usb_bulk_read: FnUsbBulkRead =
                *lib.get(b"usb_bulk_read\0").map_err(|_| UsbError::NoValeriaInterface)?;
            let usb_bulk_write: FnUsbBulkWrite =
                *lib.get(b"usb_bulk_write\0").map_err(|_| UsbError::NoValeriaInterface)?;

            let serial_of = |dev: *mut Usb0Device| {
                let handle = usb_open(dev);
                if handle.is_null() {
                    return None;
                }
                let serial = read_serial(handle, (*dev).descriptor.i_serial_number, usb_get_string_simple);
                usb_close(handle);
                serial
            };
            let matching_device = |product: Option<u16>, serial: Option<&str>| {
                Self::find_apple_dev(usb_get_busses(), product, selected.is_some(), |dev| {
                    let Some(expected) = serial else { return true };
                    let actual = serial_of(dev);
                    let matches = actual.as_deref().is_some_and(|actual| same_serial(actual, expected));
                    debug!("libusb0 identity match={matches} (selected serial bytes={}, driver serial bytes={:?})",
                        expected.len(), actual.as_ref().map(String::len));
                    matches
                })
            };
            let wait_deadline = Instant::now() + timeout;
            let dev = loop {
                usb_init();
                usb_find_busses();
                usb_find_devices();
                let expected = selected.filter(|d| d.needs_serial_match).and_then(|d| d.serial.as_deref());
                if let Some(dev) = matching_device(selected.map(|d| d.product_id), expected)? {
                    break dev;
                }
                if Instant::now() >= wait_deadline {
                    return Err(if selected.is_some() { UsbError::DriverRequired } else { UsbError::NoAppleDevice });
                }
                std::thread::sleep(Duration::from_millis(150));
            };
            let product_id = (*dev).descriptor.id_product;
            info!("libusb0.dll: Apple device detected (05AC:{product_id:04X})");

            let location = selected.map(|device| &device.id);
            let mut config = Self::find_valeria_configuration(product_id, location);
            let initial = usb_open(dev);
            if initial.is_null() {
                return Err(resolve_windows_open_error(io::Error::last_os_error(), UsbError::DriverRequired));
            }
            let serial = read_serial(initial, (*dev).descriptor.i_serial_number, usb_get_string_simple);
            if selected.is_some() {
                match serial.as_deref().map(ensure_pairing_record) {
                    Some(Ok(())) => {}
                    Some(Err(error)) => {
                        usb_close(initial);
                        return Err(match error {
                            TrustError::Inaccessible => UsbError::SetupAccessDenied,
                            _ => UsbError::PairBeforeDriver,
                        });
                    }
                    None => {
                        usb_close(initial);
                        return Err(UsbError::AmbiguousDevice);
                    }
                }
            }
            let expected_serial = if selected.is_some() { serial.as_deref() } else { None };
            let active = read_active_configuration(initial, usb_control_msg);
            info!("libusb0.dll: initial active USB config={active:?}, dock_in_desc={}", config.is_some());
            let dock_active = config.as_ref().is_some_and(|cfg| active == Some(cfg.number));
            let normal_config = configuration_values(
                initial,
                (*dev).descriptor.b_num_configurations,
                usb_get_descriptor,
            )
            .filter(|number| config.as_ref().is_none_or(|dock| *number < dock.number))
            .max();
            if !dock_active {
                if let Some(number) = normal_config.filter(|number| active != Some(*number)) {
                    let rc = usb_set_config(initial, c_int::from(number));
                    debug!("libusb0.dll: selecting normal configuration {number} before Dock activation -> {rc}");
                }
                let rc = usb_control_msg(initial, 0x40, 0x52, 0, 2, ptr::null_mut(), 0, 1000);
                usb_close(initial);
                info!("libusb0.dll: Valeria switch (0x40, 0x52, 0, 2) -> rc={rc}; waiting...");

                let deadline = Instant::now() + timeout;
                std::thread::sleep(Duration::from_millis(750).min(timeout));
                loop {
                    usb_find_busses();
                    usb_find_devices();
                    if let Some(dev) = matching_device(expected_serial.is_none().then_some(product_id), expected_serial)? {
                        let current_product = (*dev).descriptor.id_product;
                        config = Self::find_valeria_configuration(current_product, location);
                        if config.is_some() {
                            break;
                        }
                    }
                    if Instant::now() >= deadline {
                        return Err(UsbError::NoValeriaInterface);
                    }
                    std::thread::sleep(Duration::from_millis(200));
                }
            } else {
                usb_close(initial);
            }

            let Some(ValeriaConfiguration { number: cfg_num, video, mux }) = config else {
                return Err(UsbError::NoValeriaInterface);
            };

            usb_find_busses();
            usb_find_devices();

            let Some(dev) = matching_device(expected_serial.is_none().then_some(product_id), expected_serial)? else {
                return Err(UsbError::NoAppleDevice);
            };
            let h = usb_open(dev);
            if h.is_null() {
                return Err(resolve_windows_open_error(io::Error::last_os_error(), UsbError::NoAppleDevice));
            }

            let active = read_active_configuration(h, usb_control_msg);
            debug!("libusb0.dll: active USB configuration after opening the video device {active:?}");
            if active != Some(cfg_num) {
                let rc = usb_set_config(h, c_int::from(cfg_num));
                debug!("libusb0.dll: usb_set_configuration({cfg_num}) -> {rc}");
                if rc < 0 {
                    warn!("libusb0.dll: usb_set_configuration({cfg_num}) failed: {rc}");
                    usb_close(h);
                    return Err(resolve_usb_error(Some(rc), UsbError::DriverRequired));
                }
            }

            let Some(mux) = mux else {
                restore_normal_configuration(h, normal_config, usb_control_msg, usb_set_config);
                usb_close(h);
                return Err(UsbError::NoValeriaInterface);
            };
            let mux_handle = usb_open(dev);
            if mux_handle.is_null() {
                let error = io::Error::last_os_error();
                restore_normal_configuration(h, normal_config, usb_control_msg, usb_set_config);
                usb_close(h);
                return Err(resolve_windows_open_error(error, UsbError::DockStartup(io::Error::other("could not open the mux interface"))));
            }
            let mux_iface_num = c_int::from(mux.number);
            let rc = usb_claim_iface(mux_handle, mux_iface_num);
            if rc < 0 {
                usb_close(mux_handle);
                restore_normal_configuration(h, normal_config, usb_control_msg, usb_set_config);
                usb_close(h);
                return Err(resolve_usb_error(Some(rc), UsbError::DockStartup(io::Error::other(format!("claim mux interface: {rc}")))));
            }
            let lockdown = (|| {
                let serial = read_serial(mux_handle, (*dev).descriptor.i_serial_number, usb_get_string_simple)
                    .ok_or_else(|| io::Error::other("could not read the Apple device USB serial"))?;
                let ch_in = usb_clear_halt(mux_handle, u32::from(mux.ep_in));
                let ch_out = usb_clear_halt(mux_handle, u32::from(mux.ep_out));
                debug!("libusb0.dll: reset mux pipes (in={ch_in}, out={ch_out})");
                start_screen_capture(
                    Libusb0MuxIo {
                        handle: mux_handle,
                        ep_in: c_int::from(mux.ep_in),
                        ep_out: c_int::from(mux.ep_out),
                        usb_bulk_read,
                        usb_bulk_write,
                    },
                    &serial,
                )
            })();
            let mut lockdown = match lockdown {
                Ok(session) => session,
                Err(error) => {
                    let _ = usb_release_iface(mux_handle, mux_iface_num);
                    usb_close(mux_handle);
                    restore_normal_configuration(h, normal_config, usb_control_msg, usb_set_config);
                    usb_close(h);
                    return Err(match error.get_ref().and_then(|error| error.downcast_ref::<TrustError>()) {
                        Some(TrustError::Locked) => UsbError::DeviceLocked,
                        Some(TrustError::Pairing | TrustError::Rejected) => UsbError::PairingRejected,
                        Some(TrustError::Inaccessible) => UsbError::SetupAccessDenied,
                        None => UsbError::DockStartup(error),
                    });
                }
            };

            let developer_mode = match lockdown.developer_mode_status() {
                Ok(status) => status,
                Err(error) => {
                    debug!("Could not read the connected device's Developer Mode status: {error}");
                    None
                }
            };
            debug!("Connected device Developer Mode enabled: {developer_mode:?}");

            let rc = usb_claim_iface(h, c_int::from(video.number));
            info!("libusb0.dll: claiming video interface {} -> {rc}", video.number);
            if rc < 0 {
                drop(lockdown);
                let _ = usb_release_iface(mux_handle, mux_iface_num);
                usb_close(mux_handle);
                restore_normal_configuration(h, normal_config, usb_control_msg, usb_set_config);
                usb_close(h);
                return Err(resolve_usb_error(Some(rc), UsbError::DockStartup(io::Error::other(format!("claim video interface: {rc}")))));
            }

            let ch_in = usb_clear_halt(h, u32::from(video.ep_in));
            let ch_out = usb_clear_halt(h, u32::from(video.ep_out));
            info!("libusb0.dll: reset video pipes (in={ch_in}, out={ch_out})");

            if ch_in < 0 || ch_out < 0 {
                drop(lockdown);
                let _ = usb_release_iface(mux_handle, mux_iface_num);
                usb_close(mux_handle);
                let _ = usb_release_iface(h, c_int::from(video.number));
                restore_normal_configuration(h, normal_config, usb_control_msg, usb_set_config);
                usb_close(h);
                return Err(UsbError::DockStartup(io::Error::other(format!("reset video pipes: in={ch_in}, out={ch_out}"))));
            }

            info!("libusb0.dll: Valeria ready (cfg={cfg_num}, video iface={}, in=0x{:02x}, out=0x{:02x})", video.number, video.ep_in, video.ep_out);
            Ok(Self {
                _lib: lib,
                handle: h,
                iface_num: c_int::from(video.number),
                normal_config,
                mux_handle,
                mux_iface_num,
                ep_in: c_int::from(video.ep_in),
                ep_out: c_int::from(video.ep_out),
                lockdown: Some(lockdown),
                developer_mode,
                usb_close,
                usb_set_config,
                usb_release_iface,
                usb_control_msg,
                usb_bulk_read,
                usb_bulk_write,
                usb_strerror,
            })
        }
    }

    unsafe fn find_apple_dev(
        mut bus: *mut Usb0Bus, product_id: Option<u16>, require_unique: bool,
        mut accept: impl FnMut(*mut Usb0Device) -> bool,
    ) -> Result<Option<*mut Usb0Device>, UsbError> {
        let mut found = None;
        while !bus.is_null() {
            let mut dev = (*bus).devices;
            while !dev.is_null() {
                let descriptor = &(*dev).descriptor;
                if descriptor.id_vendor == APPLE_VID
                    && product_id.is_none_or(|pid| descriptor.id_product == pid)
                    && accept(dev)
                {
                    if !require_unique {
                        return Ok(Some(dev));
                    }
                    if found.replace(dev).is_some() {
                        return Err(UsbError::AmbiguousDevice);
                    }
                }
                dev = (*dev).next;
            }
            bus = (*bus).next;
        }
        Ok(found)
    }

    fn find_valeria_configuration(product_id: u16, location: Option<&WiredDeviceId>) -> Option<ValeriaConfiguration> {
        let ctx = Context::new().ok()?;
        for dev in ctx.devices().ok()?.iter() {
            let Ok(desc) = dev.device_descriptor() else {
                continue;
            };
            if desc.vendor_id() != APPLE_VID || desc.product_id() != product_id
                || location.is_some_and(|id| *id != WiredDeviceId::of(&dev))
            {
                continue;
            }
            for cfg_idx in 0..desc.num_configurations() {
                let Ok(cfg) = dev.config_descriptor(cfg_idx) else {
                    continue;
                };
                if let Some(video) = Self::find_bulk_interface(
                    &cfg,
                    (VALERIA_CLASS, VALERIA_SUBCLASS, VALERIA_PROTOCOL),
                ) {
                    return Some(ValeriaConfiguration {
                        number: cfg.number(),
                        video,
                        mux: Self::find_bulk_interface(&cfg, (0xff, 0xfe, 0x02)),
                    });
                }
            }
        }
        None
    }

    fn find_bulk_interface(cfg: &ConfigDescriptor, class: (u8, u8, u8)) -> Option<BulkInterface> {
        for iface in cfg.interfaces() {
            for desc in iface.descriptors() {
                if (desc.class_code(), desc.sub_class_code(), desc.protocol_code()) != class {
                    continue;
                }
                let mut ep_in = None;
                let mut ep_out = None;
                for ep in desc.endpoint_descriptors().filter(|ep| ep.transfer_type() == TransferType::Bulk) {
                    match ep.direction() {
                        Direction::In => ep_in = Some(ep.address()),
                        Direction::Out => ep_out = Some(ep.address()),
                    }
                }
                if let (Some(ep_in), Some(ep_out)) = (ep_in, ep_out) {
                    return Some(BulkInterface { number: desc.interface_number(), ep_in, ep_out });
                }
            }
        }
        None
    }
}

impl BulkTransport for Libusb0Transport {
    fn developer_mode_status(&self) -> Option<bool> {
        self.developer_mode
    }

    fn request_video_start(&self) -> bool {
        // Explicitly clear endpoint halt on the device when Windows pipe resets
        // alone have not led to any video traffic.
        let mut cleared = true;
        for endpoint in [self.ep_in, self.ep_out] {
            let result = unsafe {
                (self.usb_control_msg)(self.handle, 0x02, 0x01, 0, endpoint, ptr::null_mut(), 0, 500)
            };
            debug!("Dock endpoint {endpoint:#04x} CLEAR_FEATURE result: {result}");
            cleared &= result == 0;
        }
        cleared
    }

    fn read_bulk(&self, buf: &mut [u8], timeout: Duration) -> Result<usize, UsbError> {
        unsafe {
            let ms = timeout.as_millis().max(1) as c_int;
            let rc = (self.usb_bulk_read)(
                self.handle,
                self.ep_in,
                buf.as_mut_ptr() as *mut c_char,
                buf.len() as c_int,
                ms,
            );
            if rc == -116 || rc == -110 {
                return Err(UsbError::Rusb(rusb::Error::Timeout));
            }
            if rc < 0 {
                debug!("libusb0.dll usb_bulk_read -> {rc}");
                return Err(UsbError::Rusb(rusb::Error::Io));
            }
            Ok(rc as usize)
        }
    }

    fn write_bulk(&self, data: &[u8], timeout: Duration) -> Result<(), UsbError> {
        unsafe {
            let ms = timeout.as_millis().max(1) as c_int;
            let rc = (self.usb_bulk_write)(
                self.handle,
                self.ep_out,
                data.as_ptr() as *const c_char,
                data.len() as c_int,
                ms,
            );
            if rc < 0 {
                let err_ptr = (self.usb_strerror)();
                let err_str = if err_ptr.is_null() {
                    String::new()
                } else {
                    std::ffi::CStr::from_ptr(err_ptr).to_string_lossy().into_owned()
                };
                debug!("libusb0.dll usb_bulk_write -> {rc} ({err_str})");
                if rc == -116 || rc == -110 {
                    return Err(UsbError::Rusb(rusb::Error::Timeout));
                }
                return Err(UsbError::Rusb(rusb::Error::Io));
            }
            if rc as usize != data.len() {
                return Err(UsbError::ShortWrite {
                    wrote: rc as usize,
                    expected: data.len(),
                });
            }
            debug!("libusb0.dll usb_bulk_write -> {rc} bytes OK");
            Ok(())
        }
    }
}

impl Drop for Libusb0Transport {
    fn drop(&mut self) {
        drop(self.lockdown.take());
        unsafe {
            let _ = (self.usb_release_iface)(self.mux_handle, self.mux_iface_num);
            (self.usb_close)(self.mux_handle);
            let _ = (self.usb_release_iface)(self.handle, self.iface_num);
            restore_normal_configuration(self.handle, self.normal_config, self.usb_control_msg, self.usb_set_config);
            (self.usb_close)(self.handle);
        }
    }
}
