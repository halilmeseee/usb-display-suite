// UsbDisplay.exe: desktop control panel of USB Display Suite (C# 5, WinForms, .NET Framework 4,
// built with the csc.exe that ships with Windows; see scripts\package-release.ps1).
//
// - "Paylaşımı Başlat": enables the Virtual Display Driver device (Root\MttVDD), then runs
//   ud-host.exe hidden (--gui) with the chosen resolution / scale / toggles and shows its live
//   status (`@ud {json}` lines on its stdout, see host-windows/crates/ud-host/src/status.rs).
// - "Paylaşımı Durdur", closing the window, logoff/shutdown: ud-host ends first (stdin closed),
//   then the VDD device is disabled, so Windows returns to its own screens and no window is
//   stranded on an invisible monitor. ud-host is in a kill-on-close job object and also exits
//   when its stdin pipe breaks, so a crash of this app cannot leave it running; a VDD left
//   enabled by a crash is switched off at the next start.
// - Settings live in %LOCALAPPDATA%\UsbDisplay\config.json; ud-host's log in ud-host.log there.
//
// Runs elevated (app.manifest): enabling / disabling a device needs administrator rights.

// Sources: MainForm.cs (window), Controls.cs, ThemeManager.cs, Config.cs, HostProcess.cs,
// AboutForm.cs, ..\common\VddController.cs, ..\common\ProcessRunner.cs.

using System;
using System.Diagnostics;
using System.IO;
using System.Runtime.InteropServices;
using System.Threading;
using System.Windows.Forms;
using UsbDisplay.Common;

namespace UsbDisplay
{
    static class Program
    {
        static readonly string CrashLog = Path.Combine(Config.Dir, "gui-crash.log");

        // Appends the exception to %LOCALAPPDATA%\UsbDisplay\gui-crash.log; never throws.
        static void LogCrash(string kind, Exception ex)
        {
            try
            {
                Directory.CreateDirectory(Config.Dir);
                File.AppendAllText(CrashLog, "# " + DateTime.Now.ToString("yyyy-MM-dd HH:mm:ss") + "  " + kind +
                    "  v" + BuildInfo.Version + Environment.NewLine + (ex != null ? ex.ToString() : "(no exception object)") +
                    Environment.NewLine + Environment.NewLine, new System.Text.UTF8Encoding(false));
            }
            catch { }
        }

        [DllImport("user32.dll")]
        static extern bool SetForegroundWindow(IntPtr hwnd);
        [DllImport("user32.dll")]
        static extern bool ShowWindow(IntPtr hwnd, int cmd);

        [STAThread]
        static void Main()
        {
            bool first;
            using (var single = new Mutex(true, @"Global\UsbDisplayControlPanel", out first))
            {
                if (!first)
                {
                    // Already open: bring that window to the front.
                    foreach (var p in Process.GetProcessesByName(Path.GetFileNameWithoutExtension(Application.ExecutablePath)))
                    {
                        if (p.Id == Process.GetCurrentProcess().Id || p.MainWindowHandle == IntPtr.Zero) continue;
                        ShowWindow(p.MainWindowHandle, 9 /* SW_RESTORE */);
                        SetForegroundWindow(p.MainWindowHandle);
                    }
                    return;
                }
                Application.EnableVisualStyles();
                Application.SetCompatibleTextRenderingDefault(false);
                // UI exceptions reach ThreadException (logged, shown, the app keeps running) instead of
                // closing the window silently.
                Application.SetUnhandledExceptionMode(UnhandledExceptionMode.CatchException);
                AppDomain.CurrentDomain.UnhandledException += (s, e) =>
                {
                    LogCrash("UnhandledException", e.ExceptionObject as Exception);
                    try { VddController.DisableIfEnabled(); } catch { }
                };
                Application.ThreadException += (s, e) =>
                {
                    LogCrash("ThreadException", e.Exception);
                    MessageBox.Show(e.Exception.Message + "\n\nAyrıntılar: " + CrashLog, "USB Display",
                        MessageBoxButtons.OK, MessageBoxIcon.Error);
                };
                Application.Run(new MainForm());
                GC.KeepAlive(single);
            }
        }
    }
}
