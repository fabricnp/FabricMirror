param(
    [Parameter(Mandatory)][string] $BasePayload,
    [Parameter(Mandatory)][string] $Application,
    [Parameter(Mandatory)][string] $SignedDrivers,
    [Parameter(Mandatory)][string] $DriverSourceArchive,
    [Parameter(Mandatory)][string] $DriverLicenseDirectory,
    [Parameter(Mandatory)][string] $SignTool,
    [Parameter(Mandatory)][string] $Output
)
$ErrorActionPreference = 'Stop'
$BasePayload = (Resolve-Path -LiteralPath $BasePayload).Path
$Application = (Resolve-Path -LiteralPath $Application).Path
$SignedDrivers = (Resolve-Path -LiteralPath $SignedDrivers).Path
$DriverSourceArchive = (Resolve-Path -LiteralPath $DriverSourceArchive).Path
$DriverLicenseDirectory = (Resolve-Path -LiteralPath $DriverLicenseDirectory).Path
$SignTool = (Resolve-Path -LiteralPath $SignTool).Path
$Output = [IO.Path]::GetFullPath($Output)
$license = @('COPYING_GPL.txt','COPYING_LGPL.txt') | ForEach-Object {
    (Resolve-Path -LiteralPath (Join-Path $DriverLicenseDirectory $_)).Path
}
# Each signed package goes in a four-digit hexadecimal USB product ID folder.
$packages = @(Get-ChildItem -LiteralPath $SignedDrivers -Directory | Sort-Object Name)
if ($packages.Count -eq 0) { throw 'No signed driver package folders were provided.' }
$template = Get-Content -Raw -LiteralPath (Join-Path $PSScriptRoot 'FabricMirrorDock.inf.in')
$entries = [ordered]@{}
$usbIds = @()
$runtime = $null
$runtimeHash = $null
foreach ($package in $packages) {
    $product = $package.Name.ToUpperInvariant()
    if ($product -notmatch '^[0-9A-F]{4}$' -or $package.Attributes -band [IO.FileAttributes]::ReparsePoint) {
        throw "Invalid signed driver package folder '$($package.Name)'. Use a four-digit USB product ID."
    }
    $infFiles = @(Get-ChildItem -LiteralPath $package.FullName -File -Filter '*.inf')
    if ($infFiles.Count -ne 1 -or $infFiles[0].BaseName -notmatch '^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$') {
        throw "USB product 05AC:$product must have exactly one named driver INF."
    }
    $inf = $infFiles[0].Name
    $cat = "$($infFiles[0].BaseName).cat"
    $catalogPath = Join-Path $package.FullName $cat
    foreach ($name in @($inf,$cat,'libusb0.sys','libusb0.dll')) {
        $path = Join-Path $package.FullName $name
        if (!(Test-Path -LiteralPath $path -PathType Leaf)) { throw "Missing $product/$name." }
        $entries["Drivers/$product/$name"] = $path
    }
    $signing = Get-AuthenticodeSignature -LiteralPath $catalogPath
    $publisher = if ($signing.SignerCertificate) {
        $signing.SignerCertificate.GetNameInfo([Security.Cryptography.X509Certificates.X509NameType]::SimpleName, $false)
    }
    if ($signing.Status -ne 'Valid' -or $publisher -notin @('Microsoft Windows Hardware Compatibility Publisher','Microsoft Windows Hardware Compatibility')) {
        throw "The catalog for USB product 05AC:$product is not signed by Microsoft for Windows drivers."
    }
    $actual = Get-Content -Raw -LiteralPath $infFiles[0].FullName
    $deviceName = [regex]::Match($actual, '(?m)^DeviceName = "FabricMirror ([A-Za-z0-9][A-Za-z0-9 ._-]{0,63}) USB Dock"\r?$')
    if (!$deviceName.Success) { throw "Invalid device name in $product/$inf." }
    $expected = $template.Replace('@PRODUCT_ID@',$product).Replace('@DEVICE@',$deviceName.Groups[1].Value).Replace('@CATALOG@',$cat)
    if (($actual.Trim() -replace '\r\n',"`n") -cne ($expected.Trim() -replace '\r\n',"`n")) {
        throw "The signed INF for USB product 05AC:$product differs from the reviewed submission template."
    }

    foreach ($name in @($inf,'libusb0.sys','libusb0.dll')) {
        & $SignTool verify /q /kp /c $catalogPath $entries["Drivers/$product/$name"]
        if ($LASTEXITCODE -ne 0) { throw "Windows did not verify $product/$name against its driver catalog." }
    }

    $dll = $entries["Drivers/$product/libusb0.dll"]
    $hash = (Get-FileHash -LiteralPath $dll).Hash
    if ($null -eq $runtime) {
        $runtime = $dll
        $runtimeHash = $hash
    } elseif ($hash -ne $runtimeHash) {
        throw 'All packages must use the same libusb-win32 user-mode library.'
    }
    $usbIds += "05AC:$product"
}
$expectedSourceHash = '9508E8C63950DCBE589748A6B2662962EDB46535BCD3EAEB4974A83C6C6B3A85'
if ((Get-FileHash -Algorithm SHA256 -LiteralPath $DriverSourceArchive).Hash -ne $expectedSourceHash) {
    throw 'The libusb-win32 source archive must match the reviewed upstream release_1.4.0.2 source ZIP.'
}
$entries['libusb0.dll'] = $runtime
$entries['Licenses/libusb-win32-1.4.0.2-source.zip'] = $DriverSourceArchive
foreach ($file in $license) { $entries["Licenses/libusb-win32/$([IO.Path]::GetFileName($file))"] = $file }

Add-Type -AssemblyName System.IO.Compression,System.IO.Compression.FileSystem
$work = Join-Path ([IO.Path]::GetTempPath()) ('FabricMirror-bundle-' + [guid]::NewGuid().ToString('N'))
$null = New-Item -Path $work -ItemType Directory
try {
    $payload = Join-Path $work 'FabricMirrorPayload.zip'
    Copy-Item -LiteralPath $BasePayload -Destination $payload
    $archive = [IO.Compression.ZipFile]::Open($payload, [IO.Compression.ZipArchiveMode]::Update)
    try {
        $baseApp = $archive.GetEntry('FabricMirror.exe')
        if (!$baseApp) { throw 'The base payload is missing FabricMirror.exe.' }
        if ($archive.Entries | Where-Object { $_.FullName -match '^(?i:Drivers/|libusb0\.dll$)' }) {
            throw 'The base payload already contains a Dock package or runtime.'
        }
        $baseApp.Delete()
        $null = [IO.Compression.ZipFileExtensions]::CreateEntryFromFile($archive, $Application, 'FabricMirror.exe')
        foreach ($name in $entries.Keys) {
            $null = [IO.Compression.ZipFileExtensions]::CreateEntryFromFile($archive, $entries[$name], $name)
        }
        $readme = $archive.GetEntry('Read me.txt')
        if ($readme) { $readme.Delete() }
        $updated = $archive.CreateEntry('Read me.txt')
        $writer = New-Object IO.StreamWriter($updated.Open())
        try {
            $writer.WriteLine("FabricMirror for Windows x64. Included USB product IDs: $($usbIds -join ', ').")
            $writer.WriteLine('Open iOS Wired setup from the installer, or select iOS Wired in FabricMirror. Connect an unlocked device and follow the Apple Trust and Windows approval prompts as they appear.')
            $writer.WriteLine('If Apple Devices is needed for first-time Trust, FabricMirror can download and open it through Microsoft Store.')
            $writer.WriteLine('Third-party licenses and corresponding libusb-win32 source are available in Licenses.')
        } finally { $writer.Dispose() }
    } finally { $archive.Dispose() }

    $csc = Join-Path $env:WINDIR 'Microsoft.NET\Framework64\v4.0.30319\csc.exe'
    $installer = Join-Path $PSScriptRoot 'Setup.cs'
    $icon = Join-Path (Split-Path $PSScriptRoot -Parent) 'assets\FabricMirror.ico'
    $null = New-Item -ItemType Directory -Force -Path (Split-Path $Output -Parent)
    $iconArguments = @()
    if (Test-Path -LiteralPath $icon -PathType Leaf) { $iconArguments += "/win32icon:$icon" }
    & $csc /nologo /target:winexe /platform:x64 /optimize+ /define:WITH_SIGNED_DOCK /reference:System.IO.Compression.dll /reference:System.Windows.Forms.dll /reference:Microsoft.CSharp.dll "/resource:$payload,FabricMirror.Payload" @iconArguments "/out:$Output" $installer
    if ($LASTEXITCODE -ne 0) { throw 'Installer compilation failed.' }
    Get-Item -LiteralPath $Output
} finally {
    $expectedRoot = [IO.Path]::GetFullPath([IO.Path]::GetTempPath()).TrimEnd('\') + '\'
    if ([IO.Path]::GetFullPath($work).StartsWith($expectedRoot, [StringComparison]::OrdinalIgnoreCase)) {
        Remove-Item -LiteralPath $work -Recurse
    }
}
