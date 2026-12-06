// ProcessRunner: runs a console tool hidden, collects stdout + stderr, enforces a timeout.
// Shared source: compiled into UsbDisplay.exe and UsbDisplay-Setup.exe (C# 5, .NET Framework 4).

using System;
using System.Diagnostics;
using System.IO;
using System.Text;

namespace UsbDisplay.Common
{
    public static class ProcessRunner
    {
        // Returns the exit code; output = stdout and stderr lines in arrival order. A process
        // still running after timeoutMs is killed (TimeoutException).
        public static int Run(string exe, string args, int timeoutMs, out string output)
        {
            var psi = new ProcessStartInfo(exe, args)
            {
                UseShellExecute = false,
                CreateNoWindow = true,
                RedirectStandardOutput = true,
                RedirectStandardError = true,
                StandardOutputEncoding = Encoding.UTF8,
            };
            var sb = new StringBuilder();
            using (var p = new Process { StartInfo = psi })
            {
                p.OutputDataReceived += (s, e) => { if (e.Data != null) lock (sb) sb.AppendLine(e.Data); };
                p.ErrorDataReceived += (s, e) => { if (e.Data != null) lock (sb) sb.AppendLine(e.Data); };
                p.Start();
                p.BeginOutputReadLine();
                p.BeginErrorReadLine();
                if (!p.WaitForExit(timeoutMs))
                {
                    try { p.Kill(); } catch { }
                    throw new TimeoutException(Path.GetFileName(exe) + " timed out");
                }
                p.WaitForExit(); // drain the async readers
                lock (sb) output = sb.ToString().Trim();
                return p.ExitCode;
            }
        }

        public static string System32(string exe)
        {
            return Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.System), exe);
        }
    }
}
