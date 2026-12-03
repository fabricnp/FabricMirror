# FabricMirror

![FabricMirror logo](assets/FabricMirror-logo.png)

> **Proprietary Software — All Rights Reserved.** FabricMirror is restricted for use solely by the copyright holder (`fabricnp`) and individuals who have obtained explicit written permission. See [License and permissions](#license).

FabricMirror mirrors an unlocked iPhone or iPad (screen and audio) over USB on Windows 10 and Windows 11 x64, providing a dedicated low-latency video window (`FabricMirror iOS Wired`) for OBS **Window Capture** while playing device audio through your Windows default output.

**Status.** Testing builds for Windows x64 work out of the box on standard consumer PCs by generating local, machine-trusted `libusb-win32 1.4.0.2` USB Dock catalogs with `libwdi v1.5.1` during installation. Official Microsoft Partner Center driver signing is planned after the testing phase. See [Windows driver signing](docs/driver-signing.md).

---

## Install and use (for authorized testers)

Testers do **not** need Rust, Visual Studio, PowerShell knowledge, or manual driver tools.

1. **Request permission** from the maintainer before downloading or running a release build ([License](#license)).
2. Download **[FabricMirror-v0.1.0-windows-x64-testing-installer.zip](https://github.com/fabricnp/FabricMirror/releases/latest/download/FabricMirror-v0.1.0-windows-x64-testing-installer.zip)** from the [Latest Release](https://github.com/fabricnp/FabricMirror/releases/latest) (or [all releases](https://github.com/fabricnp/FabricMirror/releases)) and extract the entire ZIP folder.
   - Verify the ZIP checksum against [SHA256SUMS.txt](https://github.com/fabricnp/FabricMirror/releases/latest/download/SHA256SUMS.txt) if desired.
   - Everything required is inside the package: `FabricMirror-Setup-x64.exe` (with the app, `libusb0.dll`, `wdi-simple.exe`, third-party notices/sources, and `LICENSE`) plus `START-HERE.txt`.
3. Double-click **`FabricMirror-Setup-x64.exe`** and click **Install**.
   - If Windows SmartScreen warns on an unsigned testing build, select **More info → Run anyway**.
   - Approve the single **FabricMirror Setup** administrator (UAC) prompt so setup can generate and trust local test Dock driver catalogs in `C:\ProgramData\FabricMirrorDriverPackages\` for iPhone (`05AC:12A8`), iPad (`05AC:12AB`), and any currently attached Apple device (no terminal or PowerShell windows open).
   - Setup also checks whether **Apple Devices** is present and installs it silently from Microsoft Store if missing (or gives you a link to open Microsoft Store if offline).
4. Click **Finish** to launch **FabricMirror** (or open it from the Start Menu or Desktop shortcut).
5. Click **iOS Wired** and connect your unlocked **iPhone or iPad** (Lightning or USB-C) with a USB **data cable**.
   - **First-time Apple Trust:** If the PC has never paired with that device, **Apple Devices** opens automatically so you can unlock the phone/iPad and tap **Trust This Computer? → Trust**.
   - **USB mirroring driver switch:** Once paired, click **OK** (or press **F2** / **USB setup**) to enable the FabricMirror USB driver. FabricMirror automatically closes Apple Devices cleanly before binding the driver and—if you attach an iOS device with another USB Product ID later—generates its local catalog on demand with `wdi-simple.exe`.
   - If Windows still asks for a one-time reboot (`Restart Windows once`), save your work, restart once, and reopen FabricMirror.
6. In **OBS Studio**, add a **Window Capture** source targeting **`FabricMirror iOS Wired`**, and capture your Windows desktop/default audio device separately.

### Troubleshooting and diagnostics

Keep the iPhone or iPad connected and unlocked when checking device status from PowerShell inside `%LOCALAPPDATA%\Programs\FabricMirror`:

```powershell
.\FabricMirror.exe --list-devices
.\FabricMirror.exe --diagnose
.\FabricMirror.exe --check-driver
```

- **No device found:** Unlock the iPhone/iPad, confirm the USB-C or Lightning cable supports data (not charging-only), and try a direct motherboard/laptop USB port.
- **Trust required / Apple Devices didn't finish:** Open **USB setup (`F2`)** or launch **Apple Devices**, confirm the device appears and is trusted on its screen, then close Apple Devices and return to FabricMirror.
- **Mirroring doesn't start with Developer Mode on:** On the iPhone/iPad, open **Settings → Privacy & Security → Developer Mode**, turn it **off**, restart the device, and reconnect.
- **USB driver blocked (e.g. strict Windows 11 Memory Integrity / WDAC):** Press **F2** (or run `.\FabricMirror.exe --restore-apple-driver`) to restore the standard Apple USB driver immediately. See [Windows driver signing](docs/driver-signing.md) for details on strict HVCI/Code Integrity policies during testing.
- **Multiple Apple devices attached:** Use **Choose device** in the app (or `--device <port>` from `--list-devices`) to select one unit at a time.

---

## Owner build and packaging

Source compilation and distribution builds are reserved for the maintainer (`fabricnp`) on Windows 10/11 x64 with [Git for Windows](https://git-scm.com/download/win), [Visual Studio C++ Build Tools](https://visualstudio.microsoft.com/visual-cpp-build-tools/) (Desktop development with C++ + Windows 10/11 SDK), the [64-bit Rust MSVC toolchain](https://rustup.rs/), and [NASM](https://www.nasm.us/):

```powershell
cargo test --locked
cargo build --release --locked
.\packaging\New-FabricMirrorTestingBundle.ps1 -BuildApp
```

- Output artifacts are generated under `dist\testing-windows-x64\`:
  - `FabricMirror-v0.1.0-windows-x64-testing-installer.zip` (containing `FabricMirror-Setup-x64.exe`, `START-HERE.txt`, and `LICENSE`)
  - `FabricMirror-testing-windows-x64.zip` (portable ZIP with `Setup-Local-Test-Driver.cmd`)
  - `SHA256SUMS.txt`
- For production Microsoft Partner Center signed builds after testing, see [docs/driver-signing.md](docs/driver-signing.md).

---

## How it works

FabricMirror discovers Apple mobile USB devices (`VID 0x05AC`), uses the machine's Apple Lockdown pairing record to open a trusted TLS/Lockdown session, switches the device to its Dock/Valeria video configuration using standalone `libusb0.sys` (`libusb-win32 1.4.0.2`), decodes H.264 video (`openh264` / Windows display pipeline) into a capture-ready native window, and outputs LPCM audio through Windows WASAPI.

---

## License

**Copyright (c) 2026 Bibek Mishra (fabricnp). All rights reserved.**

FabricMirror's original source code, documentation, installer, packaging scripts, and branding (`FabricMirror` name and logo) are proprietary—**not open source and not MIT**. Only the copyright holder may use, copy, modify, compile, or distribute this software. Anyone else wishing to test, use, modify, or redistribute any part of FabricMirror must obtain prior written permission from the maintainer (`bibekmishra974@gmail.com`). See [LICENSE](LICENSE) for full terms.

Third-party open-source dependencies remain governed by their own licenses, included in the repository and packaged distributions:
- **libusb 1.0.27 (`libusb1-sys`):** GNU LGPL v2.1 (`Source/libusb1-sys-0.7.0.crate`, `ThirdPartyNotices/`).
- **libusb-win32 1.4.0.2:** GNU LGPL / GPL ([third-party/libusb-win32](third-party/libusb-win32), bundled in `Licenses/libusb-win32/`).
- **libwdi v1.5.1:** GNU LGPL v3 / GPL v3 ([third-party/libwdi](third-party/libwdi), bundled in `Licenses/libwdi/`).
- **Rust crate dependencies:** Listed in `Cargo.lock` and `ThirdPartyNotices/`.
