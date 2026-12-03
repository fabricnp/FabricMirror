using System;
using System.Diagnostics;
using System.IO;
using System.IO.Compression;
using System.Reflection;
using System.Runtime.InteropServices;
using System.Windows.Forms;

[assembly: AssemblyTitle("FabricMirror Setup")]
[assembly: AssemblyProduct("FabricMirror")]
#if WITH_SIGNED_DOCK
[assembly: AssemblyDescription("FabricMirror wired mirroring installer for Windows x64")]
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
                throw new InvalidOperationException("FabricMirror requires 64-bit Windows.");

#if INSTALLER_SMOKE_TEST
            if (args.Length != 1)
                throw new ArgumentException("A temporary test destination is required.");
            string directory = Path.GetFullPath(args[0]);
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
#endif
            Directory.CreateDirectory(directory);
            Extract(directory);
#if !INSTALLER_SMOKE_TEST
            string app = Path.Combine(directory, "FabricMirror.exe");
            CreateShortcut(app);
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
#endif
            return 0;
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

    private static void Extract(string directory)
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
                    throw new IOException("Could not update " + entry.Name + ". Close FabricMirror and run setup again.", error);
                }
                finally
                {
                    if (File.Exists(temporary))
                        File.Delete(temporary);
                }
            }
        }
    }

    private static void CreateShortcut(string app)
    {
        string programs = Environment.GetFolderPath(Environment.SpecialFolder.Programs);
        Directory.CreateDirectory(programs);
        object shell = Activator.CreateInstance(Type.GetTypeFromProgID("WScript.Shell", true));
        object shortcut = null;
        try
        {
            shortcut = ((dynamic)shell).CreateShortcut(Path.Combine(programs, "FabricMirror.lnk"));
            dynamic link = shortcut;
            link.TargetPath = app;
            link.WorkingDirectory = Path.GetDirectoryName(app);
            link.IconLocation = app + ",0";
            link.Description = "Mirror a wired iPhone or iPad";
            link.Save();
        }
        finally
        {
            if (shortcut != null) Marshal.FinalReleaseComObject(shortcut);
            Marshal.FinalReleaseComObject(shell);
        }
    }
}
