use std::fmt;

use rusb::{Context, Device, UsbContext};

use crate::usb::{UsbError, APPLE_VID, VALERIA_CLASS, VALERIA_PROTOCOL, VALERIA_SUBCLASS};

const DOCK_INTERFACE: (u8, u8, u8) = (VALERIA_CLASS, VALERIA_SUBCLASS, VALERIA_PROTOCOL);
const MUX_INTERFACE: (u8, u8, u8) = (0xff, 0xfe, 0x02);

/// A USB device location. A port path, when available, stays stable across re-enumeration.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct WiredDeviceId {
    bus: u8,
    ports: Vec<u8>,
    address: u8,
}

impl WiredDeviceId {
    pub(crate) fn of(device: &Device<Context>) -> Self {
        let ports = device.port_numbers().unwrap_or_default();
        Self {
            bus: device.bus_number(),
            address: if ports.is_empty() { device.address() } else { 0 },
            ports,
        }
    }
}

impl fmt::Display for WiredDeviceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.ports.is_empty() {
            return write!(f, "{}:{}", self.bus, self.address);
        }
        write!(f, "{}-{}", self.bus, self.ports[0])?;
        for port in &self.ports[1..] {
            write!(f, ".{port}")?;
        }
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub struct WiredDevice {
    pub id: WiredDeviceId,
    pub product_id: u16,
    pub product_name: Option<String>,
    /// True when a Dock interface already appears in the device's descriptors.
    pub dock_advertised: bool,
    #[cfg(windows)]
    pub(crate) serial: Option<String>,
    #[cfg(windows)]
    pub(crate) needs_serial_match: bool,
}

/// Connection states emitted by the wired session controller.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WiredStatus {
    Standby,
    WaitingForDevice,
    WaitingForPort(String),
    PortDeviceChanged(String),
    ChooseDevice,
    Connecting(WiredDeviceId),
    Streaming(WiredDeviceId),
    NeedsTrust,
    TrustBeforeDriver,
    TrustRejected,
    NeedsUnlock,
    NeedsDriver,
    DockDriverBlocked(u32),
    NeedsRestart,
    DeviceBusy,
    DockUnavailable,
    VideoUnavailable,
    ConnectionError(String),
}

impl fmt::Display for WiredStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Standby => f.write_str("Choose iOS Wired to start"),
            Self::WaitingForDevice => f.write_str("Connect an iPhone or iPad by USB"),
            Self::WaitingForPort(port) => write!(f, "Waiting for USB port {port}"),
            Self::PortDeviceChanged(port) => write!(f, "A different device is on USB port {port}. Reopen the viewer to select it."),
            Self::ChooseDevice => write!(f, "{}", UsbError::MultipleDevices),
            Self::Connecting(port) => write!(f, "Connecting to USB port {port}"),
            Self::Streaming(port) => write!(f, "Mirroring USB port {port}"),
            Self::NeedsTrust => write!(f, "{}", UsbError::PairingRequired),
            Self::TrustBeforeDriver => write!(f, "{}", UsbError::PairBeforeDriver),
            Self::TrustRejected => write!(f, "{}", UsbError::PairingRejected),
            Self::NeedsUnlock => write!(f, "{}", UsbError::DeviceLocked),
            Self::NeedsDriver => write!(f, "{}", UsbError::DriverRequired),
            Self::DockDriverBlocked(code) => write!(f, "{}", UsbError::DockDriverBlocked(*code)),
            Self::NeedsRestart => write!(f, "{}", UsbError::RestartRequired),
            Self::DeviceBusy => write!(f, "{}", UsbError::DeviceBusy),
            Self::DockUnavailable => f.write_str("Dock video interface unavailable"),
            Self::VideoUnavailable => write!(f, "{}", UsbError::NoDecodedVideo),
            Self::ConnectionError(message) => f.write_str(message),
        }
    }
}

impl From<UsbError> for WiredStatus {
    fn from(error: UsbError) -> Self {
        match error {
            UsbError::NoAppleDevice => Self::WaitingForDevice,
            UsbError::MultipleDevices => Self::ChooseDevice,
            UsbError::PairingRequired => Self::NeedsTrust,
            UsbError::PairBeforeDriver => Self::TrustBeforeDriver,
            UsbError::PairingRejected => Self::TrustRejected,
            UsbError::DeviceLocked => Self::NeedsUnlock,
            UsbError::RestartRequired => Self::NeedsRestart,
            UsbError::DeviceBusy => Self::DeviceBusy,
            UsbError::DriverRequired | UsbError::WindowsCompositeBlocked { .. } => Self::NeedsDriver,
            UsbError::DockDriverBlocked(code) => Self::DockDriverBlocked(code),
            UsbError::NoValeriaInterface => Self::DockUnavailable,
            UsbError::NoDecodedVideo => Self::VideoUnavailable,
            error => Self::ConnectionError(error.to_string()),
        }
    }
}

/// Lists Apple mobile USB devices with a Lockdown mux or Dock interface.
pub fn list_wired_devices() -> Result<Vec<WiredDevice>, UsbError> {
    let context = Context::new()?;
    let mut result = Vec::new();
    for device in context.devices()?.iter() {
        let Ok(desc) = device.device_descriptor() else {
            continue;
        };
        if desc.vendor_id() != APPLE_VID {
            continue;
        }
        let mut mux = false;
        let mut dock = false;
        for index in 0..desc.num_configurations() {
            if let Ok(config) = device.config_descriptor(index) {
                for interface in config.interfaces() {
                    for desc in interface.descriptors() {
                        let class = (desc.class_code(), desc.sub_class_code(), desc.protocol_code());
                        mux |= class == MUX_INTERFACE;
                        dock |= class == DOCK_INTERFACE;
                    }
                }
            }
        }
        if mux || dock {
            let handle = device.open().ok();
            let product_name = handle.as_ref()
                .and_then(|handle| handle.read_product_string_ascii(&desc).ok())
                .filter(|name| !name.is_empty());
            #[cfg(windows)]
            let serial = handle.as_ref()
                .and_then(|handle| handle.read_serial_number_string_ascii(&desc).ok())
                .filter(|serial| !serial.is_empty());
            result.push(WiredDevice {
                id: WiredDeviceId::of(&device),
                product_id: desc.product_id(),
                dock_advertised: dock,
                product_name,
                #[cfg(windows)]
                serial,
                #[cfg(windows)]
                needs_serial_match: false,
            });
        }
    }
    #[cfg(windows)]
    {
        let mut counts = std::collections::HashMap::new();
        for device in &result {
            *counts.entry(device.product_id).or_insert(0) += 1;
        }
        for device in &mut result {
            device.needs_serial_match = counts[&device.product_id] > 1;
        }
    }
    result.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(result)
}

/// Selects an explicit USB port or automatically selects the only attached device.
pub fn select_wired_device<'a>(
    devices: &'a [WiredDevice],
    requested: Option<&str>,
) -> Result<Option<&'a WiredDevice>, UsbError> {
    if let Some(id) = requested {
        return Ok(devices.iter().find(|device| device.id.to_string() == id));
    }
    match devices {
        [] => Ok(None),
        [device] => Ok(Some(device)),
        _ => Err(UsbError::MultipleDevices),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(ports: &[u8]) -> WiredDevice {
        WiredDevice {
            id: WiredDeviceId { bus: 3, ports: ports.to_vec(), address: 0 },
            product_id: 0x12a8,
            product_name: Some("iPhone".to_owned()),
            dock_advertised: false,
            #[cfg(windows)]
            serial: None,
            #[cfg(windows)]
            needs_serial_match: true,
        }
    }

    #[test]
    fn a_second_device_requires_an_explicit_selection_even_with_the_same_product_id() {
        let devices = [device(&[2, 1]), device(&[2, 2])];
        assert!(matches!(select_wired_device(&devices, None), Err(UsbError::MultipleDevices)));
        assert_eq!(select_wired_device(&devices, Some("3-2.2")).unwrap().unwrap().id, devices[1].id);
        assert!(select_wired_device(&devices, Some("3-2.3")).unwrap().is_none());
        assert!(select_wired_device(&devices[..1], None).unwrap().is_some());
    }
}
