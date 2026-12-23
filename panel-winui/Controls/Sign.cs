using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml.Shapes;
using Windows.Foundation;

namespace Kasane.Panel.Controls;

/// <summary>
/// 選ぶ場面の、区切りごとの小さな印。4 通りを見比べている（窓では M で替わる。KASANE_STAGE_SIGN でも選べる）:
/// dots 点でかいた形、letters 点の A〜D、lines 線の A〜D、serif 大きな A〜D。
/// 点は、説明の字になって飛ぶ（Pop）ときの出どころでもある。
/// </summary>
public static class Sign
{
    public static readonly string[] Kinds = ["dots", "letters", "lines", "serif"];
    public static string Kind { get; set; } = Environment.GetEnvironmentVariable("KASANE_STAGE_SIGN") is { Length: > 0 } given ? given : Kinds[0];

    /// <summary>印の絵と、点の場所（絵の中）、幅。</summary>
    public sealed record Made(FrameworkElement Picture, IReadOnlyList<Point> Dots, double Wide);

    /// <summary>点の並び。# は大きい点、+ は中くらいの点、. は小さい点。訳文の出し方は、左がふだん・右が指したときで、詰まっている方が訳文。</summary>
    static readonly Dictionary<string, string[]> Forms = new()
    {
        ["soft"] = [".##.###..", "#..#...#.", "#.......#", ".#......#", "#.......#", "#..##..#.", ".##..##.."],
        ["rect"] = ["#########", "#.......#", "#.......#", "#.......#", "#.......#", "#.......#", "#########"],
        ["brush"] = [".+++++++.", "+#######+", "#########", "#########", "#########", "+#######+", ".+++++++."],
        ["slip"] = [".........", "#########", "#########", "#########", "#########", "#########", "........."],
        ["always"] = [".........", "####.####", "####.####", "####.####", "####.####", "####.####", "........."],
        ["replace"] = [".........", "####.####", "####.#..#", "####.#..#", "####.#..#", "####.####", "........."],
        ["hover"] = [".........", "####.####", "#..#.####", "#..#.####", "#..#.####", "####.####", "........."],
        ["off"] = [".........", "####.####", "#..#.#..#", "#..#.#..#", "#..#.#..#", "####.####", "........."],
    };
    static readonly string[][] Letters =
    [
        [".###.", "#...#", "#...#", "#####", "#...#", "#...#", "#...#"], ["####.", "#...#", "#...#", "####.", "#...#", "#...#", "####."],
        [".###.", "#...#", "#....", "#....", "#....", "#...#", ".###."], ["####.", "#...#", "#...#", "#...#", "#...#", "#...#", "####."],
    ];
    /// <summary>線の字（38 × 52 の中の折れ線）。</summary>
    static readonly double[][][] Strokes =
    [
        [[2, 50, 2, 16, 14, 2, 26, 2, 38, 16, 38, 50], [2, 32, 38, 32]], [[29, 25, 38, 32, 38, 43, 30, 50, 2, 50, 2, 2, 28, 2, 36, 9, 36, 18, 29, 25, 2, 25]],
        [[38, 11, 29, 2, 12, 2, 2, 12, 2, 40, 12, 50, 29, 50, 38, 41]], [[2, 2, 24, 2, 38, 16, 38, 36, 24, 50, 2, 50, 2, 2, 4, 2]],
    ];

    public static Made Make(string id, int at, double tall, Brush ink)
    {
        var form = Kind == "dots" ? Forms[id] : Letters[at];
        var pitch = tall / 7;
        var made = Dotted(form, pitch, ink);
        switch (Kind)
        {
            case "lines":
                var scale = tall / 52;
                var path = new PathGeometry();
                foreach (var line in Strokes[at])
                {
                    var points = line.Chunk(2).Select(p => new Point(p[0] * scale, p[1] * scale)).ToArray();
                    var figure = new PathFigure { StartPoint = points[0], IsClosed = false, IsFilled = false };
                    foreach (var point in points.Skip(1)) figure.Segments.Add(new LineSegment { Point = point });
                    path.Figures.Add(figure);
                }
                var wide = 40 * scale;
                return new(new Microsoft.UI.Xaml.Shapes.Path { Data = path, Stroke = ink, StrokeThickness = Math.Max(1.6, 2.2 * scale), StrokeLineJoin = PenLineJoin.Miter, Width = wide, Height = tall }, Fit(made, wide), wide);
            case "serif":
                // 大きな字は、印の高さより少し背が高く見える（字の足を、印の下の縁にそろえる）
                var size = tall * 1.62;
                var block = new TextBlock { Text = "ABCD"[at].ToString(), Foreground = ink, FontFamily = Neo.Word, FontSize = size, LineHeight = size, LineStackingStrategy = LineStackingStrategy.BlockLineHeight };
                block.Measure(new Size(double.PositiveInfinity, double.PositiveInfinity));
                var letter = new Canvas { Width = block.DesiredSize.Width, Height = tall, Children = { block } };
                Canvas.SetTop(block, tall - block.BaselineOffset);
                return new(letter, Fit(made, block.DesiredSize.Width), block.DesiredSize.Width);
            default: return made;
        }
    }

    static IReadOnlyList<Point> Fit(Made dotted, double wide) => [.. dotted.Dots.Select(p => new Point(p.X * wide / dotted.Wide, p.Y))];

    static Made Dotted(string[] form, double pitch, Brush ink)
    {
        var (bright, faint, dots) = (new GeometryGroup { FillRule = FillRule.Nonzero }, new GeometryGroup { FillRule = FillRule.Nonzero }, new List<Point>());
        for (var y = 0; y < form.Length; y++)
            for (var x = 0; x < form[y].Length; x++)
            {
                var (mark, center) = (form[y][x], new Point((x + 0.5) * pitch, (y + 0.5) * pitch));
                var r = pitch * mark switch { '#' => 0.38, '+' => 0.24, _ => 0.12 };
                (mark == '.' ? faint : bright).Children.Add(new EllipseGeometry { Center = center, RadiusX = r, RadiusY = r });
                if (mark != '.') dots.Add(center);
            }
        var (wide, tall) = (form[0].Length * pitch, form.Length * pitch);
        var picture = new Canvas
        {
            Width = wide, Height = tall,
            Children = { new Microsoft.UI.Xaml.Shapes.Path { Data = faint, Fill = ink, Opacity = 0.34 }, new Microsoft.UI.Xaml.Shapes.Path { Data = bright, Fill = ink } },
        };
        return new(picture, dots, wide);
    }
}
