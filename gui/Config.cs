// Settings of the control panel: %LOCALAPPDATA%\UsbDisplay\config.json.

using System;
using System.IO;
using System.Text;
using System.Web.Script.Serialization;

namespace UsbDisplay
{
    public class Config
    {
        public string Resolution = "2800x1752@120";
        public int Scale = 175;
        public string Encoder = "auto";
        public string Theme = "system";
        public bool Audio = true;
        public bool Touch = true;
        public bool Pen = true;

        public static readonly string Dir = Path.Combine(
            Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData), "UsbDisplay");
        static readonly string FilePath = Path.Combine(Dir, "config.json");

        public static readonly string[] Resolutions = { "2800x1752@120", "2560x1600@120", "1920x1080@120", "1920x1080@60" };
        public static readonly int[] Scales = { 100, 125, 150, 175, 200 };
        // ud-host --encoder values and their labels.
        public static readonly string[] Encoders = { "auto", "qsv", "nvenc", "amf", "x264" };
        public static readonly string[] EncoderNames = { "Otomatik", "Intel QSV", "NVIDIA NVENC", "AMD AMF", "CPU (x264)" };

        public static Config Load()
        {
            Config c = null;
            try
            {
                if (File.Exists(FilePath))
                    c = new JavaScriptSerializer().Deserialize<Config>(File.ReadAllText(FilePath, Encoding.UTF8));
            }
            catch { }
            if (c == null) c = new Config();
            // Unknown values (older / hand-edited file): back to the defaults.
            if (Array.IndexOf(Resolutions, c.Resolution) < 0) c.Resolution = Resolutions[0];
            if (Array.IndexOf(Scales, c.Scale) < 0) c.Scale = 175;
            if (Array.IndexOf(Encoders, c.Encoder) < 0) c.Encoder = "auto";
            return c;
        }

        public void Save()
        {
            try
            {
                Directory.CreateDirectory(Dir);
                File.WriteAllText(FilePath, new JavaScriptSerializer().Serialize(this), new UTF8Encoding(false));
            }
            catch { }
        }

        public static string ResolutionLabel(string resolution)
        {
            var parts = resolution.Split('@');
            return parts[0] + " @ " + parts[1] + " Hz";
        }

        public string HostArguments()
        {
            var parts = Resolution.Split('@');
            var sb = new StringBuilder("--gui");
            sb.Append(" --resolution ").Append(parts[0]);
            sb.Append(" --fps ").Append(parts[1]);
            sb.Append(" --scale ").Append(Scale);
            sb.Append(" --encoder ").Append(Encoder);
            if (!Audio) sb.Append(" --no-audio");
            if (!Touch) sb.Append(" --no-touch");
            if (!Pen) sb.Append(" --no-pen");
            return sb.ToString();
        }
    }
}
