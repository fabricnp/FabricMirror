[CmdletBinding()]
param(
    [string] $Application,
    [string] $BasePayload,
    [string] $OutputDirectory = (Join-Path (Split-Path $PSScriptRoot -Parent) 'dist\testing-windows-x64'),
    [switch] $BuildApp,
    [switch] $RebuildTool,
    [switch] $SkipInstaller,
    [switch] $ExcludeSources
)

$ErrorActionPreference = 'Stop'

$repoRoot = Split-Path $PSScriptRoot -Parent
if (-not $Application) {
    $Application = Join-Path $repoRoot 'target\release\FabricMirror.exe'
}

if ($BuildApp -or -not (Test-Path -LiteralPath $Application -PathType Leaf)) {
    Write-Host 'Building FabricMirror release binary...'
    Push-Location $repoRoot
    try {
        & cargo build --release --locked
        if ($LASTEXITCODE -ne 0) {
            throw "cargo build --release --locked failed with exit code $LASTEXITCODE."
        }
    } finally {
        Pop-Location
    }
}

$Application = (Resolve-Path -LiteralPath $Application).Path
$OutputDirectory = [IO.Path]::GetFullPath($OutputDirectory)

if (-not $BasePayload) {
    $distRoot = Join-Path $repoRoot 'dist'
    if (Test-Path -LiteralPath $distRoot -PathType Container) {
        $detected = Get-ChildItem -LiteralPath $distRoot -Recurse -File -Filter 'FabricMirror-*-windows-x64.zip' -ErrorAction SilentlyContinue |
            Where-Object { $_.FullName -notlike "$OutputDirectory\*" } |
            Sort-Object LastWriteTime -Descending |
            Select-Object -First 1
        if ($detected) {
            $BasePayload = $detected.FullName
        }
    }
} elseif (-not (Test-Path -LiteralPath $BasePayload -PathType Leaf)) {
    throw "BasePayload archive was not found at '$BasePayload'."
}

$toolBuilder = Join-Path $PSScriptRoot 'Build-FabricMirrorLocalDriverTool.ps1'
$toolInfo = & $toolBuilder -Force:$RebuildTool | Select-Object -Last 1
if (-not $toolInfo -or -not (Test-Path -LiteralPath $toolInfo.WdiSimpleExe -PathType Leaf)) {
    throw 'Build-FabricMirrorLocalDriverTool.ps1 did not return a valid wdi-simple.exe.'
}

$localScript = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot 'Install-FabricMirrorLocalDriver.ps1')).Path
$localCmd = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot 'Setup-Local-Test-Driver.cmd')).Path
$rootLicense = (Resolve-Path -LiteralPath (Join-Path $repoRoot 'LICENSE')).Path
$libusbLicenseDir = (Resolve-Path -LiteralPath (Join-Path $repoRoot 'third-party\libusb-win32')).Path
$libwdiLicenseDir = (Resolve-Path -LiteralPath (Join-Path $repoRoot 'third-party\libwdi')).Path

$bundleFolder = Join-Path $OutputDirectory 'FabricMirror-testing-windows-x64'
$portableZip = Join-Path $OutputDirectory 'FabricMirror-testing-windows-x64.zip'
$installerDir = Join-Path $OutputDirectory 'installer-contents'
$installerExe = Join-Path $installerDir 'FabricMirror-Setup-x64.exe'
$installerZip = Join-Path $OutputDirectory 'FabricMirror-v0.1.0-windows-x64-testing-installer.zip'
$shaSumsPath = Join-Path $OutputDirectory 'SHA256SUMS.txt'

$null = New-Item -ItemType Directory -Force -Path $OutputDirectory
foreach ($stale in @($bundleFolder, $portableZip, $installerDir, $installerZip, $shaSumsPath)) {
    if (Test-Path -LiteralPath $stale) {
        Remove-Item -LiteralPath $stale -Recurse -Force
    }
}

$null = New-Item -ItemType Directory -Force -Path $bundleFolder
Add-Type -AssemblyName System.IO.Compression, System.IO.Compression.FileSystem

if ($BasePayload) {
    $BasePayload = (Resolve-Path -LiteralPath $BasePayload).Path
    Write-Host "Seeding base app + third-party notices from $BasePayload ..."
    [IO.Compression.ZipFile]::ExtractToDirectory($BasePayload, $bundleFolder)
}

$licensesFolder = Join-Path $bundleFolder 'Licenses'
$null = New-Item -ItemType Directory -Force -Path (Join-Path $licensesFolder 'libusb-win32')
$null = New-Item -ItemType Directory -Force -Path (Join-Path $licensesFolder 'libwdi')

Copy-Item -LiteralPath $Application -Destination (Join-Path $bundleFolder 'FabricMirror.exe') -Force
Copy-Item -LiteralPath $rootLicense -Destination (Join-Path $bundleFolder 'LICENSE') -Force
Copy-Item -LiteralPath $toolInfo.LibusbDll -Destination (Join-Path $bundleFolder 'libusb0.dll') -Force
Copy-Item -LiteralPath $toolInfo.WdiSimpleExe -Destination (Join-Path $bundleFolder 'wdi-simple.exe') -Force
Copy-Item -LiteralPath $localScript -Destination (Join-Path $bundleFolder 'Install-FabricMirrorLocalDriver.ps1') -Force
Copy-Item -LiteralPath $localCmd -Destination (Join-Path $bundleFolder 'Setup-Local-Test-Driver.cmd') -Force

$noticesCargoLock = Join-Path $bundleFolder 'ThirdPartyNotices\Cargo.lock'
$repoCargoLock = Join-Path $repoRoot 'Cargo.lock'
if ((Test-Path -LiteralPath $noticesCargoLock -PathType Leaf) -and (Test-Path -LiteralPath $repoCargoLock -PathType Leaf)) {
    Copy-Item -LiteralPath $repoCargoLock -Destination $noticesCargoLock -Force
}

Copy-Item -LiteralPath $rootLicense -Destination (Join-Path $licensesFolder 'LICENSE') -Force
Get-ChildItem -LiteralPath $libusbLicenseDir -File | ForEach-Object {
    Copy-Item -LiteralPath $_.FullName -Destination (Join-Path $licensesFolder "libusb-win32\$($_.Name)") -Force
}
Get-ChildItem -LiteralPath $libwdiLicenseDir -File | ForEach-Object {
    Copy-Item -LiteralPath $_.FullName -Destination (Join-Path $licensesFolder "libwdi\$($_.Name)") -Force
}

if (-not $ExcludeSources) {
    Copy-Item -LiteralPath $toolInfo.LibusbSourceArchive -Destination (Join-Path $licensesFolder 'libusb-win32-1.4.0.2-source.zip') -Force
    Copy-Item -LiteralPath $toolInfo.LibwdiSourceArchive -Destination (Join-Path $licensesFolder 'libwdi-v1.5.1-source.zip') -Force
}

$installerStartHere = @'
FabricMirror v0.1.0 Windows x64 Testing Build

LICENSE & PERMISSION NOTICE:
FabricMirror is proprietary software (All Rights Reserved, Bibek Mishra / fabricnp).
Only authorized users who have received explicit permission from the copyright
holder may install or test this software. Do not redistribute or modify.
Third-party open-source dependencies remain under their own licenses inside
Licenses\ and ThirdPartyNotices\.

Quick Start (Windows 10 / 11 x64):
1. Extract this ZIP and double-click FabricMirror-Setup-x64.exe.
   - Click Install and choose Yes on the FabricMirror Setup Windows prompt.
   - Setup installs FabricMirror, libusb0.dll, and local iPhone/iPad USB
     test driver catalogs (12A8, 12AB, and any attached Apple device) with
     no terminal/PowerShell popups, and installs Apple Devices if missing.
2. Open FabricMirror, click iOS Wired, and plug in any unlocked iPhone or
   iPad (Lightning or USB-C) using a USB data cable.
3. If prompted for first-time pairing, tap Trust This Computer on your
   iPhone/iPad when Apple Devices opens.
4. Click OK (or press F2) when FabricMirror prompts to switch the USB driver.
   - Apple Devices closes cleanly once Trust is ready.
   - If you plug in an iPhone/iPad with another USB Product ID later,
     FabricMirror automatically generates and trusts its local catalog with
     the bundled wdi-simple.exe tool.
5. In OBS Studio, add Window Capture targeting "FabricMirror iOS Wired".

Troubleshooting:
- If Developer Mode is enabled on the iPhone/iPad and video does not start,
  turn off Developer Mode (Settings -> Privacy & Security -> Developer Mode),
  restart the device, and reconnect.
- To restore the default Apple USB driver at any time, press F2 in
  FabricMirror or run: FabricMirror.exe --restore-apple-driver
'@
Set-Content -LiteralPath (Join-Path $bundleFolder 'START-HERE.txt') -Value $installerStartHere -Encoding Ascii
$payloadMd = Join-Path $bundleFolder 'START-HERE.md'
if (Test-Path -LiteralPath $payloadMd -PathType Leaf) {
    Set-Content -LiteralPath $payloadMd -Value $installerStartHere -Encoding Ascii
}

[IO.Compression.ZipFile]::CreateFromDirectory($bundleFolder, $portableZip, [IO.Compression.CompressionLevel]::Optimal, $false)

$installedFileCount = (Get-ChildItem -LiteralPath $bundleFolder -Recurse -File).Count

if (-not $SkipInstaller) {
    $csc = Join-Path $env:WINDIR 'Microsoft.NET\Framework64\v4.0.30319\csc.exe'
    if (-not (Test-Path -LiteralPath $csc -PathType Leaf)) {
        throw "64-bit .NET C# compiler not found at '$csc'."
    }
    $setupCs = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot 'Setup.cs')).Path
    $icon = Join-Path $repoRoot 'assets\FabricMirror.ico'
    $iconArgs = @()
    if (Test-Path -LiteralPath $icon -PathType Leaf) { $iconArgs += "/win32icon:$icon" }

    $null = New-Item -ItemType Directory -Force -Path $installerDir
    & $csc /nologo /target:winexe /platform:x64 /optimize+ /define:WITH_LOCAL_DOCK_TESTING `
        /reference:System.Drawing.dll /reference:System.IO.Compression.dll /reference:System.Windows.Forms.dll /reference:Microsoft.CSharp.dll `
        "/resource:$portableZip,FabricMirror.Payload" @iconArgs "/out:$installerExe" $setupCs
    if ($LASTEXITCODE -ne 0) {
        throw "Installer compilation failed with exit code $LASTEXITCODE."
    }

    Set-Content -LiteralPath (Join-Path $installerDir 'START-HERE.txt') -Value $installerStartHere -Encoding Ascii
    Copy-Item -LiteralPath $rootLicense -Destination (Join-Path $installerDir 'LICENSE') -Force

    $smokeWork = Join-Path ([IO.Path]::GetTempPath()) ('FabricMirror-testing-smoke-' + [guid]::NewGuid().ToString('N'))
    $null = New-Item -ItemType Directory -Force -Path $smokeWork
    try {
        $smokeExe = Join-Path $smokeWork 'Setup-smoke.exe'
        $smokeExtract = Join-Path $smokeWork 'extracted'
        & $csc /nologo /target:exe /platform:x64 /optimize+ /define:WITH_LOCAL_DOCK_TESTING`;INSTALLER_SMOKE_TEST `
            /reference:System.IO.Compression.dll /reference:System.Windows.Forms.dll /reference:Microsoft.CSharp.dll `
            "/resource:$portableZip,FabricMirror.Payload" "/out:$smokeExe" $setupCs
        if ($LASTEXITCODE -ne 0) {
            throw "Installer smoke-test compilation failed with exit code $LASTEXITCODE."
        }
        & $smokeExe $smokeExtract
        if ($LASTEXITCODE -ne 0) {
            throw "Installer smoke-test extraction failed with exit code $LASTEXITCODE."
        }

        $expectedFiles = @(Get-ChildItem -LiteralPath $bundleFolder -Recurse -File)
        $extractedFiles = @(Get-ChildItem -LiteralPath $smokeExtract -Recurse -File)
        if ($extractedFiles.Count -ne $expectedFiles.Count) {
            throw "Smoke test extracted file count mismatch: expected $($expectedFiles.Count), got $($extractedFiles.Count)."
        }

        foreach ($rel in @(
            'FabricMirror.exe',
            'LICENSE',
            'libusb0.dll',
            'wdi-simple.exe',
            'Install-FabricMirrorLocalDriver.ps1',
            'Setup-Local-Test-Driver.cmd',
            'START-HERE.txt',
            'Licenses\LICENSE',
            'Licenses\libusb-win32\COPYING_GPL.txt',
            'Licenses\libusb-win32\COPYING_LGPL.txt',
            'Licenses\libusb-win32\NOTICE',
            'Licenses\libwdi\COPYING',
            'Licenses\libwdi\COPYING-LGPL',
            'Licenses\libwdi\NOTICE'
        )) {
            $expectedFile = Join-Path $bundleFolder $rel
            $actualFile = Join-Path $smokeExtract $rel
            if (-not (Test-Path -LiteralPath $actualFile -PathType Leaf)) {
                throw "Smoke test extracted bundle is missing '$rel'."
            }
            if ((Get-FileHash -LiteralPath $expectedFile).Hash -ne (Get-FileHash -LiteralPath $actualFile).Hash) {
                throw "Smoke test hash mismatch on '$rel'."
            }
        }
    } finally {
        $expectedRoot = [IO.Path]::GetFullPath([IO.Path]::GetTempPath()).TrimEnd('\') + '\'
        if ([IO.Path]::GetFullPath($smokeWork).StartsWith($expectedRoot, [StringComparison]::OrdinalIgnoreCase)) {
            Remove-Item -LiteralPath $smokeWork -Recurse -Force -ErrorAction SilentlyContinue
        }
    }

    [IO.Compression.ZipFile]::CreateFromDirectory($installerDir, $installerZip, [IO.Compression.CompressionLevel]::Optimal, $false)
    $installerHash = (Get-FileHash -Algorithm SHA256 -LiteralPath $installerZip).Hash.ToLowerInvariant()
    $portableHash = (Get-FileHash -Algorithm SHA256 -LiteralPath $portableZip).Hash.ToLowerInvariant()
    @(
        "$installerHash  $(Split-Path $installerZip -Leaf)",
        "$portableHash  $(Split-Path $portableZip -Leaf)"
    ) | Set-Content -LiteralPath $shaSumsPath -Encoding Ascii
}

Write-Host ''
Write-Host "Testing build created successfully ($installedFileCount embedded app/driver/notice files):"
Write-Host "  Installer ZIP: $installerZip"
Write-Host "  Portable ZIP:  $portableZip"
if (-not $SkipInstaller) {
    Write-Host "  Installer EXE: $installerExe"
}

[PSCustomObject]@{
    InstallerZip      = if ($SkipInstaller) { $null } else { $installerZip }
    InstallerExe      = if ($SkipInstaller) { $null } else { $installerExe }
    PortableZip       = $portableZip
    BundleFolder      = $bundleFolder
    EmbeddedFileCount = $installedFileCount
}
