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

    /// <summary>印の絵と、点の場所（絵の中）、幅と高さ。</summary>
    public sealed record Made(FrameworkElement Picture, IReadOnlyList<Point> Dots, double Wide, double Tall)
    {
        /// <summary>選んでいる間だけ見せる、詰まった升（はじめは見えない）。暗い所でも、点との形の違いで見分けられる。</summary>
        public IReadOnlyList<UIElement> Lit { get; init; } = [];
    }

    /// <summary>升の一辺（点の間に対する割合）。わずかに隙間を残して、点の格子の続きに見せる。</summary>
    const double Block = 0.88;

    static RectangleGeometry Square(Point center, double side) => new() { Rect = new Rect(center.X - side / 2, center.Y - side / 2, side, side) };

    // ---- 点の字: 名前そのものが印になる物（翻訳エンジン・言語・キー）は、行き先を示す表示板のように、点の字で書く ----

    /// <summary>5 × 7 の点の字。</summary>
    static readonly Dictionary<char, string> Glyphs = new()
    {
        ['A'] = ".###.|#...#|#...#|#####|#...#|#...#|#...#", ['B'] = "####.|#...#|#...#|####.|#...#|#...#|####.", ['C'] = ".###.|#...#|#....|#....|#....|#...#|.###.",
        ['D'] = "####.|#...#|#...#|#...#|#...#|#...#|####.", ['E'] = "#####|#....|#....|####.|#....|#....|#####", ['F'] = "#####|#....|#....|####.|#....|#....|#....",
        ['G'] = ".###.|#...#|#....|#.###|#...#|#...#|.###.", ['H'] = "#...#|#...#|#...#|#####|#...#|#...#|#...#", ['I'] = "###|.#.|.#.|.#.|.#.|.#.|###",
        ['J'] = "..###|...#.|...#.|...#.|...#.|#..#.|.##..", ['K'] = "#...#|#..#.|#.#..|##...|#.#..|#..#.|#...#", ['L'] = "#....|#....|#....|#....|#....|#....|#####",
        ['M'] = "#...#|##.##|#.#.#|#.#.#|#...#|#...#|#...#", ['N'] = "#...#|#...#|##..#|#.#.#|#..##|#...#|#...#", ['O'] = ".###.|#...#|#...#|#...#|#...#|#...#|.###.",
        ['P'] = "####.|#...#|#...#|####.|#....|#....|#....", ['Q'] = ".###.|#...#|#...#|#...#|#.#.#|#..#.|.##.#", ['R'] = "####.|#...#|#...#|####.|#.#..|#..#.|#...#",
        ['S'] = ".####|#....|#....|.###.|....#|....#|####.", ['T'] = "#####|..#..|..#..|..#..|..#..|..#..|..#..", ['U'] = "#...#|#...#|#...#|#...#|#...#|#...#|.###.",
        ['V'] = "#...#|#...#|#...#|#...#|#...#|.#.#.|..#..", ['W'] = "#...#|#...#|#...#|#.#.#|#.#.#|#.#.#|.#.#.", ['X'] = "#...#|#...#|.#.#.|..#..|.#.#.|#...#|#...#",
        ['Y'] = "#...#|#...#|.#.#.|..#..|..#..|..#..|..#..", ['Z'] = "#####|....#|...#.|..#..|.#...|#....|#####", ['+'] = ".....|..#..|..#..|#####|..#..|..#..|.....",
        ['>'] = ".....|..#..|...#.|#####|...#.|..#..|.....", ['!'] = "##|##|##|##|##|..|##", [' '] = "..|..|..|..|..|..|..",
    };

    /// <summary>点の字の並び。</summary>
    public static string[] Letter(string text) => [.. Enumerable.Range(0, 7).Select(row => string.Join('.', text.Select(c => Glyphs[c].Split('|')[row])))];

    /// <summary>点の字で書く。wide に収まらなければ、点の間を詰める。</summary>
    public static Made Spell(string text, double pitch, double wide, Brush ink)
    {
        var form = Letter(text);
        return Dotted(form, Math.Min(pitch, wide / form[0].Length), ink);
    }

    /// <summary>「扉」という字を、4 つの言語で（英語・韓国語・中国語の簡体字・繁体字）。</summary>
    public static readonly string[] Door =
        [
            "....#.................", "....#.................", "....#.................", ".####..###...###..#.##", "#...#.#...#.#...#.##..", "#...#.#...#.#...#.#...", "#...#.#...#.#...#.#...", "#...#.#...#.#...#.#...", ".####..###...###..#...",
        ],
        DoorKo =
        [
            "..###########..", "..#.........#..", "..#.........#..", "..#.........#..", "..#.........#..", "..###########..", "...............", "###############", ".......#.......", ".......#.......", "..#....#.......", "..#............", "..#............", "..#............", "..############.",
        ],
        DoorHans =
        [
            "..#............", "...#..#########", "...#..........#", "#.............#", "#.............#", "#.............#", "#.............#", "#.............#", "#.............#", "#.............#", "#.............#", "#.............#", "#.............#", "#..........#..#", "#...........##.",
        ],
        DoorHant =
        [
            "#######.#######", "#.....#.#.....#", "#.....#.#.....#", "#######.#######", "#.....#.#.....#", "#.....#.#.....#", "#######.#######", "#.............#", "#.............#", "#.............#", "#.............#", "#.............#", "#.............#", "#..........#..#", "#...........##.",
        ];

    /// <summary>大きな字を点で書く。2 つ以上あれば、点の枠の中で、点がぱらぱらと入れ替わりながら、順に替わり続ける（枠の中の字は、どれでもよい）。</summary>
    public static Made Draw(string[][] forms, double pitch, Brush ink)
    {
        if (forms.Length == 1) return Dotted([.. forms[0].Select(row => row.Replace('.', ' '))], pitch, ink);
        const int groups = 6, frame = 4;
        var (wide, tall) = (forms.Max(f => f[0].Length) + frame * 2, forms.Max(f => f.Length) + frame * 2);
        var picture = new Canvas { Width = wide * pitch, Height = tall * pitch };
        var (first, lit) = (new List<Point>(), new List<UIElement>());
        var (ring, solid) = (new GeometryGroup { FillRule = FillRule.Nonzero }, new GeometryGroup { FillRule = FillRule.Nonzero });
        foreach (var (x, y) in Enumerable.Range(0, wide).SelectMany(x => new[] { (x, 0), (x, tall - 1) }).Concat(Enumerable.Range(1, tall - 2).SelectMany(y => new[] { (0, y), (wide - 1, y) })))
        {
            var center = new Point((x + 0.5) * pitch, (y + 0.5) * pitch);
            ring.Children.Add(new EllipseGeometry { Center = center, RadiusX = pitch * 0.22, RadiusY = pitch * 0.22 });
            solid.Children.Add(Square(center, pitch * Block * 0.7));
        }
        var around = new Microsoft.UI.Xaml.Shapes.Path { Data = solid, Fill = ink, Opacity = 0 };
        picture.Children.Add(new Microsoft.UI.Xaml.Shapes.Path { Data = ring, Fill = ink });
        picture.Children.Add(around);
        lit.Add(around);
        for (var i = 0; i < forms.Length; i++)
        {
            var (form, left, top) = (forms[i], (wide - forms[i][0].Length) / 2, (tall - forms[i].Length) / 2);
            var parts = Enumerable.Range(0, groups).Select(_ => (Dots: new GeometryGroup { FillRule = FillRule.Nonzero }, Cells: new GeometryGroup { FillRule = FillRule.Nonzero })).ToArray();
            for (var y = 0; y < form.Length; y++)
                for (var x = 0; x < form[y].Length; x++)
                {
                    if (form[y][x] != '#') continue;
                    var center = new Point((x + left + 0.5) * pitch, (y + top + 0.5) * pitch);
                    var part = parts[(int)(Cells.Scatter(x + left + 60, y + top + 90) * groups) % groups];
                    part.Dots.Children.Add(new EllipseGeometry { Center = center, RadiusX = pitch * 0.4, RadiusY = pitch * 0.4 });
                    part.Cells.Children.Add(Square(center, pitch * Block));
                    if (i == 0) first.Add(center);
                }
            for (var k = 0; k < groups; k++)
            {
                var cells = new Microsoft.UI.Xaml.Shapes.Path { Data = parts[k].Cells, Fill = ink, Opacity = 0 };
                var path = new Canvas { Children = { new Microsoft.UI.Xaml.Shapes.Path { Data = parts[k].Dots, Fill = ink }, cells } };
                lit.Add(cells);
                picture.Children.Add(path);
                var seen = Tilt.Compositor.CreateExpressionAnimation(FormattableString.Invariant($"Floor(Mod(beat.S / 1.7 + {k * 0.045}, {forms.Length})) == {i} ? 1 : 0"));
                seen.SetReferenceParameter("beat", Pulse.At);
                Microsoft.UI.Xaml.Hosting.ElementCompositionPreview.GetElementVisual(path).StartAnimation("Opacity", seen);
            }
        }
        return new(picture, first, wide * pitch, tall * pitch) { Lit = lit };
    }

    /// <summary>API キーが要る物の横に付ける、錠の印。shut は、まだ鍵が無い（閉まっている）。</summary>
    public static Made Lock(bool shut, double pitch, Brush ink) => Dotted([".###.", "#...#", shut ? "#...#" : "#....", "#####", "##.##", "##.##", "#####"], pitch, ink);

    /// <summary>外の頁が開くことを示す、右上への矢印。</summary>
    public static Made Out(double pitch, Brush ink) => Dotted([".####", "...##", "..#.#", ".#..#", "#...."], pitch, ink);

    /// <summary>小さな窓（キーの枠と見分けが付くように、上の縁だけ太い）: 訳している窓（中の行が詰まっている）、訳す窓を待っている（空の枠）、止まっている（とびとびの点の枠）。</summary>
    public static readonly string[] Pane = ["###########", "+         +", "+ #### ## +", "+         +", "+ ## #### +", "+         +", "+++++++++++"],
        PaneIdle = ["###########", "+         +", "+         +", "+         +", "+         +", "+         +", "+++++++++++"],
        PaneOff = ["+ + + + + +", "           ", "+         +", "           ", "+         +", "           ", "+ + + + + +"],
        /// <summary>訳したい窓の上の矢印（訳しはじめるキーの前に置く）。</summary>
        PaneHere = ["###############", "+             +", "+ +++ +++++ + +", "+             +", "+ ++++ #      +", "+      ##     +", "+ ++   ###    +", "+      ####   +", "+      ##     +", "+       #     +", "+++++++++++++++"];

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
        ["follow"] = ["######...", "#....#...", "#..######", "#..#....#", "####....#", "...#....#", "...######"],
        ["rub"] = [".........", ".##...##.", "#..#.#..#", "....#....", ".........", "#########", "........."],
        ["capture"] = ["##.....##", "#.......#", "...###...", "...###...", "...###...", "#.......#", "##.....##"],
        ["private"] = ["###.#....", "####.+..+", "#####.+..", "####.#..+", "#####.+..", "####.+..+", "###.#...."],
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
                return new(new Microsoft.UI.Xaml.Shapes.Path { Data = path, Stroke = ink, StrokeThickness = Math.Max(1.6, 2.2 * scale), StrokeLineJoin = PenLineJoin.Miter, Width = wide, Height = tall }, Fit(made, wide), wide, tall);
            case "serif":
                // 大きな字は、印の高さより少し背が高く見える（字の足を、印の下の縁にそろえる）
                var size = tall * 1.62;
                var block = new TextBlock { Text = "ABCD"[at].ToString(), Foreground = ink, FontFamily = Neo.Word, FontSize = size, LineHeight = size, LineStackingStrategy = LineStackingStrategy.BlockLineHeight };
                block.Measure(new Size(double.PositiveInfinity, double.PositiveInfinity));
                var letter = new Canvas { Width = block.DesiredSize.Width, Height = tall, Children = { block } };
                Canvas.SetTop(block, tall - block.BaselineOffset);
                return new(letter, Fit(made, block.DesiredSize.Width), block.DesiredSize.Width, tall);
            default: return made;
        }
    }

    static IReadOnlyList<Point> Fit(Made dotted, double wide) => [.. dotted.Dots.Select(p => new Point(p.X * wide / dotted.Wide, p.Y))];

    internal static Made Dotted(string[] form, double pitch, Brush ink)
    {
        var (bright, faint, cells, dots) = (new GeometryGroup { FillRule = FillRule.Nonzero }, new GeometryGroup { FillRule = FillRule.Nonzero }, new GeometryGroup { FillRule = FillRule.Nonzero }, new List<Point>());
        for (var y = 0; y < form.Length; y++)
            for (var x = 0; x < form[y].Length; x++)
            {
                var (mark, center) = (form[y][x], new Point((x + 0.5) * pitch, (y + 0.5) * pitch));
                if (mark == ' ') continue;
                var r = pitch * mark switch { '#' => 0.38, '+' => 0.24, _ => 0.12 };
                (mark == '.' ? faint : bright).Children.Add(new EllipseGeometry { Center = center, RadiusX = r, RadiusY = r });
                if (mark == '.') continue;
                dots.Add(center);
                cells.Children.Add(Square(center, pitch * (mark == '#' ? Block : Block * 0.6)));
            }
        var (wide, tall) = (form[0].Length * pitch, form.Length * pitch);
        var lit = new Microsoft.UI.Xaml.Shapes.Path { Data = cells, Fill = ink, Opacity = 0 };
        var picture = new Canvas
        {
            Width = wide, Height = tall,
            Children = { new Microsoft.UI.Xaml.Shapes.Path { Data = faint, Fill = ink, Opacity = 0.34 }, new Microsoft.UI.Xaml.Shapes.Path { Data = bright, Fill = ink }, lit },
        };
        return new(picture, dots, wide, tall) { Lit = [lit] };
    }
}
