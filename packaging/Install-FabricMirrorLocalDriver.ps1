[CmdletBinding()]
param(
    [string[]] $ProductIds,
    [string] $AppDirectory = $PSScriptRoot,
    [string] $PackageRoot = (Join-Path $env:ProgramData 'FabricMirrorDriverPackages'),
    [string] $WdiSimplePath,
    [switch] $ConnectedOnly,
    [switch] $Force,
    [switch] $PauseOnExit,
    [switch] $NoElevate
)

$ErrorActionPreference = 'Stop'

function Test-IsAdministrator {
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    $principal = New-Object Security.Principal.WindowsPrincipal($identity)
    return $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
}

function Resolve-WdiSimple {
    param(
        [string] $ExplicitPath,
        [string] $ScriptDir,
        [string] $AppDir
    )

    $candidates = @()
    if ($ExplicitPath) {
        if (-not (Test-Path -LiteralPath $ExplicitPath -PathType Leaf)) {
            throw "wdi-simple.exe was not found at '$ExplicitPath'."
        }
        return (Resolve-Path -LiteralPath $ExplicitPath).Path
    }

    $candidates += @(
        (Join-Path $ScriptDir 'wdi-simple.exe'),
        (Join-Path $AppDir 'wdi-simple.exe'),
        (Join-Path $ScriptDir 'tools\wdi-simple.exe'),
        (Join-Path (Split-Path $ScriptDir -Parent) 'dist\local-driver-tool\wdi-simple.exe'),
        (Join-Path (Split-Path $ScriptDir -Parent) 'build\local-driver-tool\wdi-simple.exe')
    )

    foreach ($candidate in $candidates) {
        if ($candidate -and (Test-Path -LiteralPath $candidate -PathType Leaf)) {
            return (Resolve-Path -LiteralPath $candidate).Path
        }
    }

    $builder = Join-Path $ScriptDir 'Build-FabricMirrorLocalDriverTool.ps1'
    if (Test-Path -LiteralPath $builder -PathType Leaf) {
        Write-Host 'wdi-simple.exe was not found next to the script. Building it from libwdi sources...'
        $built = & $builder
        if ($built -and $built.WdiSimpleExe -and (Test-Path -LiteralPath $built.WdiSimpleExe -PathType Leaf)) {
            return (Resolve-Path -LiteralPath $built.WdiSimpleExe).Path
        }
    }

    throw 'wdi-simple.exe was not found. Use the FabricMirror testing bundle or run packaging\Build-FabricMirrorLocalDriverTool.ps1 first.'
}

function Get-DetectedAppleParentPids {
    $excludedNonIosBootPids = @('1222', '1227', '1280', '1281', '1282', '1283')
    $discovered = New-Object System.Collections.Generic.HashSet[string]([StringComparer]::OrdinalIgnoreCase)

    $pattern = '^USB\\VID_05AC&PID_([0-9A-Fa-f]{4})\\[^\\]+$'
    $usedCimFallback = $false

    if (Get-Command Get-PnpDevice -ErrorAction SilentlyContinue) {
        try {
            $devices = @(Get-PnpDevice -PresentOnly -ErrorAction Stop | Where-Object { $_.InstanceId -match $pattern })
            foreach ($dev in $devices) {
                $pidHex = [regex]::Match($dev.InstanceId, $pattern).Groups[1].Value.ToUpperInvariant()
                if ($excludedNonIosBootPids -contains $pidHex) { continue }
                $service = [string]$dev.Service
                $name = [string]$dev.FriendlyName
                if (($service -in @('usbccgp', 'libusb0', 'libusbk', '')) -or ($name -match 'iPhone|iPad|iPod|Apple Mobile')) {
                    $null = $discovered.Add($pidHex)
                }
            }
        } catch {
            $usedCimFallback = $true
        }
    } else {
        $usedCimFallback = $true
    }

    if ($usedCimFallback) {
        $entities = @(Get-CimInstance -ClassName Win32_PnPEntity -Filter "PNPDeviceID LIKE 'USB\\VID_05AC&PID_%'" -ErrorAction SilentlyContinue)
        foreach ($ent in $entities) {
            $pnpId = [string]$ent.PNPDeviceID
            $m = [regex]::Match($pnpId, $pattern)
            if (-not $m.Success) { continue }
            $pidHex = $m.Groups[1].Value.ToUpperInvariant()
            if ($excludedNonIosBootPids -contains $pidHex) { continue }
            $service = [string]$ent.Service
            $name = [string]$ent.Name
            if (($service -in @('usbccgp', 'libusb0', 'libusbk', '')) -or ($name -match 'iPhone|iPad|iPod|Apple Mobile')) {
                $null = $discovered.Add($pidHex)
            }
        }
    }

    return @($discovered | Sort-Object)
}

function Resolve-TargetProductIds {
    param(
        [string[]] $ExplicitIds,
        [switch] $OnlyConnected
    )

    $set = New-Object System.Collections.Generic.HashSet[string]([StringComparer]::OrdinalIgnoreCase)
    if ($ExplicitIds -and $ExplicitIds.Count -gt 0) {
        foreach ($entry in $ExplicitIds) {
            foreach ($token in ($entry -split '[,\s;]+')) {
                $clean = $token.Trim()
                if (-not $clean) { continue }
                $clean = $clean -replace '^0x', ''
                if ($clean -notmatch '^[0-9A-Fa-f]{4}$') {
                    throw "Invalid USB Product ID '$token'. Expected 4 hexadecimal digits (for example 12A8 or 12AB)."
                }
                $null = $set.Add($clean.ToUpperInvariant())
            }
        }
    } else {
        if (-not $OnlyConnected) {
            # Default Apple composite USB IDs (iPhone = 12A8, iPad = 12AB) so setup works even before plugging in.
            $null = $set.Add('12A8')
            $null = $set.Add('12AB')
        }
        foreach ($pidHex in (Get-DetectedAppleParentPids)) {
            $null = $set.Add($pidHex)
        }
    }

    return @($set | Sort-Object)
}

function Set-ProtectedDirectoryAcl {
    param(
        [Parameter(Mandatory)][string] $Path,
        [switch] $InheritToChildren
    )

    $acl = New-Object Security.AccessControl.DirectorySecurity
    if ($InheritToChildren) {
        $null = & icacls.exe $Path /reset /T /C /Q 2>&1
        if ($LASTEXITCODE -eq 0) { return }
        $acl.SetAccessRuleProtection($false, $false)
    } else {
        $acl.SetAccessRuleProtection($true, $false)
        $inheritFlags = [Security.AccessControl.InheritanceFlags]'ContainerInherit, ObjectInherit'
        $propFlags = [Security.AccessControl.PropagationFlags]::None

        $systemSid = New-Object Security.Principal.SecurityIdentifier('S-1-5-18')
        $adminSid = New-Object Security.Principal.SecurityIdentifier('S-1-5-32-544')
        $usersSid = New-Object Security.Principal.SecurityIdentifier('S-1-5-32-545')

        $acl.AddAccessRule((New-Object Security.AccessControl.FileSystemAccessRule(
            $systemSid, [Security.AccessControl.FileSystemRights]::FullControl, $inheritFlags, $propFlags,
            [Security.AccessControl.AccessControlType]::Allow)))
        $acl.AddAccessRule((New-Object Security.AccessControl.FileSystemAccessRule(
            $adminSid, [Security.AccessControl.FileSystemRights]::FullControl, $inheritFlags, $propFlags,
            [Security.AccessControl.AccessControlType]::Allow)))
        $acl.AddAccessRule((New-Object Security.AccessControl.FileSystemAccessRule(
            $usersSid, [Security.AccessControl.FileSystemRights]::ReadAndExecute, $inheritFlags, $propFlags,
            [Security.AccessControl.AccessControlType]::Allow)))
    }
    Set-Acl -LiteralPath $Path -AclObject $acl
}

function Test-ExistingValidPackage {
    param(
        [Parameter(Mandatory)][string] $PidDirectory,
        [Parameter(Mandatory)][string] $PidHex
    )

    if (-not (Test-Path -LiteralPath $PidDirectory -PathType Container)) { return $null }
    $infFiles = @(Get-ChildItem -LiteralPath $PidDirectory -File -Filter '*.inf')
    if ($infFiles.Count -ne 1) { return $null }

    $inf = $infFiles[0]
    $cat = Join-Path $PidDirectory "$($inf.BaseName).cat"
    $sys = Join-Path $PidDirectory 'amd64\libusb0.sys'
    $dll = Join-Path $PidDirectory 'amd64\libusb0.dll'
    if (-not ((Test-Path -LiteralPath $cat -PathType Leaf) -and
              (Test-Path -LiteralPath $sys -PathType Leaf) -and
              (Test-Path -LiteralPath $dll -PathType Leaf))) {
        return $null
    }

    $infText = Get-Content -Raw -LiteralPath $inf.FullName
    if (($infText -notmatch '(?m)^Provider\s*=\s*"libusb-win32"\r?$') -or
        ($infText -notmatch "VID_05AC&PID_$PidHex")) {
        return $null
    }

    $sig = Get-AuthenticodeSignature -LiteralPath $cat
    if ($sig.Status -ne 'Valid' -or -not $sig.SignerCertificate) {
        return $null
    }

    return [PSCustomObject]@{
        InfPath  = $inf.FullName
        CatPath  = $cat
        DllPath  = $dll
        Signer   = $sig.SignerCertificate.Subject
        CatalogThumbprint = $sig.SignerCertificate.Thumbprint
    }
}

function Test-SetupVerifyInf {
    param([Parameter(Mandatory)][string] $InfPath)

    if (-not ('FabricMirrorSetupVerify' -as [type])) {
        Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;

public static class FabricMirrorSetupVerify
{
    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    public struct SP_INF_SIGNER_INFO_V2_W
    {
        public uint cbSize;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 260)]
        public string CatalogFile;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 260)]
        public string DigitalSigner;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 260)]
        public string DigitalSignerVersion;
        public uint SignerScore;
    }

    [DllImport("setupapi.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    public static extern bool SetupVerifyInfFileW(
        string InfName,
        IntPtr AltPlatformInfo,
        ref SP_INF_SIGNER_INFO_V2_W InfSignerInfo);

    public static string Verify(string infPath)
    {
        var info = new SP_INF_SIGNER_INFO_V2_W();
        info.cbSize = (uint)Marshal.SizeOf(typeof(SP_INF_SIGNER_INFO_V2_W));
        bool ok = SetupVerifyInfFileW(infPath, IntPtr.Zero, ref info);
        int err = Marshal.GetLastWin32Error();
        if (!ok && err != unchecked((int)0xE0000241))
            throw new InvalidOperationException(string.Format("SetupVerifyInfFileW failed for {0} with Win32 error 0x{1:X8}.", infPath, err));
        if (string.IsNullOrEmpty(info.DigitalSigner))
            throw new InvalidOperationException(string.Format("SetupVerifyInfFileW returned no signer for {0} (error 0x{1:X8}).", infPath, err));
        return info.DigitalSigner;
    }
}
'@
    }
    return [FabricMirrorSetupVerify]::Verify($InfPath)
}

function Copy-MatchingRuntimeDll {
    param(
        [Parameter(Mandatory)][string] $SourceDll,
        [Parameter(Mandatory)][string] $TargetDirectory
    )

    if (-not (Test-Path -LiteralPath $TargetDirectory -PathType Container)) {
        return $null
    }

    $destDll = Join-Path $TargetDirectory 'libusb0.dll'
    $srcHash = (Get-FileHash -Algorithm SHA256 -LiteralPath $SourceDll).Hash
    if (Test-Path -LiteralPath $destDll -PathType Leaf) {
        $destHash = (Get-FileHash -Algorithm SHA256 -LiteralPath $destDll).Hash
        if ($destHash -eq $srcHash) {
            return $destDll
        }
    }

    try {
        Copy-Item -LiteralPath $SourceDll -Destination $destDll -Force
        return $destDll
    } catch {
        throw "Could not update '$destDll' ($($_.Exception.Message)). Close FabricMirror.exe and run this setup script again."
    }
}

$resolvedAppDir = if ($AppDirectory) { [IO.Path]::GetFullPath($AppDirectory) } else { $PSScriptRoot }
$resolvedPackageRoot = [IO.Path]::GetFullPath($PackageRoot)
$resolvedWdi = Resolve-WdiSimple -ExplicitPath $WdiSimplePath -ScriptDir $PSScriptRoot -AppDir $resolvedAppDir

if (-not (Test-IsAdministrator)) {
    if ($NoElevate) {
        throw 'Administrator privileges are required for libwdi to generate and trust local driver catalogs.'
    }

    $argList = @(
        '-NoProfile',
        '-ExecutionPolicy', 'Bypass',
        '-File', ('"{0}"' -f $PSCommandPath),
        '-AppDirectory', ('"{0}"' -f $resolvedAppDir),
        '-PackageRoot', ('"{0}"' -f $resolvedPackageRoot),
        '-WdiSimplePath', ('"{0}"' -f $resolvedWdi)
    )
    if ($ProductIds -and $ProductIds.Count -gt 0) {
        $argList += @('-ProductIds', ('"{0}"' -f ($ProductIds -join ',')))
    }
    if ($ConnectedOnly) { $argList += '-ConnectedOnly' }
    if ($Force) { $argList += '-Force' }
    if ($PauseOnExit) { $argList += '-PauseOnExit' }

    Write-Host 'Requesting Windows Administrator permission to generate and trust local libwdi test driver catalogs...'
    $proc = Start-Process -FilePath 'powershell.exe' -ArgumentList $argList -Verb RunAs -PassThru -Wait
    exit $proc.ExitCode
}

$exitCode = 0
try {
    if (-not [Environment]::Is64BitOperatingSystem) {
        throw 'FabricMirror requires 64-bit Windows (x64).'
    }

    $targetPids = Resolve-TargetProductIds -ExplicitIds $ProductIds -OnlyConnected:$ConnectedOnly
    if ($targetPids.Count -eq 0) {
        throw 'No target Apple USB Product IDs were found. Connect your unlocked iPhone/iPad or pass -ProductIds 12A8,12AB.'
    }

    $null = New-Item -ItemType Directory -Force -Path $resolvedPackageRoot
    Set-ProtectedDirectoryAcl -Path $resolvedPackageRoot

    Write-Host "FabricMirror local test driver setup (via libwdi)"
    Write-Host "  Tool:         $resolvedWdi"
    Write-Host "  Package root: $resolvedPackageRoot"
    Write-Host "  Product IDs:  $(($targetPids | ForEach-Object { "05AC:$_" }) -join ', ')"
    Write-Host ''

    $sampleDllPath = $null
    $results = @()

    foreach ($pidHex in $targetPids) {
        $pidDir = Join-Path $resolvedPackageRoot $pidHex
        $existing = if (-not $Force) { Test-ExistingValidPackage -PidDirectory $pidDir -PidHex $pidHex } else { $null }

        if ($existing) {
            $verifiedSigner = Test-SetupVerifyInf -InfPath $existing.InfPath
            Write-Host "[OK] 05AC:$pidHex already has a verified local Dock package ($($existing.InfPath | Split-Path -Leaf); Signer: $verifiedSigner)."
            if (-not $sampleDllPath) { $sampleDllPath = $existing.DllPath }
            $results += [PSCustomObject]@{ ProductId = "05AC:$pidHex"; Status = 'ExistingValid'; Signer = $verifiedSigner; InfPath = $existing.InfPath }
            continue
        }

        $stageDir = Join-Path $resolvedPackageRoot "_staging_${pidHex}_$([guid]::NewGuid().ToString('N'))"
        $backupDir = Join-Path $resolvedPackageRoot "_backup_${pidHex}_$([guid]::NewGuid().ToString('N'))"
        $null = New-Item -ItemType Directory -Force -Path $stageDir
        try {
            $infName = "FabricMirrorDock_$pidHex.inf"
            $catName = "FabricMirrorDock_$pidHex.cat"
            $deviceName = switch ($pidHex) {
                '12A8' { 'FabricMirror iPhone USB Dock' }
                '12AB' { 'FabricMirror iPad USB Dock' }
                default { "FabricMirror Apple Mobile USB Dock ($pidHex)" }
            }

            Write-Host "Generating local libusb-win32 INF + catalog for 05AC:$pidHex ..."
            $wdiOutput = & $resolvedWdi -x -l 0 -v 0x05AC -p "0x$pidHex" -m 'Apple Inc.' -n $deviceName -f $infName -d $stageDir 2>&1
            $wdiExit = $LASTEXITCODE
            if ($wdiExit -ne 0) {
                $detail = ($wdiOutput | Out-String).Trim()
                throw "wdi-simple.exe failed for 05AC:$pidHex (exit $wdiExit).`n$detail"
            }

            $stageInf = Join-Path $stageDir $infName
            $stageCat = Join-Path $stageDir $catName
            $stageSys = Join-Path $stageDir 'amd64\libusb0.sys'
            $stageDll = Join-Path $stageDir 'amd64\libusb0.dll'
            foreach ($required in @($stageInf, $stageCat, $stageSys, $stageDll)) {
                if (-not (Test-Path -LiteralPath $required -PathType Leaf)) {
                    $detail = ($wdiOutput | Out-String).Trim()
                    throw "Expected file '$required' was not produced by libwdi for 05AC:$pidHex.`n$detail"
                }
            }

            $sig = Get-AuthenticodeSignature -LiteralPath $stageCat
            if ($sig.Status -ne 'Valid' -or -not $sig.SignerCertificate) {
                throw "Generated catalog '$stageCat' is not trusted by Windows (Status: $($sig.Status), $($sig.StatusMessage))."
            }

            if (Test-Path -LiteralPath $pidDir) {
                Move-Item -LiteralPath $pidDir -Destination $backupDir -Force
            }
            Move-Item -LiteralPath $stageDir -Destination $pidDir -Force
            Set-ProtectedDirectoryAcl -Path $pidDir -InheritToChildren
            if (Test-Path -LiteralPath $backupDir) {
                Remove-Item -LiteralPath $backupDir -Recurse -Force -ErrorAction SilentlyContinue
            }

            $finalInf = Join-Path $pidDir $infName
            $verifiedSigner = Test-SetupVerifyInf -InfPath $finalInf
            $finalDll = Join-Path $pidDir 'amd64\libusb0.dll'
            if (-not $sampleDllPath) { $sampleDllPath = $finalDll }

            Write-Host "[OK] 05AC:$pidHex staged and verified (Signer: $verifiedSigner)."
            $results += [PSCustomObject]@{ ProductId = "05AC:$pidHex"; Status = 'Generated'; Signer = $verifiedSigner; InfPath = $finalInf }
        } catch {
            if ((Test-Path -LiteralPath $backupDir) -and -not (Test-Path -LiteralPath $pidDir)) {
                Move-Item -LiteralPath $backupDir -Destination $pidDir -Force -ErrorAction SilentlyContinue
            }
            throw
        } finally {
            if (Test-Path -LiteralPath $stageDir) {
                Remove-Item -LiteralPath $stageDir -Recurse -Force -ErrorAction SilentlyContinue
            }
        }
    }

    if ($sampleDllPath -and (Test-Path -LiteralPath (Join-Path $resolvedAppDir 'FabricMirror.exe') -PathType Leaf)) {
        $copiedDll = Copy-MatchingRuntimeDll -SourceDll $sampleDllPath -TargetDirectory $resolvedAppDir
        if ($copiedDll) {
            Write-Host "[OK] libusb0.dll ready beside FabricMirror.exe ($copiedDll)."
        }
    }

    Write-Host ''
    Write-Host 'Local testing driver setup succeeded!'
    Write-Host 'Next steps:'
    Write-Host '  1. Connect your unlocked iPhone or iPad by USB.'
    Write-Host '  2. Launch FabricMirror.exe and select iOS Wired.'
    Write-Host '  3. If prompted for first-time pairing, install/open Apple Devices and tap Trust on the device.'
    Write-Host '  4. Press F2 (or run FabricMirror.exe --setup-driver) to switch the paired device to the local Dock driver.'
} catch {
    $exitCode = 1
    Write-Host ''
    Write-Error $_.Exception.Message
} finally {
    if ($PauseOnExit) {
        Write-Host ''
        Read-Host 'Press Enter to close this window'
    }
}

exit $exitCode
