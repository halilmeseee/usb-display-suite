// Main window. Everything is in TableLayoutPanel / FlowLayoutPanel cells, designed at 96 DPI and
// scaled by AutoScaleMode.Dpi; no control has a fixed position. The UI changes only on events
// (ud-host status lines, theme changes, user input): no polling timer.

using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Drawing;
using System.Globalization;
using System.Threading;
using System.Windows.Forms;
using Microsoft.Win32;
using UsbDisplay.Common;

namespace UsbDisplay
{
    enum ShareState { Idle, Starting, Running, Stopping }

    enum Tone { Muted, Busy, Ok, Error }

    class MainForm : Form
    {
        // Design width (96 DPI units) of the window's client area.
        const int DesignWidth = 440;

        readonly Config config = Config.Load();
        readonly HostProcess host = new HostProcess();
        readonly TableLayoutPanel root;
        readonly ShareButton share = new ShareButton();
        readonly ThemedCombo resolution = new ThemedCombo(), scale = new ThemedCombo(), encoder = new ThemedCombo();
        readonly ThemedCombo theme = new ThemedCombo();
        readonly ToggleSwitch audio = new ToggleSwitch(), touch = new ToggleSwitch(), pen = new ToggleSwitch();
        readonly Label stateText;
        readonly Label tabletValue, modeValue, encoderValue, fpsValue, audioValue;
        // Debounce of setting changes while sharing (one-shot, runs only after a change).
        readonly System.Windows.Forms.Timer restartTimer = new System.Windows.Forms.Timer { Interval = 700 };
        ShareState state = ShareState.Idle;
        Tone tone = Tone.Muted;
        bool closeWhenStopped;
        bool sessionAudio;
        bool muted;
        string audioDevice;

        public MainForm()
        {
            SuspendLayout(); // AutoScale (Dpi) runs at ResumeLayout, over the whole design
            Text = "USB Display";
            FormBorderStyle = FormBorderStyle.FixedSingle;
            MaximizeBox = false;
            StartPosition = FormStartPosition.CenterScreen;
            Ui.Dpi(this);
            Font = Ui.Font(9.5f, FontStyle.Regular);
            ClientSize = new Size(DesignWidth, 600);
            try { Icon = Icon.ExtractAssociatedIcon(typeof(MainForm).Assembly.Location); } catch { }
            ThemeManager.Mode = ThemeManager.FromConfig(config.Theme);
            // Own font on the drop-downs, set before layout: their ItemHeight (and so height) is
            // final from the start instead of changing once the handles exist.
            foreach (var c in new[] { resolution, scale, encoder, theme }) c.Font = Ui.Font(9.5f, FontStyle.Regular);

            root = new TableLayoutPanel
            {
                Dock = DockStyle.Fill,
                ColumnCount = 1,
                Padding = new Padding(16, 12, 16, 6),
                BackColor = Color.Transparent,
            };
            root.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
            root.Controls.Add(BuildHeader());
            root.Controls.Add(BuildSettings());
            root.Controls.Add(BuildToggles());

            share.Size = new Size(136, 136);
            share.Anchor = AnchorStyles.None;
            share.Margin = new Padding(0, 4, 0, 2);
            share.Font = Ui.Font(11f, FontStyle.Bold);
            share.Click += (s, e) => ToggleSharing();
            root.Controls.Add(share);

            stateText = Ui.Label("Paylaşım kapalı", 10f, FontStyle.Regular, TextRole.Muted);
            stateText.Anchor = AnchorStyles.Left | AnchorStyles.Right; // centred, wraps when long
            stateText.TextAlign = ContentAlignment.MiddleCenter;
            stateText.Margin = new Padding(0, 2, 0, 8);
            root.Controls.Add(stateText);

            var status = new Card { ColumnCount = 2 };
            status.ColumnStyles.Add(new ColumnStyle(SizeType.AutoSize));
            status.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
            tabletValue = AddStatusRow(status, "Tablet");
            modeValue = AddStatusRow(status, "Çözünürlük");
            encoderValue = AddStatusRow(status, "Kodlayıcı");
            fpsValue = AddStatusRow(status, "Kare hızı");
            audioValue = AddStatusRow(status, "Ses");
            root.Controls.Add(status);
            for (int i = 0; i < root.Controls.Count; i++) root.RowStyles.Add(new RowStyle(SizeType.AutoSize));
            Controls.Add(root);

            // The window is as tall as its content (wrapped text, larger fonts): no clipping.
            root.Layout += (s, e) => FitHeight();

            resolution.SelectedIndexChanged += (s, e) => SettingsChanged();
            scale.SelectedIndexChanged += (s, e) => SettingsChanged();
            encoder.SelectedIndexChanged += (s, e) => SettingsChanged();
            audio.CheckedChanged += (s, e) => SettingsChanged();
            touch.CheckedChanged += (s, e) => SettingsChanged();
            pen.CheckedChanged += (s, e) => SettingsChanged();
            theme.SelectedIndexChanged += (s, e) =>
            {
                ThemeManager.Mode = (ThemeMode)Math.Max(0, theme.SelectedIndex);
                config.Theme = ThemeManager.ToConfig(ThemeManager.Mode);
                config.Save();
            };
            restartTimer.Tick += (s, e) => { restartTimer.Stop(); RestartHost(); };

            host.Status += ev => UI(() => OnHostStatus(ev));
            host.Exited += (code, last) => UI(() => OnHostExited(code, last));
            SessionEndingEventHandler sessionEnding = (s, e) => StopBlocking();
            SystemEvents.SessionEnding += sessionEnding;
            Disposed += (s, e) => { SystemEvents.SessionEnding -= sessionEnding; restartTimer.Dispose(); };
            ThemeManager.Watch(this);
            ThemeManager.Bind(this, ApplyTheme);
            ClearStatus();
            ResumeLayout(false);
            PerformLayout();
        }

        // Logo | title over subtitle | theme selector | (i)
        Control BuildHeader()
        {
            var header = new TableLayoutPanel
            {
                Dock = DockStyle.Fill,
                AutoSize = true,
                AutoSizeMode = AutoSizeMode.GrowAndShrink,
                ColumnCount = 4,
                RowCount = 1,
                BackColor = Color.Transparent,
                Margin = new Padding(0, 0, 0, 10),
            };
            header.ColumnStyles.Add(new ColumnStyle(SizeType.AutoSize));
            header.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
            header.ColumnStyles.Add(new ColumnStyle(SizeType.AutoSize));
            header.ColumnStyles.Add(new ColumnStyle(SizeType.AutoSize));

            var logo = new PictureBox
            {
                Image = Icon != null ? new Icon(Icon, 32, 32).ToBitmap() : null,
                SizeMode = PictureBoxSizeMode.Zoom,
                Size = new Size(34, 34),
                Anchor = AnchorStyles.None,
                Margin = new Padding(0, 0, 10, 0),
                BackColor = Color.Transparent,
            };
            var titles = new TableLayoutPanel
            {
                Dock = DockStyle.Fill,
                AutoSize = true,
                AutoSizeMode = AutoSizeMode.GrowAndShrink,
                ColumnCount = 1,
                RowCount = 2,
                BackColor = Color.Transparent,
                Margin = Padding.Empty,
            };
            titles.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
            var title = Ui.Label("USB Display", 15f, FontStyle.Bold, TextRole.Title);
            title.Margin = Padding.Empty;
            var subtitle = Ui.Label("Tablet: ikinci ekran, ses ve kalem", 8.5f, FontStyle.Regular, TextRole.Muted);
            subtitle.Margin = Padding.Empty;
            subtitle.Anchor = AnchorStyles.Left | AnchorStyles.Right; // wraps instead of overlapping
            titles.Controls.Add(title, 0, 0);
            titles.Controls.Add(subtitle, 0, 1);

            theme.Dock = DockStyle.None;
            theme.Anchor = AnchorStyles.None;
            theme.Width = 96;
            theme.Margin = new Padding(8, 0, 6, 0);
            theme.Items.AddRange(ThemeManager.ModeNames);
            theme.SelectedIndex = (int)ThemeManager.Mode;
            theme.AccessibleName = "Tema";

            var info = new InfoButton { Anchor = AnchorStyles.None, Margin = Padding.Empty, AccessibleName = "Hakkında" };
            info.Click += (s, e) => ShowAbout();

            header.Controls.Add(logo, 0, 0);
            header.Controls.Add(titles, 1, 0);
            header.Controls.Add(theme, 2, 0);
            header.Controls.Add(info, 3, 0);
            return header;
        }

        // Two rows: [Çözünürlük | Ölçek], [Kodlayıcı (both columns)].
        Control BuildSettings()
        {
            var card = new Card { ColumnCount = 2 };
            card.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 58));
            card.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 42));

            foreach (var r in Config.Resolutions) resolution.Items.Add(Config.ResolutionLabel(r));
            resolution.SelectedIndex = Math.Max(0, Array.IndexOf(Config.Resolutions, config.Resolution));
            foreach (var s in Config.Scales) scale.Items.Add("%" + s);
            scale.SelectedIndex = Math.Max(0, Array.IndexOf(Config.Scales, config.Scale));
            encoder.Items.AddRange(Config.EncoderNames);
            encoder.SelectedIndex = Math.Max(0, Array.IndexOf(Config.Encoders, config.Encoder));

            card.Controls.Add(Field("Çözünürlük ve Hz", resolution, new Padding(0, 0, 8, 8)), 0, 0);
            card.Controls.Add(Field("Ekran ölçeği", scale, new Padding(0, 0, 0, 8)), 1, 0);
            var enc = Field("Kodlayıcı", encoder, Padding.Empty);
            card.Controls.Add(enc, 0, 1);
            card.SetColumnSpan(enc, 2);
            return card;
        }

        // Caption above a drop-down, as one cell.
        static Control Field(string caption, ComboBox combo, Padding margin)
        {
            var t = new TableLayoutPanel
            {
                Dock = DockStyle.Fill,
                AutoSize = true,
                AutoSizeMode = AutoSizeMode.GrowAndShrink,
                ColumnCount = 1,
                RowCount = 2,
                BackColor = Color.Transparent,
                Margin = margin,
            };
            t.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
            var l = Ui.Label(caption, 8.5f, FontStyle.Regular, TextRole.Muted);
            l.Margin = new Padding(0, 0, 0, 3);
            t.Controls.Add(l, 0, 0);
            t.Controls.Add(combo, 0, 1);
            return t;
        }

        // One row per switch: text on the left, switch on the right.
        Control BuildToggles()
        {
            var card = new Card { ColumnCount = 2 };
            card.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
            card.ColumnStyles.Add(new ColumnStyle(SizeType.AutoSize));
            AddToggle(card, audio, "Ses aktarımı", config.Audio);
            AddToggle(card, touch, "Dokunmatik", config.Touch);
            AddToggle(card, pen, "S-Pen (kalem)", config.Pen);
            return card;
        }

        static void AddToggle(TableLayoutPanel card, ToggleSwitch t, string text, bool value)
        {
            int row = card.RowCount;
            card.RowCount = row + 1;
            card.RowStyles.Add(new RowStyle(SizeType.AutoSize));
            t.Checked = value;
            t.Anchor = AnchorStyles.Right;
            t.Margin = new Padding(8, 3, 0, 3);
            t.AccessibleName = text;
            var name = Ui.Label(text, 9.5f, FontStyle.Regular, TextRole.Text);
            name.Anchor = AnchorStyles.Left | AnchorStyles.Right; // wraps, never runs under the switch
            name.Margin = new Padding(0, 3, 0, 3);
            name.Cursor = Cursors.Hand;
            name.Click += (s, e) => t.Checked = !t.Checked;
            card.Controls.Add(name, 0, row);
            card.Controls.Add(t, 1, row);
        }

        static Label AddStatusRow(TableLayoutPanel card, string name)
        {
            int row = card.RowCount;
            card.RowCount = row + 1;
            card.RowStyles.Add(new RowStyle(SizeType.AutoSize));
            var n = Ui.Label(name, 9.5f, FontStyle.Regular, TextRole.Muted);
            n.Anchor = AnchorStyles.Left;
            n.Margin = new Padding(0, 1, 12, 1);
            var v = Ui.Label("—", 9.5f, FontStyle.Bold, TextRole.Text);
            v.Anchor = AnchorStyles.Left | AnchorStyles.Right; // long device names wrap
            v.TextAlign = ContentAlignment.MiddleRight;
            v.Margin = new Padding(0, 1, 0, 1);
            card.Controls.Add(n, 0, row);
            card.Controls.Add(v, 1, row);
            return v;
        }

        void FitHeight()
        {
            // Minimized, or 0-size mid-resize / DPI move: nothing to measure (and GDI+ would throw).
            if (root == null || !IsHandleCreated || WindowState == FormWindowState.Minimized
                || ClientSize.Width <= 2 || ClientSize.Height <= 2) return;
            int h = root.GetPreferredSize(new Size(ClientSize.Width, 0)).Height;
            // Taller than the screen (huge text scale on a small display): fit and scroll instead.
            int max = Screen.FromControl(this).WorkingArea.Height - (Height - ClientSize.Height);
            root.AutoScroll = h > max;
            if (h > max) h = max;
            if (h > 0 && h != ClientSize.Height) ClientSize = new Size(ClientSize.Width, h);
        }

        protected override void OnLoad(EventArgs e)
        {
            base.OnLoad(e);
            // Drop-downs get their final height (ItemHeight) only once their handles exist: lay the
            // panels out again, innermost first, so every row fits its content.
            Relayout(root);
            FitHeight();
        }

        static void Relayout(Control c)
        {
            foreach (Control child in c.Controls) Relayout(child);
            if (c is TableLayoutPanel || c is FlowLayoutPanel) c.PerformLayout();
        }

        void ApplyTheme()
        {
            var p = ThemeManager.Current;
            BackColor = p.Back;
            ForeColor = p.Text;
            Ui.Apply(this);
            stateText.ForeColor = ToneColor(tone);
            if (IsHandleCreated) ThemeManager.ApplyTitleBar(Handle);
            Invalidate(true);
        }

        static Color ToneColor(Tone t)
        {
            var p = ThemeManager.Current;
            switch (t)
            {
                case Tone.Busy: return p.Warn;
                case Tone.Ok: return p.Ok;
                case Tone.Error: return p.Error;
                default: return p.Muted;
            }
        }

        void ShowStatus(string text, Tone t)
        {
            tone = t;
            stateText.Text = text;
            stateText.ForeColor = ToneColor(t);
        }

        void ShowAbout()
        {
            using (var f = new AboutForm(Icon)) f.ShowDialog(this);
        }

        protected override void OnShown(EventArgs e)
        {
            base.OnShown(e);
            // A crash of a previous run may have left the virtual monitor on: switch it off.
            if (Process.GetProcessesByName("ud-host").Length == 0)
                Background(() => VddController.DisableIfEnabled(), null);
        }

        void UI(Action a)
        {
            if (IsDisposed) return;
            try { BeginInvoke(a); } catch (InvalidOperationException) { }
        }

        // Runs work off the UI thread; then (on the UI thread) done(error or null).
        void Background(Action work, Action<Exception> done)
        {
            var t = new Thread(() =>
            {
                Exception error = null;
                try { work(); } catch (Exception ex) { error = ex; }
                if (done != null) UI(() => done(error));
            }) { IsBackground = true };
            t.Start();
        }

        void ReadSettings()
        {
            config.Resolution = Config.Resolutions[Math.Max(0, resolution.SelectedIndex)];
            config.Scale = Config.Scales[Math.Max(0, scale.SelectedIndex)];
            config.Encoder = Config.Encoders[Math.Max(0, encoder.SelectedIndex)];
            config.Audio = audio.Checked;
            config.Touch = touch.Checked;
            config.Pen = pen.Checked;
        }

        void SettingsChanged()
        {
            ReadSettings();
            config.Save();
            // While sharing, apply by restarting ud-host (the virtual monitor stays on).
            if (state == ShareState.Running)
            {
                restartTimer.Stop();
                restartTimer.Start();
            }
        }

        void SetState(ShareState s, string text, Tone t)
        {
            state = s;
            share.Enabled = s == ShareState.Idle || s == ShareState.Running;
            share.Active = s == ShareState.Running || s == ShareState.Stopping;
            share.Caption = s == ShareState.Idle || s == ShareState.Starting ? "Paylaşımı\nBaşlat" : "Paylaşımı\nDurdur";
            ShowStatus(text, t);
            // Window closed while starting / stopping: finish the shutdown once that settles.
            if (closeWhenStopped)
            {
                if (s == ShareState.Idle) UI(Close);
                else if (s == ShareState.Running) UI(() => StopSharing(null));
            }
        }

        void ClearStatus()
        {
            tabletValue.Text = "—";
            modeValue.Text = "—";
            encoderValue.Text = "—";
            fpsValue.Text = "—";
            sessionAudio = false;
            muted = false;
            audioDevice = null;
            UpdateAudioText();
        }

        void UpdateAudioText()
        {
            if (!config.Audio) audioValue.Text = "Kapalı";
            else if (state != ShareState.Running || tabletValue.Text == "—") audioValue.Text = "Açık (bağlantı bekleniyor)";
            else if (!sessionAudio) audioValue.Text = "Yok";
            else if (muted) audioValue.Text = "Windows'ta sessiz";
            else audioValue.Text = "Açık" + (audioDevice != null ? " — " + audioDevice : "");
        }

        void ToggleSharing()
        {
            if (state == ShareState.Idle) StartSharing();
            else if (state == ShareState.Running) StopSharing(null);
        }

        void StartSharing()
        {
            ReadSettings();
            config.Save();
            SetState(ShareState.Starting, "Sanal ekran açılıyor…", Tone.Busy);
            ClearStatus();
            string warning = null;
            Background(() =>
            {
                switch (VddController.State())
                {
                    case VddState.Disabled: VddController.SetEnabled(true); break;
                    case VddState.Missing: warning = "Sanal ekran sürücüsü kurulu değil: ana ekran yansıtılacak"; break;
                }
                host.Start(config.HostArguments());
            }, error =>
            {
                if (error != null)
                {
                    SetState(ShareState.Idle, "Başlatılamadı: " + error.Message, Tone.Error);
                    Background(() => { host.Stop(); VddController.DisableIfEnabled(); }, null);
                    return;
                }
                SetState(ShareState.Running, warning ?? "Başlatılıyor…", Tone.Busy);
                UpdateAudioText();
            });
        }

        // then: runs on the UI thread once ud-host is down and the virtual monitor is off.
        void StopSharing(Action then)
        {
            restartTimer.Stop();
            SetState(ShareState.Stopping, "Durduruluyor…", Tone.Busy);
            Background(() =>
            {
                host.Stop();
                VddController.DisableIfEnabled();
            }, error =>
            {
                ClearStatus();
                if (error == null) SetState(ShareState.Idle, "Paylaşım kapalı", Tone.Muted);
                else SetState(ShareState.Idle, "Sanal ekran kapatılamadı: " + error.Message, Tone.Error);
                if (then != null) then();
            });
        }

        // Logoff / shutdown / crash: no time for the UI, do it synchronously.
        void StopBlocking()
        {
            try { host.Stop(); } catch { }
            try { VddController.DisableIfEnabled(); } catch { }
        }

        void RestartHost()
        {
            if (state != ShareState.Running) return;
            SetState(ShareState.Starting, "Ayarlar uygulanıyor…", Tone.Busy);
            ClearStatus();
            Background(() =>
            {
                host.Stop();
                host.Start(config.HostArguments());
            }, error =>
            {
                if (error != null)
                {
                    StopSharing(() => ShowStatus("Yeniden başlatılamadı: " + error.Message, Tone.Error));
                    return;
                }
                SetState(ShareState.Running, "Başlatılıyor…", Tone.Busy);
            });
        }

        static string Str(Dictionary<string, object> ev, string key)
        {
            object v;
            return ev.TryGetValue(key, out v) && v != null ? Convert.ToString(v, CultureInfo.InvariantCulture) : null;
        }

        static string Num(Dictionary<string, object> ev, string key, string format)
        {
            object v;
            if (!ev.TryGetValue(key, out v) || v == null) return "—";
            try { return Convert.ToDouble(v, CultureInfo.InvariantCulture).ToString(format, CultureInfo.CurrentCulture); }
            catch { return Convert.ToString(v); }
        }

        static string Capitalize(string s)
        {
            return s.Length == 0 ? s : char.ToUpper(s[0], CultureInfo.InvariantCulture) + s.Substring(1);
        }

        void OnHostStatus(Dictionary<string, object> ev)
        {
            if (state != ShareState.Running) return;
            switch (Str(ev, "ev"))
            {
                case "state":
                    switch (Str(ev, "state"))
                    {
                        case "starting": ShowStatus("Başlatılıyor…", Tone.Busy); break;
                        case "waiting": ClearStatus(); ShowStatus("Tablet bekleniyor: USB kablosunu takın", Tone.Busy); break;
                        case "tablet": ClearStatus(); ShowStatus("Tablete bağlanılıyor…", Tone.Busy); break;
                    }
                    break;
                case "session":
                    tabletValue.Text = Capitalize(Str(ev, "tablet") ?? "Android tablet");
                    modeValue.Text = Str(ev, "width") + "x" + Str(ev, "height") + " @ " + Str(ev, "fps") + " Hz";
                    encoderValue.Text = Str(ev, "encoder") ?? "—";
                    sessionAudio = Str(ev, "audio") == "True";
                    ShowStatus("Bağlı: paylaşım açık", Tone.Ok);
                    UpdateAudioText();
                    break;
                case "fps":
                    fpsValue.Text = Num(ev, "fps", "0") + " fps · " + Num(ev, "mbps", "0.0") + " Mbit/s";
                    break;
                case "audio":
                    audioDevice = Str(ev, "device");
                    UpdateAudioText();
                    break;
                case "volume":
                    muted = Str(ev, "muted") == "True";
                    UpdateAudioText();
                    break;
                case "ended":
                    ClearStatus();
                    ShowStatus("Bağlantı kapandı; yeniden bağlanılıyor…", Tone.Busy);
                    break;
                case "error":
                    ShowStatus("Hata: " + Str(ev, "message"), Tone.Error);
                    break;
            }
        }

        void OnHostExited(int code, string lastLine)
        {
            if (state != ShareState.Running) return;
            StopSharing(() => ShowStatus("ud-host kapandı (kod " + code + ")" + (lastLine != null ? ": " + TrimLog(lastLine) : ""), Tone.Error));
        }

        static string TrimLog(string logLine)
        {
            // "[time LEVEL module] message" -> message
            int i = logLine.IndexOf("] ", StringComparison.Ordinal);
            return i >= 0 ? logLine.Substring(i + 2) : logLine;
        }

        protected override void OnFormClosing(FormClosingEventArgs e)
        {
            if (state != ShareState.Idle && e.CloseReason != CloseReason.WindowsShutDown)
            {
                e.Cancel = true;
                if (closeWhenStopped) return;
                closeWhenStopped = true; // SetState closes the window once sharing is off
                if (state == ShareState.Running) StopSharing(null);
                return;
            }
            if (e.CloseReason == CloseReason.WindowsShutDown) StopBlocking();
            base.OnFormClosing(e);
        }

        protected override bool ProcessCmdKey(ref Message msg, Keys keyData)
        {
            if (keyData == Keys.F1) { ShowAbout(); return true; }
            return base.ProcessCmdKey(ref msg, keyData);
        }
    }
}
