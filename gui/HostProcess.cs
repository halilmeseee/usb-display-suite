// HostProcess: ud-host.exe run hidden with --gui. Its `@ud {json}` stdout lines become Status
// events, everything else goes to %LOCALAPPDATA%\UsbDisplay\ud-host.log. ud-host lives in a
// kill-on-close job object, so it never outlives this app.

using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;
using System.Web.Script.Serialization;

namespace UsbDisplay
{
    sealed class HostProcess
    {
        [StructLayout(LayoutKind.Sequential)]
        struct JOBOBJECT_BASIC_LIMIT_INFORMATION
        {
            public long PerProcessUserTimeLimit, PerJobUserTimeLimit;
            public uint LimitFlags;
            public UIntPtr MinimumWorkingSetSize, MaximumWorkingSetSize;
            public uint ActiveProcessLimit;
            public UIntPtr Affinity;
            public uint PriorityClass, SchedulingClass;
        }

        [StructLayout(LayoutKind.Sequential)]
        struct IO_COUNTERS
        {
            public ulong ReadOperationCount, WriteOperationCount, OtherOperationCount;
            public ulong ReadTransferCount, WriteTransferCount, OtherTransferCount;
        }

        [StructLayout(LayoutKind.Sequential)]
        struct JOBOBJECT_EXTENDED_LIMIT_INFORMATION
        {
            public JOBOBJECT_BASIC_LIMIT_INFORMATION Basic;
            public IO_COUNTERS Io;
            public UIntPtr ProcessMemoryLimit, JobMemoryLimit, PeakProcessMemoryUsed, PeakJobMemoryUsed;
        }

        [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        static extern IntPtr CreateJobObjectW(IntPtr attributes, string name);
        [DllImport("kernel32.dll", SetLastError = true)]
        static extern bool SetInformationJobObject(IntPtr job, int infoClass, ref JOBOBJECT_EXTENDED_LIMIT_INFORMATION info, uint size);
        [DllImport("kernel32.dll", SetLastError = true)]
        static extern bool AssignProcessToJobObject(IntPtr job, IntPtr process);

        const uint JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE = 0x2000;
        // adb.exe starts a long-lived adb server: let it outlive us like any adb server.
        const uint JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK = 0x1000;

        // One job for the app's lifetime; Windows kills its processes when our last handle closes,
        // i.e. also when this app crashes or is killed.
        static readonly IntPtr Job = CreateJob();

        static IntPtr CreateJob()
        {
            var job = CreateJobObjectW(IntPtr.Zero, null);
            if (job == IntPtr.Zero) return job;
            var info = new JOBOBJECT_EXTENDED_LIMIT_INFORMATION();
            info.Basic.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK;
            SetInformationJobObject(job, 9 /* JobObjectExtendedLimitInformation */, ref info,
                (uint)Marshal.SizeOf(typeof(JOBOBJECT_EXTENDED_LIMIT_INFORMATION)));
            return job;
        }

        public static readonly string LogPath = Path.Combine(Config.Dir, "ud-host.log");

        Process proc;
        StreamWriter log;
        readonly object logLock = new object();
    
        public event Action<Dictionary<string, object>> Status;
        public event Action<int, string> Exited; // exit code, last log line (unexpected exits only)
        public string LastLogLine { get; private set; }

        public bool Running { get { return proc != null && !proc.HasExited; } }

        public static string ExePath()
        {
            var env = Environment.GetEnvironmentVariable("UD_HOST_EXE");
            if (!string.IsNullOrEmpty(env)) return env;
            return Path.Combine(AppDomain.CurrentDomain.BaseDirectory, "ud-host.exe");
        }

        public void Start(string arguments)
        {
            var exe = ExePath();
            if (!File.Exists(exe)) throw new FileNotFoundException("ud-host.exe bulunamadı: " + exe);
            Directory.CreateDirectory(Config.Dir);
            log = new StreamWriter(LogPath, false, new UTF8Encoding(false)) { AutoFlush = true };
            log.WriteLine("# " + DateTime.Now.ToString("yyyy-MM-dd HH:mm:ss") + "  ud-host " + arguments);
            LastLogLine = null;
            var psi = new ProcessStartInfo(exe, arguments)
            {
                UseShellExecute = false,
                CreateNoWindow = true,
                RedirectStandardInput = true,
                RedirectStandardOutput = true,
                RedirectStandardError = true,
                StandardOutputEncoding = Encoding.UTF8,
                StandardErrorEncoding = Encoding.UTF8,
                WorkingDirectory = Path.GetDirectoryName(exe),
            };
            var p = new Process { StartInfo = psi, EnableRaisingEvents = true };
            p.OutputDataReceived += (s, e) => OnStdout(e.Data);
            p.ErrorDataReceived += (s, e) => OnStderr(e.Data);
            p.Exited += (s, e) => OnExited(p);
            p.Start();
            if (Job != IntPtr.Zero) AssignProcessToJobObject(Job, p.Handle);
            p.BeginOutputReadLine();
            p.BeginErrorReadLine();
            proc = p;
        }

        void OnStdout(string line)
        {
            if (line == null) return;
            if (!line.StartsWith("@ud ", StringComparison.Ordinal)) { WriteLog(line); return; }
            Dictionary<string, object> ev = null;
            try { ev = new JavaScriptSerializer().DeserializeObject(line.Substring(4)) as Dictionary<string, object>; }
            catch { }
            if (ev != null && Status != null) Status(ev);
        }

        void OnStderr(string line)
        {
            if (line == null) return;
            WriteLog(line);
            if (line.Contains(" WARN ") || line.Contains(" ERROR ")) LastLogLine = line;
        }

        void WriteLog(string line)
        {
            lock (logLock)
            {
                try { if (log != null) log.WriteLine(line); } catch { }
            }
        }

        void OnExited(Process p)
        {
            int code = 0;
            try { code = p.ExitCode; } catch { }
            WriteLog("# ud-host çıktı (kod " + code + ")");
            // Only the current process counts: one that Stop() ended (restart, stop) is expected.
            if (ReferenceEquals(p, proc) && Exited != null) Exited(code, LastLogLine);
        }

        // Asks ud-host to end (stdin "stop" + close), waits, kills it if it hangs. Blocking.
        public void Stop()
        {
            var p = proc;
            proc = null;
            if (p == null) return;
            try
            {
                if (!p.HasExited)
                {
                    try { p.StandardInput.WriteLine("stop"); p.StandardInput.Close(); } catch { }
                    if (!p.WaitForExit(4000))
                    {
                        try { p.Kill(); } catch { }
                        p.WaitForExit(3000);
                    }
                }
                p.WaitForExit(); // drain the async output readers
            }
            catch { }
            finally
            {
                p.Dispose();
                lock (logLock)
                {
                    try { if (log != null) log.Dispose(); } catch { }
                    log = null;
                }
            }
        }
    }

}
