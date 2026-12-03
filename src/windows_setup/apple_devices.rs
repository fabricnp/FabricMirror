use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::ptr::null_mut;
use std::process::Command;

use windows::core::HSTRING;
use windows::ApplicationModel::Core::AppListEntry;
use windows::Management::Deployment::PackageManager;
use windows::Win32::System::WinRT::{RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED};
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::{IDOK, MB_DEFBUTTON2, MB_OKCANCEL, SW_SHOWNORMAL};

use super::{branded_notice, wide};
use super::driver::DriverProgress;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const PACKAGE_FAMILY: &str = "AppleInc.AppleDevices_nzyj5cx40ttqa";
const PRODUCT_ID: &str = "9NP83LWLPZ9K";
const TITLE: &str = "FabricMirror — Apple Devices Setup";

/// Install and open Apple's pairing app under the same Windows account as the viewer.
pub(super) fn prepare(on_progress: &impl Fn(DriverProgress)) -> Result<(), String> {
    unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.map_err(|error| error.to_string())?;
    let _runtime = Runtime;
    if let Some(app) = registered_app().map_err(|error| error.to_string())? {
        return launch(&app);
    }
    if is_apple_devices_running() {
        branded_notice(
            TITLE,
            "Apple Devices is already open.\n\nUnlock your iPhone or iPad, tap Trust This Computer on your phone/iPad if asked, then return to FabricMirror.",
            MB_OKCANCEL | MB_DEFBUTTON2,
        );
        return Ok(());
    }
    if branded_notice(
        TITLE,
        "Your PC needs Apple's free Apple Devices app once so your iPhone or iPad can Trust this computer.\n\nClick OK to install it cleanly from Microsoft Store in the background.",
        MB_OKCANCEL | MB_DEFBUTTON2,
    ) != IDOK {
        return Ok(());
    }

    on_progress(DriverProgress::InstallingAppleDevices);
    let result = install();
    for _ in 0..5 {
        if let Some(app) = registered_app().map_err(|error| error.to_string())? {
            on_progress(DriverProgress::Idle);
            return launch(&app);
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
    on_progress(DriverProgress::Idle);
    if is_apple_devices_running() {
        return Ok(());
    }
    let message = result.err().unwrap_or_else(|| {
        "Apple Devices may still be finishing in Microsoft Store, or did not appear for this Windows account yet.".into()
    });
    offer_store(&message)
}

pub(super) fn is_apple_devices_running() -> bool {
    let Ok(out) = Command::new("tasklist.exe")
        .args(["/FI", "IMAGENAME eq AppleDevices.exe", "/NH"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
    else {
        return false;
    };
    String::from_utf8_lossy(&out.stdout)
        .to_ascii_lowercase()
        .contains("appledevices.exe")
}

/// Closes the Apple Devices UI once Trust pairing has completed so USB handles release cleanly before switching drivers.
pub(super) fn close_apple_devices_if_running() {
    if !is_apple_devices_running() {
        return;
    }
    let _ = Command::new("taskkill.exe")
        .args(["/IM", "AppleDevices.exe"])
        .creation_flags(CREATE_NO_WINDOW)
        .status();
    for _ in 0..8 {
        if !is_apple_devices_running() {
            std::thread::sleep(std::time::Duration::from_millis(200));
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(150));
    }
    let _ = Command::new("taskkill.exe")
        .args(["/F", "/IM", "AppleDevices.exe"])
        .creation_flags(CREATE_NO_WINDOW)
        .status();
    std::thread::sleep(std::time::Duration::from_millis(250));
}

fn registered_app() -> windows::core::Result<Option<AppListEntry>> {
    let manager = PackageManager::new()?;
    let packages = manager.FindPackagesByUserSecurityIdPackageFamilyName(
        &HSTRING::new(),
        &HSTRING::from(PACKAGE_FAMILY),
    )?;
    for package in packages {
        let apps = package.GetAppListEntriesAsync()?.get()?;
        if apps.Size()? > 0 {
            return apps.GetAt(0).map(Some);
        }
    }
    Ok(None)
}

fn launch(app: &AppListEntry) -> Result<(), String> {
    match app.LaunchAsync().and_then(|operation| operation.get()) {
        Ok(true) => Ok(()),
        Ok(false) => Err("Windows could not open Apple Devices. Try opening it from the Start menu.".into()),
        Err(error) => Err(format!("Windows could not open Apple Devices. {error}")),
    }
}

fn install() -> Result<(), String> {
    // Use the Windows App Installer alias for this user, independent of PATH.
    let app_installer = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .ok_or("Windows did not provide a local app data directory.")?
        .join(r"Microsoft\WindowsApps\winget.exe");
    let status = Command::new(app_installer)
        .args([
            "install",
            "--id",
            PRODUCT_ID,
            "--exact",
            "--source",
            "msstore",
            "--silent",
            "--disable-interactivity",
            "--accept-source-agreements",
            "--accept-package-agreements",
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .map_err(|error| format!("Windows could not start Microsoft App Installer: {error}"))?;
    if status.success() {
        return Ok(());
    }
    let code = status.code().unwrap_or_default() as u32;
    Err(format!("Microsoft Store automatic install could not complete automatically (code 0x{code:08X})."))
}

fn offer_store(error: &str) -> Result<(), String> {
    let message = format!("{error}\n\nSelect OK to open the official Apple Devices listing.");
    if branded_notice(TITLE, &message, MB_OKCANCEL | MB_DEFBUTTON2) != IDOK {
        return Ok(());
    }
    for uri in [
        format!("ms-windows-store://pdp/?ProductId={PRODUCT_ID}"),
        format!("https://apps.microsoft.com/detail/{PRODUCT_ID}"),
    ] {
        let uri = wide(&uri);
        let result = unsafe {
            ShellExecuteW(null_mut(), std::ptr::null(), uri.as_ptr(), std::ptr::null(), std::ptr::null(), SW_SHOWNORMAL)
        };
        if result as isize > 32 {
            return Ok(());
        }
    }
    Err("Windows could not open Microsoft Store or its web listing.".into())
}

struct Runtime;

impl Drop for Runtime {
    fn drop(&mut self) {
        unsafe { RoUninitialize(); }
    }
}
