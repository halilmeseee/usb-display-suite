// USB Display Suite installer / uninstaller (WinForms, .NET Framework 4.x, C# 5).
//
// Built by scripts/package-release.ps1 with the .NET Framework csc.exe that ships with Windows,
// twice from this one file:
//   UsbDisplay-Uninstall.exe  no payload; copied into the install folder, runs "/uninstall".
//   UsbDisplay-Setup.exe      same code + embedded "payload.zip" (app\ and vdd\ folders).
//
// Setup, all without driver UI or console windows:
//   0. GPL: the bundled FFmpeg DLLs come with FFmpeg-LICENSE.txt and FFmpeg-SOURCE.txt (exact
//      version BuildInfo.FfmpegVersion, source BuildInfo.FfmpegSourceUrl, build scripts
//      BuildInfo.FfmpegBuildUrl); the window links the source, the uninstall entry names it.
//   1. Copies UsbDisplay.exe (control panel) + ud-host + FFmpeg DLLs + APK to the chosen folder,
//      Start menu / desktop shortcuts to UsbDisplay.exe,
//      "Apps & features" uninstall entry.
//   2. VDD settings folder (VDDPATH or C:\VirtualDisplayDriver): BUILTIN\Users Modify, default
//      vdd_settings.xml with high-resolution presets, "ud-host --vdd-preset" for existing files.
//   3. Virtual Display Driver (signed, bundled): pnputil /add-driver + Root\MttVDD device node
//      through SetupAPI (what devcon does), left disabled: UsbDisplay.exe enables it while sharing.
//   4. VB-Audio Virtual Cable: official download, Authenticode check, silent setup.
//   5. adb: official platform-tools download when adb is not found.
//   6. Optional: "adb install -r" of the APK on a connected, authorized tablet.
//
// Command line: /S (silent) /D=<dir> /NOVDD /NOAUDIO /NOAPK /NODESKTOP
//               /uninstall [/S] [/REMOVEDRIVER]
using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Drawing;
using System.IO;
using System.IO.Compression;
using System.Linq;
using System.Net;
using System.Reflection;
using System.Runtime.InteropServices;
using System.Security.AccessControl;
using System.Security.Cryptography.X509Certificates;
using System.Security.Principal;
using System.Text;
using System.Threading;
using System.Windows.Forms;
using Microsoft.Win32;
using UsbDisplay.Common;

namespace UsbDisplaySetup
{
    static class Product
    {
        public const string Name = "USB Display Suite";
        public const string Publisher = "usb-display-suite contributors";
        public const string UninstallKey = @"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\UsbDisplaySuite";
        public const string HostExe = "ud-host.exe";
        // Desktop control panel (gui\UsbDisplay.cs): what the shortcuts start.
        public const string GuiExe = "UsbDisplay.exe";
        public const string UninstallExe = "UsbDisplay-Uninstall.exe";
        public const string ApkName = "UsbDisplay-Android.apk";
        public const string AndroidPackage = "com.halil.usbdisplay";
        public const string VddHardwareId = VddController.HardwareId;
        public const string VddSettingsKey = @"SOFTWARE\MikeTheTech\VirtualDisplayDriver";
        public const string VddDefaultDir = @"C:\VirtualDisplayDriver";
        public const string VddPresets = "1920x1080@60,1920x1080@120,2560x1600@120,2800x1752@120";
        public const string VBCableUrl = "https://download.vb-audio.com/Download_CABLE/VBCABLE_Driver_Pack45.zip";
        public const string PlatformToolsUrl = "https://dl.google.com/android/repository/platform-tools-latest-windows.zip";
        public const string ShortcutName = "USB Display.lnk";
    }

    class Options
    {
        public bool Silent, Uninstall, RemoveDriver;
        public bool Vdd = true, Audio = true, Apk = true, Desktop = true, Adb = true;
        public string Dir;

        public static Options Parse(string[] args)
        {
            var o = new Options();
            foreach (var a in args)
            {
                var u = a.ToUpperInvariant();
                if (u == "/S" || u == "/SILENT") o.Silent = true;
                else if (u == "/UNINSTALL") o.Uninstall = true;
                else if (u == "/REMOVEDRIVER") o.RemoveDriver = true;
                else if (u == "/NOVDD") o.Vdd = false;
                else if (u == "/NOAUDIO") o.Audio = false;
                else if (u == "/NOAPK") o.Apk = false;
                else if (u == "/NODESKTOP") o.Desktop = false;
                else if (u == "/NOADB") o.Adb = false;
                else if (u.StartsWith("/D=")) o.Dir = a.Substring(3).Trim('"');
            }
            return o;
        }
    }

    static class Program
    {
        public static readonly string LogPath = Path.Combine(Path.GetTempPath(), "UsbDisplay-Setup.log");

        [STAThread]
        static int Main(string[] args)
        {
            var opts = Options.Parse(args);
            var payload = Payload.Open() != null;
            if (!payload) opts.Uninstall = true;   // the payload-less build is the uninstaller
            if (!IsAdmin())
            {
                Fail(opts, "Administrator rights are required.");
                return 740; // ERROR_ELEVATION_REQUIRED
            }
            Application.EnableVisualStyles();
            Application.SetCompatibleTextRenderingDefault(false);

            if (opts.Uninstall)
            {
                if (!opts.Silent)
                {
                    var r = MessageBox.Show("Remove " + Product.Name + " from this PC?", Product.Name,
                        MessageBoxButtons.YesNo, MessageBoxIcon.Question);
                    if (r != DialogResult.Yes) return 1602; // ERROR_INSTALL_USEREXIT
                    opts.RemoveDriver = MessageBox.Show(
                        "Also remove the Virtual Display Driver (virtual monitor)?\n\n" +
                        "Choose No if other apps use it.", Product.Name,
                        MessageBoxButtons.YesNo, MessageBoxIcon.Question) == DialogResult.Yes;
                }
                var log = new Log(null);
                try { return Uninstaller.Run(opts, log); }
                catch (Exception e) { log.Write("ERROR: " + e.Message); Fail(opts, e.Message); return 1603; }
            }

            if (opts.Dir == null) opts.Dir = Installer.DefaultDir();
            if (opts.Silent)
            {
                var log = new Log(null);
                try { return Installer.Run(opts, log, null); }
                catch (Exception e) { log.Write("ERROR: " + e.ToString()); return 1603; }
            }
            var form = new SetupForm(opts);
            Application.Run(form);
            return form.ExitCode;
        }

        static bool IsAdmin()
        {
            return new WindowsPrincipal(WindowsIdentity.GetCurrent()).IsInRole(WindowsBuiltInRole.Administrator);
        }

        static void Fail(Options o, string message)
        {
            try { File.AppendAllText(LogPath, "ERROR: " + message + Environment.NewLine); } catch { }
            if (!o.Silent) MessageBox.Show(message, Product.Name, MessageBoxButtons.OK, MessageBoxIcon.Error);
        }
    }

    class Log
    {
        readonly Action<string> sink;
        public Log(Action<string> sink) { this.sink = sink; }

        public void Write(string line)
        {
            try { File.AppendAllText(Program.LogPath, DateTime.Now.ToString("HH:mm:ss ") + line + Environment.NewLine); }
            catch { }
            if (sink != null) sink(line);
        }
    }

    // ------------------------------------------------------------------------------------------
    // Embedded payload
    // ------------------------------------------------------------------------------------------
    static class Payload
    {
        public static Stream Open()
        {
            return Assembly.GetExecutingAssembly().GetManifestResourceStream("payload.zip");
        }

        // Extracts entries under prefix ("app/", "vdd/") into dir; returns the files written.
        public static List<string> Extract(string prefix, string dir)
        {
            var written = new List<string>();
            using (var s = Open())
            using (var zip = new ZipArchive(s, ZipArchiveMode.Read))
            {
                foreach (var e in zip.Entries)
                {
                    if (!e.FullName.StartsWith(prefix, StringComparison.OrdinalIgnoreCase) || e.Name.Length == 0) continue;
                    var rel = e.FullName.Substring(prefix.Length).Replace('/', '\\');
                    var dest = Path.GetFullPath(Path.Combine(dir, rel));
                    if (!dest.StartsWith(Path.GetFullPath(dir), StringComparison.OrdinalIgnoreCase))
                        throw new InvalidDataException("Bad payload path: " + e.FullName);
                    Directory.CreateDirectory(Path.GetDirectoryName(dest));
                    e.ExtractToFile(dest, true);
                    written.Add(dest);
                }
            }
            return written;
        }
    }

    // ------------------------------------------------------------------------------------------
    // Helpers: processes, downloads, signatures, shortcuts
    // ------------------------------------------------------------------------------------------
    static class Util
    {
        // ProcessRunner + the output lines in the setup log.
        public static int Run(string exe, string args, Log log, out string output, int timeoutMs = 300000)
        {
            int rc = ProcessRunner.Run(exe, args, timeoutMs, out output);
            if (log != null && output.Length > 0)
                foreach (var line in output.Split('\n')) log.Write("    " + line.TrimEnd());
            return rc;
        }

        public static string System32(string exe)
        {
            return ProcessRunner.System32(exe);
        }

        public static void Download(string url, string file, Log log)
        {
            log.Write("Downloading " + url);
            ServicePointManager.SecurityProtocol |= (SecurityProtocolType)3072; // TLS 1.2
            using (var wc = new WebClient())
            {
                wc.Headers.Add("User-Agent", "UsbDisplay-Setup");
                wc.DownloadFile(url, file);
            }
        }

        // Valid Authenticode signature (WinVerifyTrust) by a signer whose subject matches.
        public static void RequireSignature(string file, string subjectPattern)
        {
            if (!WinTrust.Verify(file)) throw new Exception("Invalid signature: " + file);
            var subject = X509Certificate.CreateFromSignedFile(file).Subject;
            if (!System.Text.RegularExpressions.Regex.IsMatch(subject, subjectPattern,
                    System.Text.RegularExpressions.RegexOptions.IgnoreCase))
                throw new Exception("Unexpected signer '" + subject + "' for " + file);
        }

        public static void Shortcut(string lnk, string target, string args, string workDir, string description)
        {
            Directory.CreateDirectory(Path.GetDirectoryName(lnk));
            var shellType = Type.GetTypeFromProgID("WScript.Shell");
            var shell = Activator.CreateInstance(shellType);
            try
            {
                var sc = shellType.InvokeMember("CreateShortcut", BindingFlags.InvokeMethod, null, shell, new object[] { lnk });
                var t = sc.GetType();
                t.InvokeMember("TargetPath", BindingFlags.SetProperty, null, sc, new object[] { target });
                t.InvokeMember("Arguments", BindingFlags.SetProperty, null, sc, new object[] { args });
                t.InvokeMember("WorkingDirectory", BindingFlags.SetProperty, null, sc, new object[] { workDir });
                t.InvokeMember("Description", BindingFlags.SetProperty, null, sc, new object[] { description });
                t.InvokeMember("Save", BindingFlags.InvokeMethod, null, sc, null);
                Marshal.FinalReleaseComObject(sc);
            }
            finally { Marshal.FinalReleaseComObject(shell); }
        }

        public static string StartMenuDir()
        {
            return Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.CommonPrograms), Product.Name);
        }

        public static string DesktopLink()
        {
            return Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.CommonDesktopDirectory), Product.ShortcutName);
        }

        // Stops the control panel and ud-host (files get replaced / removed), then switches the
        // virtual monitor off, as the control panel itself would have when stopping.
        public static void StopHost(Log log)
        {
            foreach (var exe in new[] { Product.GuiExe, Product.HostExe })
                foreach (var p in Process.GetProcessesByName(Path.GetFileNameWithoutExtension(exe)))
                {
                    log.Write("Stopping running " + exe + " (pid " + p.Id + ")");
                    try { p.Kill(); p.WaitForExit(5000); } catch { }
                }
            DisableVdd(log);
        }

        // The virtual monitor is only on while USB Display shares; otherwise it is a ghost screen.
        public static void DisableVdd(Log log)
        {
            try
            {
                if (VddController.DisableIfEnabled())
                {
                    log.Write("    Virtual display switched off (USB Display turns it on while sharing).");
                }
            }
            catch (Exception e) { log.Write("    WARNING: " + e.Message); }
        }
    }

    static class WinTrust
    {
        static readonly Guid GenericVerifyV2 = new Guid("00AAC56B-CD44-11d0-8CC2-00C04FC295EE");

        [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
        struct FileInfo
        {
            public uint cbStruct;
            public string pcwszFilePath;
            public IntPtr hFile;
            public IntPtr pgKnownSubject;
        }

        [StructLayout(LayoutKind.Sequential)]
        struct Data
        {
            public uint cbStruct;
            public IntPtr pPolicyCallbackData, pSIPClientData;
            public uint dwUIChoice, fdwRevocationChecks, dwUnionChoice;
            public IntPtr pFile;
            public uint dwStateAction;
            public IntPtr hWVTStateData, pwszURLReference;
            public uint dwProvFlags, dwUIContext;
            public IntPtr pSignatureSettings;
        }

        [DllImport("wintrust.dll", CharSet = CharSet.Unicode)]
        static extern int WinVerifyTrust(IntPtr hwnd, [MarshalAs(UnmanagedType.LPStruct)] Guid action, ref Data data);

        public static bool Verify(string path)
        {
            var fi = new FileInfo { cbStruct = (uint)Marshal.SizeOf(typeof(FileInfo)), pcwszFilePath = path };
            var pFile = Marshal.AllocHGlobal(Marshal.SizeOf(fi));
            try
            {
                Marshal.StructureToPtr(fi, pFile, false);
                var d = new Data
                {
                    cbStruct = (uint)Marshal.SizeOf(typeof(Data)),
                    dwUIChoice = 2,          // WTD_UI_NONE
                    fdwRevocationChecks = 0, // WTD_REVOKE_NONE
                    dwUnionChoice = 1,       // WTD_CHOICE_FILE
                    pFile = pFile,
                    dwStateAction = 0,
                };
                return WinVerifyTrust(IntPtr.Zero, GenericVerifyV2, ref d) == 0;
            }
            finally
            {
                Marshal.DestroyStructure(pFile, typeof(FileInfo));
                Marshal.FreeHGlobal(pFile);
            }
        }
    }

    // ------------------------------------------------------------------------------------------
    // Install
    // ------------------------------------------------------------------------------------------
    static class Installer
    {
        public static string DefaultDir()
        {
            using (var k = Registry.LocalMachine.OpenSubKey(Product.UninstallKey))
            {
                var loc = k == null ? null : k.GetValue("InstallLocation") as string;
                if (!string.IsNullOrEmpty(loc)) return loc;
            }
            return Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.ProgramFiles), "UsbDisplay");
        }

        public static string VddSettingsDir()
        {
            using (var k = Registry.LocalMachine.OpenSubKey(Product.VddSettingsKey))
            {
                var p = k == null ? null : k.GetValue("VDDPATH") as string;
                return string.IsNullOrEmpty(p) ? Product.VddDefaultDir : p;
            }
        }

        public static bool VirtualCablePresent()
        {
            const string render = @"SOFTWARE\Microsoft\Windows\CurrentVersion\MMDevices\Audio\Render";
            const string nameKey = "{a45c254e-df1c-4efd-8020-67d146a850e0},2";
            const string ifKey = "{b3f8fa53-0004-438e-9003-51a46e139bfc},6";
            using (var root = Registry.LocalMachine.OpenSubKey(render))
            {
                if (root == null) return false;
                foreach (var id in root.GetSubKeyNames())
                {
                    using (var props = root.OpenSubKey(id + @"\Properties"))
                    {
                        if (props == null) continue;
                        var text = (props.GetValue(nameKey) as string) + " " + (props.GetValue(ifKey) as string);
                        if (System.Text.RegularExpressions.Regex.IsMatch(text, "CABLE Input|VB-Audio|USB Display Tablet",
                            System.Text.RegularExpressions.RegexOptions.IgnoreCase)) return true;
                    }
                }
            }
            return false;
        }

        public static string FindAdb(string installDir)
        {
            var candidates = new List<string>();
            if (installDir != null) candidates.Add(Path.Combine(installDir, @"platform-tools\adb.exe"));
            foreach (var dir in (Environment.GetEnvironmentVariable("PATH") ?? "").Split(';'))
                if (dir.Trim().Length > 0) candidates.Add(Path.Combine(dir.Trim(), "adb.exe"));
            var home = Environment.GetEnvironmentVariable("ANDROID_HOME");
            if (!string.IsNullOrEmpty(home)) candidates.Add(Path.Combine(home, @"platform-tools\adb.exe"));
            candidates.Add(Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData), @"Android\Sdk\platform-tools\adb.exe"));
            foreach (var c in candidates)
            {
                try { if (File.Exists(c)) return c; } catch (ArgumentException) { }
            }
            return null;
        }

        // Returns the process exit code: 0, or 3010 when Windows wants a reboot.
        public static int Run(Options o, Log log, Action<int, int> progress)
        {
            bool reboot = false;
            int step = 0, steps = 7;
            Action next = () => { step++; if (progress != null) progress(step, steps); };
            var dir = Path.GetFullPath(o.Dir);
            log.Write(Product.Name + " setup -> " + dir);

            // 1. Files
            log.Write("[1/7] Copying files");
            Util.StopHost(log);
            Directory.CreateDirectory(dir);
            Payload.Extract("app/", dir);
            // The uninstaller is the payload-less build of this program, shipped inside app/.
            var uninst = Path.Combine(dir, Product.UninstallExe);
            if (!File.Exists(uninst)) throw new InvalidDataException(Product.UninstallExe + " missing from the package");
            next();

            // 2. Shortcuts + uninstall entry
            log.Write("[2/7] Shortcuts and uninstall entry");
            var gui = Path.Combine(dir, Product.GuiExe);
            if (!File.Exists(gui)) throw new InvalidDataException(Product.GuiExe + " missing from the package");
            Util.Shortcut(Path.Combine(Util.StartMenuDir(), Product.ShortcutName), gui, "", dir, "USB Display: tablet as a second screen");
            Util.Shortcut(Path.Combine(Util.StartMenuDir(), "Uninstall USB Display.lnk"), uninst, "/uninstall", dir, "Remove USB Display Suite");
            if (o.Desktop) Util.Shortcut(Util.DesktopLink(), gui, "", dir, "USB Display: tablet as a second screen");
            WriteUninstallEntry(dir, uninst, gui);
            next();

            // 3. VDD settings folder
            if (o.Vdd)
            {
                log.Write("[3/7] Virtual display settings");
                PrepareVddSettings(dir, log);
            }
            next();

            // 4. VDD driver
            if (o.Vdd)
            {
                log.Write("[4/7] Virtual Display Driver");
                reboot |= InstallVdd(log);
            }
            next();

            // 5. VB-Cable
            if (o.Audio)
            {
                log.Write("[5/7] Tablet speaker (VB-Audio Virtual Cable)");
                if (VirtualCablePresent()) log.Write("    Already installed.");
                else
                {
                    try { InstallVBCable(log); }
                    catch (Exception e) { log.Write("    WARNING: VB-Cable not installed: " + e.Message); }
                }
            }
            next();

            // 6. adb
            var adb = FindAdb(dir);
            if (adb == null && o.Adb)
            {
                log.Write("[6/7] Android platform-tools (adb)");
                try { adb = InstallPlatformTools(dir, log); }
                catch (Exception e) { log.Write("    WARNING: adb not installed: " + e.Message); }
            }
            else if (adb != null) log.Write("[6/7] adb: " + adb);
            next();

            // 7. APK
            if (o.Apk)
            {
                log.Write("[7/7] Android app");
                var apk = Path.Combine(dir, Product.ApkName);
                if (adb == null) log.Write("    adb not available; install " + apk + " by hand.");
                else if (!File.Exists(apk)) log.Write("    " + Product.ApkName + " not in the package.");
                else InstallApk(adb, apk, log);
            }
            next();

            log.Write(reboot ? "Done. Restart Windows to finish the driver install." : "Done.");
            return reboot ? 3010 : 0;
        }

        static void WriteUninstallEntry(string dir, string uninst, string icon)
        {
            using (var k = Registry.LocalMachine.CreateSubKey(Product.UninstallKey))
            {
                long kb = new DirectoryInfo(dir).EnumerateFiles("*", SearchOption.AllDirectories).Sum(f => f.Length) / 1024;
                k.SetValue("DisplayName", Product.Name);
                k.SetValue("DisplayVersion", BuildInfo.Version);
                k.SetValue("Publisher", Product.Publisher);
                k.SetValue("InstallLocation", dir);
                k.SetValue("DisplayIcon", icon);
                k.SetValue("UninstallString", "\"" + uninst + "\" /uninstall");
                k.SetValue("QuietUninstallString", "\"" + uninst + "\" /uninstall /S");
                k.SetValue("URLInfoAbout", BuildInfo.Url);
                k.SetValue("Comments", "Includes FFmpeg " + BuildInfo.FfmpegVersion + " (GPLv3+). Source: " +
                    BuildInfo.FfmpegSourceUrl + " Build scripts: " + BuildInfo.FfmpegBuildUrl);
                k.SetValue("NoModify", 1, RegistryValueKind.DWord);
                k.SetValue("NoRepair", 1, RegistryValueKind.DWord);
                k.SetValue("EstimatedSize", (int)Math.Min(kb, int.MaxValue), RegistryValueKind.DWord);
            }
        }

        static void PrepareVddSettings(string dir, Log log)
        {
            var settingsDir = VddSettingsDir();
            Directory.CreateDirectory(settingsDir);
            // BUILTIN\Users: Modify, inherited, so ud-host (no admin) can add the tablet's mode.
            var users = new SecurityIdentifier(WellKnownSidType.BuiltinUsersSid, null);
            var acl = Directory.GetAccessControl(settingsDir);
            acl.AddAccessRule(new FileSystemAccessRule(users, FileSystemRights.Modify,
                InheritanceFlags.ContainerInherit | InheritanceFlags.ObjectInherit, PropagationFlags.None, AccessControlType.Allow));
            Directory.SetAccessControl(settingsDir, acl);
            log.Write("    Users can modify " + settingsDir);

            var settings = Path.Combine(settingsDir, "vdd_settings.xml");
            if (!File.Exists(settings))
            {
                var tmp = Path.Combine(Path.GetTempPath(), "UsbDisplay-vdd-" + Guid.NewGuid().ToString("N"));
                try
                {
                    Payload.Extract("vdd/", tmp);
                    File.Copy(Path.Combine(tmp, "vdd_settings.xml"), settings);
                    log.Write("    Wrote " + settings + " (" + Product.VddPresets + ")");
                }
                finally { try { Directory.Delete(tmp, true); } catch { } }
            }
            else
            {
                // Files from an earlier VDD install may predate the inherited rule.
                var fileAcl = File.GetAccessControl(settings);
                fileAcl.AddAccessRule(new FileSystemAccessRule(users, FileSystemRights.Modify, AccessControlType.Allow));
                File.SetAccessControl(settings, fileAcl);
            }
            string output;
            int rc = Util.Run(Path.Combine(dir, Product.HostExe), "--vdd-preset " + Product.VddPresets, log, out output, 60000);
            if (rc != 0) log.Write("    WARNING: ud-host --vdd-preset exit code " + rc);
        }

        static bool InstallVdd(Log log)
        {
            var tmp = Path.Combine(Path.GetTempPath(), "UsbDisplay-vdd-" + Guid.NewGuid().ToString("N"));
            try
            {
                Payload.Extract("vdd/", tmp);
                var inf = Directory.GetFiles(tmp, "*.inf").First();
                string output;
                // 0 ok, 259 staged but no device to update yet, 3010 reboot needed.
                int rc = Util.Run(Util.System32("pnputil.exe"), "/add-driver \"" + inf + "\" /install", log, out output);
                if (rc != 0 && rc != 259 && rc != 3010) throw new Exception("pnputil /add-driver failed (" + rc + ")");
                bool reboot = rc == 3010;
                if (VddController.Exists())
                {
                    log.Write("    Virtual display device present.");
                }
                else
                {
                    log.Write("    Creating the " + Product.VddHardwareId + " device");
                    reboot |= VddController.CreateAndInstall(inf);
                }
                // Leave it disabled: the desktop layout stays as it is until sharing starts.
                Util.DisableVdd(log);
                return reboot;
            }
            finally { try { Directory.Delete(tmp, true); } catch { } }
        }

        static void InstallVBCable(Log log)
        {
            var tmp = Path.Combine(Path.GetTempPath(), "UsbDisplay-vbcable-" + Guid.NewGuid().ToString("N"));
            Directory.CreateDirectory(tmp);
            try
            {
                var zip = Path.Combine(tmp, "vbcable.zip");
                Util.Download(Product.VBCableUrl, zip, log);
                ZipFile.ExtractToDirectory(zip, Path.Combine(tmp, "x"));
                var setup = Directory.GetFiles(Path.Combine(tmp, "x"), "VBCABLE_Setup_x64.exe", SearchOption.AllDirectories).FirstOrDefault();
                if (setup == null) throw new Exception("VBCABLE_Setup_x64.exe not in the download");
                Util.RequireSignature(setup, "Burel|VB-Audio");
                string output;
                int rc = Util.Run(setup, "-i -h", log, out output);
                log.Write(rc == 0 ? "    Installed. Choose \"CABLE Input\" in the sound menu to play on the tablet."
                                  : "    VB-Cable setup exit code " + rc);
            }
            finally { try { Directory.Delete(tmp, true); } catch { } }
        }

        static string InstallPlatformTools(string dir, Log log)
        {
            var tmp = Path.Combine(Path.GetTempPath(), "UsbDisplay-adb-" + Guid.NewGuid().ToString("N"));
            Directory.CreateDirectory(tmp);
            try
            {
                var zip = Path.Combine(tmp, "platform-tools.zip");
                Util.Download(Product.PlatformToolsUrl, zip, log);
                ZipFile.ExtractToDirectory(zip, Path.Combine(tmp, "x"));
                var src = Path.Combine(tmp, @"x\platform-tools");
                Util.RequireSignature(Path.Combine(src, "adb.exe"), "Google");
                var dest = Path.Combine(dir, "platform-tools");
                if (Directory.Exists(dest)) Directory.Delete(dest, true);
                Directory.Move(src, dest);
                var adb = Path.Combine(dest, "adb.exe");
                log.Write("    adb: " + adb);
                return adb;
            }
            finally { try { Directory.Delete(tmp, true); } catch { } }
        }

        static void InstallApk(string adb, string apk, Log log)
        {
            string output;
            Util.Run(adb, "start-server", null, out output, 30000);
            Util.Run(adb, "devices", null, out output, 30000);
            var lines = output.Split('\n').Skip(1).Select(l => l.Trim()).Where(l => l.Length > 0).ToList();
            var ready = lines.Where(l => l.EndsWith("\tdevice")).Select(l => l.Split('\t')[0]).ToList();
            if (ready.Count == 0)
            {
                log.Write(lines.Any(l => l.EndsWith("unauthorized"))
                    ? "    Tablet found but not authorized: accept the USB debugging prompt, then install " + apk
                    : "    No tablet connected (USB debugging on?). The app is in " + apk);
                return;
            }
            foreach (var serial in ready)
            {
                log.Write("    Installing on the tablet");
                int rc = Util.Run(adb, "-s " + serial + " install -r \"" + apk + "\"", log, out output);
                if (rc != 0 && output.Contains("INSTALL_FAILED_UPDATE_INCOMPATIBLE"))
                {
                    // Installed earlier with another signing key (e.g. a debug build).
                    log.Write("    Replacing an app signed with a different key");
                    Util.Run(adb, "-s " + serial + " uninstall " + Product.AndroidPackage, log, out output);
                    rc = Util.Run(adb, "-s " + serial + " install \"" + apk + "\"", log, out output);
                }
                log.Write(rc == 0 ? "    App installed." : "    WARNING: adb install failed (" + rc + ")");
            }
        }
    }

    // ------------------------------------------------------------------------------------------
    // Uninstall
    // ------------------------------------------------------------------------------------------
    static class Uninstaller
    {
        public static int Run(Options o, Log log)
        {
            string dir = null;
            using (var k = Registry.LocalMachine.OpenSubKey(Product.UninstallKey))
                if (k != null) dir = k.GetValue("InstallLocation") as string;
            if (string.IsNullOrEmpty(dir)) dir = Path.GetDirectoryName(Assembly.GetExecutingAssembly().Location);
            log.Write("Uninstalling " + Product.Name + " from " + dir);

            Util.StopHost(log);
            try { Directory.Delete(Util.StartMenuDir(), true); } catch { }
            try { File.Delete(Util.DesktopLink()); } catch { }
            Registry.LocalMachine.DeleteSubKeyTree(Product.UninstallKey, false);

            if (o.RemoveDriver)
            {
                int n = VddController.Remove();
                log.Write("Removed " + n + " virtual display device(s)");
                var infDir = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.Windows), "INF");
                foreach (var inf in Directory.GetFiles(infDir, "oem*.inf"))
                {
                    string text;
                    try { text = File.ReadAllText(inf); } catch { continue; }
                    if (text.IndexOf(Product.VddHardwareId, StringComparison.OrdinalIgnoreCase) < 0) continue;
                    string output;
                    Util.Run(Util.System32("pnputil.exe"), "/delete-driver " + Path.GetFileName(inf) + " /uninstall /force", log, out output);
                }
            }

            // Anything else still running from the install folder (the adb server of the bundled
            // platform-tools) keeps its files locked and would leave the folder behind.
            StopProcessesIn(dir, log);

            // Everything but the running uninstaller now; a hidden cmd removes the rest after exit.
            var self = Assembly.GetExecutingAssembly().Location;
            bool selfInside = false;
            if (Directory.Exists(dir))
            {
                foreach (var f in Directory.GetFiles(dir, "*", SearchOption.AllDirectories))
                    if (!string.Equals(f, self, StringComparison.OrdinalIgnoreCase)) { try { File.Delete(f); } catch { } }
                foreach (var d in Directory.GetDirectories(dir)) { try { Directory.Delete(d, true); } catch { } }
                selfInside = self.StartsWith(dir.TrimEnd('\\') + "\\", StringComparison.OrdinalIgnoreCase);
                if (!selfInside) { try { Directory.Delete(dir, true); } catch { } }
            }
            log.Write("Done. The VDD settings folder (" + Installer.VddSettingsDir() + ") and VB-Cable were kept.");
            if (!o.Silent) MessageBox.Show(Product.Name + " was removed.", Product.Name, MessageBoxButtons.OK, MessageBoxIcon.Information);
            // Last thing before exit (not before the message box, which keeps this exe locked):
            // ~1 s for this process to end, then remove the folder including this exe. One retry
            // covers a slow exit. Working directory outside the folder, or cmd itself locks it.
            if (selfInside && Directory.Exists(dir))
            {
                var q = "\"" + dir.TrimEnd('\\') + "\"";
                Process.Start(new ProcessStartInfo(Util.System32("cmd.exe"),
                    "/c ping 127.0.0.1 -n 2 > nul & rd /s /q " + q +
                    " & if exist " + q + " (ping 127.0.0.1 -n 3 > nul & rd /s /q " + q + ")")
                {
                    CreateNoWindow = true,
                    UseShellExecute = false,
                    WorkingDirectory = Path.GetTempPath(),
                });
            }
            return 0;
        }

        static void StopProcessesIn(string dir, Log log)
        {
            if (string.IsNullOrEmpty(dir)) return;
            var prefix = dir.TrimEnd('\\') + "\\";
            int me = Process.GetCurrentProcess().Id;
            foreach (var p in Process.GetProcesses())
            {
                string path;
                try { path = p.MainModule.FileName; } catch { continue; } // system / protected
                if (p.Id == me || !path.StartsWith(prefix, StringComparison.OrdinalIgnoreCase)) continue;
                log.Write("Stopping " + Path.GetFileName(path) + " (pid " + p.Id + ")");
                try { p.Kill(); p.WaitForExit(5000); } catch { }
            }
        }
    }

    // ------------------------------------------------------------------------------------------
    // Setup window
    // ------------------------------------------------------------------------------------------
    class SetupForm : Form
    {
        readonly Options opts;
        readonly TextBox dirBox = new TextBox();
        readonly CheckBox vdd = new CheckBox(), audio = new CheckBox(), adb = new CheckBox(),
            apk = new CheckBox(), desktop = new CheckBox(), launch = new CheckBox();
        readonly Button browse = new Button(), install = new Button(), cancel = new Button();
        readonly ProgressBar bar = new ProgressBar();
        readonly TextBox logBox = new TextBox();
        bool running, finished;
        public int ExitCode = 1602;

        public SetupForm(Options o)
        {
            opts = o;
            Text = Product.Name + " " + BuildInfo.Version + " Setup";
            Font = new Font("Segoe UI", 9f);
            FormBorderStyle = FormBorderStyle.FixedDialog;
            MaximizeBox = false;
            StartPosition = FormStartPosition.CenterScreen;
            AutoScaleDimensions = new SizeF(96f, 96f);
            AutoScaleMode = AutoScaleMode.Dpi;
            ClientSize = new Size(560, 470);

            var title = new Label { Text = Product.Name, Font = new Font("Segoe UI", 14f, FontStyle.Bold), Location = new Point(16, 12), AutoSize = true };
            var sub = new Label { Text = "Use an Android tablet as a USB second screen and speaker.", Location = new Point(18, 44), AutoSize = true };
            var dirLabel = new Label { Text = "Install folder:", Location = new Point(18, 78), AutoSize = true };
            dirBox.SetBounds(18, 98, 430, 24);
            dirBox.Text = o.Dir;
            browse.Text = "Browse...";
            browse.SetBounds(456, 96, 86, 27);
            browse.Click += (s, e) =>
            {
                using (var dlg = new FolderBrowserDialog { Description = "Install folder", SelectedPath = dirBox.Text })
                    if (dlg.ShowDialog(this) == DialogResult.OK) dirBox.Text = dlg.SelectedPath;
            };

            bool cable = Installer.VirtualCablePresent();
            bool haveAdb = Installer.FindAdb(o.Dir) != null;
            int y = 136;
            Check(vdd, "Virtual display (Virtual Display Driver, signed, Secure Boot compatible)", o.Vdd, true, ref y);
            Check(audio, cable ? "Tablet speaker: VB-Audio Virtual Cable already installed" : "Tablet speaker (download VB-Audio Virtual Cable, donationware)", o.Audio && !cable, !cable, ref y);
            Check(adb, haveAdb ? "Android platform-tools (adb) already installed" : "Android platform-tools (adb, download from Google)", o.Adb && !haveAdb, !haveAdb, ref y);
            Check(apk, "Install the Android app on the connected tablet (USB debugging on)", o.Apk, true, ref y);
            Check(desktop, "Desktop shortcut", o.Desktop, true, ref y);
            Check(launch, "Start USB Display when setup finishes", true, true, ref y);

            bar.SetBounds(18, y + 6, 524, 18);
            logBox.SetBounds(18, y + 32, 524, 410 - (y + 32));
            logBox.Multiline = true;
            logBox.ReadOnly = true;
            logBox.ScrollBars = ScrollBars.Vertical;
            logBox.BackColor = SystemColors.Window;
            logBox.Font = new Font("Consolas", 8.5f);

            install.Text = "Install";
            install.SetBounds(356, 426, 90, 30);
            install.Click += (s, e) => OnInstall();
            cancel.Text = "Cancel";
            cancel.SetBounds(452, 426, 90, 30);
            cancel.Click += (s, e) => Close();
            AcceptButton = install;

            // GPL notice for the bundled FFmpeg DLLs: exact version + link to the corresponding source.
            var gpl = new LinkLabel
            {
                Text = "Includes FFmpeg " + BuildInfo.FfmpegVersion + " (GPLv3+): source code",
                Location = new Point(18, 434),
                Size = new Size(330, 30),
                Font = new Font("Segoe UI", 7.5f),
            };
            gpl.LinkArea = new LinkArea(gpl.Text.IndexOf("source code", StringComparison.Ordinal), "source code".Length);
            gpl.LinkClicked += (s, e) => OpenUrl(BuildInfo.FfmpegSourceUrl);
            try { Icon = Icon.ExtractAssociatedIcon(Application.ExecutablePath); } catch { }

            Controls.AddRange(new Control[] { title, sub, dirLabel, dirBox, browse, bar, logBox, install, cancel, gpl });
            FormClosing += (s, e) => { if (running) e.Cancel = true; };
        }

        // Through Explorer, so the browser does not run elevated like this installer.
        static void OpenUrl(string url)
        {
            try
            {
                Process.Start(new ProcessStartInfo(
                    Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.Windows), "explorer.exe"), "\"" + url + "\""));
            }
            catch { }
        }

        void Check(CheckBox c, string text, bool on, bool enabled, ref int y)
        {
            c.Text = text;
            c.Checked = on;
            c.Enabled = enabled;
            c.SetBounds(18, y, 524, 22);
            Controls.Add(c);
            y += 24;
        }

        void Append(string line)
        {
            if (InvokeRequired) { BeginInvoke(new Action<string>(Append), line); return; }
            logBox.AppendText(line + Environment.NewLine);
        }

        void OnInstall()
        {
            if (finished) { Close(); return; }
            opts.Dir = dirBox.Text.Trim();
            if (opts.Dir.Length == 0 || !Path.IsPathRooted(opts.Dir))
            {
                MessageBox.Show(this, "Choose a full folder path.", Text, MessageBoxButtons.OK, MessageBoxIcon.Warning);
                return;
            }
            opts.Vdd = vdd.Checked;
            opts.Audio = audio.Checked;
            opts.Adb = adb.Checked;
            opts.Apk = apk.Checked;
            opts.Desktop = desktop.Checked;
            foreach (Control c in Controls) if (c is CheckBox || c == dirBox || c == browse) c.Enabled = false;
            install.Enabled = cancel.Enabled = false;
            running = true;
            UseWaitCursor = true;
            var log = new Log(Append);
            var t = new Thread(() =>
            {
                string error = null;
                int code;
                try
                {
                    code = Installer.Run(opts, log, (i, n) => BeginInvoke(new Action(() => { bar.Maximum = n; bar.Value = i; })));
                }
                catch (Exception e) { error = e.Message; log.Write("ERROR: " + e); code = 1603; }
                BeginInvoke(new Action(() => Finish(code, error)));
            });
            t.IsBackground = true;
            t.Start();
        }

        void Finish(int code, string error)
        {
            running = false;
            finished = true;
            UseWaitCursor = false;
            ExitCode = code;
            install.Text = "Close";
            install.Enabled = true;
            if (error != null)
            {
                MessageBox.Show(this, "Setup failed: " + error + "\n\nLog: " + Program.LogPath, Text, MessageBoxButtons.OK, MessageBoxIcon.Error);
                return;
            }
            if (code == 3010)
                MessageBox.Show(this, "Restart Windows to finish installing the virtual display driver.", Text, MessageBoxButtons.OK, MessageBoxIcon.Information);
            else if (launch.Checked)
            {
                // Through Explorer (the shortcut), so UsbDisplay.exe asks for elevation itself (UAC).
                try
                {
                    Process.Start(new ProcessStartInfo(Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.Windows), "explorer.exe"),
                        "\"" + Path.Combine(Util.StartMenuDir(), Product.ShortcutName) + "\""));
                }
                catch (Exception e) { Append("Could not start USB Display: " + e.Message); }
            }
        }
    }
}
