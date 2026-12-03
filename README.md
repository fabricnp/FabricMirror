# FabricMirror

![FabricMirror logo](assets/FabricMirror-logo.png)

FabricMirror mirrors an iPhone or iPad over USB on Windows x64. It provides a dedicated video window for OBS Window Capture and plays device audio through the Windows default output.

**Status.** Source builds are available. Wired playback has been tested on a Windows PC with a compatible Dock driver already installed. A driver-inclusive installer for a clean Windows PC is pending Microsoft driver signing and hardware testing. [Driver signing help wanted](docs/driver-signing.md)

## Install and run

1. On Windows 10 or 11 x64, install [Git for Windows](https://git-scm.com/download/win), [Visual Studio C++ Build Tools](https://visualstudio.microsoft.com/visual-cpp-build-tools/) with the **Desktop development with C++** workload and a Windows SDK, the [64-bit Rust MSVC toolchain](https://rustup.rs/), and [NASM](https://www.nasm.us/). Open a new PowerShell window and check that `git --version`, `cargo --version`, and `nasm -v` work.
2. Clone the repository and build the app in PowerShell.

   ```powershell
   git clone https://github.com/fabricnp/FabricMirror.git
   Set-Location FabricMirror
   cargo build --release --locked
   cargo test --locked
   ```

3. Start the app and select **iOS Wired**.

   ```powershell
   .\target\release\FabricMirror.exe
   ```

4. Connect an unlocked iPhone or iPad with a USB data cable. If the device asks **Trust This Computer?**, tap **Trust** and complete any prompt on the device. For first-time pairing, open **USB setup** if the app prompts you. FabricMirror can offer to install Apple Devices from the Microsoft Store and then open it so you can complete pairing.
5. Windows needs a compatible Dock driver and the matching x64 `libusb0.dll` runtime for video. FabricMirror can reuse an existing working binding. If your binding is present but the runtime is missing, obtain the matching DLL from the same trusted driver distribution and place it beside `FabricMirror.exe`. If the app shows **USB setup required** on a clean PC, see the driver status below.
6. If multiple Apple devices are connected, select the device shown in FabricMirror. The viewer mirrors one device at a time. After the video window opens, add a **Window Capture** source in OBS and select the FabricMirror mirror window. Capture Windows audio separately in OBS.

### Diagnostics and recovery

Keep the device connected while running these commands. The port printed by `--list-devices` can be supplied to `--device` when multiple devices are attached.

```powershell
.\target\release\FabricMirror.exe --list-devices
.\target\release\FabricMirror.exe --diagnose
.\target\release\FabricMirror.exe --check-driver
```

- **No device found.** Unlock it, try a USB data cable and a different port, then run diagnostics again.
- **Trust required.** Open **USB setup**, complete Apple pairing, then reconnect the device if needed.
- **USB setup required.** FabricMirror can detect the device, but a suitable Dock driver is still needed. The source build includes no driver binaries or signed device packages.
- **USB driver blocked.** Open **USB setup** to restore the normal Apple USB connection when a compatible recovery driver is available.
- **Video setup times out.** Close other apps using the device, reconnect and try again. Open an issue with the exact error if it persists.

In bug reports, include the Windows build, iOS or iPadOS version, USB product ID and the exact error. Review any attached output for usernames, paths, serial numbers and credentials. Keep pairing files, private certificates, packet captures and recordings off public issues.

## How it works

The Rust app discovers Apple mobile devices over USB and uses the computer’s existing Apple pairing record to establish a trusted session with the selected device. The Dock driver provides access to the device’s capture interface. FabricMirror receives H.264 video and PCM audio over USB, feeds the video to its decoder and renders it in a native Windows window. The Windows path uses Media Foundation and Direct3D when available and plays audio through WASAPI.

The app uses the USB port and device identity to keep the selected unit separate from the other connected devices. Windows matches driver packages by hardware ID. A driver package can cover multiple units that share the same USB product ID. Coverage across all iPhone and iPad models and OS versions has yet to be verified.

## Help with Windows driver signing

We’re looking for a publisher enrolled in Microsoft’s Windows Hardware Developer Program to review the Dock driver packages, help with Windows HLK testing and submit them to Microsoft for signing. The app can already reuse a compatible Windows-trusted driver. A self-contained clean-PC installer needs Microsoft-signed catalogs covering the exact USB product IDs and driver files.

Making the source public can help attract a signing partner. Microsoft requires the publisher to enroll in its hardware program and register a valid EV certificate. [Signing status and contributor details](docs/driver-signing.md)

## License

FabricMirror’s original code and documentation are available under the [MIT License](LICENSE). The FabricMirror name and logo are reserved for official project branding.

Third-party components retain their own licenses. The libusb-win32-derived INF template retains its GNU LGPL terms and [upstream license notices](third-party/libusb-win32). Dependency versions are recorded in `Cargo.lock`.
