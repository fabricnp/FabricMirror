use std::time::{Duration, Instant};

use log::{debug, info, warn};
use rusb::{Context, Device, DeviceHandle, Direction, TransferType, UsbContext};
use thiserror::Error;

/// Apple USB Vendor ID.
pub const APPLE_VID: u16 = 0x05AC;

/// Valeria (QuickTime USB AV streaming) interface triple.
pub const VALERIA_CLASS: u8 = 0xFF;
pub const VALERIA_SUBCLASS: u8 = 0x2A;
pub const VALERIA_PROTOCOL: u8 = 0xFF;

/// Vendor control transfer to switch an Apple iOS device into Valeria mode.
/// Observed in usbscreen.dll (0x1002979B): bmRequestType=0x40, bRequest=0x52, wValue=0, wIndex=2.
const VALERIA_REQ_TYPE: u8 = 0x40;
const VALERIA_REQ_SWITCH: u8 = 0x52;
const VALERIA_VALUE_ENABLE: u16 = 0x0000;
const VALERIA_INDEX_ENABLE: u16 = 0x0002;

#[derive(Debug, Error)]
pub enum UsbError {
    #[error("libusb error: {0}")]
    Rusb(#[from] rusb::Error),
    #[error("no Apple iOS USB device (VID 0x05AC) found")]
    NoAppleDevice,
    #[error("multiple Apple mobile devices attached. Use --list-devices and --device <port>")]
    MultipleDevices,
    #[error("the selected USB device could not be uniquely identified by its Windows driver")]
    AmbiguousDevice,
    #[error("the selected device needs a Windows USB driver that supports switching to Dock mode")]
    DriverRequired,
    #[error("Windows reports a pending restart for this USB device")]
    RestartRequired,
    #[error("Windows reports a conflicting USB driver filter on this device")]
    DriverConflict,
    #[error("Windows reports a USB device or driver problem (code {0})")]
    DriverProblem(u32),
    #[error("Windows blocked the Dock USB driver (code {0}). Open USB setup to restore the normal Apple connection")]
    DockDriverBlocked(u32),
    #[error("the Dock USB driver is active, but the app’s USB component could not load")]
    DriverComponentMissing,
    #[error("the device is busy. Close the other app using this device and retry")]
    DeviceBusy,
    #[error("Windows denied access to the device or its pairing files. Check the driver and Trust setup")]
    SetupAccessDenied,
    #[error("unlock the device and follow the Trust prompts. Use USB setup to open Apple Devices again")]
    PairingRequired,
    #[error("Trust setup needs the Apple Devices connection. Pair there before enabling the Dock USB driver")]
    PairBeforeDriver,
    #[error("the device rejected or declined Trust. Pair through the Apple connection, then reconnect")]
    PairingRejected,
    #[error("unlock the Apple device to start wired mirroring")]
    DeviceLocked,
    #[error("the device did not start sending Dock video")]
    NoVideo,
    #[error("Dock video did not start with Developer Mode on. On the device, open Settings → Privacy & Security → Developer Mode. Turn it off, restart the device, and reconnect")]
    NoVideoWithDeveloperMode,
    #[error("mirroring opened but the app could not decode live video. Reconnect the device and check supported formats")]
    NoDecodedVideo,
    #[error("the device did not expose its Dock video interface after the USB mode switch")]
    NoValeriaInterface,
    #[error("Windows could not select the Dock configuration for Apple device {vid:04x}:{pid:04x}")]
    WindowsCompositeBlocked { vid: u16, pid: u16 },
    #[error("short USB write: wrote {wrote} of {expected} bytes")]
    ShortWrite { wrote: usize, expected: usize },
    #[error("wired Dock startup failed: {0}")]
    DockStartup(#[source] std::io::Error),
}

pub trait BulkTransport: Send {
    fn read_bulk(&self, buf: &mut [u8], timeout: Duration) -> Result<usize, UsbError>;
    fn write_bulk(&self, data: &[u8], timeout: Duration) -> Result<(), UsbError>;
    fn developer_mode_status(&self) -> Option<bool> {
        None
    }
    fn request_video_start(&self) -> bool {
        false
    }
}

pub struct ValeriaTransport {
    handle: DeviceHandle<Context>,
    iface_num: u8,
    ep_in: u8,
    ep_out: u8,
    mux_iface: Option<(u8, u8, u8)>,
}

impl ValeriaTransport {
    /// Discovers an Apple iOS device, triggers Valeria mode if needed, and claims bulk endpoints.
    pub fn open_first(timeout: Duration) -> Result<Self, UsbError> {
        Self::open_matching(None, timeout)
    }

    #[cfg(not(windows))]
    pub(crate) fn open_device(device: &crate::device::WiredDevice, timeout: Duration) -> Result<Self, UsbError> {
        Self::open_matching(Some(&device.id), timeout)
    }

    fn open_matching(id: Option<&crate::device::WiredDeviceId>, timeout: Duration) -> Result<Self, UsbError> {
        let ctx = Context::new()?;

        if let Some(t) = Self::try_find_valeria(&ctx, id)? {
            info!("Found device already in Valeria mode (iface {}, in=0x{:02x}, out=0x{:02x})", t.iface_num, t.ep_in, t.ep_out);
            return Ok(t);
        }

        // Not yet in Valeria mode: find first Apple device and send 0x40/0x52 control transfer.
        let apple_dev = Self::find_first_apple_device(&ctx, id)?;
        let desc = apple_dev.device_descriptor()?;
        info!(
            "Found Apple device {:04x}:{:04x}, sending Valeria mode switch (0x40, 0x52, 0, 2)...",
            desc.vendor_id(),
            desc.product_id()
        );

        {
            let handle = apple_dev.open()?;
            match handle.write_control(
                VALERIA_REQ_TYPE,
                VALERIA_REQ_SWITCH,
                VALERIA_VALUE_ENABLE,
                VALERIA_INDEX_ENABLE,
                &[],
                Duration::from_millis(1000),
            ) {
                Ok(_) => info!("Valeria switch control transfer succeeded; waiting for re-enumeration..."),
                Err(e) => {
                    warn!("Valeria control transfer returned {e}; trying libusb0.dll fallback...");
                    #[cfg(target_os = "windows")]
                    {
                        crate::libusbk::send_control_via_libusb0(
                            APPLE_VID,
                            VALERIA_REQ_TYPE as i32,
                            VALERIA_REQ_SWITCH as i32,
                            VALERIA_VALUE_ENABLE as i32,
                            VALERIA_INDEX_ENABLE as i32,
                        );
                    }
                }
            }
        }

        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(250));
            if let Some(t) = Self::try_find_valeria(&ctx, id)? {
                info!(
                    "Valeria interface ready (iface {}, bulk IN=0x{:02x}, bulk OUT=0x{:02x})",
                    t.iface_num, t.ep_in, t.ep_out
                );
                return Ok(t);
            }
        }

        Err(UsbError::NoValeriaInterface)
    }

    fn find_first_apple_device(ctx: &Context, id: Option<&crate::device::WiredDeviceId>) -> Result<Device<Context>, UsbError> {
        for dev in ctx.devices()?.iter() {
            if id.is_some_and(|id| *id != crate::device::WiredDeviceId::of(&dev)) {
                continue;
            }
            if let Ok(desc) = dev.device_descriptor() {
                if desc.vendor_id() == APPLE_VID {
                    return Ok(dev);
                }
            }
        }
        Err(UsbError::NoAppleDevice)
    }

    fn try_find_valeria(ctx: &Context, id: Option<&crate::device::WiredDeviceId>) -> Result<Option<Self>, UsbError> {
        for dev in ctx.devices()?.iter() {
            if id.is_some_and(|id| *id != crate::device::WiredDeviceId::of(&dev)) {
                continue;
            }
            let Ok(desc) = dev.device_descriptor() else {
                continue;
            };
            if desc.vendor_id() != APPLE_VID {
                continue;
            }
            for cfg_idx in 0..desc.num_configurations() {
                let Ok(cfg) = dev.config_descriptor(cfg_idx) else {
                    continue;
                };
                for iface in cfg.interfaces() {
                    for idesc in iface.descriptors() {
                        debug!(
                            "  cfg={} iface={} alt={} class=0x{:02x} sub=0x{:02x} proto=0x{:02x} eps={}",
                            cfg.number(),
                            idesc.interface_number(),
                            idesc.setting_number(),
                            idesc.class_code(),
                            idesc.sub_class_code(),
                            idesc.protocol_code(),
                            idesc.num_endpoints()
                        );
                        if idesc.class_code() == VALERIA_CLASS
                            && idesc.sub_class_code() == VALERIA_SUBCLASS
                            && idesc.protocol_code() == VALERIA_PROTOCOL
                        {
                            let mut ep_in = None;
                            let mut ep_out = None;
                            for ep in idesc.endpoint_descriptors() {
                                if ep.transfer_type() == TransferType::Bulk {
                                    match ep.direction() {
                                        Direction::In => ep_in = Some(ep.address()),
                                        Direction::Out => ep_out = Some(ep.address()),
                                    }
                                }
                            }
                            if let (Some(ep_in), Some(ep_out)) = (ep_in, ep_out) {
                                // Also locate the imux interface (FF/FE/02) in the same configuration.
                                let mut mux_iface = None;
                                for m_iface in cfg.interfaces() {
                                    for m_desc in m_iface.descriptors() {
                                        if m_desc.class_code() == 0xFF
                                            && m_desc.sub_class_code() == 0xFE
                                            && m_desc.protocol_code() == 0x02
                                        {
                                            let mut m_in = None;
                                            let mut m_out = None;
                                            for ep in m_desc.endpoint_descriptors() {
                                                if ep.transfer_type() == TransferType::Bulk {
                                                    match ep.direction() {
                                                        Direction::In => m_in = Some(ep.address()),
                                                        Direction::Out => m_out = Some(ep.address()),
                                                    }
                                                }
                                            }
                                            if let (Some(mi), Some(mo)) = (m_in, m_out) {
                                                mux_iface = Some((m_desc.interface_number(), mi, mo));
                                            }
                                        }
                                    }
                                }

                                let handle = match dev.open() {
                                    Ok(h) => h,
                                    Err(rusb::Error::Io | rusb::Error::NotSupported | rusb::Error::Access) => {
                                        return Err(UsbError::WindowsCompositeBlocked {
                                            vid: desc.vendor_id(),
                                            pid: desc.product_id(),
                                        });
                                    }
                                    Err(e) => return Err(UsbError::Rusb(e)),
                                };
                                let _ = handle.write_control(
                                    VALERIA_REQ_TYPE,
                                    VALERIA_REQ_SWITCH,
                                    VALERIA_VALUE_ENABLE,
                                    VALERIA_INDEX_ENABLE,
                                    &[],
                                    Duration::from_millis(1000),
                                );
                                let active_cfg = handle.active_configuration().unwrap_or(0);
                                if active_cfg != cfg.number() {
                                    debug!("Setting USB configuration {} (was {})", cfg.number(), active_cfg);
                                    if let Err(e) = handle.set_active_configuration(cfg.number()) {
                                        warn!("set_active_configuration({}) failed: {e}", cfg.number());
                                    }
                                }
                                handle.claim_interface(idesc.interface_number())?;
                                if let Err(e) = handle.set_alternate_setting(
                                    idesc.interface_number(),
                                    idesc.setting_number(),
                                ) {
                                    warn!(
                                        "set_alternate_setting({}, {}) failed: {e}",
                                        idesc.interface_number(),
                                        idesc.setting_number()
                                    );
                                }
                                let _ = handle.clear_halt(ep_in);
                                let _ = handle.clear_halt(ep_out);

                                // Initialize imux (FF/FE/02) + lockdownd StartSession so iOS sees a paired host.
                                if let Some((m_num, m_in, m_out)) = mux_iface {
                                    if handle.claim_interface(m_num).is_ok() {
                                        let _ = handle.clear_halt(m_in);
                                        let _ = handle.clear_halt(m_out);
                                        let serial = handle
                                            .read_serial_number_string_ascii(&desc)
                                            .unwrap_or_default();
                                        crate::imux::unlock_imux_session(&handle, m_in, m_out, &serial);
                                    }
                                }
                                let _ = handle.set_alternate_setting(
                                    idesc.interface_number(),
                                    idesc.setting_number(),
                                );
                                let _ = handle.clear_halt(ep_in);
                                let _ = handle.clear_halt(ep_out);
                                return Ok(Some(Self {
                                    handle,
                                    iface_num: idesc.interface_number(),
                                    ep_in,
                                    ep_out,
                                    mux_iface,
                                }));
                            }
                        }
                    }
                }
            }
        }
        Ok(None)
    }

}

impl BulkTransport for ValeriaTransport {
    fn read_bulk(&self, buf: &mut [u8], timeout: Duration) -> Result<usize, UsbError> {
        Ok(self.handle.read_bulk(self.ep_in, buf, timeout)?)
    }

    fn write_bulk(&self, data: &[u8], timeout: Duration) -> Result<(), UsbError> {
        let wrote = self.handle.write_bulk(self.ep_out, data, timeout)?;
        if wrote != data.len() {
            return Err(UsbError::ShortWrite {
                wrote,
                expected: data.len(),
            });
        }
        Ok(())
    }
}

impl Drop for ValeriaTransport {
    fn drop(&mut self) {
        if let Some((m_num, _, _)) = self.mux_iface {
            let _ = self.handle.release_interface(m_num);
        }
        let _ = self.handle.release_interface(self.iface_num);
    }
}
