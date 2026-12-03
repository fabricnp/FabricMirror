# Windows driver signing

## Current state

FabricMirror’s USB video path uses a standalone libusb-win32 driver for the Apple USB composite parent. The project includes an INF template and a Windows installer builder. This repository contains no kernel driver binaries, signing certificates or signed Dock packages.

An app or installer signature and a kernel driver signature are checked separately. The signed catalog must cover the exact INF and driver files. Windows must also allow the kernel driver to load under that machine’s policy. An existing compatible Windows-trusted driver can be reused for testing. [Windows driver signing requirements](https://learn.microsoft.com/en-us/windows-hardware/drivers/dashboard/code-signing-reqs) · [Driver catalog rules](https://learn.microsoft.com/en-us/windows-hardware/drivers/install/catalog-files)

## Help wanted

If you represent an enrolled hardware publisher and can help with signing or HLK testing, open a GitHub issue describing which part you can support. We need device-package review, Windows HLK testing and submission through Microsoft Partner Center. Start with the x64 package and the connected device’s USB product ID. Share eligibility and test results in the issue. Exchange any submission files through a mutually agreed channel and keep signing keys and account credentials private.

Microsoft's Hardware dashboard requires separate enrollment and a registered, valid EV code-signing certificate. A Microsoft Store developer account alone does not provide driver signing. Microsoft documents attestation signing for testing and recommends the Windows Hardware Compatibility Program and HLK testing for production drivers. Public source does not waive these requirements. [Hardware program registration](https://learn.microsoft.com/en-us/windows-hardware/drivers/dashboard/hardware-program-register) · [Microsoft signing options](https://learn.microsoft.com/en-us/windows-hardware/drivers/dashboard/driver-signing-offerings) · [Windows HLK](https://learn.microsoft.com/en-us/windows-hardware/test/hlk/)

## Prepare and verify a driver-inclusive build

1. Obtain the x64 binaries from the [libusb-win32 1.4.0.2 release](https://github.com/mcuee/libusb-win32/releases/tag/release_1.4.0.2). Download the [matching source ZIP](https://github.com/mcuee/libusb-win32/archive/refs/tags/release_1.4.0.2.zip) for the installer builder. Prepare the package from `packaging/FabricMirrorDock.inf.in`. Replace `@PRODUCT_ID@` with the four-digit USB product ID reported by `FabricMirror.exe --list-devices`, `@DEVICE@` with a generic model label such as `iPad`, and `@CATALOG@` with the catalog filename. Use the resulting INF and the reviewed x64 driver files to prepare the submission through the enrolled publisher. Keep the returned signed packages intact.
2. Place each package in a folder named for its four-digit USB product ID, for example `12AB`. Each folder must contain one INF, a matching catalog with the same base name, `libusb0.sys` and `libusb0.dll`. Packages in a single build use the same x64 DLL.
3. Build the release app using the [README instructions](../README.md#install-and-run). Create the base payload ZIP with `FabricMirror.exe` at its root. For the standard build, the command below creates this ZIP. Include the appropriate license notices alongside any additional dependencies you redistribute. Install the Windows SDK tools and use the x64 SignTool executable.

   ```powershell
   New-Item -ItemType Directory -Force .\build | Out-Null
   Compress-Archive -LiteralPath .\target\release\FabricMirror.exe `
     -DestinationPath .\build\FabricMirrorPayload.zip -Force
   ```
4. Run the builder with the signed package root, the reviewed upstream source archive and its license files.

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

5. Test on clean Windows x64 with normal driver-security settings. Verify Apple Trust on a fresh pairing, the Windows administrator prompt, the active driver after installation, first video and audio, reconnect, and recovery to the normal Apple USB connection. If Windows requests a restart, restart and reopen FabricMirror before retesting. Test iPhone and iPad separately before sharing the installer.
