using System;
using System.Collections.Generic;
using System.ComponentModel;
using System.Diagnostics;
using System.IO;
using System.IO.Compression;
using System.Reflection;
using System.Runtime.InteropServices;
using System.Security.Cryptography;
using System.Windows.Forms;
#if WITH_LOCAL_DOCK_TESTING && !INSTALLER_SMOKE_TEST
using System.Drawing;
using System.Drawing.Drawing2D;
using System.Security.AccessControl;
using System.Security.Cryptography.X509Certificates;
using System.Security.Principal;
using System.Text;
using System.Text.RegularExpressions;
using System.Threading;
using Microsoft.Win32;
#endif

[assembly: AssemblyTitle("FabricMirror Setup")]
[assembly: AssemblyProduct("FabricMirror")]
[assembly: AssemblyCompany("FabricMirror (fabricnp)")]
[assembly: AssemblyCopyright("Copyright (c) 2026 Bibek Mishra (fabricnp). All rights reserved.")]
#if WITH_SIGNED_DOCK
[assembly: AssemblyDescription("FabricMirror wired mirroring installer for Windows x64")]
#elif WITH_LOCAL_DOCK_TESTING
[assembly: AssemblyDescription("FabricMirror installer with local USB driver setup for Windows x64")]
#else
[assembly: AssemblyDescription("FabricMirror preview installer for Windows x64")]
#endif
[assembly: AssemblyVersion("0.1.0.0")]
[assembly: AssemblyFileVersion("0.1.0.0")]

internal static class Setup
{
    [STAThread]
    private static int Main(string[] args)
    {
        try
        {
            if (!Environment.Is64BitOperatingSystem)
                throw new InvalidOperationException("FabricMirror requires 64-bit Windows (Windows 10 or Windows 11 x64).");

#if INSTALLER_SMOKE_TEST
            if (args.Length != 1)
                throw new ArgumentException("A temporary test destination is required.");
            string directory = Path.GetFullPath(args[0]);
            Directory.CreateDirectory(directory);
            Extract(directory);
            return 0;
#elif WITH_LOCAL_DOCK_TESTING
            if (args.Length >= 2 && string.Equals(args[0], "--stage-drivers", StringComparison.OrdinalIgnoreCase))
            {
                return LocalTestingSetup.RunElevatedCli(args);
            }
            Application.EnableVisualStyles();
            Application.SetCompatibleTextRenderingDefault(false);
            using (var form = new TestingInstallerForm())
            {
                Application.Run(form);
                return form.ExitCode;
            }
#else
            const string title = "FabricMirror Setup";
            string directory = Path.Combine(
                Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData),
                "Programs", "FabricMirror");
#if WITH_SIGNED_DOCK
            const string message = "Install FabricMirror for this Windows user?\n\nIncludes wired drivers for supported iPhone and iPad models. FabricMirror can download Apple Devices for first-time Trust. Windows may ask for administrator approval during USB driver setup.";
#else
            const string message = "Install FabricMirror for this Windows user?\n\nThis preview requires a compatible USB driver already trusted by Windows for wired mirroring.";
#endif
            if (MessageBox.Show(message, title, MessageBoxButtons.OKCancel, MessageBoxIcon.Information,
                MessageBoxDefaultButton.Button2) != DialogResult.OK)
                return 0;

            Directory.CreateDirectory(directory);
            Extract(directory);
            string app = Path.Combine(directory, "FabricMirror.exe");
            CreateShortcut(app, true, false);
#if WITH_SIGNED_DOCK
            const string launchMessage = "FabricMirror is installed. Open iOS Wired setup now?\n\nConnect your unlocked iPhone or iPad and follow the Trust and Windows approval prompts as they appear.";
            const string launchArguments = "--start-wired";
#else
            const string launchMessage = "FabricMirror is installed. Open it now?";
            const string launchArguments = "";
#endif
            if (MessageBox.Show(launchMessage, title,
                MessageBoxButtons.YesNo, MessageBoxIcon.Information) == DialogResult.Yes)
                Process.Start(new ProcessStartInfo(app, launchArguments) { WorkingDirectory = directory, UseShellExecute = true });
            return 0;
#endif
        }
        catch (Exception error)
        {
            string message = "FabricMirror setup could not finish.\n\n" + error.Message;
#if INSTALLER_SMOKE_TEST
            Console.Error.WriteLine(message);
#else
            MessageBox.Show(message, "FabricMirror Setup", MessageBoxButtons.OK, MessageBoxIcon.Error);
#endif
            return 1;
        }
    }

    internal static void Extract(string directory)
    {
        string root = directory.TrimEnd(Path.DirectorySeparatorChar) + Path.DirectorySeparatorChar;
        using (Stream embedded = Assembly.GetExecutingAssembly().GetManifestResourceStream("FabricMirror.Payload"))
        using (var archive = new ZipArchive(embedded, ZipArchiveMode.Read))
        {
            foreach (ZipArchiveEntry entry in archive.Entries)
            {
                if (entry.Name.Length == 0)
                    continue;
                string path = Path.GetFullPath(Path.Combine(root, entry.FullName));
                if (!path.StartsWith(root, StringComparison.OrdinalIgnoreCase))
                    throw new InvalidDataException("The installer contains an invalid file path.");
                Directory.CreateDirectory(Path.GetDirectoryName(path));
                string temporary = path + "." + Guid.NewGuid().ToString("N") + ".tmp";
                try
                {
                    using (Stream input = entry.Open())
                    using (Stream destination = new FileStream(temporary, FileMode.CreateNew))
                        input.CopyTo(destination);

                    if (File.Exists(path))
                        File.Replace(temporary, path, null);
                    else
                        File.Move(temporary, path);
                }
                catch (IOException error)
                {
                    throw new IOException("Could not update " + entry.Name + ". Please close FabricMirror if it is open and try again.", error);
                }
                finally
                {
                    if (File.Exists(temporary))
                        File.Delete(temporary);
                }
            }
        }
    }

    internal static void CreateShortcut(string app, bool startMenu, bool desktop)
    {
        object shell = Activator.CreateInstance(Type.GetTypeFromProgID("WScript.Shell", true));
        try
        {
            if (startMenu)
            {
                string programs = Environment.GetFolderPath(Environment.SpecialFolder.Programs);
                Directory.CreateDirectory(programs);
                SaveShortcut(shell, Path.Combine(programs, "FabricMirror.lnk"), app);
            }
            if (desktop)
            {
                string desktopDir = Environment.GetFolderPath(Environment.SpecialFolder.DesktopDirectory);
                if (!string.IsNullOrEmpty(desktopDir) && Directory.Exists(desktopDir))
                    SaveShortcut(shell, Path.Combine(desktopDir, "FabricMirror.lnk"), app);
            }
        }
        finally
        {
            Marshal.FinalReleaseComObject(shell);
        }
        RefreshShellIconCache();
    }

    [DllImport("shell32.dll")]
    private static extern void SHChangeNotify(int wEventId, uint uFlags, IntPtr dwItem1, IntPtr dwItem2);

    private static void RefreshShellIconCache()
    {
        try
        {
            SHChangeNotify(0x08000000, 0x0000, IntPtr.Zero, IntPtr.Zero); // SHCNE_ASSOCCHANGED | SHCNF_IDLIST
            string ie4uinit = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.System), "ie4uinit.exe");
            if (File.Exists(ie4uinit))
            {
                using (Process.Start(new ProcessStartInfo(ie4uinit, "-show")
                {
                    UseShellExecute = false,
                    CreateNoWindow = true
                })) { }
            }
        }
        catch { }
    }

    private static void SaveShortcut(object shell, string linkPath, string app)
    {
        object shortcut = null;
        try
        {
            shortcut = ((dynamic)shell).CreateShortcut(linkPath);
            dynamic link = shortcut;
            link.TargetPath = app;
            link.WorkingDirectory = Path.GetDirectoryName(app);
            link.IconLocation = app + ",0";
            link.Description = "Mirror a wired iPhone or iPad over USB";
            link.Save();
        }
        finally
        {
            if (shortcut != null) Marshal.FinalReleaseComObject(shortcut);
        }
    }

#if WITH_LOCAL_DOCK_TESTING && !INSTALLER_SMOKE_TEST
    private sealed class TestingInstallerForm : Form
    {
        private readonly Icon appIcon;
        private readonly Panel headerPanel;
        private readonly PictureBox logoBox;
        private readonly Label headerTitle;
        private readonly Label headerSubtitle;
        private readonly Panel bodyPanel;
        private readonly Panel footerPanel;

        private readonly Label statusHeading;
        private readonly Label statusDetail;
        private readonly ProgressBar progressBar;
        private readonly CheckBox checkAppleDevices;
        private readonly CheckBox checkDesktopShortcut;
        private readonly CheckBox checkLaunchApp;
        private readonly Button primaryButton;
        private readonly Button secondaryButton;
        private readonly LinkLabel storeLink;

        private readonly string installDir;
        private int stepState; // 0 = welcome, 1 = installing, 2 = done, 3 = error
        private bool working;
        private bool showStoreLink;

        public int ExitCode { get; private set; }

        public TestingInstallerForm()
        {
            installDir = Path.Combine(
                Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData),
                "Programs", "FabricMirror");
            appIcon = LoadOwnIcon();
            if (appIcon != null)
                this.Icon = appIcon;

            this.Text = "FabricMirror Setup";
            this.FormBorderStyle = FormBorderStyle.FixedDialog;
            this.MaximizeBox = false;
            this.MinimizeBox = true;
            this.StartPosition = FormStartPosition.CenterScreen;
            this.AutoScaleMode = AutoScaleMode.Dpi;
            this.ClientSize = new Size(500, 340);
            this.BackColor = Color.FromArgb(245, 248, 252);
            this.Font = new Font("Segoe UI", 9.5f, FontStyle.Regular);

            var accentBar = new Panel
            {
                Dock = DockStyle.Top,
                Height = 4,
                BackColor = Color.FromArgb(6, 93, 206)
            };

            headerPanel = new Panel
            {
                Dock = DockStyle.Top,
                Height = 82,
                BackColor = Color.White,
                Padding = new Padding(22, 16, 22, 12)
            };
            headerPanel.Paint += delegate(object s, PaintEventArgs e)
            {
                using (var pen = new Pen(Color.FromArgb(220, 228, 237), 1))
                    e.Graphics.DrawLine(pen, 0, headerPanel.Height - 1, headerPanel.Width, headerPanel.Height - 1);
            };

            logoBox = new PictureBox
            {
                Location = new Point(22, 17),
                Size = new Size(48, 48),
                SizeMode = PictureBoxSizeMode.Zoom,
                BackColor = Color.Transparent
            };
            if (appIcon != null)
            {
                using (var sized = new Icon(appIcon, 64, 64))
                    logoBox.Image = sized.ToBitmap();
            }

            headerTitle = new Label
            {
                Location = new Point(82, 17),
                Size = new Size(396, 28),
                Font = new Font("Segoe UI Semibold", 13.5f, FontStyle.Bold),
                ForeColor = Color.FromArgb(24, 34, 48),
                Text = "FabricMirror Setup"
            };
            headerSubtitle = new Label
            {
                Location = new Point(83, 45),
                Size = new Size(396, 20),
                Font = new Font("Segoe UI", 9.25f),
                ForeColor = Color.FromArgb(80, 96, 119),
                Text = "iPhone and iPad USB screen & audio mirroring"
            };
            headerPanel.Controls.AddRange(new Control[] { logoBox, headerTitle, headerSubtitle });

            footerPanel = new Panel
            {
                Dock = DockStyle.Bottom,
                Height = 58,
                BackColor = Color.FromArgb(245, 248, 252)
            };
            footerPanel.Paint += delegate(object s, PaintEventArgs e)
            {
                using (var pen = new Pen(Color.FromArgb(220, 228, 237), 1))
                    e.Graphics.DrawLine(pen, 0, 0, footerPanel.Width, 0);
            };

            primaryButton = new Button
            {
                Location = new Point(368, 13),
                Size = new Size(110, 32),
                FlatStyle = FlatStyle.System,
                Font = new Font("Segoe UI Semibold", 9.5f),
                Text = "Install"
            };
            primaryButton.Click += OnPrimaryClick;

            secondaryButton = new Button
            {
                Location = new Point(268, 13),
                Size = new Size(92, 32),
                FlatStyle = FlatStyle.System,
                Text = "Cancel"
            };
            secondaryButton.Click += delegate { if (!working) { this.ExitCode = stepState == 3 ? 1 : 0; this.Close(); } };

            footerPanel.Controls.AddRange(new Control[] { secondaryButton, primaryButton });

            bodyPanel = new Panel
            {
                Dock = DockStyle.Fill,
                Padding = new Padding(24, 18, 24, 14),
                BackColor = Color.White
            };

            statusHeading = new Label
            {
                Location = new Point(24, 18),
                Size = new Size(452, 26),
                Font = new Font("Segoe UI Semibold", 11f, FontStyle.Bold),
                ForeColor = Color.FromArgb(24, 34, 48)
            };

            statusDetail = new Label
            {
                Location = new Point(24, 48),
                Size = new Size(452, 92),
                Font = new Font("Segoe UI", 9.25f),
                ForeColor = Color.FromArgb(62, 76, 98)
            };

            progressBar = new ProgressBar
            {
                Location = new Point(24, 128),
                Size = new Size(452, 16),
                Style = ProgressBarStyle.Marquee,
                MarqueeAnimationSpeed = 28,
                Visible = false
            };

            checkAppleDevices = new CheckBox
            {
                Location = new Point(24, 134),
                Size = new Size(452, 24),
                Checked = true,
                ForeColor = Color.FromArgb(24, 34, 48),
                Text = "Install Apple Devices automatically if missing (needed once for Trust)"
            };

            checkDesktopShortcut = new CheckBox
            {
                Location = new Point(24, 160),
                Size = new Size(452, 24),
                Checked = true,
                ForeColor = Color.FromArgb(24, 34, 48),
                Text = "Create a FabricMirror shortcut on the Desktop"
            };

            checkLaunchApp = new CheckBox
            {
                Location = new Point(24, 146),
                Size = new Size(452, 24),
                Checked = true,
                Visible = false,
                ForeColor = Color.FromArgb(24, 34, 48),
                Text = "Open FabricMirror right away"
            };

            storeLink = new LinkLabel
            {
                Location = new Point(24, 174),
                Size = new Size(452, 20),
                Visible = false,
                Text = "Need Apple Devices? Open Microsoft Store listing"
            };
            storeLink.LinkClicked += delegate
            {
                try
                {
                    Process.Start(new ProcessStartInfo("ms-windows-store://pdp/?ProductId=9NP83LWLPZ9K") { UseShellExecute = true });
                }
                catch
                {
                    Process.Start(new ProcessStartInfo("https://apps.microsoft.com/detail/9NP83LWLPZ9K") { UseShellExecute = true });
                }
            };

            bodyPanel.Controls.AddRange(new Control[]
            {
                statusHeading, statusDetail, progressBar,
                checkAppleDevices, checkDesktopShortcut, checkLaunchApp, storeLink
            });

            this.Controls.AddRange(new Control[] { bodyPanel, footerPanel, headerPanel, accentBar });
            this.AcceptButton = primaryButton;
            this.CancelButton = secondaryButton;
            this.FormClosing += delegate(object s, FormClosingEventArgs e)
            {
                if (working)
                    e.Cancel = true;
            };

            ShowWelcome();
        }

        protected override void Dispose(bool disposing)
        {
            if (disposing)
            {
                if (logoBox.Image != null) logoBox.Image.Dispose();
                if (appIcon != null) appIcon.Dispose();
            }
            base.Dispose(disposing);
        }

        private static Icon LoadOwnIcon()
        {
            try
            {
                return Icon.ExtractAssociatedIcon(Application.ExecutablePath);
            }
            catch
            {
                return null;
            }
        }

        private void ShowWelcome()
        {
            stepState = 0;
            working = false;
            headerSubtitle.Text = "Simple Windows x64 installer";
            statusHeading.Text = "Ready to install FabricMirror";
            statusDetail.Text =
                "Setup will extract the app to your user folder and ask Windows permission once " +
                "to prepare local USB drivers for iPhone and iPad.\n\n" +
                "No terminal windows will open during installation.";
            progressBar.Visible = false;
            checkAppleDevices.Visible = true;
            checkDesktopShortcut.Visible = true;
            checkLaunchApp.Visible = false;
            storeLink.Visible = false;
            primaryButton.Text = "Install";
            primaryButton.Enabled = true;
            secondaryButton.Text = "Cancel";
            secondaryButton.Visible = true;
            secondaryButton.Enabled = true;
        }

        private void OnPrimaryClick(object sender, EventArgs e)
        {
            if (stepState == 0 || stepState == 3)
            {
                StartInstall();
            }
            else if (stepState == 2)
            {
                if (checkLaunchApp.Checked)
                {
                    string app = Path.Combine(installDir, "FabricMirror.exe");
                    if (File.Exists(app))
                    {
                        Process.Start(new ProcessStartInfo(app, "--start-wired")
                        {
                            WorkingDirectory = installDir,
                            UseShellExecute = true
                        });
                    }
                }
                this.ExitCode = 0;
                this.Close();
            }
        }

        private void SetProgress(string heading, string detail)
        {
            if (this.IsDisposed) return;
            if (this.InvokeRequired)
            {
                this.BeginInvoke(new Action(delegate { SetProgress(heading, detail); }));
                return;
            }
            headerSubtitle.Text = "Installing FabricMirror...";
            statusHeading.Text = heading;
            statusDetail.Text = detail;
        }

        private void StartInstall()
        {
            stepState = 1;
            working = true;
            showStoreLink = false;
            progressBar.Visible = true;
            checkAppleDevices.Visible = false;
            checkDesktopShortcut.Visible = false;
            checkLaunchApp.Visible = false;
            storeLink.Visible = false;
            primaryButton.Enabled = false;
            secondaryButton.Enabled = false;

            bool wantAppleDevices = checkAppleDevices.Checked;
            bool wantDesktopShortcut = checkDesktopShortcut.Checked;

            var thread = new Thread(delegate()
            {
                try
                {
                    SetProgress("Installing FabricMirror files...",
                        "Copying app, video decoder runtime (libusb0.dll), and local driver tools.");
                    Directory.CreateDirectory(installDir);
                    Extract(installDir);

                    SetProgress("Creating shortcuts...",
                        "Adding FabricMirror with its icon to your Windows shortcuts.");
                    CreateShortcut(Path.Combine(installDir, "FabricMirror.exe"), true, wantDesktopShortcut);

                    SetProgress("Configuring iPhone & iPad USB support...",
                        "Respond Yes to the Windows FabricMirror Setup prompt so local USB driver catalogs can be trusted.");
                    LocalTestingSetup.InvokeHiddenElevatedStageDrivers(installDir);

                    if (wantAppleDevices)
                    {
                        SetProgress("Checking Apple Devices for iPhone Trust...",
                            "Checking whether Apple Devices is already available on this PC (hidden Store install if missing).");
                        if (!LocalTestingSetup.EnsureAppleDevicesInstalledSilently())
                            showStoreLink = true;
                    }

                    this.BeginInvoke(new Action(ShowFinished));
                }
                catch (Exception error)
                {
                    string friendly = error.Message;
                    this.BeginInvoke(new Action(delegate { ShowError(friendly); }));
                }
            });
            thread.IsBackground = true;
            thread.Start();
        }

        private void ShowFinished()
        {
            stepState = 2;
            working = false;
            progressBar.Visible = false;
            headerSubtitle.Text = "Installation complete";
            statusHeading.Text = "FabricMirror is ready";
            statusDetail.Text =
                "1. Connect and unlock your iPhone or iPad using a USB data cable.\n" +
                "2. If prompted on the phone/iPad, tap Trust This Computer.\n" +
                "3. When FabricMirror prompts to switch to the Dock driver, click OK.";
            checkLaunchApp.Visible = true;
            storeLink.Visible = showStoreLink;
            primaryButton.Text = "Finish";
            primaryButton.Enabled = true;
            secondaryButton.Visible = false;
            this.ExitCode = 0;
        }

        private void ShowError(string message)
        {
            stepState = 3;
            working = false;
            progressBar.Visible = false;
            headerSubtitle.Text = "Setup could not finish";
            statusHeading.Text = "Action needed to finish setup";
            statusDetail.Text = message;
            checkLaunchApp.Visible = false;
            storeLink.Visible = false;
            primaryButton.Text = "Retry";
            primaryButton.Enabled = true;
            secondaryButton.Text = "Close";
            secondaryButton.Visible = true;
            secondaryButton.Enabled = true;
            this.ExitCode = 1;
        }
    }

    internal static class LocalTestingSetup
    {
        private static readonly string[] DefaultPids = new[] { "12A8", "12AB" };
        private static readonly HashSet<string> ExcludedNonBootPids = new HashSet<string>(StringComparer.OrdinalIgnoreCase)
        {
            "1222", "1227", "1280", "1281", "1282", "1283"
        };

        public static void InvokeHiddenElevatedStageDrivers(string installDir)
        {
            string resultFile = Path.Combine(Path.GetTempPath(), "FabricMirror-stage-" + Guid.NewGuid().ToString("N") + ".txt");
            try
            {
                var info = new ProcessStartInfo(Application.ExecutablePath,
                    string.Format("--stage-drivers \"{0}\" \"{1}\"", installDir, resultFile))
                {
                    UseShellExecute = true,
                    Verb = "runas",
                    WindowStyle = ProcessWindowStyle.Hidden
                };

                Process process;
                try
                {
                    process = Process.Start(info);
                }
                catch (Win32Exception ex)
                {
                    if (ex.NativeErrorCode == 1223)
                        throw new InvalidOperationException("Windows administrator permission was canceled. Click Retry and choose Yes on the FabricMirror Setup prompt.");
                    throw new InvalidOperationException("Could not start elevated driver setup: " + ex.Message);
                }

                using (process)
                {
                    if (process == null)
                        throw new InvalidOperationException("Windows did not start elevated driver setup.");
                    process.WaitForExit();
                    if (process.ExitCode != 0)
                    {
                        string detail = File.Exists(resultFile) ? File.ReadAllText(resultFile, Encoding.UTF8).Trim() : "";
                        if (string.IsNullOrEmpty(detail))
                            detail = "Local USB driver staging returned exit code " + process.ExitCode + ".";
                        throw new InvalidOperationException(detail);
                    }
                }
            }
            finally
            {
                try { if (File.Exists(resultFile)) File.Delete(resultFile); } catch { }
            }
        }

        public static int RunElevatedCli(string[] args)
        {
            string installDir = Path.GetFullPath(args[1]);
            string resultFile = args.Length >= 3 ? args[2] : null;
            try
            {
                StageAllDrivers(installDir);
                return 0;
            }
            catch (Exception ex)
            {
                if (!string.IsNullOrEmpty(resultFile))
                {
                    try { File.WriteAllText(resultFile, ex.Message, Encoding.UTF8); } catch { }
                }
                return 1;
            }
        }

        private static void StageAllDrivers(string installDir)
        {
            var principal = new WindowsPrincipal(WindowsIdentity.GetCurrent());
            if (!principal.IsInRole(WindowsBuiltInRole.Administrator))
                throw new InvalidOperationException("Administrator permission is required to trust local test driver catalogs.");

            string wdiSimple = Path.Combine(installDir, "wdi-simple.exe");
            if (!File.Exists(wdiSimple))
                throw new FileNotFoundException("The local driver catalog generator (wdi-simple.exe) is missing from " + installDir);

            string packageRoot = Path.Combine(
                Environment.GetFolderPath(Environment.SpecialFolder.CommonApplicationData),
                "FabricMirrorDriverPackages");
            Directory.CreateDirectory(packageRoot);
            ApplyProtectedRootAcl(packageRoot);

            var pids = new SortedSet<string>(DefaultPids, StringComparer.OrdinalIgnoreCase);
            foreach (string detected in DetectConnectedAppleParentPids())
                pids.Add(detected);

            string sampleDll = null;
            foreach (string pid in pids)
            {
                string dll = EnsurePidPackage(packageRoot, wdiSimple, pid);
                if (sampleDll == null && !string.IsNullOrEmpty(dll))
                    sampleDll = dll;
            }

            if (!string.IsNullOrEmpty(sampleDll) && File.Exists(Path.Combine(installDir, "FabricMirror.exe")))
                EnsureMatchingDll(sampleDll, Path.Combine(installDir, "libusb0.dll"));
        }

        private static string EnsurePidPackage(string packageRoot, string wdiSimple, string pidHex)
        {
            string pidDir = Path.Combine(packageRoot, pidHex);
            string existingDll = TryGetValidExistingDll(pidDir, pidHex);
            if (!string.IsNullOrEmpty(existingDll))
                return existingDll;

            string stageDir = Path.Combine(packageRoot, "_staging_" + pidHex + "_" + Guid.NewGuid().ToString("N"));
            string backupDir = Path.Combine(packageRoot, "_backup_" + pidHex + "_" + Guid.NewGuid().ToString("N"));
            Directory.CreateDirectory(stageDir);
            try
            {
                string infName = "FabricMirrorDock_" + pidHex + ".inf";
                string catName = "FabricMirrorDock_" + pidHex + ".cat";
                string deviceName = pidHex == "12A8"
                    ? "FabricMirror iPhone USB Dock"
                    : pidHex == "12AB"
                        ? "FabricMirror iPad USB Dock"
                        : "FabricMirror Apple Mobile USB Dock (" + pidHex + ")";

                string arguments = string.Format(
                    "-x -l 0 -v 0x05AC -p 0x{0} -m \"Apple Inc.\" -n \"{1}\" -f \"{2}\" -d \"{3}\"",
                    pidHex, deviceName, infName, stageDir);

                var start = new ProcessStartInfo(wdiSimple, arguments)
                {
                    UseShellExecute = false,
                    CreateNoWindow = true,
                    RedirectStandardOutput = true,
                    RedirectStandardError = true
                };
                string combinedOut;
                int exitCode;
                using (var proc = Process.Start(start))
                {
                    string stdout = proc.StandardOutput.ReadToEnd();
                    string stderr = proc.StandardError.ReadToEnd();
                    proc.WaitForExit();
                    exitCode = proc.ExitCode;
                    combinedOut = (stdout + "\n" + stderr).Trim();
                }

                if (exitCode != 0)
                    throw new InvalidOperationException("Failed to prepare USB driver catalog for 05AC:" + pidHex + " (exit " + exitCode + "). " + combinedOut);

                string stageInf = Path.Combine(stageDir, infName);
                string stageCat = Path.Combine(stageDir, catName);
                string stageSys = Path.Combine(stageDir, "amd64\\libusb0.sys");
                string stageDll = Path.Combine(stageDir, "amd64\\libusb0.dll");
                if (!File.Exists(stageInf) || !File.Exists(stageCat) || !File.Exists(stageSys) || !File.Exists(stageDll))
                    throw new InvalidOperationException("Generated USB driver package for 05AC:" + pidHex + " is incomplete.");

                if (Directory.Exists(pidDir))
                    Directory.Move(pidDir, backupDir);
                Directory.Move(stageDir, pidDir);
                ResetInheritanceRecursively(pidDir);

                string finalInf = Path.Combine(pidDir, infName);
                VerifyInfTrusted(finalInf);

                if (Directory.Exists(backupDir))
                    Directory.Delete(backupDir, true);

                return Path.Combine(pidDir, "amd64\\libusb0.dll");
            }
            catch
            {
                try
                {
                    if (Directory.Exists(backupDir) && !Directory.Exists(pidDir))
                        Directory.Move(backupDir, pidDir);
                }
                catch { }
                throw;
            }
            finally
            {
                try { if (Directory.Exists(stageDir)) Directory.Delete(stageDir, true); } catch { }
            }
        }

        private static string TryGetValidExistingDll(string pidDir, string pidHex)
        {
            if (!Directory.Exists(pidDir)) return null;
            string[] infs = Directory.GetFiles(pidDir, "*.inf", SearchOption.TopDirectoryOnly);
            if (infs.Length != 1) return null;

            string inf = infs[0];
            string cat = Path.Combine(pidDir, Path.GetFileNameWithoutExtension(inf) + ".cat");
            string sys = Path.Combine(pidDir, "amd64\\libusb0.sys");
            string dll = Path.Combine(pidDir, "amd64\\libusb0.dll");
            if (!File.Exists(cat) || !File.Exists(sys) || !File.Exists(dll))
                return null;

            string infText = File.ReadAllText(inf);
            if (!Regex.IsMatch(infText, "(?m)^Provider\\s*=\\s*\"libusb-win32\"\\r?$")
                || infText.IndexOf("VID_05AC&PID_" + pidHex, StringComparison.OrdinalIgnoreCase) < 0)
                return null;

            try
            {
                VerifyInfTrusted(inf);
                return dll;
            }
            catch
            {
                return null;
            }
        }

        private static void ApplyProtectedRootAcl(string path)
        {
            var acl = new DirectorySecurity();
            acl.SetAccessRuleProtection(true, false);
            var inherit = InheritanceFlags.ContainerInherit | InheritanceFlags.ObjectInherit;
            acl.AddAccessRule(new FileSystemAccessRule(new SecurityIdentifier("S-1-5-18"),
                FileSystemRights.FullControl, inherit, PropagationFlags.None, AccessControlType.Allow));
            acl.AddAccessRule(new FileSystemAccessRule(new SecurityIdentifier("S-1-5-32-544"),
                FileSystemRights.FullControl, inherit, PropagationFlags.None, AccessControlType.Allow));
            acl.AddAccessRule(new FileSystemAccessRule(new SecurityIdentifier("S-1-5-32-545"),
                FileSystemRights.ReadAndExecute, inherit, PropagationFlags.None, AccessControlType.Allow));
            Directory.SetAccessControl(path, acl);
        }

        private static void ResetInheritanceRecursively(string dir)
        {
            var start = new ProcessStartInfo("icacls.exe", "\"" + dir + "\" /reset /T /C /Q")
            {
                UseShellExecute = false,
                CreateNoWindow = true
            };
            using (var proc = Process.Start(start))
            {
                proc.WaitForExit();
            }
        }

        private static void EnsureMatchingDll(string sourceDll, string destDll)
        {
            if (File.Exists(destDll) && FileSha256(sourceDll) == FileSha256(destDll))
                return;
            try
            {
                File.Copy(sourceDll, destDll, true);
            }
            catch (IOException ex)
            {
                throw new IOException("Could not update libusb0.dll (" + ex.Message + "). Close FabricMirror and click Retry.", ex);
            }
        }

        private static string FileSha256(string path)
        {
            using (var sha = SHA256.Create())
            using (var stream = File.OpenRead(path))
                return BitConverter.ToString(sha.ComputeHash(stream));
        }

        public static bool EnsureAppleDevicesInstalledSilently()
        {
            if (IsAppleDevicesInstalled())
                return true;

            string winget = Path.Combine(
                Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData),
                "Microsoft\\WindowsApps\\winget.exe");
            if (!File.Exists(winget))
                return false;

            try
            {
                var start = new ProcessStartInfo(winget,
                    "install --id 9NP83LWLPZ9K --exact --source msstore --silent --disable-interactivity --accept-source-agreements --accept-package-agreements")
                {
                    UseShellExecute = false,
                    CreateNoWindow = true
                };
                using (var proc = Process.Start(start))
                {
                    if (proc == null) return false;
                    proc.WaitForExit(180000);
                }
            }
            catch
            {
                return false;
            }

            for (int i = 0; i < 6; i++)
            {
                if (IsAppleDevicesInstalled())
                    return true;
                Thread.Sleep(500);
            }
            return false;
        }

        private static bool IsAppleDevicesInstalled()
        {
            const string familyPrefix = "AppleInc.AppleDevices_";
            string userKeyPath = @"Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppModel\Repository\Packages";
            using (var key = Registry.CurrentUser.OpenSubKey(userKeyPath))
            {
                if (key != null)
                {
                    foreach (string name in key.GetSubKeyNames())
                    {
                        if (name.StartsWith(familyPrefix, StringComparison.OrdinalIgnoreCase))
                            return true;
                    }
                }
            }
            return false;
        }

        [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
        private struct SP_INF_SIGNER_INFO_V2_W
        {
            public uint cbSize;
            [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 260)] public string CatalogFile;
            [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 260)] public string DigitalSigner;
            [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 260)] public string DigitalSignerVersion;
            public uint SignerScore;
        }

        [StructLayout(LayoutKind.Sequential)]
        private struct SP_DEVINFO_DATA
        {
            public uint cbSize;
            public Guid ClassGuid;
            public uint DevInst;
            public IntPtr Reserved;
        }

        [DllImport("setupapi.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        private static extern bool SetupVerifyInfFileW(string InfName, IntPtr AltPlatformInfo, ref SP_INF_SIGNER_INFO_V2_W InfSignerInfo);

        [DllImport("setupapi.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        private static extern IntPtr SetupDiGetClassDevsW(IntPtr ClassGuid, string Enumerator, IntPtr hwndParent, uint Flags);

        [DllImport("setupapi.dll", SetLastError = true)]
        private static extern bool SetupDiEnumDeviceInfo(IntPtr DeviceInfoSet, uint MemberIndex, ref SP_DEVINFO_DATA DeviceInfoData);

        [DllImport("setupapi.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        private static extern bool SetupDiGetDeviceInstanceIdW(IntPtr DeviceInfoSet, ref SP_DEVINFO_DATA DeviceInfoData,
            StringBuilder DeviceInstanceId, uint DeviceInstanceIdSize, out uint RequiredSize);

        [DllImport("setupapi.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        private static extern bool SetupDiGetDeviceRegistryPropertyW(IntPtr DeviceInfoSet, ref SP_DEVINFO_DATA DeviceInfoData,
            uint Property, out uint PropertyRegDataType, byte[] PropertyBuffer, uint PropertyBufferSize, out uint RequiredSize);

        [DllImport("setupapi.dll", SetLastError = true)]
        private static extern bool SetupDiDestroyDeviceInfoList(IntPtr DeviceInfoSet);

        private static void VerifyInfTrusted(string infPath)
        {
            var info = new SP_INF_SIGNER_INFO_V2_W();
            info.cbSize = (uint)Marshal.SizeOf(typeof(SP_INF_SIGNER_INFO_V2_W));
            bool ok = SetupVerifyInfFileW(infPath, IntPtr.Zero, ref info);
            int err = Marshal.GetLastWin32Error();
            if (!ok && err != unchecked((int)0xE0000241))
                throw new InvalidOperationException(string.Format("Windows could not verify {0} (error 0x{1:X8}).", Path.GetFileName(infPath), err));
            if (string.IsNullOrEmpty(info.DigitalSigner))
                throw new InvalidOperationException("Generated driver catalog reported no trusted signer for " + Path.GetFileName(infPath));
        }

        private static IEnumerable<string> DetectConnectedAppleParentPids()
        {
            var found = new SortedSet<string>(StringComparer.OrdinalIgnoreCase);
            IntPtr set = SetupDiGetClassDevsW(IntPtr.Zero, "USB", IntPtr.Zero, 0x02 | 0x04);
            if (set == IntPtr.Zero || set == new IntPtr(-1))
                return found;
            try
            {
                var pattern = new Regex(@"^USB\\VID_05AC&PID_([0-9A-Fa-f]{4})\\[^\\]+$", RegexOptions.IgnoreCase);
                uint index = 0;
                while (true)
                {
                    var dev = new SP_DEVINFO_DATA { cbSize = (uint)Marshal.SizeOf(typeof(SP_DEVINFO_DATA)) };
                    if (!SetupDiEnumDeviceInfo(set, index++, ref dev))
                        break;
                    var sb = new StringBuilder(260);
                    uint req;
                    if (!SetupDiGetDeviceInstanceIdW(set, ref dev, sb, (uint)sb.Capacity, out req))
                        continue;
                    Match m = pattern.Match(sb.ToString());
                    if (!m.Success) continue;
                    string pidHex = m.Groups[1].Value.ToUpperInvariant();
                    if (ExcludedNonBootPids.Contains(pidHex)) continue;
                    string svc = ReadDeviceStringProperty(set, ref dev, 4); // SPDRP_SERVICE
                    if (string.IsNullOrEmpty(svc)
                        || string.Equals(svc, "usbccgp", StringComparison.OrdinalIgnoreCase)
                        || string.Equals(svc, "libusb0", StringComparison.OrdinalIgnoreCase)
                        || string.Equals(svc, "libusbk", StringComparison.OrdinalIgnoreCase))
                    {
                        found.Add(pidHex);
                    }
                }
            }
            finally
            {
                SetupDiDestroyDeviceInfoList(set);
            }
            return found;
        }

        private static string ReadDeviceStringProperty(IntPtr set, ref SP_DEVINFO_DATA dev, uint property)
        {
            byte[] buf = new byte[512];
            uint regType, req;
            if (!SetupDiGetDeviceRegistryPropertyW(set, ref dev, property, out regType, buf, (uint)buf.Length, out req))
                return null;
            int len = Math.Min((int)req, buf.Length);
            string s = Encoding.Unicode.GetString(buf, 0, len);
            int nul = s.IndexOf('\0');
            return nul >= 0 ? s.Substring(0, nul).Trim() : s.Trim();
        }
    }
#endif
}
