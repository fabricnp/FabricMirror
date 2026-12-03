//! User-initiated staging and binding of a Windows-trusted package.
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};

use windows_sys::Win32::Devices::DeviceAndDriverInstallation as di;
use windows_sys::Win32::Devices::Properties::DEVPKEY_Device_DriverInfPath;
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_AUTHENTICODE_TRUSTED_PUBLISHER, ERROR_CANCELLED, ERROR_DRIVER_BLOCKED,
    ERROR_INVALID_IMAGE_HASH, HANDLE, WAIT_OBJECT_0,
};
use windows_sys::Win32::System::SystemInformation::GetSystemWindowsDirectoryW;
use windows_sys::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject, INFINITE};
use windows_sys::Win32::UI::Shell::{
    IsUserAnAdmin, SHGetFolderPathW, ShellExecuteExW, CSIDL_COMMON_APPDATA, SEE_MASK_FLAG_NO_UI,
    SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    IDOK, MB_DEFBUTTON2, MB_OK, MB_OKCANCEL, SW_HIDE,
};

use super::{
    branded_notice, class_property_for, is_serial, match_parent, parse_parent, show_restart_notice, usb_parents,
    wide, DeviceInfoList, DriverBinding,
};
use crate::device::WiredDevice;
use crate::device::{list_wired_devices, select_wired_device, WiredStatus};
use crate::imux::{probe_pairing_record, PairingRecordStatus};
use crate::usb::UsbError;

const EXIT_RESTART: u32 = 3010;
const CERT_E_UNTRUSTED_ROOT: u32 = 0x800B0109;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const LOCAL_DOCK: &str = "local-dock";
const GENERATE_LOCAL_DOCK: &str = "generate-local-dock";
const BUNDLED_DOCK: &str = "bundled-dock";
const DOCK_CLASS: windows_sys::core::GUID =
    windows_sys::core::GUID::from_u128(0xeb781aaf_9c70_4523_a5df_642a87eca567);

#[derive(Clone, Copy)]
pub enum TargetDriver {
    Dock,
    Apple,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum DriverProgress {
    #[default]
    Idle,
    InstallingAppleDevices,
    AwaitingApproval,
    Installing,
    Checking,
}

impl TargetDriver {
    fn argument(self) -> &'static str {
        match self {
            Self::Dock => "dock",
            Self::Apple => "apple",
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Dock => "standalone Dock USB driver",
            Self::Apple => "Apple USB driver",
        }
    }
}

struct PresentDevice {
    list: DeviceInfoList,
    data: di::SP_DEVINFO_DATA,
}

impl PresentDevice {
    fn open(instance: &str) -> Result<Self, String> {
        let id = wide(instance);
        let mut devinst = 0;
        if unsafe { di::CM_Locate_DevNodeW(&mut devinst, id.as_ptr(), di::CM_LOCATE_DEVNODE_NORMAL) }
            != di::CR_SUCCESS
        {
            return Err("The selected Apple device is no longer present.".into());
        }
        let usb = wide("USB");
        let raw = unsafe {
            di::SetupDiGetClassDevsW(null(), usb.as_ptr(), null_mut(), di::DIGCF_PRESENT | di::DIGCF_ALLCLASSES)
        };
        if raw == -1 {
            return Err(system_error("Windows could not open the USB device list"));
        }
        let list = DeviceInfoList(raw);
        let mut data = di::SP_DEVINFO_DATA {
            cbSize: size_of::<di::SP_DEVINFO_DATA>() as u32, ..Default::default()
        };
        if unsafe { di::SetupDiOpenDeviceInfoW(list.0, id.as_ptr(), null_mut(), 0, &mut data) } == 0 {
            return Err(system_error("Windows could not open the selected USB device"));
        }
        if data.DevInst != devinst {
            return Err("The selected USB device changed during setup. Select it again.".into());
        }
        Ok(Self { list, data })
    }

    fn active_package(&self) -> Result<String, String> {
        let mut value = [0u16; 260];
        let mut kind = 0;
        let ok = unsafe {
            di::SetupDiGetDevicePropertyW(self.list.0, &self.data, &DEVPKEY_Device_DriverInfPath,
                &mut kind, value.as_mut_ptr().cast(), size_of_val(&value) as u32, null_mut(), 0)
        };
        let inf = wide_text(&value).to_ascii_lowercase();
        if ok == 0 || !valid_inf(&inf) {
            return Err("Windows did not identify the selected device’s current driver package.".into());
        }
        Ok(inf)
    }
}

struct Candidate {
    data: di::SP_DRVINFO_DATA_V2_W,
    inf: String,
    signer: String,
}

#[repr(C)]
struct DriverDetail {
    base: di::SP_DRVINFO_DETAIL_DATA_W,
    extra: [u16; 1024],
}

fn candidate_info(device: &PresentDevice, data: &di::SP_DRVINFO_DATA_V2_W) -> Option<(String, String, String)> {
    let mut detail: DriverDetail = unsafe { std::mem::zeroed() };
    detail.base.cbSize = size_of::<di::SP_DRVINFO_DETAIL_DATA_W>() as u32;
    let ok = unsafe {
        di::SetupDiGetDriverInfoDetailW(device.list.0, &device.data, data,
            &mut detail.base, size_of::<DriverDetail>() as u32, null_mut())
    };
    if ok == 0 {
        return None;
    }
    let base = &detail.base;
    let start = std::mem::offset_of!(di::SP_DRVINFO_DETAIL_DATA_W, HardwareID);
    let hardware = unsafe {
        std::slice::from_raw_parts((&detail as *const DriverDetail).cast::<u8>().add(start).cast::<u16>(),
            (size_of::<DriverDetail>() - start) / size_of::<u16>())
    };
    let path = PathBuf::from(wide_text(&base.InfFileName));
    let inf = path.file_name()?.to_str()?.to_ascii_lowercase();
    Some((inf, wide_text(&base.SectionName), wide_text(hardware)))
}

fn compatible_candidate(device: &mut PresentDevice, pid: u16, target: TargetDriver, chosen: Option<&str>, source: Option<&std::path::Path>) -> Result<Candidate, String> {
    let source_name = if let Some(path) = source {
        let mut params = di::SP_DEVINSTALL_PARAMS_W { cbSize: size_of::<di::SP_DEVINSTALL_PARAMS_W>() as u32, ..Default::default() };
        let path_units: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
        if path_units.len() > params.DriverPath.len() {
            return Err("The local driver package path is too long.".into());
        }
        if unsafe { di::SetupDiGetDeviceInstallParamsW(device.list.0, &device.data, &mut params) } == 0 {
            return Err(system_error("Windows could not read the device installation parameters"));
        }
        params.Flags |= di::DI_ENUMSINGLEINF;
        params.DriverPath.fill(0);
        params.DriverPath[..path_units.len()].copy_from_slice(&path_units);
        if unsafe { di::SetupDiSetDeviceInstallParamsW(device.list.0, &device.data, &params) } == 0 {
            return Err(system_error("Windows could not open the local driver package for review"));
        }
        path.file_name().and_then(|name| name.to_str())
    } else { None };
    if unsafe { di::SetupDiBuildDriverInfoList(device.list.0, &mut device.data, di::SPDIT_COMPATDRIVER) } == 0 {
        return Err(system_error("Windows could not list compatible staged drivers"));
    }
    let hardware_id = format!("USB\\VID_05AC&PID_{pid:04X}");
    let mut signature_error = None;
    let mut inbox_composite = None;
    for index in 0.. {
        let mut data = di::SP_DRVINFO_DATA_V2_W {
            cbSize: size_of::<di::SP_DRVINFO_DATA_V2_W>() as u32, ..Default::default()
        };
        if unsafe { di::SetupDiEnumDriverInfoW(device.list.0, &device.data, di::SPDIT_COMPATDRIVER, index, &mut data) } == 0 {
            break;
        }
        let Some((inf, section, hardware)) = candidate_info(device, &data) else { continue };
        let expected_source = source_name.map_or_else(|| valid_inf(&inf), |name| inf.eq_ignore_ascii_case(name));
        if !expected_source || chosen.is_some_and(|name| !inf.eq_ignore_ascii_case(name)) {
            continue;
        }
        let provider = wide_text(&data.ProviderName);
        if matches!(target, TargetDriver::Apple)
            && is_inbox_composite(&inf, &provider, &section, &hardware)
        {
            // SetupAPI listed this inbox driver for the selected composite device.
            // Prefer a verified hardware-specific Apple package when one is present.
            match verify_package(&inf) {
                Ok(signer) if signer.eq_ignore_ascii_case("Microsoft Windows") => {
                    inbox_composite = Some(Candidate { data, inf, signer });
                }
                Ok(_) => signature_error = Some("Windows reported an unexpected signer for its USB composite driver.".into()),
                Err(error) => signature_error = Some(error),
            }
            continue;
        }
        if !is_exact_parent_hardware(&hardware, &hardware_id)
            || !allowed_package(target, &provider, &section)
        {
            continue;
        }
        let verification = source.map_or_else(|| verify_package(&inf), verify_inf_path);
        match verification {
            Ok(signer) => return Ok(Candidate { data, inf, signer }),
            Err(error) => signature_error = Some(error),
        }
    }
    inbox_composite.ok_or_else(|| signature_error.unwrap_or_else(|| {
        format!("No compatible {} package was found for USB device 05AC:{pid:04X}.", target.name())
    }))
}

fn is_exact_parent_hardware(hardware: &str, parent: &str) -> bool {
    let hardware = hardware.to_ascii_uppercase();
    hardware == parent || hardware.strip_prefix(parent)
        .and_then(|suffix| suffix.strip_prefix("&REV_"))
        .is_some_and(|revision| revision.len() == 4 && revision.bytes().all(|byte| byte.is_ascii_hexdigit()))
}

fn is_inbox_composite(inf: &str, provider: &str, section: &str, hardware: &str) -> bool {
    inf.eq_ignore_ascii_case("usb.inf")
        && provider.eq_ignore_ascii_case("Microsoft")
        && matches!(section.to_ascii_uppercase().as_str(), "COMPOSITE.DEV" | "COMPOSITE.DEV.NT" | "COMPOSITE.DEV.NTAMD64")
        && hardware.eq_ignore_ascii_case(r"USB\COMPOSITE")
}

fn allowed_package(target: TargetDriver, provider: &str, section: &str) -> bool {
    match target {
        TargetDriver::Dock => provider.eq_ignore_ascii_case("libusb-win32")
            && matches!(section.to_ascii_uppercase().as_str(), "LIBUSB_WIN32_DEV" | "LIBUSB_WIN32_DEV.NT" | "LIBUSB_WIN32_DEV.NTAMD64"),
        TargetDriver::Apple => provider.eq_ignore_ascii_case("Apple, Inc.")
            || provider.eq_ignore_ascii_case("Apple Inc."),
    }
}

fn valid_inf(inf: &str) -> bool {
    (5..80).contains(&inf.len()) && inf.ends_with(".inf")
        && inf[..inf.len() - 4].bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

fn verify_package(inf: &str) -> Result<String, String> {
    let mut windows_dir = [0u16; 260];
    let len = unsafe { GetSystemWindowsDirectoryW(windows_dir.as_mut_ptr(), windows_dir.len() as u32) };
    if len == 0 || len as usize >= windows_dir.len() {
        return Err(system_error("Windows did not provide its system directory"));
    }
    let path = PathBuf::from(wide_text(&windows_dir)).join("INF").join(inf);
    let path: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut store = [0u16; 1024];
    if unsafe { di::SetupGetInfDriverStoreLocationW(path.as_ptr(), null(), null(), store.as_mut_ptr(), store.len() as u32, null_mut()) } == 0 {
        return Err(system_error("Windows could not find the candidate in its Driver Store"));
    }
    verify_inf_path(&PathBuf::from(wide_text(&store)))
}

fn verify_inf_path(path: &std::path::Path) -> Result<String, String> {
    let path: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut signature = di::SP_INF_SIGNER_INFO_V2_W {
        cbSize: size_of::<di::SP_INF_SIGNER_INFO_V2_W>() as u32, ..Default::default()
    };
    let valid = unsafe { di::SetupVerifyInfFileW(path.as_ptr(), null(), &mut signature) } != 0;
    let code = last_error();
    let signer = wide_text(&signature.DigitalSigner);
    if trusted_catalog(valid, code, &signer) {
        return Ok(signer);
    }
    if code == CERT_E_UNTRUSTED_ROOT {
        return Err("Windows rejects the driver catalog because its signing root is untrusted (0x800B0109). A Windows-trusted package for this device is required.".into());
    }
    Err(format!("Windows could not verify the driver catalog (0x{code:08X}). A Windows-trusted package for this device is required."))
}

fn program_data_driver_root() -> Option<PathBuf> {
    let mut common = [0u16; 260];
    if unsafe { SHGetFolderPathW(null_mut(), CSIDL_COMMON_APPDATA as i32, null_mut(), 0, common.as_mut_ptr()) } < 0 {
        return None;
    }
    Some(PathBuf::from(wide_text(&common)).join("FabricMirrorDriverPackages"))
}

fn current_exe_dir() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|error| error.to_string())?;
    let parent = exe.parent().ok_or("Windows did not identify the FabricMirror installation directory.")?;
    Ok(parent.to_path_buf())
}

fn local_dock_package(pid: u16) -> Result<Option<PathBuf>, String> {
    let Some(root) = program_data_driver_root() else {
        return Ok(None);
    };
    dock_package_for_product(&root, pid)
}

fn bundled_dock_package(pid: u16) -> Result<Option<PathBuf>, String> {
    dock_package_for_product(&current_exe_dir()?.join("Drivers"), pid)
}

fn local_wdi_tool() -> Result<Option<PathBuf>, String> {
    let path = current_exe_dir()?.join("wdi-simple.exe");
    Ok(path.is_file().then_some(path))
}

fn ensure_protected_package_root(root: &Path) -> Result<(), String> {
    std::fs::create_dir_all(root).map_err(|error| {
        format!("Could not create '{}': {error}", root.display())
    })?;
    let output = Command::new("icacls.exe")
        .arg(root)
        .args(["/inheritance:r", "/grant:r", "*S-1-5-18:(OI)(CI)F", "*S-1-5-32-544:(OI)(CI)F", "*S-1-5-32-545:(OI)(CI)RX"])
        .creation_flags(CREATE_NO_WINDOW)
        .output();
    if let Ok(result) = output {
        if !result.status.success() {
            let detail = String::from_utf8_lossy(&result.stderr);
            return Err(format!("Could not configure permissions on '{}'. {}", root.display(), detail.trim()));
        }
    }
    Ok(())
}

fn generate_local_dock_package(pid: u16) -> Result<PathBuf, String> {
    let wdi = local_wdi_tool()?
        .ok_or("The local driver catalog generator (wdi-simple.exe) was not found beside FabricMirror.exe.")?;
    let root = program_data_driver_root()
        .ok_or("Windows did not provide its ProgramData directory for local driver packages.")?;
    ensure_protected_package_root(&root)?;

    let pid_hex = format!("{pid:04X}");
    let target_dir = root.join(&pid_hex);
    let stage_dir = root.join(format!("_staging_{pid_hex}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&stage_dir);
    std::fs::create_dir_all(&stage_dir).map_err(|error| {
        format!("Could not create local driver staging directory: {error}")
    })?;

    let result = (|| -> Result<PathBuf, String> {
        let inf_name = format!("FabricMirrorDock_{pid_hex}.inf");
        let cat_name = format!("FabricMirrorDock_{pid_hex}.cat");
        let device_name = format!("FabricMirror Apple Mobile USB Dock ({pid_hex})");
        let pid_arg = format!("0x{pid_hex}");

        let output = Command::new(&wdi)
            .args(["-x", "-l", "0", "-v", "0x05AC", "-p", &pid_arg, "-m", "Apple Inc."])
            .args(["-n", &device_name, "-f", &inf_name, "-d"])
            .arg(&stage_dir)
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|error| format!("Could not start wdi-simple.exe: {error}"))?;

        if !output.status.success() {
            let detail = format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
            return Err(format!(
                "wdi-simple.exe could not generate a local Dock package for 05AC:{pid_hex} (exit {}). {}",
                output.status.code().unwrap_or(-1),
                detail.trim()
            ));
        }

        for required in [&inf_name, &cat_name, "amd64\\libusb0.sys", "amd64\\libusb0.dll"] {
            if !stage_dir.join(required).is_file() {
                return Err(format!("wdi-simple.exe completed without creating '{required}' for 05AC:{pid_hex}."));
            }
        }

        if target_dir.exists() {
            std::fs::remove_dir_all(&target_dir).map_err(|error| {
                format!("Could not replace existing local package folder for 05AC:{pid_hex}: {error}")
            })?;
        }
        std::fs::rename(&stage_dir, &target_dir).map_err(|error| {
            format!("Could not move generated local Dock package for 05AC:{pid_hex}: {error}")
        })?;
        let _ = Command::new("icacls.exe")
            .arg(&target_dir)
            .args(["/reset", "/T", "/C", "/Q"])
            .creation_flags(CREATE_NO_WINDOW)
            .output();

        // Ensure user-mode runtime DLL sits beside FabricMirror.exe if missing.
        if let Ok(exe_dir) = current_exe_dir() {
            let exe_dll = exe_dir.join("libusb0.dll");
            if !exe_dll.exists() {
                let _ = std::fs::copy(target_dir.join("amd64\\libusb0.dll"), exe_dll);
            }
        }

        Ok(target_dir.join(inf_name))
    })();

    if result.is_err() {
        let _ = std::fs::remove_dir_all(&stage_dir);
    }
    result
}

fn dock_package_for_product(root: &Path, pid: u16) -> Result<Option<PathBuf>, String> {
    let directory = root.join(format!("{pid:04X}"));
    let files = match std::fs::read_dir(directory) {
        Ok(files) => files,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("Could not read the Dock package folder for USB product {pid:04X}. {error}")),
    };
    let mut package = None;
    for file in files {
        let file = file.map_err(|error| error.to_string())?;
        let path = file.path();
        if !path.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("inf"))
            || !file.file_type().map_err(|error| error.to_string())?.is_file() {
            continue;
        }
        if package.replace(path).is_some() {
            return Err(format!("Multiple Dock driver INFs were found for USB product {pid:04X}."));
        }
    }
    Ok(package)
}

fn is_microsoft_driver_publisher(signer: &str) -> bool {
    signer.eq_ignore_ascii_case("Microsoft Windows Hardware Compatibility Publisher")
        || signer.eq_ignore_ascii_case("Microsoft Windows Hardware Compatibility")
}

fn dock_source_candidate(instance: &str, pid: u16, source: &std::path::Path, selection: &str) -> Result<Candidate, String> {
    let mut present = PresentDevice::open(instance)?;
    let candidate = compatible_candidate(&mut present, pid, TargetDriver::Dock, None, Some(source))?;
    if selection == BUNDLED_DOCK && !is_microsoft_driver_publisher(&candidate.signer) {
        return Err("The bundled Dock package does not have a Microsoft driver catalog signature.".into());
    }
    Ok(candidate)
}

fn stage_dock_package(path: &std::path::Path) -> Result<String, String> {
    let units: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut published = [0u16; 260];
    if unsafe { di::SetupCopyOEMInfW(units.as_ptr(), null(), di::SPOST_PATH, 0, published.as_mut_ptr(), published.len() as u32, null_mut(), null_mut()) } == 0 {
        return Err(system_error("Windows could not stage the trusted Dock driver"));
    }
    let path = PathBuf::from(wide_text(&published));
    let name = path.file_name().and_then(|name| name.to_str()).unwrap_or_default().to_ascii_lowercase();
    if !valid_inf(&name) { return Err("Windows did not identify the staged driver package.".into()); }
    Ok(name)
}

fn trusted_catalog(verified: bool, code: u32, signer: &str) -> bool {
    !signer.is_empty() && (verified || code == ERROR_AUTHENTICODE_TRUSTED_PUBLISHER)
}

fn validate_transition(instance: &str, target: TargetDriver) -> Result<u16, String> {
    let (pid, Some(serial)) = parse_parent(instance).ok_or("The selection is not an Apple USB parent.")? else {
        return Err("Windows did not provide a stable identity for the selected USB device.".into());
    };
    if !is_serial(&serial) || instance.contains('"') {
        return Err("The USB device identity is invalid.".into());
    }
    let parents = usb_parents(pid, false);
    let parent = parents.iter().find(|parent| parent.instance_id == instance)
        .ok_or("The selected Apple USB device was unplugged or changed.")?;
    match (target, parent.driver) {
        (TargetDriver::Dock, DriverBinding::AppleComposite) => {
            let conflict = [di::SPCRP_UPPERFILTERS, di::SPCRP_LOWERFILTERS].into_iter()
                .any(|key| class_property_for(&DOCK_CLASS, key).iter().any(|filter| filter.eq_ignore_ascii_case("libusb0")));
            if conflict {
                return Err("The destination USB driver class has a conflicting libusb-win32 filter.".into());
            }
        }
        (TargetDriver::Apple, DriverBinding::Dock | DriverBinding::DockBlocked(_)) => {}
        (_, DriverBinding::RestartRequired) => return Err("Windows requires a restart before another driver change.".into()),
        _ => return Err(format!("Current device state: {}. This driver change is unavailable.", parent.driver)),
    }
    Ok(pid)
}

/// Inspects and reviews the exact device and package, then requests UAC only if the user continues.
pub fn request(device: &WiredDevice, target: TargetDriver, check_only: bool) -> Result<(), String> {
    request_with_progress(device, target, check_only, &|_| {})
}

pub(crate) fn request_with_progress(device: &WiredDevice, target: TargetDriver, check_only: bool, on_progress: &impl Fn(DriverProgress)) -> Result<(), String> {
    let candidates = usb_parents(device.product_id, false);
    let parent = match_parent(&candidates, device.product_id, device.serial.as_deref(), device.needs_serial_match)
        .ok_or("Windows could not identify the selected Apple USB parent uniquely.")?;
    if matches!(target, TargetDriver::Dock)
        && parent.serial.as_deref().map(probe_pairing_record) != Some(PairingRecordStatus::Available)
    {
        return Err("Pair the selected device in Apple Devices and approve Trust before setting up Dock.".into());
    }
    if matches!((target, parent.driver),
        (TargetDriver::Dock, DriverBinding::Dock)
        | (TargetDriver::Apple, DriverBinding::AppleComposite)
    ) {
        println!("The {} is already active. Windows administrator approval is unnecessary.", target.name());
        return Ok(());
    }
    let instance = &parent.instance_id;
    let pid = validate_transition(instance, target)?;
    let mut present = PresentDevice::open(instance)?;
    let previous = present.active_package()?;
    let bundled = match target {
        TargetDriver::Dock => bundled_dock_package(pid)?,
        TargetDriver::Apple => None,
    };
    let (new_inf, new_signer, source_selection) = if let Some(source) = bundled {
        let candidate = dock_source_candidate(instance, pid, &source, BUNDLED_DOCK)?;
        (candidate.inf, candidate.signer, Some(BUNDLED_DOCK))
    } else {
        match compatible_candidate(&mut present, pid, target, None, None) {
            Ok(driver) => (driver.inf, driver.signer, None),
            Err(error) if matches!(target, TargetDriver::Dock) => {
                if let Some(source) = local_dock_package(pid)? {
                    let candidate = dock_source_candidate(instance, pid, &source, LOCAL_DOCK)?;
                    (candidate.inf, candidate.signer, Some(LOCAL_DOCK))
                } else if local_wdi_tool()?.is_some() {
                    (
                        format!("FabricMirrorDock_{pid:04X}.inf"),
                        format!("USB\\VID_05AC&PID_{pid:04X} (libwdi autogenerated)"),
                        Some(GENERATE_LOCAL_DOCK),
                    )
                } else {
                    return Err(error);
                }
            }
            Err(error) => return Err(error),
        }
    };
    if check_only {
        let suffix = if source_selection == Some(GENERATE_LOCAL_DOCK) {
            " (generated locally with libwdi on setup)"
        } else {
            ""
        };
        println!("USB port {} (05AC:{pid:04X}) can change from {previous} to {new_inf}{suffix}. Publisher: {new_signer}.",
            device.id);
        return Ok(());
    }
    let message = if matches!(target, TargetDriver::Dock) {
        format!(
            "Enable USB mirroring for {}?\n\nDevice: 05AC:{pid:04X} (USB port {})\nPackage: {new_inf}\nPublisher: {new_signer}\n\nWindows will ask for administrator permission next. If Apple Devices is open, FabricMirror will close it cleanly so the driver switch finishes smoothly.",
            device.product_name.as_deref().unwrap_or("your Apple device"),
            device.id
        )
    } else {
        format!(
            "Restore the standard Apple USB driver for {} on port {} (05AC:{pid:04X})?\n\nWindows will ask for administrator approval. The device will reconnect.",
            device.product_name.as_deref().unwrap_or("your Apple device"),
            device.id
        )
    };
    let title = match target {
        TargetDriver::Dock => "FabricMirror — Enable USB Mirroring Driver",
        TargetDriver::Apple => "FabricMirror — Restore Apple USB Driver",
    };
    if branded_notice(title, &message, MB_OKCANCEL | MB_DEFBUTTON2) != IDOK {
        println!("USB driver setup canceled. The selected device keeps its current driver.");
        return Ok(());
    }
    on_progress(DriverProgress::AwaitingApproval);
    let _clear_progress = ClearProgress(on_progress);
    let selection = source_selection.unwrap_or(&new_inf);
    match elevate(target, instance, &previous, selection, on_progress)? {
        Some(0) => {
            on_progress(DriverProgress::Checking);
            let expected = match target { TargetDriver::Dock => DriverBinding::Dock, TargetDriver::Apple => DriverBinding::AppleComposite };
            let deadline = Instant::now() + Duration::from_secs(8);
            loop {
                let observed = usb_parents(pid, false);
                let binding = observed.iter().find(|p| p.instance_id == *instance).map(|parent| parent.driver);
                if binding == Some(expected) {
                    println!("Windows confirmed the selected device’s {}.", target.name());
                    break;
                }
                if binding == Some(DriverBinding::RestartRequired) {
                    on_progress(DriverProgress::Idle);
                    show_restart_notice();
                    break;
                }
                if let Some(DriverBinding::DockBlocked(code)) = binding {
                    return Err(UsbError::DockDriverBlocked(code).to_string());
                }
                if Instant::now() >= deadline {
                    return Err("Windows completed setup, but the selected device has not returned with the expected driver. Reconnect it and run diagnostics.".into());
                }
                std::thread::sleep(Duration::from_millis(250));
            }
        }
        Some(EXIT_RESTART) => {
            println!("Windows requires a restart to finish setting up the selected device.");
            on_progress(DriverProgress::Idle);
            show_restart_notice();
        }
        Some(_) => return Err("The Windows setup helper could not complete the driver change. Inspect the device before retrying.".into()),
        None => println!("Administrator approval was canceled. You can retry USB setup when ready."),
    }
    Ok(())
}

struct ClearProgress<'a, F: Fn(DriverProgress)>(&'a F);

impl<F: Fn(DriverProgress)> Drop for ClearProgress<'_, F> {
    fn drop(&mut self) { (self.0)(DriverProgress::Idle); }
}

/// Opens the appropriate setup action only in response to the viewer's setup shortcut.
pub fn show_setup(status: &WiredStatus, port: Option<&str>) {
    show_setup_with_progress(status, port, |_| {});
}

pub fn show_setup_with_progress(status: &WiredStatus, port: Option<&str>, on_progress: impl Fn(DriverProgress)) {
    let action = match status {
        WiredStatus::NeedsTrust => {
            if let Err(error) = super::apple_devices::prepare(&on_progress) {
                branded_notice("FabricMirror First Time Trust", &error, MB_OK);
            }
            return;
        }
        WiredStatus::NeedsDriver => TargetDriver::Dock,
        WiredStatus::TrustBeforeDriver | WiredStatus::TrustRejected | WiredStatus::DockDriverBlocked(_) => TargetDriver::Apple,
        _ => return,
    };
    let result = (|| {
        let devices = list_wired_devices().map_err(|error| error.to_string())?;
        let device = select_wired_device(&devices, port).map_err(|error| error.to_string())?
            .ok_or("Connect the selected Apple USB device.")?;
        request_with_progress(device, action, false, &on_progress)
    })();
    if let Err(error) = result {
        let title = if status == &WiredStatus::NeedsDriver { "FabricMirror USB Driver Not Installed" } else { "FabricMirror USB Setup" };
        branded_notice(title, &error, MB_OK);
    }
}

fn elevate(target: TargetDriver, instance: &str, previous: &str, chosen: &str, on_progress: &impl Fn(DriverProgress)) -> Result<Option<u32>, String> {
    let exe: Vec<_> = std::env::current_exe().map_err(|error| error.to_string())?
        .as_os_str().encode_wide().chain([0]).collect();
    let verb = wide("runas");
    // These arguments are validated identifiers without whitespace or quotation marks.
    let args = wide(&format!("--driver-helper {} {instance} {previous} {chosen}", target.argument()));
    let mut execute = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
        lpVerb: verb.as_ptr(), lpFile: exe.as_ptr(), lpParameters: args.as_ptr(), nShow: SW_HIDE,
        ..Default::default()
    };
    if unsafe { ShellExecuteExW(&mut execute) } == 0 {
        let code = last_error();
        return if code == ERROR_CANCELLED { Ok(None) } else {
            Err(format!("Windows could not start administrator setup (error {code}). Contact your administrator if policy blocks it."))
        };
    }
    if execute.hProcess.is_null() {
        return Err("Windows did not return a setup process handle.".into());
    }
    let process = ProcessHandle(execute.hProcess);
    on_progress(DriverProgress::Installing);
    if unsafe { WaitForSingleObject(process.0, INFINITE) } != WAIT_OBJECT_0 {
        return Err(system_error("Windows could not wait for driver setup"));
    }
    let mut code = 0;
    if unsafe { GetExitCodeProcess(process.0, &mut code) } == 0 {
        return Err(system_error("Windows could not read the setup result"));
    }
    Ok(Some(code))
}

struct ProcessHandle(HANDLE);

impl Drop for ProcessHandle {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0); }
    }
}

/// Elevated entry point. Resolves the exact instance and package again under the elevated token.
pub fn run_helper(args: &[String]) -> u32 {
    match bind(args) {
        Ok(code) => code,
        Err(error) => {
            branded_notice("FabricMirror USB Setup Failed", &error, MB_OK);
            1
        }
    }
}

fn is_dock_stage_source(mode: &str, chosen: &str) -> bool {
    mode == "dock" && matches!(chosen, LOCAL_DOCK | GENERATE_LOCAL_DOCK | BUNDLED_DOCK)
}

fn bind(args: &[String]) -> Result<u32, String> {
    if unsafe { IsUserAnAdmin() } == 0 {
        return Err("Windows administrator approval is required for a driver change.".into());
    }
    let [mode, instance, previous, chosen] = args else { return Err("Invalid driver setup request.".into()) };
    let stage_source = is_dock_stage_source(mode, chosen);
    if !valid_inf(previous) || (!stage_source && !valid_inf(chosen)) {
        return Err("Invalid Windows driver package name.".into());
    }
    let target = match mode.as_str() {
        "dock" => TargetDriver::Dock,
        "apple" => TargetDriver::Apple,
        _ => return Err("Invalid driver setup mode.".into()),
    };
    let pid = validate_transition(instance, target)?;
    let mut present = PresentDevice::open(instance)?;
    if !present.active_package()?.eq_ignore_ascii_case(previous) {
        return Err("The device’s driver changed after review. Start setup again.".into());
    }
    let published = if stage_source {
        let (_, Some(serial)) = parse_parent(instance).ok_or("The selected device identity changed.")? else {
            return Err("The selected device identity changed.".into());
        };
        if probe_pairing_record(&serial) != PairingRecordStatus::Available {
            return Err("Pair the selected device and approve Trust before installing the Dock driver.".into());
        }
        let (source, verification_mode) = if chosen == BUNDLED_DOCK {
            (
                bundled_dock_package(pid)?.ok_or("The reviewed Dock driver package is missing.")?,
                BUNDLED_DOCK,
            )
        } else if chosen == GENERATE_LOCAL_DOCK {
            let path = match local_dock_package(pid)? {
                Some(existing) => existing,
                None => generate_local_dock_package(pid)?,
            };
            (path, LOCAL_DOCK)
        } else {
            (
                local_dock_package(pid)?.ok_or("The reviewed Dock driver package is missing.")?,
                LOCAL_DOCK,
            )
        };
        dock_source_candidate(instance, pid, &source, verification_mode)?;
        let published = stage_dock_package(&source)?;
        validate_transition(instance, target)?;
        present = PresentDevice::open(instance)?;
        if !present.active_package()?.eq_ignore_ascii_case(previous) {
            return Err("The device’s driver changed during staging. Start setup again.".into());
        }
        published
    } else { chosen.clone() };
    let driver = compatible_candidate(&mut present, pid, target, Some(&published), None)?;
    if chosen == BUNDLED_DOCK && !is_microsoft_driver_publisher(&driver.signer) {
        return Err("The staged Dock package does not have a Microsoft driver catalog signature.".into());
    }
    if matches!(target, TargetDriver::Dock) {
        // Release Apple Devices UI handles after Trust exists so Windows rarely asks for a restart.
        super::apple_devices::close_apple_devices_if_running();
    }
    let mut reboot = 0;
    if unsafe {
        di::DiInstallDevice(null_mut(), present.list.0, &present.data, &driver.data,
            di::DIIDFLAG_NOFINISHINSTALLUI, &mut reboot)
    } == 0 {
        let code = last_error();
        if matches!(code, ERROR_DRIVER_BLOCKED | ERROR_INVALID_IMAGE_HASH) {
            return Err(format!("Windows blocked the selected driver (0x{code:08X}). Choose a driver package Windows accepts."));
        }
        if matches!(code, 32 | 33 | 170) {
            return Err("Windows reports that the selected device is busy. Close other apps using it and check the current binding before retrying.".into());
        }
        return Err(format!("Windows could not bind the selected driver (0x{code:08X}). Check the current binding before retrying."));
    }
    let mut params = di::SP_DEVINSTALL_PARAMS_W {
        cbSize: size_of::<di::SP_DEVINSTALL_PARAMS_W>() as u32, ..Default::default()
    };
    if unsafe { di::SetupDiGetDeviceInstallParamsW(present.list.0, &present.data, &mut params) } != 0
        && params.Flags & (di::DI_NEEDRESTART | di::DI_NEEDREBOOT) != 0
    {
        reboot = 1;
    }
    Ok(if reboot != 0 { EXIT_RESTART } else { 0 })
}

fn wide_text(text: &[u16]) -> String {
    String::from_utf16_lossy(&text[..text.iter().position(|unit| *unit == 0).unwrap_or(text.len())])
}

fn last_error() -> u32 {
    io::Error::last_os_error().raw_os_error().unwrap_or_default() as u32
}

fn system_error(action: &str) -> String {
    format!("{action} (Windows error 0x{:08X}).", last_error())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn looks_up_bundled_packages_by_the_discovered_product_id() -> io::Result<()> {
        let run = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("fabricmirror-package-test-{}-{run}", std::process::id()));
        let directory = root.join("129F");
        std::fs::create_dir_all(&directory)?;
        let inf = directory.join("AnotherModel.INF");
        let extra = directory.join("Extra.inf");
        let result = (|| {
            std::fs::write(&inf, [])?;
            assert_eq!(dock_package_for_product(&root, 0x129F).unwrap(), Some(inf));
            assert_eq!(dock_package_for_product(&root, 0x12A8).unwrap(), None);
            std::fs::write(&extra, [])?;
            assert!(dock_package_for_product(&root, 0x129F).is_err());
            Ok(())
        })();
        std::fs::remove_dir_all(root)?;
        result
    }

    #[test]
    fn helper_arguments_and_standalone_driver_sections_are_narrowly_scoped() {
        assert!(valid_inf("oem129.inf"));
        assert!(!valid_inf("..\\oem129.inf"));
        assert!(!valid_inf("oem129.inf --device web"));
        assert!(allowed_package(TargetDriver::Dock, "libusb-win32", "LIBUSB_WIN32_DEV.NTAMD64"));
        assert!(!allowed_package(TargetDriver::Dock, "libusb-win32", "InstallFilter"));
        assert!(!allowed_package(TargetDriver::Dock, "Apple, Inc.", "LIBUSB_WIN32_DEV"));
    }

    #[test]
    fn restore_accepts_the_inbox_composite_driver_and_keeps_child_interfaces_out() {
        let parent = r"USB\VID_05AC&PID_129F";
        assert!(is_exact_parent_hardware(r"usb\vid_05ac&pid_129f&rev_0101", parent));
        assert!(!is_exact_parent_hardware(r"USB\VID_05AC&PID_129F&REV_0101&MI_00", parent));
        assert!(!is_exact_parent_hardware(r"USB\VID_05AC&PID_129F&MI_00", parent));
        assert!(is_inbox_composite("usb.inf", "Microsoft", "Composite.Dev.NT", r"USB\COMPOSITE"));
        assert!(!is_inbox_composite("oem20.inf", "Microsoft", "Composite.Dev.NT", r"USB\COMPOSITE"));
    }

    #[test]
    fn untrusted_catalogs_stay_blocked_even_when_the_store_lists_the_package() {
        assert!(trusted_catalog(true, 0, "Windows Hardware Compatibility Publisher"));
        assert!(trusted_catalog(false, ERROR_AUTHENTICODE_TRUSTED_PUBLISHER, "Windows-trusted publisher"));
        assert!(!trusted_catalog(false, CERT_E_UNTRUSTED_ROOT, "Untrusted root"));
        assert!(!trusted_catalog(false, 0xE0000242, "Unknown publisher"));
        assert!(!trusted_catalog(true, 0, ""));
        assert!(is_microsoft_driver_publisher("Microsoft Windows Hardware Compatibility Publisher"));
        assert!(!is_microsoft_driver_publisher("USB\\VID_05AC&PID_12AB (libwdi autogenerated)"));
        assert!(is_dock_stage_source("dock", GENERATE_LOCAL_DOCK));
        assert!(is_dock_stage_source("dock", LOCAL_DOCK));
        assert!(!is_dock_stage_source("apple", GENERATE_LOCAL_DOCK));
        assert!(valid_inf("FabricMirrorDock_12AB.inf"));
    }
}
