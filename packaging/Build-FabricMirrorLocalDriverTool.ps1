[CmdletBinding()]
param(
    [string] $OutputDirectory = (Join-Path (Split-Path $PSScriptRoot -Parent) 'dist\local-driver-tool'),
    [string] $CacheDirectory = (Join-Path (Split-Path $PSScriptRoot -Parent) 'dist\upstream-cache'),
    [string] $LibwdiSourceArchive,
    [string] $LibusbBinArchive,
    [string] $LibusbSourceArchive,
    [switch] $Force
)

$ErrorActionPreference = 'Stop'

$repoRoot = Split-Path $PSScriptRoot -Parent
$OutputDirectory = [IO.Path]::GetFullPath($OutputDirectory)
$CacheDirectory = [IO.Path]::GetFullPath($CacheDirectory)

$expectedHashes = @{
    LibwdiSource = '746547AAF927CAE44C75512D763941805928427F4BA4DF3DBB40C3F7F561821E'
    LibusbBin    = '00004C92CDB99BE36E17FB2377165EB97E63B48BA895BFC04A642EA9C3E26D94'
    LibusbSource = '9508E8C63950DCBE589748A6B2662962EDB46535BCD3EAEB4974A83C6C6B3A85'
}

$urls = @{
    LibwdiSource = 'https://github.com/pbatard/libwdi/archive/refs/tags/v1.5.1.zip'
    LibusbBin    = 'https://github.com/mcuee/libusb-win32/releases/download/release_1.4.0.2/libusb-win32-bin-1.4.0.2.zip'
    LibusbSource = 'https://github.com/mcuee/libusb-win32/archive/refs/tags/release_1.4.0.2.zip'
}

function Resolve-VerifiedArchive {
    param(
        [Parameter(Mandatory)][string] $Label,
        [Parameter(Mandatory)][string] $ExpectedSha256,
        [Parameter(Mandatory)][string] $DownloadUrl,
        [Parameter(Mandatory)][string] $CachePath,
        [string] $ExplicitPath,
        [string[]] $ExistingCandidates
    )

    $candidates = @()
    if ($ExplicitPath) {
        $resolved = (Resolve-Path -LiteralPath $ExplicitPath).Path
        $hash = (Get-FileHash -Algorithm SHA256 -LiteralPath $resolved).Hash
        if ($hash -ne $ExpectedSha256) {
            throw "$Label archive SHA-256 mismatch at '$resolved'. Expected $ExpectedSha256, got $hash."
        }
        return $resolved
    }

    $candidates += $CachePath
    if ($ExistingCandidates) { $candidates += $ExistingCandidates }

    foreach ($candidate in $candidates) {
        if ($candidate -and (Test-Path -LiteralPath $candidate -PathType Leaf)) {
            $hash = (Get-FileHash -Algorithm SHA256 -LiteralPath $candidate).Hash
            if ($hash -eq $ExpectedSha256) {
                return (Resolve-Path -LiteralPath $candidate).Path
            }
        }
    }

    $null = New-Item -ItemType Directory -Force -Path (Split-Path $CachePath -Parent)
    $tempFile = "$CachePath.download.$([guid]::NewGuid().ToString('N'))"
    try {
        Write-Host "Downloading $Label from $DownloadUrl ..."
        Invoke-WebRequest -UseBasicParsing -Uri $DownloadUrl -OutFile $tempFile
        $hash = (Get-FileHash -Algorithm SHA256 -LiteralPath $tempFile).Hash
        if ($hash -ne $ExpectedSha256) {
            throw "Downloaded $Label SHA-256 mismatch. Expected $ExpectedSha256, got $hash."
        }
        Move-Item -LiteralPath $tempFile -Destination $CachePath -Force
        return (Resolve-Path -LiteralPath $CachePath).Path
    } finally {
        if (Test-Path -LiteralPath $tempFile) { Remove-Item -LiteralPath $tempFile -Force -ErrorAction SilentlyContinue }
    }
}

function Find-VcVars64 {
    $vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
    $installPaths = @()
    if (Test-Path -LiteralPath $vswhere -PathType Leaf) {
        $found = & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath 2>$null
        if ($found) { $installPaths += $found }
    }
    $installPaths += @(
        'C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools',
        'C:\Program Files\Microsoft Visual Studio\2022\Community',
        'C:\Program Files\Microsoft Visual Studio\2022\Professional',
        'C:\Program Files\Microsoft Visual Studio\2022\Enterprise',
        'C:\Program Files (x86)\Microsoft Visual Studio\2019\BuildTools',
        'C:\Program Files (x86)\Microsoft Visual Studio\2019\Community'
    )
    foreach ($root in $installPaths) {
        if (-not $root) { continue }
        $vcvars = Join-Path $root 'VC\Auxiliary\Build\vcvars64.bat'
        if (Test-Path -LiteralPath $vcvars -PathType Leaf) {
            return $vcvars
        }
    }
    throw 'Visual Studio C++ x64 build tools (vcvars64.bat) were not found. Install Visual Studio C++ Build Tools with the Desktop development with C++ workload and Windows SDK.'
}

$distDownloads = @()
$distRoot = Join-Path $repoRoot 'dist'
if (Test-Path -LiteralPath $distRoot -PathType Container) {
    $distDownloads = @(Get-ChildItem -LiteralPath $distRoot -Directory | ForEach-Object { Join-Path $_.FullName 'downloads' })
}

$resolvedLibwdi = Resolve-VerifiedArchive -Label 'libwdi v1.5.1 source' `
    -ExpectedSha256 $expectedHashes.LibwdiSource `
    -DownloadUrl $urls.LibwdiSource `
    -CachePath (Join-Path $CacheDirectory 'libwdi-v1.5.1.zip') `
    -ExplicitPath $LibwdiSourceArchive `
    -ExistingCandidates @()

$resolvedLibusbBin = Resolve-VerifiedArchive -Label 'libusb-win32 1.4.0.2 binary archive' `
    -ExpectedSha256 $expectedHashes.LibusbBin `
    -DownloadUrl $urls.LibusbBin `
    -CachePath (Join-Path $CacheDirectory 'libusb-win32-bin-1.4.0.2.zip') `
    -ExplicitPath $LibusbBinArchive `
    -ExistingCandidates ($distDownloads | ForEach-Object { Join-Path $_ 'libusb-win32-bin.zip' })

$resolvedLibusbSrc = Resolve-VerifiedArchive -Label 'libusb-win32 1.4.0.2 source archive' `
    -ExpectedSha256 $expectedHashes.LibusbSource `
    -DownloadUrl $urls.LibusbSource `
    -CachePath (Join-Path $CacheDirectory 'libusb-win32-1.4.0.2-source.zip') `
    -ExplicitPath $LibusbSourceArchive `
    -ExistingCandidates ($distDownloads | ForEach-Object { Join-Path $_ 'libusb-win32-source.zip' })

$outExe = Join-Path $OutputDirectory 'wdi-simple.exe'
$outDll = Join-Path $OutputDirectory 'libusb0.dll'
$outLibwdiSrc = Join-Path $OutputDirectory 'libwdi-v1.5.1-source.zip'
$outLibusbSrc = Join-Path $OutputDirectory 'libusb-win32-1.4.0.2-source.zip'

if (-not $Force -and (Test-Path -LiteralPath $outExe -PathType Leaf) -and (Test-Path -LiteralPath $outDll -PathType Leaf)) {
    & $outExe -h *> $null
    if ($LASTEXITCODE -eq 0) {
        Copy-Item -LiteralPath $resolvedLibwdi -Destination $outLibwdiSrc -Force
        Copy-Item -LiteralPath $resolvedLibusbSrc -Destination $outLibusbSrc -Force
        Write-Host "Using existing verified wdi-simple.exe at $outExe"
        [PSCustomObject]@{
            WdiSimpleExe        = $outExe
            LibusbDll           = $outDll
            LibwdiSourceArchive = $outLibwdiSrc
            LibusbSourceArchive = $outLibusbSrc
        }
        return
    }
}

$vcvars64 = Find-VcVars64
Add-Type -AssemblyName System.IO.Compression.FileSystem

$work = Join-Path ([IO.Path]::GetTempPath()) ('FabricMirror-libwdi-build-' + [guid]::NewGuid().ToString('N'))
$null = New-Item -ItemType Directory -Force -Path $work
try {
    $libwdiExtract = Join-Path $work 'libwdi-extract'
    $libusbExtract = Join-Path $work 'libusb-extract'
    [IO.Compression.ZipFile]::ExtractToDirectory($resolvedLibwdi, $libwdiExtract)
    [IO.Compression.ZipFile]::ExtractToDirectory($resolvedLibusbBin, $libusbExtract)

    $libwdiRoot = Join-Path $libwdiExtract 'libwdi-1.5.1'
    if (-not (Test-Path -LiteralPath $libwdiRoot -PathType Container)) {
        $dirs = @(Get-ChildItem -LiteralPath $libwdiExtract -Directory)
        if ($dirs.Count -ne 1) { throw 'Unexpected libwdi archive layout.' }
        $libwdiRoot = $dirs[0].FullName
    }

    $libusbRoot = Join-Path $libusbExtract 'libusb-win32-bin-1.4.0.2'
    if (-not (Test-Path -LiteralPath $libusbRoot -PathType Container)) {
        $dirs = @(Get-ChildItem -LiteralPath $libusbExtract -Directory)
        if ($dirs.Count -ne 1) { throw 'Unexpected libusb-win32 archive layout.' }
        $libusbRoot = $dirs[0].FullName
    }

    $installerLicense = Join-Path $libusbRoot 'installer_license.txt'
    if (-not (Test-Path -LiteralPath $installerLicense -PathType Leaf)) {
        $lgpl = Join-Path $libusbRoot 'COPYING_LGPL.txt'
        if (-not (Test-Path -LiteralPath $lgpl -PathType Leaf)) {
            throw 'Missing COPYING_LGPL.txt in libusb-win32 binary archive.'
        }
        Copy-Item -LiteralPath $lgpl -Destination $installerLicense -Force
    }

    $libusbAmd64Sys = Join-Path $libusbRoot 'bin\amd64\libusb0.sys'
    $libusbAmd64Dll = Join-Path $libusbRoot 'bin\amd64\libusb0.dll'
    foreach ($drvFile in @($libusbAmd64Sys, $libusbAmd64Dll)) {
        if (-not (Test-Path -LiteralPath $drvFile -PathType Leaf)) {
            throw "Missing expected driver file: $drvFile"
        }
        $sig = Get-AuthenticodeSignature -LiteralPath $drvFile
        if ($sig.Status -ne 'Valid') {
            throw "Upstream libusb-win32 file '$drvFile' failed signature verification ($($sig.Status))."
        }
    }

    $libusbPosixPath = $libusbRoot.Replace('\', '/')
    $configH = @"
/* config.h. Manual config for MSVC (generated by Build-FabricMirrorLocalDriverTool.ps1). */
#ifndef _MSC_VER
#error "Please make sure the msvc/ directory is removed from your build path."
#endif

#if defined(_PREFAST_)
#pragma warning(disable:28719)
#endif
#if defined(_MSC_VER)
#pragma warning(disable:6258)
#pragma warning(disable:6387)
#endif

#ifndef WDK_DIR
// #define WDK_DIR "disabled"
#endif

#define WDF_VER 1011
#define COINSTALLER_DIR "wdf"
#define X64_DIR "x64"

#ifndef LIBUSB0_DIR
#define LIBUSB0_DIR "$libusbPosixPath"
#endif

#ifndef LIBUSBK_DIR
// #define LIBUSBK_DIR "disabled"
#endif

#ifndef USER_DIR
// #define USER_DIR "disabled"
#endif

// #define OPT_M32
#define OPT_M64
// #define OPT_ARM

#define INCLUDE_DEBUG_LOGGING
#define ENABLE_LOGGING 1
"@
    Set-Content -LiteralPath (Join-Path $libwdiRoot 'msvc\config.h') -Value $configH -Encoding Ascii
    Set-Content -LiteralPath (Join-Path $libwdiRoot 'libwdi\build64.h') -Value '#define BUILD64' -Encoding Ascii

    $buildCmd = Join-Path $work 'build-wdi.cmd'
    $cmdBody = @"
@echo off
setlocal
call "$vcvars64" >nul || exit /b 1
cd /d "$libwdiRoot" || exit /b 1
if not exist "x64\Release\helper" mkdir "x64\Release\helper" || exit /b 1
cl /nologo /O2 /MT /Imsvc /D_CRT_SECURE_NO_WARNINGS libwdi\embedder.c /Fe:libwdi\embedder.exe || exit /b 1
cl /nologo /O1 /MT /Imsvc /D_CRT_SECURE_NO_WARNINGS /D_WIN64 libwdi\installer.c /Fe:x64\Release\helper\installer_x64.exe /link newdev.lib setupapi.lib advapi32.lib ole32.lib shell32.lib user32.lib /SUBSYSTEM:CONSOLE || exit /b 1
pushd libwdi || exit /b 1
embedder.exe embedded.h || exit /b 1
popd || exit /b 1
cl /nologo /O2 /MT /Imsvc /Ilibwdi /Iexamples\getopt /DWIN32 /D_WIN64 /DNDEBUG /D_CONSOLE /DHAVE_STRING_H /D_CRT_SECURE_NO_WARNINGS examples\wdi-simple.c examples\getopt\getopt.c examples\getopt\getopt1.c libwdi\libwdi.c libwdi\libwdi_dlg.c libwdi\logging.c libwdi\pki.c libwdi\tokenizer.c libwdi\vid_data.c /Fe:wdi-simple.exe /link setupapi.lib newdev.lib ntdll.lib shell32.lib ole32.lib advapi32.lib user32.lib gdi32.lib comdlg32.lib /SUBSYSTEM:CONSOLE || exit /b 1
"@
    Set-Content -LiteralPath $buildCmd -Value $cmdBody -Encoding Ascii

    Write-Host 'Compiling libwdi v1.5.1 wdi-simple.exe (x64 static /MT)...'
    $buildLog = Join-Path $work 'build-wdi.log'
    $prevEap = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        & cmd.exe /d /c "`"$buildCmd`" > `"$buildLog`" 2>&1"
        $buildExit = $LASTEXITCODE
    } finally {
        $ErrorActionPreference = $prevEap
    }
    if ($buildExit -ne 0) {
        $logText = if (Test-Path -LiteralPath $buildLog -PathType Leaf) {
            Get-Content -Raw -LiteralPath $buildLog
        } else {
            '(no build log output)'
        }
        throw "Building wdi-simple.exe failed with exit code $buildExit.`n$logText"
    }

    $builtExe = Join-Path $libwdiRoot 'wdi-simple.exe'
    if (-not (Test-Path -LiteralPath $builtExe -PathType Leaf)) {
        throw 'Build completed without producing wdi-simple.exe.'
    }

    & $builtExe -h *> $null
    if ($LASTEXITCODE -ne 0) {
        throw "Smoke check (-h) failed for built wdi-simple.exe (exit $LASTEXITCODE)."
    }

    $smokeExtract = Join-Path $work 'smoke-extract'
    & $builtExe -x -l 0 -v 0x05AC -p 0x12A8 -t 1 -m 'Apple Inc.' -n 'FabricMirror Apple Mobile USB Dock' -f 'FabricMirrorDock_12A8.inf' -d $smokeExtract *> $null
    if ($LASTEXITCODE -ne 0) {
        throw "Smoke extraction check failed for built wdi-simple.exe (exit $LASTEXITCODE)."
    }
    foreach ($expected in @('FabricMirrorDock_12A8.inf', 'amd64\libusb0.sys', 'amd64\libusb0.dll', 'x86\libusb0_x86.dll')) {
        if (-not (Test-Path -LiteralPath (Join-Path $smokeExtract $expected) -PathType Leaf)) {
            throw "Smoke extraction missing '$expected'."
        }
    }

    $null = New-Item -ItemType Directory -Force -Path $OutputDirectory
    Copy-Item -LiteralPath $builtExe -Destination $outExe -Force
    Copy-Item -LiteralPath $libusbAmd64Dll -Destination $outDll -Force
    Copy-Item -LiteralPath $resolvedLibwdi -Destination $outLibwdiSrc -Force
    Copy-Item -LiteralPath $resolvedLibusbSrc -Destination $outLibusbSrc -Force

    Write-Host "Built and verified $outExe"
    [PSCustomObject]@{
        WdiSimpleExe        = $outExe
        LibusbDll           = $outDll
        LibwdiSourceArchive = $outLibwdiSrc
        LibusbSourceArchive = $outLibusbSrc
    }
} finally {
    $expectedRoot = [IO.Path]::GetFullPath([IO.Path]::GetTempPath()).TrimEnd('\') + '\'
    if ([IO.Path]::GetFullPath($work).StartsWith($expectedRoot, [StringComparison]::OrdinalIgnoreCase)) {
        Remove-Item -LiteralPath $work -Recurse -Force -ErrorAction SilentlyContinue
    }
}
