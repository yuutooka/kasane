using System.Text.Json;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml.Media.Imaging;
using Microsoft.UI.Xaml.Shapes;
using Windows.Foundation;

namespace Kasane.Panel.Services;

/// <summary>
/// 見本の部品: 本物の処理の途中の絵（%USERPROFILE%\.kasane\panel-samples の parts-*.png）と、その輪郭（parts.json）、字の輪郭（sheets.json）。
/// 位置はどれも、横 1280・縦 314 の見本の絵の中。無ければ null（部品に分けた頁は出さない）。
/// </summary>
public sealed class SampleParts
{
    public const double Width = 1280, Height = 314;

    /// <summary>画面の絵（parts-screen）の上下の余り。後ろの画面を縦に送っても、端が空かないように。</summary>
    public double Margin { get; private init; }
    /// <summary>札の四角。</summary>
    public Rect Plate { get; private init; }
    readonly Dictionary<string, float[][]> _lines = [];
    readonly Dictionary<(string, int), BitmapImage> _pictures = [];
    readonly Dictionary<string, (float X, float Y, float Light)[]> _dots = [];

    /// <summary>部品の絵から取った点（見本の絵の中の位置と、明るさ 0〜1）。左から順。screen・letters・fill・soft・rect・brush・slip・text。</summary>
    public (float X, float Y, float Light)[] Dots(string name) => _dots.GetValueOrDefault(name, []);

    public static SampleParts? Load()
    {
        try
        {
            using var parts = JsonDocument.Parse(File.ReadAllText(PathOf("parts.json")));
            using var letters = JsonDocument.Parse(File.ReadAllText(PathOf("sheets.json")));
            var root = parts.RootElement;
            var plate = root.GetProperty("slipBox").Deserialize<double[]>()!;
            var found = new SampleParts
            {
                Margin = root.GetProperty("margin").GetDouble(),
                Plate = new Rect(plate[0], plate[1], plate[2] - plate[0], plate[3] - plate[1]),
            };
            foreach (var name in new[] { "mask", "soft", "rect", "brush", "slip" }) found._lines[name] = root.GetProperty(name).Deserialize<float[][]>()!;
            found._lines["plate"] = [[(float)plate[0], (float)plate[1], (float)plate[2], (float)plate[1], (float)plate[2], (float)plate[3], (float)plate[0], (float)plate[3]]];
            if (root.TryGetProperty("dots", out var dots))
                foreach (var one in dots.EnumerateObject())
                    found._dots[one.Name] = [.. one.Value.Deserialize<float[]>()!.Chunk(3).Select(d => (d[0], d[1], d[2] / 255)).OrderBy(d => d.Item1)];
            found._lines["original"] = letters.RootElement.GetProperty("en").Deserialize<float[][]>()!;
            found._lines["translated"] = letters.RootElement.GetProperty("jp").Deserialize<float[][]>()!;
            return found;
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException or JsonException or KeyNotFoundException or InvalidOperationException or IndexOutOfRangeException)
        {
            return null;
        }
    }

    static string PathOf(string name) => KasaneFiles.PathOf(global::System.IO.Path.Combine("panel-samples", name));

    /// <summary>部品の絵（before は訳す前の画面そのもの）。出す幅（画素）に合わせて読み込む（縮めすぎて、ざらつかないように）。</summary>
    public BitmapImage Picture(string name, double pixels)
    {
        var wide = Math.Clamp((int)Math.Ceiling(pixels / 160) * 160, 160, 1440);
        if (_pictures.TryGetValue((name, wide), out var image)) return image;
        return _pictures[(name, wide)] = new BitmapImage(new Uri(PathOf(name == "before" ? "before.png" : $"parts-{name}.png"))) { DecodePixelWidth = wide };
    }

    /// <summary>輪郭（mask・soft・rect・brush・slip・plate）か、字（original・translated）の形。大きさは返した scale で後から決める。</summary>
    public Microsoft.UI.Xaml.Shapes.Path Outline(string name, out ScaleTransform scale)
    {
        var shape = new PathGeometry { FillRule = FillRule.EvenOdd };
        foreach (var p in _lines[name])
        {
            if (p.Length < 6) continue;
            var line = new PolyLineSegment();
            for (var i = 2; i + 1 < p.Length; i += 2) line.Points.Add(new Point(p[i] + 0.5, p[i + 1] + 0.5));
            shape.Figures.Add(new PathFigure { StartPoint = new Point(p[0] + 0.5, p[1] + 0.5), IsClosed = true, Segments = { line } });
        }
        shape.Transform = scale = new ScaleTransform();
        return new Microsoft.UI.Xaml.Shapes.Path { Data = shape, IsHitTestVisible = false };
    }
}
