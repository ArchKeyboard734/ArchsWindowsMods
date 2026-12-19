using System; using System.IO; using System.Drawing; using System.Drawing.Drawing2D; using System.Drawing.Imaging;
using System.Collections.Generic; using System.Text.RegularExpressions; using System.Globalization;
public static class SvgIco {
    // the logo's shapes: (matrix a b c d e f, path of M/L/Z only, fill colour)
    static List<Tuple<float[], string, string>> Load(string svg) {
        var list = new List<Tuple<float[], string, string>>();
        var rx = new Regex("<g transform=\"matrix\\(([^)]*)\\)\">\\s*<path d=\"([^\"]*)\" style=\"fill:([^;\"]*)");
        foreach (Match m in rx.Matches(svg)) {
            var a = Array.ConvertAll(m.Groups[1].Value.Split(','), s => float.Parse(s, CultureInfo.InvariantCulture));
            list.Add(Tuple.Create(a, m.Groups[2].Value, m.Groups[3].Value));
        }
        return list;
    }
    static GraphicsPath Path(string d) {
        var p = new GraphicsPath(FillMode.Alternate); var pts = new List<PointF>();
        foreach (Match t in Regex.Matches(d, "([MLZ])([^MLZ]*)")) {
            var c = t.Groups[1].Value;
            if (c == "M" && pts.Count > 0) { p.AddPolygon(pts.ToArray()); pts.Clear(); }
            if (c == "Z") { if (pts.Count > 0) { p.AddPolygon(pts.ToArray()); pts.Clear(); } continue; }
            var n = t.Groups[2].Value.Split(','); pts.Add(new PointF(float.Parse(n[0], CultureInfo.InvariantCulture), float.Parse(n[1], CultureInfo.InvariantCulture)));
        }
        if (pts.Count > 0) p.AddPolygon(pts.ToArray());
        return p;
    }
    static Color Col(string hex, Color red) {
        hex = hex.TrimStart('#'); if (hex.Length == 3) hex = "" + hex[0] + hex[0] + hex[1] + hex[1] + hex[2] + hex[2];
        var c = Color.FromArgb(Convert.ToInt32(hex.Substring(0, 2), 16), Convert.ToInt32(hex.Substring(2, 2), 16), Convert.ToInt32(hex.Substring(4, 2), 16));
        return (c.R == 0xE3 && c.G == 0x13 && c.B == 0x00) ? red : c; // the red can be swapped (grey "off" icon)
    }
    public static Bitmap Render(string svg, int size, Color red) {
        // drawn 4x larger and scaled down, for clean edges at every size
        int big = size * 4;
        var b = new Bitmap(big, big, PixelFormat.Format32bppArgb);
        using (var g = Graphics.FromImage(b)) {
            g.SmoothingMode = SmoothingMode.AntiAlias; g.PixelOffsetMode = PixelOffsetMode.HighQuality;
            g.ScaleTransform(big / 256f, big / 256f);
            foreach (var s in Load(svg)) {
                var st = g.Save();
                g.MultiplyTransform(new Matrix(s.Item1[0], s.Item1[1], s.Item1[2], s.Item1[3], s.Item1[4], s.Item1[5]));
                using (var br = new SolidBrush(Col(s.Item3, red))) g.FillPath(br, Path(s.Item2));
                g.Restore(st);
            }
        }
        var o = new Bitmap(size, size, PixelFormat.Format32bppArgb);
        using (var g = Graphics.FromImage(o)) { g.InterpolationMode = InterpolationMode.HighQualityBicubic; g.PixelOffsetMode = PixelOffsetMode.HighQuality; g.DrawImage(b, new Rectangle(0, 0, size, size), 0, 0, big, big, GraphicsUnit.Pixel); }
        b.Dispose(); return o;
    }
    public static void Ico(string svgPath, string icoPath, Color red) {
        var svg = File.ReadAllText(svgPath);
        int[] sizes = { 16, 20, 24, 32, 40, 48, 64, 96, 128, 256 };
        var pngs = new List<byte[]>();
        foreach (var z in sizes) { var ms = new MemoryStream(); using (var bm = Render(svg, z, red)) bm.Save(ms, ImageFormat.Png); pngs.Add(ms.ToArray()); }
        using (var w = new BinaryWriter(File.Create(icoPath))) {
            w.Write((short)0); w.Write((short)1); w.Write((short)sizes.Length);
            int off = 6 + 16 * sizes.Length;
            for (int i = 0; i < sizes.Length; i++) {
                w.Write((byte)(sizes[i] >= 256 ? 0 : sizes[i])); w.Write((byte)(sizes[i] >= 256 ? 0 : sizes[i]));
                w.Write((byte)0); w.Write((byte)0); w.Write((short)1); w.Write((short)32); w.Write(pngs[i].Length); w.Write(off); off += pngs[i].Length;
            }
            foreach (var p in pngs) w.Write(p);
        }
    }
    public static void Preview(string svgPath, string outPath) {
        var svg = File.ReadAllText(svgPath);
        int[] sizes = { 16, 20, 24, 32, 48, 96, 256 };
        var o = new Bitmap(620, 270); var g = Graphics.FromImage(o); g.Clear(Color.FromArgb(32, 32, 32)); int x = 8;
        foreach (var z in sizes) { using (var bm = Render(svg, z, Color.FromArgb(0xE3, 0x13, 0x00))) g.DrawImage(bm, x, 8, z, z); x += z + 10; }
        using (var bm = Render(svg, 24, Color.FromArgb(0x8A, 0x8A, 0x8A))) g.DrawImage(bm, 8, 120, 24, 24);
        g.Dispose(); o.Save(outPath);
    }
}
