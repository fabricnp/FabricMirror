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

const PACKAGE_FAMILY: &str = "AppleInc.AppleDevices_nzyj5cx40ttqa";
const PRODUCT_ID: &str = "9NP83LWLPZ9K";
const TITLE: &str = "FabricMirror First Time Trust";

/// Install and open Apple's pairing app under the same Windows account as the viewer.
pub(super) fn prepare(on_progress: &impl Fn(DriverProgress)) -> Result<(), String> {
    unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.map_err(|error| error.to_string())?;
    let _runtime = Runtime;
    if let Some(app) = registered_app().map_err(|error| error.to_string())? {
        return launch(&app);
    }
    if branded_notice(
        TITLE,
        "FabricMirror can install Apple Devices from Microsoft Store to set up USB Trust. Select OK to download and install it under the Microsoft Store terms. When Apple Devices opens, unlock the iPhone or iPad and follow the Trust prompts.",
        MB_OKCANCEL | MB_DEFBUTTON2,
    ) != IDOK {
        return Ok(());
    }

    on_progress(DriverProgress::InstallingAppleDevices);
    let result = install();
    on_progress(DriverProgress::Idle);
    if let Some(app) = registered_app().map_err(|error| error.to_string())? {
        return launch(&app);
    }
    let message = result.err().unwrap_or_else(|| {
        "Windows finished the installation, but Apple Devices has not appeared for this Windows account.".into()
    });
    offer_store(&message)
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
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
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
        .map_err(|error| format!("Windows could not start App Installer. {error}"))?;
    if status.success() {
        return Ok(());
    }
    let code = status.code().unwrap_or_default() as u32;
    Err(format!("Microsoft Store could not install Apple Devices (0x{code:08X})."))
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
