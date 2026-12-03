//! Onboarding checks for the selected Apple USB composite parent.
mod apple_devices;
pub mod driver;

use std::ffi::OsStr;
use std::fmt;
use std::os::windows::ffi::OsStrExt;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};

use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
    CM_Get_DevNode_Status, SetupDiBuildDriverInfoList, SetupDiDestroyDeviceInfoList,
    SetupDiDestroyDriverInfoList, SetupDiEnumDeviceInfo, SetupDiEnumDriverInfoW,
    SetupDiGetClassDevsW, SetupDiGetClassRegistryPropertyW, SetupDiGetDeviceInstanceIdW,
    SetupDiGetDeviceRegistryPropertyW, CM_PROB_DRIVER_BLOCKED, CM_PROB_NEED_RESTART,
    CM_PROB_UNSIGNED_DRIVER, CR_SUCCESS, DIGCF_ALLCLASSES,
    DIGCF_PRESENT, DN_HAS_PROBLEM, DN_NEED_RESTART, HDEVINFO, SPCRP_LOWERFILTERS,
    SPCRP_UPPERFILTERS, SPDIT_COMPATDRIVER, SPDRP_LOWERFILTERS, SPDRP_SERVICE,
    SPDRP_UPPERFILTERS, SP_DEVINFO_DATA, SP_DRVINFO_DATA_V2_W,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    LoadImageW, MessageBoxIndirectW, IMAGE_ICON, LR_DEFAULTCOLOR, MB_ICONINFORMATION, MB_OK,
    MB_USERICON, MSGBOXPARAMSW,
};

use crate::device::WiredDevice;
use crate::imux::{probe_pairing_record, PairingRecordStatus};
use crate::usb::UsbError;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DriverBinding {
    Dock,
    DockBlocked(u32),
    AppleComposite,
    Other,
    Missing,
    Unidentified,
    RestartRequired,
    Conflict,
    Problem(u32),
}

impl fmt::Display for DriverBinding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Dock => f.write_str("standalone Dock driver bound"),
            Self::DockBlocked(code) => write!(f, "Windows blocked the Dock driver (code {code})"),
            Self::AppleComposite => f.write_str("Windows USB composite driver bound"),
            Self::Other => f.write_str("another USB driver is bound"),
            Self::Missing => f.write_str("no USB driver bound"),
            Self::Unidentified => f.write_str("USB driver identity unavailable"),
            Self::RestartRequired => f.write_str("Windows restart required for this device"),
            Self::Conflict => f.write_str("conflicting libusb-win32 device filter"),
            Self::Problem(code) => write!(f, "Windows USB device problem {code}"),
        }
    }
}

#[derive(Debug, Eq, PartialEq)]
pub struct SetupReport {
    pub driver: DriverBinding,
    pub pairing: PairingRecordStatus,
    /// Matching libusb-win32 packages from SetupAPI. Availability does not establish release approval.
    pub matching_driver_packages: Option<usize>,
}

impl SetupReport {
    /// Returns a specific setup blocker before any Dock transfer or driver action.
    pub fn check(&self) -> Result<(), UsbError> {
        match self.driver {
            DriverBinding::RestartRequired => return Err(UsbError::RestartRequired),
            DriverBinding::Conflict => return Err(UsbError::DriverConflict),
            DriverBinding::DockBlocked(code) => return Err(UsbError::DockDriverBlocked(code)),
            DriverBinding::Problem(code) => return Err(UsbError::DriverProblem(code)),
            _ => {}
        }
        if self.pairing == PairingRecordStatus::Inaccessible {
            return Err(UsbError::SetupAccessDenied);
        }
        if matches!(self.pairing, PairingRecordStatus::Missing | PairingRecordStatus::Invalid) {
            match self.driver {
                DriverBinding::AppleComposite => return Err(UsbError::PairingRequired),
                DriverBinding::Dock => return Err(UsbError::PairBeforeDriver),
                _ => {}
            }
        }
        match self.driver {
            DriverBinding::AppleComposite | DriverBinding::Other | DriverBinding::Missing => {
                Err(UsbError::DriverRequired)
            }
            _ => Ok(()),
        }
    }
}

struct UsbParent {
    product_id: u16,
    serial: Option<String>,
    instance_id: String,
    driver: DriverBinding,
    matching_driver_packages: Option<usize>,
}

/// Reads the present Windows parent devnode and checks for local Apple pairing material.
pub fn inspect(device: &WiredDevice) -> SetupReport {
    inspect_inner(device, false)
}

/// Includes a read-only Windows Driver Store inventory for diagnostics.
pub fn diagnose(device: &WiredDevice) -> SetupReport {
    inspect_inner(device, true)
}

#[derive(Clone, PartialEq, Eq)]
pub struct DeviceIdentity(String);

/// Pins a deliberate port selection to the USB parent serial when Windows can identify it.
pub fn device_identity(device: &WiredDevice) -> Option<DeviceIdentity> {
    let parents = usb_parents(device.product_id, false);
    let parent = match_parent(&parents, device.product_id, device.serial.as_deref(), device.needs_serial_match)?;
    Some(DeviceIdentity(normalized_serial(parent.serial.as_deref()?)))
}

fn inspect_inner(device: &WiredDevice, check_packages: bool) -> SetupReport {
    let parents = usb_parents(device.product_id, check_packages);
    let parent = match_parent(&parents, device.product_id, device.serial.as_deref(), device.needs_serial_match);
    let serial = device.serial.as_deref().filter(|serial| is_serial(serial))
        .or_else(|| parent.and_then(|parent| parent.serial.as_deref()));
    SetupReport {
        driver: parent.map_or(DriverBinding::Unidentified, |parent| parent.driver),
        pairing: serial.map_or(PairingRecordStatus::Unknown, probe_pairing_record),
        matching_driver_packages: parent.and_then(|parent| parent.matching_driver_packages),
    }
}

fn match_parent<'a>(parents: &'a [UsbParent], pid: u16, serial: Option<&str>, needs_serial: bool) -> Option<&'a UsbParent> {
    let serial = serial.filter(|serial| is_serial(serial));
    let mut candidates = parents.iter().filter(|parent| parent.product_id == pid);
    if let Some(serial) = serial {
        let wanted = normalized_serial(serial);
        let mut matches = candidates.clone().filter(|parent| {
            parent.serial.as_deref().is_some_and(|value| normalized_serial(value) == wanted)
        });
        if let Some(first) = matches.next() {
            return matches.next().is_none().then_some(first);
        }
    }
    let first = candidates.next()?;
    if needs_serial || candidates.next().is_some() || (serial.is_some() && first.serial.is_some()) {
        return None;
    }
    Some(first)
}

fn normalized_serial(serial: &str) -> String {
    serial.chars().filter(|ch| *ch != '-').map(|ch| ch.to_ascii_uppercase()).collect()
}

fn is_serial(serial: &str) -> bool {
    matches!(serial.len(), 24 | 25 | 40)
        && serial.bytes().all(|byte| byte.is_ascii_hexdigit() || byte == b'-')
}

fn parse_parent(instance_id: &str) -> Option<(u16, Option<String>)> {
    let (hardware, suffix) = instance_id.strip_prefix("USB\\VID_05AC&PID_")?.split_once('\\')?;
    if hardware.len() != 4 {
        return None; // MI_xx children can have a different driver than the composite parent.
    }
    let pid = u16::from_str_radix(hardware, 16).ok()?;
    Some((pid, is_serial(suffix).then(|| suffix.to_owned())))
}

fn classify_driver(service: Option<&str>, has_libusb_filter: bool, status: u32, problem: u32) -> DriverBinding {
    if problem == CM_PROB_NEED_RESTART || status & DN_NEED_RESTART != 0 {
        return DriverBinding::RestartRequired;
    }
    if has_libusb_filter {
        return DriverBinding::Conflict;
    }
    match (service, status & DN_HAS_PROBLEM != 0) {
        (None, _) => DriverBinding::Missing,
        (Some(service), true) if service.eq_ignore_ascii_case("libusb0")
            && matches!(problem, CM_PROB_DRIVER_BLOCKED | CM_PROB_UNSIGNED_DRIVER) => DriverBinding::DockBlocked(problem),
        (_, true) => DriverBinding::Problem(problem),
        (Some(service), _) if service.eq_ignore_ascii_case("libusb0") => DriverBinding::Dock,
        (Some(service), _) if service.eq_ignore_ascii_case("usbccgp") => DriverBinding::AppleComposite,
        _ => DriverBinding::Other,
    }
}

struct DeviceInfoList(HDEVINFO);

impl Drop for DeviceInfoList {
    fn drop(&mut self) {
        unsafe { SetupDiDestroyDeviceInfoList(self.0); }
    }
}

fn usb_parents(wanted_pid: u16, check_packages: bool) -> Vec<UsbParent> {
    let usb = wide("USB");
    let list = unsafe { SetupDiGetClassDevsW(null(), usb.as_ptr(), null_mut(), DIGCF_PRESENT | DIGCF_ALLCLASSES) };
    if list == -1 {
        return Vec::new();
    }
    let list = DeviceInfoList(list);
    let mut result = Vec::new();
    for index in 0.. {
        let mut info = SP_DEVINFO_DATA { cbSize: size_of::<SP_DEVINFO_DATA>() as u32, ..Default::default() };
        if unsafe { SetupDiEnumDeviceInfo(list.0, index, &mut info) } == 0 {
            break;
        }
        let mut id = [0u16; 256];
        if unsafe { SetupDiGetDeviceInstanceIdW(list.0, &info, id.as_mut_ptr(), id.len() as u32, null_mut()) } == 0 {
            continue;
        }
        let id = String::from_utf16_lossy(&id[..id.iter().position(|value| *value == 0).unwrap_or(id.len())])
            .to_ascii_uppercase();
        let Some((product_id, serial)) = parse_parent(&id) else { continue };
        if product_id != wanted_pid {
            continue;
        }
        let service = property(list.0, &info, SPDRP_SERVICE).into_iter().next();
        let device_filter = [SPDRP_UPPERFILTERS, SPDRP_LOWERFILTERS].into_iter().any(|key| {
            property(list.0, &info, key).iter().any(|filter| filter.eq_ignore_ascii_case("libusb0"))
        });
        let class_filter = [SPCRP_UPPERFILTERS, SPCRP_LOWERFILTERS].into_iter().any(|key| {
            class_property(&info, key).iter().any(|filter| filter.eq_ignore_ascii_case("libusb0"))
        });
        let (mut status, mut problem) = (0, 0);
        let matching_driver_packages = if check_packages { count_matching_packages(list.0, &mut info) } else { None };
        if unsafe { CM_Get_DevNode_Status(&mut status, &mut problem, info.DevInst, 0) } != CR_SUCCESS {
            result.push(UsbParent { product_id, serial, instance_id: id, driver: DriverBinding::Unidentified, matching_driver_packages });
            continue;
        }
        result.push(UsbParent { product_id, serial, instance_id: id, driver: classify_driver(service.as_deref(), device_filter || class_filter, status, problem), matching_driver_packages });
    }
    result
}

fn count_matching_packages(list: HDEVINFO, info: &mut SP_DEVINFO_DATA) -> Option<usize> {
    if unsafe { SetupDiBuildDriverInfoList(list, info, SPDIT_COMPATDRIVER) } == 0 {
        return None;
    }
    let mut count = 0;
    for index in 0.. {
        let mut driver = SP_DRVINFO_DATA_V2_W {
            cbSize: size_of::<SP_DRVINFO_DATA_V2_W>() as u32, ..Default::default()
        };
        if unsafe { SetupDiEnumDriverInfoW(list, info, SPDIT_COMPATDRIVER, index, &mut driver) } == 0 {
            break;
        }
        let provider = parse_property(&driver.ProviderName, size_of_val(&driver.ProviderName) as u32);
        if provider.first().is_some_and(|name| name.eq_ignore_ascii_case("libusb-win32")) {
            count += 1;
        }
    }
    unsafe { SetupDiDestroyDriverInfoList(list, info, SPDIT_COMPATDRIVER); }
    Some(count)
}

fn property(list: HDEVINFO, info: &SP_DEVINFO_DATA, key: u32) -> Vec<String> {
    let mut values = [0u16; 1024];
    let mut used = 0;
    if unsafe {
        SetupDiGetDeviceRegistryPropertyW(
            list, info, key, null_mut(), values.as_mut_ptr().cast(),
            size_of_val(&values) as u32, &mut used,
        )
    } == 0 {
        return Vec::new();
    }
    parse_property(&values, used)
}

fn class_property(info: &SP_DEVINFO_DATA, key: u32) -> Vec<String> {
    class_property_for(&info.ClassGuid, key)
}

fn class_property_for(guid: &windows_sys::core::GUID, key: u32) -> Vec<String> {
    let mut values = [0u16; 1024];
    let mut used = 0;
    if unsafe {
        SetupDiGetClassRegistryPropertyW(
            guid, key, null_mut(), values.as_mut_ptr().cast(),
            size_of_val(&values) as u32, &mut used, null(), null(),
        )
    } == 0 {
        return Vec::new();
    }
    parse_property(&values, used)
}

fn parse_property(values: &[u16], used: u32) -> Vec<String> {
    values[..(used as usize / 2).min(values.len())].split(|value| *value == 0)
        .filter(|value| !value.is_empty()).map(String::from_utf16_lossy).collect()
}

fn wide(value: &str) -> Vec<u16> {
    OsStr::new(value).encode_wide().chain([0]).collect()
}

pub(crate) const APP_ICON_RESOURCE: usize = 101;

pub(crate) fn branded_notice(title: &str, message: &str, buttons: u32) -> i32 {
    let title = wide(title);
    let message = wide(message);
    unsafe {
        let module = GetModuleHandleW(null());
        let has_icon = !LoadImageW(
            module,
            APP_ICON_RESOURCE as *const u16,
            IMAGE_ICON,
            32,
            32,
            LR_DEFAULTCOLOR,
        )
        .is_null();
        let params = MSGBOXPARAMSW {
            cbSize: size_of::<MSGBOXPARAMSW>() as u32,
            hwndOwner: null_mut(),
            hInstance: if has_icon { module } else { null_mut() },
            lpszText: message.as_ptr(),
            lpszCaption: title.as_ptr(),
            dwStyle: buttons | if has_icon { MB_USERICON } else { MB_ICONINFORMATION },
            lpszIcon: if has_icon {
                APP_ICON_RESOURCE as *const u16
            } else {
                null()
            },
            dwContextHelpId: 0,
            lpfnMsgBoxCallback: None,
            dwLanguageId: 0,
        };
        MessageBoxIndirectW(&params)
    }
}

/// Explains the restart reported by the selected device's devnode.
pub fn show_restart_notice() {
    static SHOWN: AtomicBool = AtomicBool::new(false);
    if SHOWN.swap(true, Ordering::AcqRel) {
        return;
    }
    branded_notice(
        "FabricMirror — Restart Windows Once",
        "Almost ready! Windows finished updating your iPhone/iPad USB driver and needs one PC restart to complete the switch.\n\nSave your work and restart Windows, then open FabricMirror and plug your device back in.",
        MB_OK,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trust_precedes_driver_setup_and_existing_dock_binding_is_reused() {
        let check = |driver, pairing| SetupReport { driver, pairing, matching_driver_packages: None }.check();
        assert!(check(DriverBinding::Dock, PairingRecordStatus::Available).is_ok());
        assert!(matches!(check(DriverBinding::AppleComposite, PairingRecordStatus::Missing), Err(UsbError::PairingRequired)));
        assert!(matches!(check(DriverBinding::AppleComposite, PairingRecordStatus::Available), Err(UsbError::DriverRequired)));
        assert!(matches!(check(DriverBinding::Dock, PairingRecordStatus::Missing), Err(UsbError::PairBeforeDriver)));
        assert!(matches!(check(DriverBinding::Dock, PairingRecordStatus::Inaccessible), Err(UsbError::SetupAccessDenied)));
    }

    #[test]
    fn restart_and_filter_conflicts_block_even_when_trust_exists() {
        assert_eq!(classify_driver(Some("usbccgp"), false, DN_NEED_RESTART, 0), DriverBinding::RestartRequired);
        assert_eq!(classify_driver(Some("libusb0"), true, 0, 0), DriverBinding::Conflict);
        assert_eq!(classify_driver(Some("usbccgp"), false, DN_HAS_PROBLEM, 52), DriverBinding::Problem(52));
        assert!(matches!(SetupReport { driver: DriverBinding::RestartRequired, pairing: PairingRecordStatus::Available, matching_driver_packages: None }.check(), Err(UsbError::RestartRequired)));
    }

    #[test]
    fn only_a_blocked_standalone_dock_driver_offers_apple_recovery() {
        for code in [CM_PROB_DRIVER_BLOCKED, CM_PROB_UNSIGNED_DRIVER] {
            let driver = classify_driver(Some("libusb0"), false, DN_HAS_PROBLEM, code);
            let report = SetupReport { driver, pairing: PairingRecordStatus::Missing, matching_driver_packages: None };
            assert_eq!(driver, DriverBinding::DockBlocked(code));
            assert!(matches!(report.check(), Err(UsbError::DockDriverBlocked(observed)) if observed == code));
            assert_eq!(classify_driver(Some("usbccgp"), false, DN_HAS_PROBLEM, code), DriverBinding::Problem(code));
            assert_eq!(classify_driver(Some("libusb0"), true, DN_HAS_PROBLEM, code), DriverBinding::Conflict);
        }
    }

    #[test]
    fn a_parent_with_the_same_product_id_cannot_stand_in_for_another_serial() {
        let (product_id, serial) = parse_parent("USB\\VID_05AC&PID_12AB\\000080300000000000000000").unwrap();
        let parents = [UsbParent { product_id, serial, instance_id: String::new(), driver: DriverBinding::Dock, matching_driver_packages: None }];
        assert!(parse_parent("USB\\VID_05AC&PID_12AB&MI_00\\5&ABCDE&0&0000").is_none());
        assert!(match_parent(&parents, product_id, Some("00008030-0000000000000000"), true).is_some());
        assert!(match_parent(&parents, product_id, Some("00008030-0000000000000001"), false).is_none());
        assert!(match_parent(&parents, product_id, None, true).is_none());
    }
}
