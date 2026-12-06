// ThemeManager: light / dark palettes, the "Sistem / Karanlık / Aydınlık" choice and live
// tracking of the Windows app theme (HKCU ...\Themes\Personalize\AppsUseLightTheme).

using System;
using System.Drawing;
using System.Drawing.Drawing2D;
using System.Runtime.InteropServices;
using System.Windows.Forms;
using Microsoft.Win32;

namespace UsbDisplay
{
    public enum ThemeMode { System, Dark, Light }

    public sealed class Palette
    {
        public Color Back, Card, CardBorder, Input, Text, Muted, Accent, Accent2, Stop, Stop2, Ok, Warn, Error, Off;
        public bool IsDark;

        public static readonly Palette Dark = new Palette
        {
            IsDark = true,
            Back = Color.FromArgb(11, 18, 32),
            Card = Color.FromArgb(19, 34, 64),
            CardBorder = Color.FromArgb(36, 56, 92),
            Input = Color.FromArgb(11, 18, 32),
            Text = Color.FromArgb(226, 236, 248),
            Muted = Color.FromArgb(138, 156, 184),
            Accent = Color.FromArgb(34, 211, 238),
            Accent2 = Color.FromArgb(59, 130, 246),
            Stop = Color.FromArgb(244, 63, 94),
            Stop2 = Color.FromArgb(190, 24, 93),
            Ok = Color.FromArgb(52, 211, 153),
            Warn = Color.FromArgb(251, 191, 36),
            Error = Color.FromArgb(251, 113, 133),
            Off = Color.FromArgb(55, 70, 96),
        };

        public static readonly Palette Light = new Palette
        {
            IsDark = false,
            Back = Color.FromArgb(243, 246, 251),
            Card = Color.White,
            CardBorder = Color.FromArgb(220, 227, 238),
            Input = Color.FromArgb(248, 250, 252),
            Text = Color.FromArgb(15, 23, 42),
            Muted = Color.FromArgb(91, 107, 130),
            Accent = Color.FromArgb(8, 145, 178),
            Accent2 = Color.FromArgb(37, 99, 235),
            Stop = Color.FromArgb(225, 29, 72),
            Stop2 = Color.FromArgb(190, 24, 93),
            Ok = Color.FromArgb(5, 150, 105),
            Warn = Color.FromArgb(180, 83, 9),
            Error = Color.FromArgb(225, 29, 72),
            Off = Color.FromArgb(203, 213, 225),
        };
    }

    public static class ThemeManager
    {
        const string PersonalizeKey = @"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize";

        static ThemeMode mode = ThemeMode.System;
        static Palette current = SystemPalette();

        // Raised (on the UI thread of the caller of Watch) when the effective palette changes.
        public static event Action Changed;

        public static Palette Current { get { return current; } }

        public static ThemeMode Mode
        {
            get { return mode; }
            set { mode = value; Refresh(); }
        }

        public static readonly string[] ModeNames = { "Sistem", "Karanlık", "Aydınlık" };

        public static string ToConfig(ThemeMode m) { return m.ToString().ToLowerInvariant(); }

        public static ThemeMode FromConfig(string s)
        {
            if (string.Equals(s, "dark", StringComparison.OrdinalIgnoreCase)) return ThemeMode.Dark;
            if (string.Equals(s, "light", StringComparison.OrdinalIgnoreCase)) return ThemeMode.Light;
            return ThemeMode.System;
        }

        static Palette SystemPalette()
        {
            try
            {
                using (var k = Registry.CurrentUser.OpenSubKey(PersonalizeKey))
                {
                    var v = k == null ? null : k.GetValue("AppsUseLightTheme");
                    if (v is int && (int)v == 0) return Palette.Dark;
                }
            }
            catch { }
            return Palette.Light;
        }

        static void Refresh()
        {
            var next = mode == ThemeMode.Dark ? Palette.Dark : mode == ThemeMode.Light ? Palette.Light : SystemPalette();
            if (ReferenceEquals(next, current)) return;
            current = next;
            if (Changed != null) Changed();
        }

        // Follows Windows theme switches while `owner` lives. The handler is removed when the
        // owner is disposed (SystemEvents holds static references: no leak).
        public static void Watch(Control owner)
        {
            UserPreferenceChangedEventHandler handler = (s, e) =>
            {
                if (mode != ThemeMode.System || owner.IsDisposed || !owner.IsHandleCreated) return;
                try { owner.BeginInvoke((Action)Refresh); } catch (InvalidOperationException) { }
            };
            SystemEvents.UserPreferenceChanged += handler;
            owner.Disposed += (s, e) => SystemEvents.UserPreferenceChanged -= handler;
        }

        [DllImport("dwmapi.dll")]
        static extern int DwmSetWindowAttribute(IntPtr hwnd, int attr, ref int value, int size);
        [DllImport("user32.dll")]
        static extern bool SetWindowPos(IntPtr hwnd, IntPtr after, int x, int y, int cx, int cy, uint flags);

        // Re-applies `apply` whenever the palette changes while `form` lives (no leak: the
        // handler is removed when the form is disposed).
        public static void Bind(Form form, Action apply)
        {
            Action handler = () => { if (!form.IsDisposed) apply(); };
            Changed += handler;
            form.Disposed += (s, e) => Changed -= handler;
            form.HandleCreated += (s, e) => apply();
        }

        // DWMWA_USE_IMMERSIVE_DARK_MODE (20; 19 on Windows 10 before 20H1).
        public static void ApplyTitleBar(IntPtr hwnd)
        {
            int dark = current.IsDark ? 1 : 0;
            try
            {
                if (DwmSetWindowAttribute(hwnd, 20, ref dark, 4) != 0) DwmSetWindowAttribute(hwnd, 19, ref dark, 4);
                // Repaint the frame now, not at the next activation.
                SetWindowPos(hwnd, IntPtr.Zero, 0, 0, 0, 0, 0x1 | 0x2 | 0x4 | 0x10 | 0x20); // NOSIZE|NOMOVE|NOZORDER|NOACTIVATE|FRAMECHANGED
            }
            catch { }
        }

        public static GraphicsPath Rounded(RectangleF r, float radius)
        {
            var p = new GraphicsPath();
            float d = Math.Min(radius * 2, Math.Min(r.Width, r.Height));
            p.AddArc(r.X, r.Y, d, d, 180, 90);
            p.AddArc(r.Right - d, r.Y, d, d, 270, 90);
            p.AddArc(r.Right - d, r.Bottom - d, d, d, 0, 90);
            p.AddArc(r.X, r.Bottom - d, d, d, 90, 90);
            p.CloseFigure();
            return p;
        }
    }

    // What a label shows; ThemeManager colours it by role.
    public enum TextRole { Text, Muted, Title, Accent }

    public static class Ui
    {
        public const string FontName = "Segoe UI";
        // Layout is designed at 96 DPI; AutoScaleMode.Dpi scales it. Previews (scripts) raise
        // these to render other DPIs on one machine; the app never changes them.
        public static float FontScale = 1f;
        public static float DesignDpi = 96f;

        // GDI+ throws "Parameter is not valid" (ArgumentException) for zero-size paths, brushes and
        // bitmaps: skip painting while a control is (nearly) empty or its window is minimized
        // (e.g. moved to the tablet screen and minimized, or mid-resize).
        public static bool CanPaint(Control c)
        {
            if (c.ClientSize.Width <= 2 || c.ClientSize.Height <= 2) return false;
            var f = c.FindForm();
            return f == null || f.WindowState != FormWindowState.Minimized;
        }

        // The colour actually behind a control: the first opaque ancestor background (layout
        // panels are transparent), else the window colour of the theme.
        public static Color OpaqueBack(Control c)
        {
            for (var x = c.Parent; x != null; x = x.Parent)
                if (x.BackColor.A == 255) return x.BackColor;
            return ThemeManager.Current.Back;
        }

        public static Font Font(float size, FontStyle style)
        {
            return new Font(FontName, size * FontScale, style);
        }

        public static void Dpi(ContainerControl c)
        {
            c.AutoScaleDimensions = new SizeF(DesignDpi, DesignDpi);
            c.AutoScaleMode = AutoScaleMode.Dpi;
        }

        public static Label Label(string text, float size, FontStyle style, TextRole role)
        {
            return new Label
            {
                Text = text,
                AutoSize = true,
                Font = Font(size, style),
                BackColor = Color.Transparent,
                Tag = role,
                Margin = new Padding(0, 2, 0, 2),
            };
        }

        // Re-colours a control tree after a theme change; custom controls paint from the palette.
        public static void Apply(Control root)
        {
            var p = ThemeManager.Current;
            foreach (Control c in root.Controls)
            {
                if (c is Label && !(c is LinkLabel))
                {
                    var role = c.Tag is TextRole ? (TextRole)c.Tag : TextRole.Text;
                    c.ForeColor = role == TextRole.Muted ? p.Muted : role == TextRole.Accent ? p.Accent : p.Text;
                }
                else if (c is LinkLabel)
                {
                    var l = (LinkLabel)c;
                    l.LinkColor = l.VisitedLinkColor = p.Accent;
                    l.ActiveLinkColor = p.Text;
                }
                else if (c is ComboBox)
                {
                    c.BackColor = p.Input;
                    c.ForeColor = p.Text;
                }
                else if (c is Button)
                {
                    var b = (Button)c;
                    b.BackColor = p.Card;
                    b.ForeColor = p.Text;
                    b.FlatAppearance.BorderColor = p.CardBorder;
                }
                Apply(c);
                c.Invalidate();
            }
        }

        // Opens a URL / file as the signed-in user (through Explorer), not elevated like this app.
        public static void Open(string target)
        {
            try
            {
                System.Diagnostics.Process.Start(new System.Diagnostics.ProcessStartInfo(
                    System.IO.Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.Windows), "explorer.exe"),
                    "\"" + target + "\""));
            }
            catch { }
        }
    }
}
