// USB Display icon generator (System.Drawing, .NET Framework 4 csc, C# 5).
// Draws the mark as anti-aliased vector shapes at every target size (no bitmap downscaling, so
// 16 and 32 px stay crisp with a simplified glyph) and writes:
//   assets/icon/usb-display.ico              16, 24, 32, 48, 64, 128, 256 (PNG entries)
//   assets/icon/usb-display-1024.png         preview / store artwork
//   client-android/.../mipmap-*/ic_launcher_foreground.png   adaptive icon foreground (108 dp)
//
// Usage: IconGen.exe <repo root>     (tools/icon/build-icons.ps1 compiles and runs it)
using System;
using System.Collections.Generic;
using System.Drawing;
using System.Drawing.Drawing2D;
using System.Drawing.Imaging;
using System.IO;

static class IconGen
{
    // Palette: dark navy tile, neon cyan + blue strokes.
    static readonly Color BgTop = Color.FromArgb(0x0B, 0x12, 0x20);
    static readonly Color BgBottom = Color.FromArgb(0x13, 0x22, 0x40);
    static readonly Color Cyan = Color.FromArgb(0x22, 0xD3, 0xEE);
    static readonly Color Blue = Color.FromArgb(0x3B, 0x82, 0xF6);
    static readonly Color ScreenFill = Color.FromArgb(0x0E, 0x17, 0x29);
    static readonly Color PenBody = Color.FromArgb(0xE0, 0xF2, 0xFE);

    static int Main(string[] args)
    {
        var root = args.Length > 0 ? args[0] : ".";
        var iconDir = Path.Combine(root, @"assets\icon");
        Directory.CreateDirectory(iconDir);

        var sizes = new[] { 16, 24, 32, 48, 64, 128, 256 };
        var pngs = new List<byte[]>();
        foreach (var s in sizes) pngs.Add(Png(RenderTile(s)));
        WriteIco(Path.Combine(iconDir, "usb-display.ico"), sizes, pngs);
        RenderTile(1024).Save(Path.Combine(iconDir, "usb-display-1024.png"), ImageFormat.Png);

        // Android adaptive foreground: 108 dp canvas, glyph inside the 66 dp safe circle.
        var res = Path.Combine(root, @"client-android\app\src\main\res");
        var densities = new[] { "mdpi", "hdpi", "xhdpi", "xxhdpi", "xxxhdpi" };
        var scales = new[] { 1.0f, 1.5f, 2.0f, 3.0f, 4.0f };
        for (int i = 0; i < densities.Length; i++)
        {
            int px = (int)Math.Round(108 * scales[i]);
            var dir = Path.Combine(res, "mipmap-" + densities[i]);
            Directory.CreateDirectory(dir);
            RenderForeground(px).Save(Path.Combine(dir, "ic_launcher_foreground.png"), ImageFormat.Png);
        }
        if (args.Length > 1)
            for (int i = 0; i < sizes.Length; i++) File.WriteAllBytes(Path.Combine(args[1], "ico-" + sizes[i] + ".png"), pngs[i]);
        Console.WriteLine("Icons written to " + Path.GetFullPath(iconDir) + " and " + Path.GetFullPath(res));
        return 0;
    }

    static Graphics Canvas(Bitmap bmp)
    {
        var g = Graphics.FromImage(bmp);
        g.SmoothingMode = SmoothingMode.AntiAlias;
        g.PixelOffsetMode = PixelOffsetMode.HighQuality;
        g.CompositingQuality = CompositingQuality.HighQuality;
        g.InterpolationMode = InterpolationMode.HighQualityBicubic;
        g.Clear(Color.Transparent);
        return g;
    }

    // Full icon: rounded tile + glyph, designed on a 1024 grid.
    static Bitmap RenderTile(int size)
    {
        var bmp = new Bitmap(size, size, PixelFormat.Format32bppArgb);
        using (var g = Canvas(bmp))
        {
            float k = size / 1024f;
            g.ScaleTransform(k, k);
            float inset = size <= 16 ? 0 : 24;
            float r = size <= 16 ? 180 : 220;
            using (var path = RoundRect(inset, inset, 1024 - 2 * inset, 1024 - 2 * inset, r))
            using (var bg = new LinearGradientBrush(new PointF(0, 0), new PointF(1024, 1024), BgTop, BgBottom))
                g.FillPath(bg, path);
            DrawGlyph(g, size);
        }
        return bmp;
    }

    // Adaptive foreground: transparent, glyph centred and scaled into the safe zone.
    static Bitmap RenderForeground(int size)
    {
        var bmp = new Bitmap(size, size, PixelFormat.Format32bppArgb);
        using (var g = Canvas(bmp))
        {
            // Glyph occupies roughly x 150..900, y 190..870 of the 1024 grid (centre ~525, 530).
            float k = size / 1024f * 0.62f;
            g.TranslateTransform(size / 2f, size / 2f);
            g.ScaleTransform(k, k);
            g.TranslateTransform(-525, -530);
            DrawGlyph(g, 256); // full detail
        }
        return bmp;
    }

    // Two displays (tablet behind, monitor in front), a USB-C plug and, from 48 px up, a pen.
    static void DrawGlyph(Graphics g, int size)
    {
        bool tiny = size <= 24, small = size <= 32, glow = size >= 64, pen = size >= 48;
        float stroke = tiny ? 70 : small ? 56 : 40;

        // Back display (tablet).
        var back = new RectangleF(360, 190, 540, 360);
        if (tiny) back = new RectangleF(400, 170, 500, 360);
        Neon(g, RoundRect(back, 46), Blue, stroke * 0.85f, glow, null);

        // Front display (monitor), filled so it hides the tablet behind it.
        var front = new RectangleF(150, 330, 540, 370);
        if (tiny) front = new RectangleF(110, 340, 560, 400);
        Neon(g, RoundRect(front, 46), Cyan, stroke, glow, ScreenFill);

        // USB-C cable + plug below the monitor.
        float cx = front.X + front.Width / 2;
        float cableTop = front.Bottom + stroke / 2, plugTop = tiny ? 800 : 775;
        if (!tiny)
            using (var cable = new Pen(Cyan, stroke * 0.7f) { StartCap = LineCap.Flat, EndCap = LineCap.Flat })
                g.DrawLine(cable, cx, cableTop, cx, plugTop + 4);
        float plugW = tiny ? 300 : 230, plugH = tiny ? 130 : 100;
        using (var plug = RoundRect(cx - plugW / 2, plugTop, plugW, plugH, plugH / 2))
        using (var b = new SolidBrush(Cyan))
            g.FillPath(b, plug);
        if (!small)
            using (var slot = RoundRect(cx - plugW / 2 + 42, plugTop + plugH / 2 - 14, plugW - 84, 28, 14))
            using (var b = new SolidBrush(ScreenFill))
                g.FillPath(b, slot);

        // Pen across the tablet, tip resting on the monitor.
        if (pen)
        {
            var from = new PointF(880, 250);
            var to = new PointF(650, 480);
            using (var body = new Pen(PenBody, 54) { StartCap = LineCap.Round, EndCap = LineCap.Flat })
                g.DrawLine(body, from, to);
            // Tip: a triangle continuing the pen direction.
            float dx = to.X - from.X, dy = to.Y - from.Y, len = (float)Math.Sqrt(dx * dx + dy * dy);
            float ux = dx / len, uy = dy / len, nx = -uy, ny = ux;
            var tip = new[]
            {
                new PointF(to.X + nx * 27, to.Y + ny * 27),
                new PointF(to.X - nx * 27, to.Y - ny * 27),
                new PointF(to.X + ux * 70, to.Y + uy * 70),
            };
            using (var b = new SolidBrush(Cyan))
                g.FillPolygon(b, tip);
        }
    }

    // Stroke with an optional soft glow (wider translucent passes) and fill.
    static void Neon(Graphics g, GraphicsPath path, Color color, float width, bool glow, Color? fill)
    {
        using (path)
        {
            if (glow)
                for (int i = 14; i >= 1; i--)
                    using (var p = new Pen(Color.FromArgb(9, color), width + i * 7) { LineJoin = LineJoin.Round })
                        g.DrawPath(p, path);
            if (fill.HasValue)
                using (var b = new SolidBrush(fill.Value))
                    g.FillPath(b, path);
            using (var p = new Pen(color, width) { LineJoin = LineJoin.Round })
                g.DrawPath(p, path);
        }
    }

    static GraphicsPath RoundRect(RectangleF r, float radius)
    {
        return RoundRect(r.X, r.Y, r.Width, r.Height, radius);
    }

    static GraphicsPath RoundRect(float x, float y, float w, float h, float r)
    {
        float d = Math.Min(2 * r, Math.Min(w, h));
        var p = new GraphicsPath();
        p.AddArc(x, y, d, d, 180, 90);
        p.AddArc(x + w - d, y, d, d, 270, 90);
        p.AddArc(x + w - d, y + h - d, d, d, 0, 90);
        p.AddArc(x, y + h - d, d, d, 90, 90);
        p.CloseFigure();
        return p;
    }

    static byte[] Png(Bitmap bmp)
    {
        using (bmp)
        using (var ms = new MemoryStream())
        {
            bmp.Save(ms, ImageFormat.Png);
            return ms.ToArray();
        }
    }

    // ICO container with PNG-compressed entries (Windows Vista and later).
    static void WriteIco(string path, int[] sizes, List<byte[]> pngs)
    {
        using (var w = new BinaryWriter(File.Create(path)))
        {
            w.Write((short)0);
            w.Write((short)1);
            w.Write((short)sizes.Length);
            int offset = 6 + 16 * sizes.Length;
            for (int i = 0; i < sizes.Length; i++)
            {
                w.Write((byte)(sizes[i] >= 256 ? 0 : sizes[i]));
                w.Write((byte)(sizes[i] >= 256 ? 0 : sizes[i]));
                w.Write((byte)0);
                w.Write((byte)0);
                w.Write((short)1);
                w.Write((short)32);
                w.Write(pngs[i].Length);
                w.Write(offset);
                offset += pngs[i].Length;
            }
            foreach (var png in pngs) w.Write(png);
        }
    }
}
