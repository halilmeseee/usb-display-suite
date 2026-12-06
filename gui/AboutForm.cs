// "Hakkında" dialog: version, licences, FFmpeg GPL notice, signature. Layout panels only.

using System;
using System.Drawing;
using System.IO;
using System.Windows.Forms;

namespace UsbDisplay
{
    class AboutForm : Form
    {
        readonly TableLayoutPanel root;

        public AboutForm(Icon icon)
        {
            SuspendLayout(); // AutoScale (Dpi) runs at ResumeLayout
            Text = "Hakkında";
            FormBorderStyle = FormBorderStyle.FixedDialog;
            MaximizeBox = MinimizeBox = false;
            ShowInTaskbar = false;
            StartPosition = FormStartPosition.CenterParent;
            Ui.Dpi(this);
            Font = Ui.Font(9f, FontStyle.Regular);
            ClientSize = new Size(400, 300); // height: FitHeight
            if (icon != null) Icon = icon;

            root = new TableLayoutPanel
            {
                Dock = DockStyle.Fill,
                ColumnCount = 2,
                Padding = new Padding(20, 18, 20, 16),
                BackColor = Color.Transparent,
            };
            root.ColumnStyles.Add(new ColumnStyle(SizeType.AutoSize));
            root.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));

            var pic = new PictureBox
            {
                Image = icon != null ? new Icon(icon, 48, 48).ToBitmap() : null,
                SizeMode = PictureBoxSizeMode.Zoom,
                Size = new Size(48, 48),
                Margin = new Padding(0, 0, 12, 0),
                BackColor = Color.Transparent,
            };
            var heading = new FlowLayoutPanel
            {
                FlowDirection = FlowDirection.TopDown,
                AutoSize = true,
                WrapContents = false,
                BackColor = Color.Transparent,
                Margin = Padding.Empty,
                Anchor = AnchorStyles.Left,
            };
            heading.Controls.Add(Ui.Label("USB Display", 16f, FontStyle.Bold, TextRole.Title));
            heading.Controls.Add(Ui.Label("Sürüm " + BuildInfo.Version, 9f, FontStyle.Regular, TextRole.Muted));
            root.Controls.Add(pic, 0, 0);
            root.Controls.Add(heading, 1, 0);

            int row = 1;
            Action<Control> add = c =>
            {
                c.Anchor = AnchorStyles.Left | AnchorStyles.Right; // wraps to the column width
                root.Controls.Add(c, 0, row);
                root.SetColumnSpan(c, 2);
                row++;
            };
            var body = Ui.Label(
                "Android tableti USB ile ikinci ekran, hoparlör ve kalem tableti olarak kullanır.\n\n" +
                "Açık kaynak, MIT lisansı. FFmpeg " + BuildInfo.FfmpegVersion + " içerir: GPLv3+ lisanslıdır, " +
                "kaynak kodu aşağıdaki bağlantıdadır.", 9f, FontStyle.Regular, TextRole.Text);
            body.Margin = new Padding(0, 14, 0, 10);
            add(body);

            var links = new FlowLayoutPanel { AutoSize = true, BackColor = Color.Transparent, Margin = Padding.Empty };
            links.Controls.Add(Link("Proje sayfası", BuildInfo.Url));
            links.Controls.Add(Link("FFmpeg kaynak kodu", BuildInfo.FfmpegSourceUrl));
            links.Controls.Add(Link("Lisanslar", Path.Combine(AppDomain.CurrentDomain.BaseDirectory, "FFmpeg-LICENSE.txt")));
            add(links);

            var sign = Ui.Label("Made by Halil with lots of AI", 10f, FontStyle.Italic, TextRole.Accent);
            sign.Margin = new Padding(0, 12, 0, 12);
            add(sign);

            var ok = new Button
            {
                Text = "Kapat",
                DialogResult = DialogResult.OK,
                FlatStyle = FlatStyle.Flat,
                AutoSize = true,
                Padding = new Padding(10, 2, 10, 2),
                Anchor = AnchorStyles.Right,
            };
            AcceptButton = CancelButton = ok;
            root.Controls.Add(ok, 0, row);
            root.SetColumnSpan(ok, 2);
            Controls.Add(root);

            ThemeManager.Bind(this, ApplyTheme);
            ResumeLayout(false);
            PerformLayout();
        }

        protected override void OnLoad(EventArgs e)
        {
            base.OnLoad(e);
            ClientSize = new Size(ClientSize.Width, root.GetPreferredSize(new Size(ClientSize.Width, 0)).Height);
        }

        void ApplyTheme()
        {
            BackColor = ThemeManager.Current.Back;
            Ui.Apply(this);
            if (IsHandleCreated) ThemeManager.ApplyTitleBar(Handle);
        }

        static LinkLabel Link(string text, string target)
        {
            var l = new LinkLabel { Text = text, AutoSize = true, BackColor = Color.Transparent, Margin = new Padding(0, 0, 14, 0) };
            l.LinkClicked += (s, e) => Ui.Open(target);
            return l;
        }
    }
}
