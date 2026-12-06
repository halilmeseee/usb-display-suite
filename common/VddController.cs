// VddController: everything USB Display does with the Virtual Display Driver device
// (Root\MttVDD) through SetupAPI: find, create + install (what devcon does), enable / disable
// (Device Manager's "Disable device"), remove.
//
// A disabled VDD adapter has no monitor, so Windows is back to its own screens and no window
// can end up on an invisible "ghost" display. UsbDisplay.exe enables it only while sharing; the
// installer leaves it disabled. All of this needs administrator rights.
//
// Shared source: compiled into UsbDisplay.exe and UsbDisplay-Setup.exe (C# 5, .NET Framework 4).

using System;
using System.ComponentModel;
using System.Linq;
using System.Runtime.InteropServices;
using System.Text;

namespace UsbDisplay.Common
{
    public enum VddState { Missing, Enabled, Disabled }

    public static class VddController
    {
        public const string HardwareId = @"Root\MttVDD";

        const uint DIGCF_PRESENT = 0x2, DIGCF_ALLCLASSES = 0x4;
        const uint SPDRP_HARDWAREID = 0x1;
        const uint DICD_GENERATE_ID = 0x1;
        const uint DIF_REMOVE = 0x5, DIF_PROPERTYCHANGE = 0x12, DIF_REGISTERDEVICE = 0x19;
        const uint DICS_ENABLE = 1, DICS_DISABLE = 2, DICS_FLAG_GLOBAL = 1;
        const uint INSTALLFLAG_FORCE = 0x1;
        const uint CM_PROB_DISABLED = 22;
        const uint DN_HAS_PROBLEM = 0x400;
        static readonly IntPtr INVALID = new IntPtr(-1);

        [StructLayout(LayoutKind.Sequential)]
        struct SP_DEVINFO_DATA
        {
            public uint cbSize;
            public Guid ClassGuid;
            public uint DevInst;
            public IntPtr Reserved;
        }

        [StructLayout(LayoutKind.Sequential)]
        struct SP_PROPCHANGE_PARAMS
        {
            public uint cbSize;          // SP_CLASSINSTALL_HEADER.cbSize (= 8)
            public uint InstallFunction; // SP_CLASSINSTALL_HEADER.InstallFunction
            public uint StateChange;
            public uint Scope;
            public uint HwProfile;
        }

        [DllImport("setupapi.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        static extern IntPtr SetupDiGetClassDevsW(IntPtr classGuid, string enumerator, IntPtr hwnd, uint flags);
        [DllImport("setupapi.dll", SetLastError = true)]
        static extern bool SetupDiEnumDeviceInfo(IntPtr set, uint index, ref SP_DEVINFO_DATA data);
        [DllImport("setupapi.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        static extern bool SetupDiGetDeviceRegistryPropertyW(IntPtr set, ref SP_DEVINFO_DATA data, uint prop,
            out uint regType, byte[] buffer, uint size, out uint required);
        [DllImport("setupapi.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        static extern bool SetupDiSetDeviceRegistryPropertyW(IntPtr set, ref SP_DEVINFO_DATA data, uint prop, byte[] buffer, uint size);
        [DllImport("setupapi.dll", SetLastError = true)]
        static extern bool SetupDiSetClassInstallParamsW(IntPtr set, ref SP_DEVINFO_DATA data,
            ref SP_PROPCHANGE_PARAMS parms, uint size);
        [DllImport("setupapi.dll", SetLastError = true)]
        static extern bool SetupDiCallClassInstaller(uint function, IntPtr set, ref SP_DEVINFO_DATA data);
        [DllImport("setupapi.dll", SetLastError = true)]
        static extern bool SetupDiDestroyDeviceInfoList(IntPtr set);
        [DllImport("setupapi.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        static extern bool SetupDiGetINFClassW(string inf, out Guid classGuid, StringBuilder className, uint size, out uint required);
        [DllImport("setupapi.dll", SetLastError = true)]
        static extern IntPtr SetupDiCreateDeviceInfoList(ref Guid classGuid, IntPtr hwnd);
        [DllImport("setupapi.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        static extern bool SetupDiCreateDeviceInfoW(IntPtr set, string name, ref Guid classGuid, string description,
            IntPtr hwnd, uint flags, ref SP_DEVINFO_DATA data);
        [DllImport("newdev.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        static extern bool UpdateDriverForPlugAndPlayDevicesW(IntPtr hwnd, string hardwareId, string inf, uint flags, out bool reboot);
        [DllImport("cfgmgr32.dll")]
        static extern uint CM_Get_DevNode_Status(out uint status, out uint problem, uint devInst, uint flags);

        static bool HasHardwareId(IntPtr set, ref SP_DEVINFO_DATA d)
        {
            uint type, required;
            SetupDiGetDeviceRegistryPropertyW(set, ref d, SPDRP_HARDWAREID, out type, null, 0, out required);
            if (required == 0) return false;
            var buf = new byte[required];
            if (!SetupDiGetDeviceRegistryPropertyW(set, ref d, SPDRP_HARDWAREID, out type, buf, required, out required)) return false;
            return Encoding.Unicode.GetString(buf).Split('\0')
                .Any(s => string.Equals(s, HardwareId, StringComparison.OrdinalIgnoreCase));
        }

        // Calls action for every VDD device node; returns how many there are. presentOnly: skip
        // nodes of removed devices (a disabled device is still present).
        static int ForEach(bool presentOnly, Action<IntPtr, SP_DEVINFO_DATA> action)
        {
            var set = SetupDiGetClassDevsW(IntPtr.Zero, null, IntPtr.Zero, DIGCF_ALLCLASSES | (presentOnly ? DIGCF_PRESENT : 0));
            if (set == INVALID) throw new Win32Exception();
            try
            {
                int n = 0;
                var d = new SP_DEVINFO_DATA { cbSize = (uint)Marshal.SizeOf(typeof(SP_DEVINFO_DATA)) };
                for (uint i = 0; SetupDiEnumDeviceInfo(set, i, ref d); i++)
                {
                    if (!HasHardwareId(set, ref d)) continue;
                    n++;
                    if (action != null) action(set, d);
                }
                return n;
            }
            finally { SetupDiDestroyDeviceInfoList(set); }
        }

        public static bool Exists()
        {
            return ForEach(true, null) > 0;
        }

        public static VddState State()
        {
            bool any = false, enabled = false;
            ForEach(true, (set, d) =>
            {
                any = true;
                uint status, problem;
                bool disabled = CM_Get_DevNode_Status(out status, out problem, d.DevInst, 0) == 0
                    && (status & DN_HAS_PROBLEM) != 0 && problem == CM_PROB_DISABLED;
                if (!disabled) enabled = true;
            });
            return !any ? VddState.Missing : enabled ? VddState.Enabled : VddState.Disabled;
        }

        // Enables or disables every VDD device node. Returns false when no VDD is installed.
        public static bool SetEnabled(bool enable)
        {
            Exception error = null;
            int n = ForEach(true, (set, d) =>
            {
                var p = new SP_PROPCHANGE_PARAMS
                {
                    cbSize = 8,
                    InstallFunction = DIF_PROPERTYCHANGE,
                    StateChange = enable ? DICS_ENABLE : DICS_DISABLE,
                    Scope = DICS_FLAG_GLOBAL,
                    HwProfile = 0,
                };
                if (!SetupDiSetClassInstallParamsW(set, ref d, ref p, (uint)Marshal.SizeOf(typeof(SP_PROPCHANGE_PARAMS)))
                    || !SetupDiCallClassInstaller(DIF_PROPERTYCHANGE, set, ref d))
                {
                    if (error == null) error = new Win32Exception();
                }
            });
            if (error != null)
                throw new InvalidOperationException("Virtual display " + (enable ? "enable" : "disable") + " failed: " + error.Message, error);
            return n > 0;
        }

        // Switches the virtual monitor off if it is on. Returns true when it was on.
        public static bool DisableIfEnabled()
        {
            if (State() != VddState.Enabled) return false;
            SetEnabled(false);
            return true;
        }

        // devcon install: a new root device node with the VDD hardware id, then the INF bound to
        // it. Returns true when Windows wants a reboot.
        public static bool CreateAndInstall(string inf)
        {
            Guid cls;
            uint required;
            var className = new StringBuilder(256);
            if (!SetupDiGetINFClassW(inf, out cls, className, 256, out required)) throw new Win32Exception();
            var set = SetupDiCreateDeviceInfoList(ref cls, IntPtr.Zero);
            if (set == INVALID) throw new Win32Exception();
            try
            {
                var d = new SP_DEVINFO_DATA { cbSize = (uint)Marshal.SizeOf(typeof(SP_DEVINFO_DATA)) };
                if (!SetupDiCreateDeviceInfoW(set, className.ToString(), ref cls, null, IntPtr.Zero, DICD_GENERATE_ID, ref d))
                    throw new Win32Exception();
                var ids = Encoding.Unicode.GetBytes(HardwareId + "\0\0");
                if (!SetupDiSetDeviceRegistryPropertyW(set, ref d, SPDRP_HARDWAREID, ids, (uint)ids.Length))
                    throw new Win32Exception();
                if (!SetupDiCallClassInstaller(DIF_REGISTERDEVICE, set, ref d))
                    throw new Win32Exception();
            }
            finally { SetupDiDestroyDeviceInfoList(set); }
            bool reboot;
            if (!UpdateDriverForPlugAndPlayDevicesW(IntPtr.Zero, HardwareId, inf, INSTALLFLAG_FORCE, out reboot))
                throw new Win32Exception();
            return reboot;
        }

        // Removes every VDD device node (present or not). Returns how many there were.
        public static int Remove()
        {
            return ForEach(false, (set, d) => SetupDiCallClassInstaller(DIF_REMOVE, set, ref d));
        }
    }
}
