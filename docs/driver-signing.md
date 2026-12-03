# Windows driver signing

## Current state

FabricMirror’s USB video path uses standalone `libusb-win32` (`libusb0.sys` 1.4.0.2) on the Apple USB composite parent so USB Configuration 5 (Valeria video + Lockdown mux) can be selected without kernel filter stacking. This repository contains no kernel driver binaries, signing certificates, or Microsoft-signed Dock packages.

Windows checks app signatures and kernel driver catalogs separately. During testing, a machine-local catalog generated with `libwdi v1.5.1` (`wdi-simple.exe`) allows `SetupVerifyInfFileW` and PnP binding on standard Windows 10/11 x64 PCs. For unrestricted clean-PC deployment under strict Windows 11 Secure Boot / Memory Integrity (HVCI) / WDAC policies without local certificate trust, a Microsoft Partner Center-signed package is required. [Windows driver signing requirements](https://learn.microsoft.com/en-us/windows-hardware/drivers/dashboard/code-signing-reqs) · [Driver catalog rules](https://learn.microsoft.com/en-us/windows-hardware/drivers/install/catalog-files)

## Testing builds (local `libwdi` catalog workflow)

During the testing phase before Microsoft Partner Center signing, the owner builds a self-contained installer ZIP containing `FabricMirror-Setup-x64.exe`, `START-HERE.txt`, and `LICENSE`:

1. Build `wdi-simple.exe` (x64 static `/MT`, compiled from pinned `pbatard/libwdi v1.5.1` + `mcuee/libusb-win32 1.4.0.2`), compile `FabricMirror.exe`, and package the testing archives:

   ```powershell
   .\packaging\New-FabricMirrorTestingBundle.ps1 -BuildApp
   ```

   This generates under `dist\testing-windows-x64\`:
   - `FabricMirror-v0.1.0-windows-x64-testing-installer.zip` (installer EXE + `START-HERE.txt` + `LICENSE`)
   - `FabricMirror-testing-windows-x64.zip` (portable ZIP + `Setup-Local-Test-Driver.cmd` + `Install-FabricMirrorLocalDriver.ps1`)
   - `SHA256SUMS.txt`

   Every distributable package embeds `FabricMirror.exe`, EV-signed `libusb0.dll` (`1.4.0.2`), `wdi-simple.exe`, all third-party licenses/notices (`Licenses/`, `ThirdPartyNotices/`, `Source/libusb1-sys-0.7.0.crate`), and upstream `libusb-win32 1.4.0.2` + `libwdi v1.5.1` source archives.

2. On an authorized tester PC, extracting the ZIP and running **`FabricMirror-Setup-x64.exe`**:
   - Shows a branded GUI installer (zero visible PowerShell or console windows) and elevates itself silently (`--stage-drivers`) using `wdi-simple.exe -x` to stage `C:\ProgramData\FabricMirrorDriverPackages\<PID>\FabricMirrorDock_<PID>.inf`, its `.cat`, and the locally trusted certificate (`LocalMachine\Root` and `TrustedPublisher`) for `12A8` (iPhone), `12AB` (iPad), and any connected Apple composite parent (`05AC:xxxx`).
   - Checks and silently installs **Apple Devices** (`9NP83LWLPZ9K`) if missing, and writes `libusb0.dll` + `wdi-simple.exe` beside `FabricMirror.exe`.
   - Leaves first-time Apple Trust intact on `usbccgp`; once Trust succeeds, `FabricMirror.exe` closes Apple Devices cleanly before `DiInstallDevice`, and if any new Apple USB Product ID is connected later, **F2** (`--setup-driver`) invokes `wdi-simple.exe` on demand during UAC elevation to generate and trust its local catalog automatically.

### Strict HVCI / Driver Blocked notes

- The bundled `1.4.0.2` `libusb0.sys` binary has 4 KB section alignment (`0x1000`), `GUARD_CF`, `NX_COMPAT`, `DYNAMIC_BASE`, and an EV signature (`DonTech ApS`). If an older `1.2.6.0` `libusb0.sys` on a PC causes Windows 11 Memory Integrity (HVCI) to block the driver, remove the old package and re-run `Setup-Local-Test-Driver.cmd -Force` (or reinstall).
- If a strict Secure Boot / WDAC / HVCI policy still blocks the driver (`DockDriverBlocked`), press **F2** (or `--restore-apple-driver`) to restore Windows' inbox Apple USB driver immediately. Full clean-PC support under strict CI requires submitting the exact driver package through Microsoft Partner Center once testing is complete.

## Production Partner Center signing (maintainer guide)

Microsoft's Hardware dashboard requires separate Partner Center Hardware Program enrollment and a registered EV code-signing certificate. [Hardware program registration](https://learn.microsoft.com/en-us/windows-hardware/drivers/dashboard/hardware-program-register) · [Microsoft signing options](https://learn.microsoft.com/en-us/windows-hardware/drivers/dashboard/driver-signing-offerings) · [Windows HLK](https://learn.microsoft.com/en-us/windows-hardware/test/hlk/)

1. Obtain the x64 binaries from the [libusb-win32 1.4.0.2 release](https://github.com/mcuee/libusb-win32/releases/tag/release_1.4.0.2) and the [matching source ZIP](https://github.com/mcuee/libusb-win32/archive/refs/tags/release_1.4.0.2.zip). Prepare the INF from `packaging/FabricMirrorDock.inf.in` (replacing `@PRODUCT_ID@`, `@DEVICE@`, and `@CATALOG@`, or consolidating all target `VID_05AC&PID_xxxx` IDs for HLK/attestation review) and submit privately through the enrolled publisher's Microsoft Partner Center account.
2. Place each returned signed package under `.\build\SignedDrivers\<PID>\` containing one INF, its matching Microsoft-signed `.cat`, `libusb0.sys`, and `libusb0.dll`.
3. Create the base payload ZIP containing `FabricMirror.exe` (plus required third-party notices and `LICENSE`):

   ```powershell
   New-Item -ItemType Directory -Force .\build | Out-Null
   Compress-Archive -LiteralPath .\target\release\FabricMirror.exe `
     -DestinationPath .\build\FabricMirrorPayload.zip -Force
   ```

4. Run the signed installer builder with the Windows SDK x64 `signtool.exe`:

   ```powershell
   .\packaging\New-FabricMirrorSignedInstaller.ps1 `
     -BasePayload .\build\FabricMirrorPayload.zip `
     -Application .\target\release\FabricMirror.exe `
     -SignedDrivers .\build\SignedDrivers `
     -DriverSourceArchive .\build\libusb-win32-1.4.0.2-source.zip `
     -DriverLicenseDirectory .\third-party\libusb-win32 `
     -SignTool 'C:\path\to\x64\signtool.exe' `
     -Output .\dist\FabricMirror-Setup-x64.exe
   ```

5. Verify on clean Windows 10/11 x64 with Memory Integrity (HVCI) and Secure Boot enabled: fresh Apple Devices Trust, UAC driver binding, video and audio playback, reconnect, and `--restore-apple-driver` recovery.
