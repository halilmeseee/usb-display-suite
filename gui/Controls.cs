// Owner-drawn controls. They paint from ThemeManager.Current and size from their font, so they
// scale with the DPI (AutoScaleMode.Dpi scales fonts; sizes follow).

using System;
using System.Drawing;
using System.Drawing.Drawing2D;
using System.Windows.Forms;

namespace UsbDisplay
{
    // Base: double-buffered, transparent, keyboard-clickable (Space / Enter).
    abstract class PaintedControl : Control
    {
        protected bool Hover;

        protected PaintedControl()
        {
            SetStyle(ControlStyles.AllPaintingInWmPaint | ControlStyles.OptimizedDoubleBuffer |
                ControlStyles.ResizeRedraw | ControlStyles.UserPaint | ControlStyles.SupportsTransparentBackColor, true);
            BackColor = Color.Transparent;
            Cursor = Cursors.Hand;
            TabStop = true;
            // Laid out at GetPreferredSize (font-relative, so DPI-correct), not at a scaled fixed size.
            AutoSize = true;
        }

        protected override void OnMouseEnter(EventArgs e) { base.OnMouseEnter(e); Hover = true; Invalidate(); }
        protected override void OnMouseLeave(EventArgs e) { base.OnMouseLeave(e); Hover = false; Invalidate(); }
        protected override void OnEnabledChanged(EventArgs e) { base.OnEnabledChanged(e); Invalidate(); }
        protected override void OnGotFocus(EventArgs e) { base.OnGotFocus(e); Invalidate(); }
        protected override void OnLostFocus(EventArgs e) { base.OnLostFocus(e); Invalidate(); }

        protected override void OnKeyDown(KeyEventArgs e)
        {
            base.OnKeyDown(e);
            if (e.KeyCode == Keys.Space || e.KeyCode == Keys.Enter) OnClick(EventArgs.Empty);
        }

        // One "em" of the control's font in pixels: the unit for DPI-proportional geometry.
        protected float Em { get { return Font.Height; } }
    }

    class ToggleSwitch : PaintedControl
    {
        bool on;
        public event EventHandler CheckedChanged;

        public bool Checked
        {
            get { return on; }
            set
            {
                if (on == value) return;
                on = value;
                Invalidate();
                if (CheckedChanged != null) CheckedChanged(this, EventArgs.Empty);
            }
        }

        public override Size GetPreferredSize(Size proposed)
        {
            int h = (int)Math.Round(Em * 1.25f);
            return new Size(h * 2 - h / 6, h);
        }

        protected override void OnClick(EventArgs e) { base.OnClick(e); if (Enabled) Checked = !Checked; }

        protected override void OnPaint(PaintEventArgs e)
        {
            if (!Ui.CanPaint(this)) return;
            var p = ThemeManager.Current;
            var g = e.Graphics;
            g.SmoothingMode = SmoothingMode.AntiAlias;
            var r = new RectangleF(1, 1, Width - 2.5f, Height - 2.5f);
            using (var path = ThemeManager.Rounded(r, r.Height / 2))
            {
                using (var b = new SolidBrush(Enabled && on ? p.Accent : p.Off)) g.FillPath(b, path);
                if (Focused) using (var pen = new Pen(p.Text, 1)) g.DrawPath(pen, path);
            }
            float inset = r.Height * 0.14f;
            float d = r.Height - inset * 2;
            float x = on ? r.Right - d - inset : r.X + inset;
            using (var b = new SolidBrush(Enabled ? Color.White : p.Muted))
                g.FillEllipse(b, x, r.Y + inset, d, d);
        }
    }

    // The big round start / stop button; keeps a square, centred inside its bounds.
    class ShareButton : PaintedControl
    {
        bool active;
        string caption = "Paylaşımı\nBaşlat";

        public ShareButton() { AutoSize = false; }

        public bool Active { get { return active; } set { active = value; Invalidate(); } }
        public string Caption { get { return caption; } set { caption = value; Invalidate(); } }

        protected override void OnPaint(PaintEventArgs e)
        {
            if (!Ui.CanPaint(this)) return;
            var p = ThemeManager.Current;
            var g = e.Graphics;
            g.SmoothingMode = SmoothingMode.AntiAlias;
            g.TextRenderingHint = System.Drawing.Text.TextRenderingHint.AntiAliasGridFit;
            float size = Math.Min(Width, Height) - 2;
            var outer = new RectangleF((Width - size) / 2, (Height - size) / 2, size, size);
            Color a, b;
            if (!Enabled) { a = p.Off; b = p.CardBorder; }
            else if (active) { a = p.Stop; b = p.Stop2; }
            else { a = p.Accent; b = p.Accent2; }

            float ring = size * 0.07f;
            for (int i = 0; i < 6; i++)
            {
                var halo = RectangleF.Inflate(outer, -i * ring / 6, -i * ring / 6);
                using (var pen = new Pen(Color.FromArgb(Enabled ? (Hover ? 40 : 24) : 12, a), ring / 6))
                    g.DrawEllipse(pen, halo);
            }
            var inner = RectangleF.Inflate(outer, -ring, -ring);
            using (var brush = new LinearGradientBrush(inner, a, b, 45f))
                g.FillEllipse(brush, inner);
            if (Hover && Enabled)
                using (var veil = new SolidBrush(Color.FromArgb(28, Color.White)))
                    g.FillEllipse(veil, inner);
            if (Focused)
                using (var pen = new Pen(Color.FromArgb(170, Color.White), 1.5f) { DashStyle = DashStyle.Dot })
                    g.DrawEllipse(pen, RectangleF.Inflate(inner, -ring / 2, -ring / 2));

            using (var fmt = new StringFormat { Alignment = StringAlignment.Center, LineAlignment = StringAlignment.Center })
            using (var text = new SolidBrush(Enabled ? Color.White : p.Muted))
                g.DrawString(caption, Font, text, inner, fmt);
        }
    }

    // Minimal vector "ⓘ": a ring, a dot and a stem drawn with anti-aliased paths (no glyph).
    class InfoButton : PaintedControl
    {
        public override Size GetPreferredSize(Size proposed)
        {
            int s = (int)Math.Round(Em * 1.5f);
            return new Size(s, s);
        }


        protected override void OnPaint(PaintEventArgs e)
        {
            if (!Ui.CanPaint(this)) return;
            var p = ThemeManager.Current;
            var g = e.Graphics;
            g.SmoothingMode = SmoothingMode.AntiAlias;
            g.PixelOffsetMode = PixelOffsetMode.HighQuality;
            float s = Math.Min(Width, Height);
            float stroke = Math.Max(1.2f, s / 15f);
            var r = new RectangleF((Width - s) / 2 + stroke, (Height - s) / 2 + stroke, s - stroke * 2, s - stroke * 2);
            var color = Hover || Focused ? p.Accent : p.Muted;
            if (Hover || Focused)
                using (var b = new SolidBrush(Color.FromArgb(p.IsDark ? 40 : 28, p.Accent))) g.FillEllipse(b, r);
            using (var pen = new Pen(color, stroke)) g.DrawEllipse(pen, r);

            float cx = r.X + r.Width / 2;
            float dot = r.Width * 0.13f;
            using (var b = new SolidBrush(color))
                g.FillEllipse(b, cx - dot / 2, r.Y + r.Height * 0.24f, dot, dot);
            using (var pen = new Pen(color, r.Width * 0.11f) { StartCap = LineCap.Round, EndCap = LineCap.Round })
                g.DrawLine(pen, cx, r.Y + r.Height * 0.46f, cx, r.Y + r.Height * 0.74f);
        }
    }

    // Flat, theme-coloured drop-down list.
    class ThemedCombo : ComboBox
    {
        public ThemedCombo()
        {
            DropDownStyle = ComboBoxStyle.DropDownList;
            DrawMode = DrawMode.OwnerDrawFixed;
            FlatStyle = FlatStyle.Flat;
            // Anchored, not docked: a drop-down list's height comes from ItemHeight, and the row
            // must follow it (a docked combo gets the row's height and its text is clipped).
            Anchor = AnchorStyles.Left | AnchorStyles.Right;
            Margin = new Padding(0, 2, 0, 0);
            IntegralHeight = false;
        }

        // Item (and so control) height from the font in effect, inherited fonts included.
        void FitItemHeight() { ItemHeight = (int)Math.Round(Font.Height * 1.5f); }
        // ComboBox measures itself from the font, not ItemHeight: report the real height to layouts.
        public override Size GetPreferredSize(Size proposed)
        {
            var s = base.GetPreferredSize(proposed);
            return new Size(s.Width, Math.Max(s.Height, ItemHeight + 6));
        }
        protected override void OnFontChanged(EventArgs e) { base.OnFontChanged(e); FitItemHeight(); }
        protected override void OnParentFontChanged(EventArgs e) { base.OnParentFontChanged(e); FitItemHeight(); }
        protected override void OnHandleCreated(EventArgs e) { base.OnHandleCreated(e); FitItemHeight(); }

        protected override void OnDrawItem(DrawItemEventArgs e)
        {
            if (e.Index < 0 || e.Bounds.Width <= 2 || e.Bounds.Height <= 2) return;
            var p = ThemeManager.Current;
            bool selected = (e.State & DrawItemState.Selected) != 0 && (e.State & DrawItemState.ComboBoxEdit) == 0;
            using (var b = new SolidBrush(selected ? p.CardBorder : p.Input))
                e.Graphics.FillRectangle(b, e.Bounds);
            int pad = Font.Height / 3;
            TextRenderer.DrawText(e.Graphics, GetItemText(Items[e.Index]), Font,
                new Rectangle(e.Bounds.X + pad, e.Bounds.Y, e.Bounds.Width - pad, e.Bounds.Height),
                Enabled ? p.Text : p.Muted, TextFormatFlags.VerticalCenter | TextFormatFlags.Left | TextFormatFlags.EndEllipsis);
        }
    }

    // Rounded card; a TableLayoutPanel so its content lays itself out.
    class Card : TableLayoutPanel
    {
        public Card()
        {
            SetStyle(ControlStyles.AllPaintingInWmPaint | ControlStyles.OptimizedDoubleBuffer |
                ControlStyles.ResizeRedraw | ControlStyles.UserPaint, true);
            Dock = DockStyle.Fill;
            AutoSize = true;
            AutoSizeMode = AutoSizeMode.GrowAndShrink;
            Padding = new Padding(14, 9, 14, 9);
            Margin = new Padding(0, 0, 0, 8);
        }

        protected override void OnPaintBackground(PaintEventArgs e)
        {
            var p = ThemeManager.Current;
            var g = e.Graphics;
            // Window colour first, so the area outside the rounded corners is not left black (the
            // parent layout panel is transparent: its BackColor has alpha 0 and paints nothing).
            g.Clear(Ui.OpaqueBack(this));
            if (!Ui.CanPaint(this)) return;
            g.SmoothingMode = SmoothingMode.AntiAlias;
            var r = new RectangleF(0.5f, 0.5f, Width - 1.5f, Height - 1.5f);
            using (var path = ThemeManager.Rounded(r, Font.Height * 0.7f))
            {
                using (var b = new SolidBrush(p.Card)) g.FillPath(b, path);
                using (var pen = new Pen(p.CardBorder)) g.DrawPath(pen, path);
            }
        }
    }
}
