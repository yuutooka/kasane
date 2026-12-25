using System.Numerics;
using Kasane.Panel.Services;
using Microsoft.UI.Composition;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Automation.Peers;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Hosting;
using Microsoft.UI.Xaml.Media;
using Windows.Foundation;
using Color = Windows.UI.Color;

namespace Kasane.Panel.Controls;

/// <summary>
/// 指したときだけ浮かび上がる言葉（ふだんは、絵と印だけにする）。名前の札がすぐに出て、少し待つと短い説明が開く。
/// 札は、画面を作っている点の格子と同じく升でできていて、押す所の側から升がぱらぱらと灯って面になる。端の角は、升の段々に欠ける。
/// 出方は 4 通りを見比べている（窓では T で替わる。KASANE_STAGE_TELL でも選べる）:
/// cells 升が灯って白い札になる。thread 升 1 つ分の細い糸が立ち、そこから面が開いて、字が 2〜4 字ずつ決まる。
/// fall 黒い面に、字が 1 字ずつ降りてくる。dust 印の点がほどけて飛び、字になる。
/// </summary>
public sealed partial class Pop : Canvas
{
    public static readonly string[] Ways = ["cells", "thread", "fall", "dust"];
    public static string Way { get; set; } = Environment.GetEnvironmentVariable("KASANE_STAGE_TELL") is { Length: > 0 } given ? given : Ways[0];

    const string Hang = "、。，．）」』】？！ー・ァィゥェォッャュョぁぃぅぇぉっゃゅょ", Marks = "・＋─□│■／＼";
    /// <summary>面が開くまでの段の数と、面の外へこぼれる升の幅。</summary>
    const int Steps = 14, Spill = 3;
    const double Open = 240, Shut = 150;

    /// <summary>When は、その字の所まで面が開く時刻の割合。</summary>
    sealed record Letter(TextBlock Block, Visual Visual, string Text, Point At, double Size, double When);

    readonly Canvas _sheet = new(), _words = new();
    readonly Border _host = new();
    readonly Dust _dust = new();
    /// <summary>升の型で開く面と、ほかの言葉へ替わったあとの名前の札（1 行ずつの帯）。</summary>
    readonly ContainerVisual _faces, _rows;
    readonly SpriteVisual _shade;
    /// <summary>F は名前の札、G・H は説明の面が開いた段（替わるときは、前の説明が閉じる間に次の面を用意するので、2 つを交互に使う）。W は名前の札の幅、A は値までの幅（升）。</summary>
    readonly CompositionPropertySet _now;
    readonly Visual _lift, _whole;
    readonly List<LoadedImageSurface> _made = [];
    readonly List<Letter> _name = [], _told = [];
    /// <summary>いまの、名前の札の面と、説明の面。</summary>
    readonly List<SpriteVisual> _tab = [], _body = [];
    string _tells = "G";
    bool _turned;
    /// <summary>前の説明の面を片付ける。</summary>
    Action? _sweep;
    readonly DispatcherTimer _decide = new() { Interval = TimeSpan.FromMilliseconds(25) };
    readonly List<(Letter Letter, double From, double To)> _deciding = [];
    readonly System.Diagnostics.Stopwatch _clock = new();
    (string, string?, string?, double, bool, bool, bool, string, double) _key;
    CompositionEasingFunction? _out, _spring;

    /// <summary>出ているか、説明まで出ているか。</summary>
    public bool Shown { get; private set; }
    public bool Telling { get; private set; }
    /// <summary>名前の札（値まで）の大きさと、説明の面の大きさ。</summary>
    public Size Tab { get; private set; }
    public Size Body { get; private set; }
    /// <summary>升の大きさ（画面の画素で割り切れる）。</summary>
    public double Cell { get; private set; } = 6;

    public Pop()
    {
        IsHitTestVisible = false;
        (HorizontalAlignment, VerticalAlignment) = (HorizontalAlignment.Left, VerticalAlignment.Top); // 場所は Move で決める（大きさを決めた部品は、Grid の中では真ん中に寄る）
        AutomationProperties.SetAccessibilityView(this, AccessibilityView.Raw); // 読み上げには、指す物の名前に入れてある
        foreach (var one in new UIElement[] { _host, _words, _dust }) _sheet.Children.Add(one);
        Children.Add(_sheet);
        var compositor = Tilt.Compositor;
        _now = compositor.CreatePropertySet();
        foreach (var name in new[] { "F", "G", "H", "W", "A" }) _now.InsertScalar(name, 0);
        var stack = compositor.CreateContainerVisual();
        ElementCompositionPreview.SetElementChildVisual(_host, stack);
        _shade = compositor.CreateSpriteVisual();
        var shadow = compositor.CreateDropShadow();
        (shadow.BlurRadius, shadow.Opacity, shadow.Color, shadow.Offset) = (20, 0.6f, Color.FromArgb(255, 0, 0, 0), new Vector3(0, 5, 0));
        _shade.Shadow = shadow;
        _shade.Opacity = 0;
        stack.Children.InsertAtTop(_shade);
        stack.Children.InsertAtTop(_faces = compositor.CreateContainerVisual());
        stack.Children.InsertAtTop(_rows = compositor.CreateContainerVisual());
        foreach (var one in new UIElement[] { this, _sheet }) ElementCompositionPreview.SetIsTranslationEnabled(one, true);
        (_lift, _whole) = (ElementCompositionPreview.GetElementVisual(_sheet), ElementCompositionPreview.GetElementVisual(this));
        _whole.IsVisible = false;
        _decide.Tick += (_, _) => Decide();
    }

    // ---- 並べる ----

    /// <summary>
    /// 言葉を決める（同じ物なら、そのまま）。value は名前の横の小さな面に入れる、いまの値。told は、待つと開く短い説明。
    /// name が空なら、値だけの小さな黒い札になる。right なら、右の端から左へ開く。stem なら、札の左下から点の糸を下ろす（説明は、その横に開く）。beside なら、説明を札の下ではなく横に開く。
    /// </summary>
    public void Set(string name, string? value = null, string? told = null, double big = 25, bool right = false, bool stem = false, bool beside = false)
    {
        var scale = XamlRoot?.RasterizationScale ?? 1;
        var key = (name, value, told, big, right, stem, beside, Way, scale);
        if (_key == key) return;
        Clear();
        Build(key);
        (_shade.Size, _shade.Offset) = (new Vector2((float)Tab.Width, (float)Tab.Height), new Vector3((float)(right ? Width - Tab.Width : 0), 0, 0));
    }

    /// <summary>
    /// 出したまま、ほかの物の札になる: 白い面は閉じずに、幅が升ごとに変わり、字は 1 字ずつ入れ替わる。開いていた説明は先に閉じる（次の説明は、Tell で開く）。
    /// まだ出ていないときと、右から開く札・字が降りてくる出方では、何もしないで false を返す（Set と Show で出す）。場所は、続けて Move で移す。
    /// </summary>
    public bool Turn(string name, string? value = null, string? told = null, double big = 25, bool stem = false, bool beside = false)
    {
        if (!Shown || !Motion.On || Way is not ("cells" or "thread") || name.Length == 0 || _key.Item1.Length == 0 || _key.Item5) return false;
        var key = (name, value, told, big, false, stem, beside, Way, XamlRoot?.RasterizationScale ?? 1);
        if (_key == key) return true;
        if (_key.Item9 != key.Item9) return false;
        _sweep?.Invoke();
        _decide.Stop();
        _deciding.Clear();
        var ((tab, high), across, tells) = ((_wide, Tab.Height), (float)Math.Round(Tab.Width / Cell), _tells);
        var (old, faces, made) = (_name.Concat(_told).ToArray(), _body.ToArray(), _made.ToArray());
        for (var i = 0; i < _name.Count; i++)
        {
            Run(_name[i].Visual, "Opacity", 0, 70, Math.Min(i, 8) * 12);
            Run(_name[i].Visual, "Translation.Y", -6, 90, Math.Min(i, 8) * 12);
        }
        foreach (var one in _told) Run(one.Visual, "Opacity", 0, 60);
        Run(_now, tells, 0, 90);
        foreach (var one in _tab) _faces.Children.Remove(one);
        foreach (var list in new[] { _tab, _body }) list.Clear();
        foreach (var list in new[] { _name, _told }) list.Clear();
        _made.Clear();
        (Telling, _tells) = (false, tells == "G" ? "H" : "G");
        foreach (var one in new[] { "F", _tells }) _now.StopAnimation(one);
        _now.InsertScalar("F", Steps);
        _now.InsertScalar(_tells, 0);
        _sweep = () =>
        {
            _sweep = null;
            foreach (var one in old) _words.Children.Remove(one.Block);
            foreach (var one in faces) _faces.Children.Remove(one);
            foreach (var one in made) one.Dispose();
        };
        var sweep = _sweep;
        Motion.After(260, () => { if (_sweep == sweep) sweep(); });

        Build(key);
        foreach (var one in _tab) one.IsVisible = false; // 引っ込めるときに、また使う
        if (!_turned)
        {
            _now.InsertScalar("W", tab);
            _now.InsertScalar("A", across);
        }
        _turned = true;
        Bands(stem, (float)(high / Tab.Height));
        var glide = Glide;
        Run(_now, "W", _wide, 200, 0, glide);
        Run(_now, "A", (float)Math.Round(Tab.Width / Cell), 200, 0, glide);
        Run(_shade, "Size.X", (float)Tab.Width, 200, 0, glide);
        Run(_shade, "Size.Y", (float)Tab.Height, 200, 0, glide);
        for (var i = 0; i < _name.Count; i++)
        {
            _name[i].Block.Text = _name[i].Text;
            Come(_name[i], 50 + Math.Min(i, 9) * 22, 110, 6);
        }
        return true;
    }

    CompositionEasingFunction? _glide;
    CompositionEasingFunction Glide => _glide ??= Tilt.Compositor.CreateCubicBezierEasingFunction(new Vector2(0.2f, 0.8f), new Vector2(0.2f, 1));

    /// <summary>幅の変わる名前の札を、升 1 つの高さの帯を重ねて作る。右の縁は、行ごとに少しずれて動く。</summary>
    void Bands(bool stem, float from)
    {
        _rows.Children.RemoveAll();
        var (compositor, cell, down) = (Tilt.Compositor, (float)Cell, (int)Math.Round(Tab.Height / Cell));
        var (white, dark) = (compositor.CreateColorBrush(Neo.InkColor), compositor.CreateColorBrush(Color.FromArgb(0xFF, 0x2B, 0x2B, 0x2F)));
        void Band(int row, CompositionBrush brush, string wide)
        {
            var (one, run) = (compositor.CreateSpriteVisual(), compositor.CreateExpressionAnimation($"Max(0, {wide}) * cell"));
            var over = row > 0 ? 1 : 0; // 滑っている間、行と行の間に筋が見えないように、上の行へ少し重ねる
            (one.Brush, one.Size, one.Offset) = (brush, new Vector2(0, cell + over), new Vector3(0, row * cell - over, 0));
            run.SetReferenceParameter("now", _now);
            run.SetScalarParameter("cell", cell);
            run.SetScalarParameter("luck", 0.04f + 0.9f * Controls.Cells.Scatter(row * 7 + 3, row * 5 + 2));
            run.SetScalarParameter("cut", Math.Max(0, 2 - (down - 1 - row))); // 下の角の欠け
            one.StartAnimation("Size.X", run);
            _rows.Children.InsertAtTop(one);
        }
        for (var row = 0; row < down; row++) Band(row, dark, "Floor(now.A + luck) - cut");
        for (var row = 0; row < down; row++) Band(row, white, "Min(Floor(now.W + luck), Floor(now.A + luck) - cut)");
        if (stem)
            for (var row = 0; row < Math.Max(1, (int)Math.Round(Body.Height / Cell)); row += 2)
            {
                var dot = compositor.CreateSpriteVisual();
                (dot.Brush, dot.Size, dot.Offset) = (white, new Vector2(cell), new Vector3(0, (down + row) * cell, 0));
                _rows.Children.InsertAtTop(dot);
            }
        _rows.IsVisible = true;
        _rows.StopAnimation("Scale.Y");
        _rows.Scale = new Vector3(1, from, 1);
        if (from != 1) Run(_rows, "Scale.Y", 1, 200, 0, Glide);
    }

    /// <summary>名前の札の幅（升。値は含まない）。</summary>
    int _wide;

    void Build((string, string?, string?, double, bool, bool, bool, string, double) key)
    {
        _key = key;
        var (name, value, told, big, right, stem, beside, _, scale) = key;
        var cell = Cell = Math.Round(6 * scale) / scale;
        var white = Way is "cells" or "thread";
        int Cells(double v) => (int)Math.Ceiling(v / cell - 0.01);

        // 字の幅から、面の升の数を決める
        var small = Math.Clamp(big * 0.53, 12, 13.5);
        var (down, line) = ((int)Math.Round(big * 1.45 / cell), Math.Round(small * 1.62));
        var (names, values, lines) = (Row(name, big, Neo.Word, white ? Neo.Black : Neo.Ink), value is null ? [] : Row(value, small, Plate.Face, Neo.Ink), new List<List<(TextBlock, double)>>());
        foreach (var one in (told ?? "").Split('。', StringSplitOptions.RemoveEmptyEntries)) lines.Add(Row(one, small, Plate.Face, Neo.Ink));
        var (pad, edge) = (cell * 2, cell * 1.5);
        var tab = name.Length == 0 ? 0 : Cells(Wide(names) + pad * 2);
        var tile = value is null ? 0 : Cells(Wide(values) + edge * 2);
        _wide = tab;
        var body = lines.Count == 0 ? (0, 0) : (Cells(lines.Max(Wide) + pad + (stem ? pad : edge)), Cells(lines.Count * line + cell * 1.6));
        var high = down * cell; // 字を置く高さ（札が高くなっても、字は真ん中に）
        if (beside && lines.Count > 0) down = body.Item2 = Math.Max(down, body.Item2); // 横に開くときは、札と説明の高さをそろえて 1 本の帯にする
        (Tab, Body) = (new Size((tab + tile) * cell, down * cell), new Size(body.Item1 * cell, body.Item2 * cell));
        var full = beside ? Tab.Width + Body.Width : Math.Max(Tab.Width, Body.Width);
        (Width, Height) = (full, beside ? Tab.Height : Tab.Height + Body.Height);
        var (x, y) = (right ? full - Tab.Width : 0, 0.0);

        // 名前の札と、値の面: 押す所の側から 1 続きに開く
        var across = tab + tile;
        var start = stem ? 0.22f : 0;
        float When(int cx, int cy) => start + (1 - start) * Reach(right ? across - 1 - cx : cx, cy, across, down);
        var black = Color.FromArgb(0xF4, 0x0B, 0x0B, 0x0D);
        bool Cut(int cx, int cy) => (right ? cx : across - 1 - cx) + (down - 1 - cy) < 2; // 押す所から遠い側の、下の角
        Face("F", x, y, across, down, white ? Neo.InkColor : black, (cx, cy) => cx < tab && !Cut(cx, cy), When, true);
        if (tile > 0) Face("F", x, y, across, down, tab == 0 ? black : white ? Color.FromArgb(0xFF, 0x2B, 0x2B, 0x2F) : Color.FromArgb(0xFF, 0x22, 0x22, 0x26), (cx, cy) => cx >= tab && !Cut(cx, cy), When, tab == 0);
        y += (Tab.Height - high) / 2;
        Place(names, _name, x + (tab * cell - Wide(names)) / 2, y, high, big, p => When((int)((p.X - x) / cell), down / 2));
        Place(values, _name, x + tab * cell + edge, y, high, small, p => When((int)((p.X - x) / cell), down / 2));

        // 説明の面
        if (lines.Count > 0)
        {
            var (bx, by) = beside ? (Tab.Width, 0.0) : (right ? full - Body.Width : 0, Tab.Height);
            float Late(int cx, int cy) => Reach(right ? body.Item1 - 1 - cx : cx, beside ? cy : cy * 2, body.Item1, body.Item2);
            Face(_tells, bx, by, body.Item1, body.Item2, black, (_, _) => true, Late, false);
            for (var i = 0; i < lines.Count; i++)
                Place(lines[i], _told, right ? full - pad - Wide(lines[i]) : bx + pad, by + (Body.Height - lines.Count * line) / 2 + i * line, line, small, p => Late((int)((p.X - bx) / cell), 0));
        }
        // 糸: 指している物の所から、升 1 つおきの点が立つ
        if (stem) Face("F", 0, Tab.Height, 1, Math.Max(1, body.Item2), Neo.InkColor, (_, cy) => cy % 2 == 0, (_, cy) => 0.3f * (1 - cy / (float)Math.Max(1, body.Item2)), false);

        static double Wide(List<(TextBlock, double)> row) => row.Sum(one => one.Item2);
    }

    /// <summary>押す所からの遠さ（0〜1）。升ごとにばらつかせるか、糸から横へ開くか。</summary>
    static float Reach(int x, int y, int across, int down)
    {
        if (Way == "thread") return x == 0 ? 0.3f * Math.Abs(y - (down - 1) / 2f) / Math.Max(1, down / 2f) : 0.3f + 0.7f * x / Math.Max(1, across - 1);
        var luck = Controls.Cells.Scatter(x * 3 + 11, y * 3 + 5) - 0.5f;
        var away = new Vector2(x, y - (down - 1) / 2f).Length() / Math.Max(1, new Vector2(across - 1, down / 2f).Length());
        return Math.Clamp(away * (1 + 0.5f * luck) * 0.9f + 0.34f * luck + 0.04f, 0, 1);
    }

    List<(TextBlock, double)> Row(string text, double size, FontFamily face, Brush ink)
    {
        var (row, all) = (new List<(TextBlock, double)>(), new Size(double.PositiveInfinity, double.PositiveInfinity));
        foreach (var c in text)
        {
            var block = new TextBlock { Text = c.ToString(), FontFamily = face, FontSize = size, Foreground = ink, FontWeight = size < 16 ? Microsoft.UI.Text.FontWeights.Medium : Microsoft.UI.Text.FontWeights.Normal, IsTextScaleFactorEnabled = false };
            AutomationProperties.SetAccessibilityView(block, AccessibilityView.Raw); // 入れ物を外しても、中の字は 1 つずつ読まれてしまう
            block.Measure(all);
            row.Add((block, c == ' ' ? size * 0.27 : block.DesiredSize.Width)); // 空きだけの字は、幅が 0 と測られる
        }
        return row;
    }

    void Place(List<(TextBlock, double)> row, List<Letter> into, double x, double y, double tall, double size, Func<Point, float> when)
    {
        foreach (var (block, wide) in row)
        {
            (block.LineHeight, block.LineStackingStrategy) = (tall, LineStackingStrategy.BlockLineHeight);
            SetLeft(block, x);
            SetTop(block, y);
            ElementCompositionPreview.SetIsTranslationEnabled(block, true);
            _words.Children.Add(block);
            var visual = ElementCompositionPreview.GetElementVisual(block);
            visual.Opacity = 0;
            var at = new Point(x + wide / 2, y + tall / 2);
            into.Add(new(block, visual, block.Text, at, size, when(at)));
            x += wide;
        }
    }

    /// <summary>升でできた面を 1 枚作る。途中の姿を縦に並べた型を、段ごとにずらして見せる。spark なら、開く間だけ、外へ升がこぼれる。</summary>
    void Face(string frame, double x, double y, int across, int down, Color color, Func<int, int, bool> part, Func<int, int, float> when, bool spark)
    {
        var compositor = Tilt.Compositor;
        var (w, h) = (across + Spill * 2, down + Spill * 2);
        var turn = new int[w * h];
        for (var i = 0; i < turn.Length; i++)
        {
            var (cx, cy) = (i % w - Spill, i / w - Spill);
            var (nx, ny) = (Math.Clamp(cx, 0, across - 1), Math.Clamp(cy, 0, down - 1));
            var at = Math.Clamp((int)MathF.Ceiling(when(nx, ny) * Steps), 1, Steps);
            turn[i] = (cx, cy) == (nx, ny) ? part(cx, cy) ? at : 0 : spark && part(nx, ny) && Controls.Cells.Scatter(cx * 5 + 40, cy * 7 + 30) < 0.36f ? -at : 0; // 負は、こぼれてすぐ消える升
        }
        // 段と段の間には、空の 1 行を挟む（場所が画素の途中に来る拡大率では、面の縁が 1 画素はみ出して、となりの段の升が細い線になって見える。2026-12-24、125%）
        var tall = h + 1;
        var surface = Controls.Cells.Stencil(w, tall * (Steps + 1), (px, py) => py % tall < h && turn[py % tall * w + px] is var t && py / tall is var k && (t > 0 ? k >= t : t < 0 && k >= -t && k < 2 - t && k < Steps));
        _made.Add(surface);
        var (box, brush) = (new Vector2(w, h) * (float)Cell, compositor.CreateMaskBrush());
        var mask = Controls.Cells.Fit(compositor.CreateSurfaceBrush(surface), box, default, new Vector2(w, tall * (Steps + 1)) * (float)Cell, (float)Cell);
        var run = compositor.CreateExpressionAnimation($"Vector2(half, half - Floor(now.{frame} + 0.5) * tall)");
        run.SetReferenceParameter("now", _now);
        run.SetScalarParameter("tall", tall * (float)Cell);
        run.SetScalarParameter("half", (float)Cell / 2);
        mask.StartAnimation("Offset", run);
        (brush.Source, brush.Mask) = (compositor.CreateColorBrush(color), mask);
        var face = compositor.CreateSpriteVisual();
        (face.Brush, face.Size, face.Offset) = (brush, box, new Vector3((float)(x - Spill * Cell), (float)(y - Spill * Cell), 0));
        _faces.Children.InsertAtTop(face);
        (frame == "F" ? _tab : _body).Add(face);
    }

    void Clear()
    {
        _sweep?.Invoke();
        _decide.Stop();
        _deciding.Clear();
        foreach (var name in new[] { "F", "G", "H" })
        {
            _now.StopAnimation(name);
            _now.InsertScalar(name, 0);
        }
        foreach (var name in new[] { "Size.X", "Size.Y" }) _shade.StopAnimation(name);
        foreach (var list in new[] { _tab, _body }) list.Clear();
        Whole();
        _faces.Children.RemoveAll();
        _words.Children.Clear();
        _name.Clear();
        _told.Clear();
        foreach (var one in _made) one.Dispose();
        _made.Clear();
        (Shown, Telling, _whole.IsVisible) = (false, false, false);
    }

    /// <summary>幅の変わる帯から、升の型で開く・閉じる面に戻す。</summary>
    void Whole()
    {
        if (!_turned) return;
        _turned = _rows.IsVisible = false;
        foreach (var name in new[] { "W", "A" }) _now.StopAnimation(name);
        foreach (var one in _tab) one.IsVisible = true;
    }

    // ---- 出す・引っ込める ----

    /// <summary>名前の札を出す。from は印の点の場所（この部品の中。dust のとき、そこから字になる）。rise は、浮き上がる向き（下からなら正）。</summary>
    public void Show(IReadOnlyList<Point>? from = null, double delay = 0, float rise = 9)
    {
        if (Shown) return;
        (Shown, _whole.IsVisible) = (true, true);
        _lift.StopAnimation("Translation.Y");
        _lift.Properties.InsertVector3("Translation", new Vector3(0, Motion.On ? rise : 0, 0));
        Run(_lift, "Translation.Y", 0, 300, delay, _spring ??= Tilt.Compositor.CreateCubicBezierEasingFunction(new Vector2(0.2f, 1.5f), new Vector2(0.4f, 1)));
        Run(_shade, "Opacity", 1, 200, delay + 60);
        Run(_now, "F", Steps, Open, delay);
        Say(_name, from, delay);
    }

    /// <summary>名前の横の値。</summary>
    public string? Value => _key.Item2;

    /// <summary>名前の横の値だけを、出したまま替える（字の数が同じとき）。</summary>
    public void Restate(string value)
    {
        var (name, old, told, big, right, stem, beside, way, scale) = _key;
        if (old is null || old.Length != value.Length || old == value) return;
        _key = (name, value, told, big, right, stem, beside, way, scale);
        for (var i = 0; i < value.Length; i++)
        {
            var one = _name[name.Length + i] = _name[name.Length + i] with { Text = value[i].ToString() };
            one.Block.Text = one.Text;
        }
    }

    /// <summary>少し待った: 説明の面が開く。</summary>
    public void Tell(IReadOnlyList<Point>? from = null)
    {
        if (!Shown || Telling || _told.Count == 0) return;
        Telling = true;
        Run(_now, _tells, Steps, Open + 40);
        Say(_told, from, 40);
    }

    /// <summary>説明の面だけを閉じる（名前の札は残す）。</summary>
    public void Hush(double ms = Shut)
    {
        if (!Telling) return;
        Telling = false;
        _deciding.RemoveAll(one => _told.Contains(one.Letter));
        foreach (var one in _told) Run(one.Visual, "Opacity", 0, 60);
        Run(_now, _tells, 0, ms);
    }

    public void Hide(bool animate = true)
    {
        if (!Shown) return;
        (Shown, Telling) = (false, false);
        Whole();
        _decide.Stop();
        _deciding.Clear();
        if (!animate || !Motion.On)
        {
            foreach (var name in new[] { "F", "G", "H" })
            {
                _now.StopAnimation(name);
                _now.InsertScalar(name, 0);
            }
            foreach (var one in _name.Concat(_told)) Run(one.Visual, "Opacity", 0, 1);
            Run(_shade, "Opacity", 0, 1);
            _whole.IsVisible = false;
            return;
        }
        foreach (var one in _name.Concat(_told)) Run(one.Visual, "Opacity", 0, 80);
        Run(_shade, "Opacity", 0, 100);
        foreach (var name in new[] { "F", _tells }) Run(_now, name, 0, Shut);
        Motion.After(Shut + 80, () => { if (!Shown) _whole.IsVisible = false; });
    }

    /// <summary>場所を移す。glide なら、滑って移る（出たあとに、上に乗った矢印をよけるとき）。ms を決めると、その長さで（ほかの物の札になるとき）。</summary>
    public void Move(Vector2 to, bool glide, double ms = 0)
    {
        if (glide && ms > 0 && Motion.On)
        {
            var slide = Tilt.Compositor.CreateVector3KeyFrameAnimation();
            slide.InsertKeyFrame(1, new Vector3(to, 0), Glide);
            slide.Duration = TimeSpan.FromMilliseconds(ms);
            _whole.StartAnimation("Translation", slide);
            return;
        }
        if (!glide || !Motion.On)
        {
            _whole.StopAnimation("Translation");
            _whole.Properties.InsertVector3("Translation", new Vector3(to, 0));
            return;
        }
        var run = Tilt.Compositor.CreateSpringVector3Animation();
        (run.FinalValue, run.DampingRatio, run.Period) = (new Vector3(to, 0), 0.9f, TimeSpan.FromMilliseconds(46));
        _whole.StartAnimation("Translation", run);
    }

    /// <summary>出始めは速く、終わりはゆっくり。</summary>
    void Run(CompositionObject target, string property, float to, double ms, double delay = 0, CompositionEasingFunction? ease = null)
    {
        var run = Tilt.Compositor.CreateScalarKeyFrameAnimation();
        run.InsertKeyFrame(1, to, ease ?? (_out ??= Tilt.Compositor.CreateCubicBezierEasingFunction(new Vector2(0.2f, 0.45f), new Vector2(0.45f, 1))));
        (run.Duration, run.DelayTime) = (TimeSpan.FromMilliseconds(Motion.On ? Math.Max(1, ms) : 1), TimeSpan.FromMilliseconds(Motion.On ? delay : 0));
        target.StartAnimation(property, run);
    }

    // ---- 字の出方 ----

    void Say(List<Letter> letters, IReadOnlyList<Point>? from, double delay)
    {
        for (var i = 0; i < letters.Count; i++) letters[i].Block.Text = letters[i].Text;
        switch (Motion.On ? Way : "")
        {
            case "cells":
                foreach (var one in letters) Come(one, delay + 20 + one.When * Open * 0.8, 90, -4);
                break;
            case "thread":
                var (dice, at) = (new Random(letters.Count), delay + Open * 0.34);
                for (var i = 0; i < letters.Count;)
                {
                    var group = Math.Min(letters.Count, i + 2 + dice.Next(3));
                    at = Math.Max(at, delay + 30 + letters[group - 1].When * Open); // 面が届いてから
                    for (; i < group; i++)
                    {
                        Come(letters[i], at, 40, 0);
                        _deciding.Add((letters[i], at, at + 84));
                    }
                    at += 46;
                }
                if (!_decide.IsEnabled) _clock.Restart();
                else for (var i = 0; i < _deciding.Count; i++) if (letters.Contains(_deciding[i].Letter)) _deciding[i] = (_deciding[i].Letter, _deciding[i].From + _clock.ElapsedMilliseconds, _deciding[i].To + _clock.ElapsedMilliseconds);
                Decide();
                _decide.Start();
                break;
            case "fall":
                for (var i = 0; i < letters.Count; i++) Come(letters[i], delay + 40 + i * 17, 180, -(float)letters[i].Size * 0.6f);
                break;
            case "dust":
                Fly(letters, from ?? [new Point(0, Height)], delay);
                break;
            default:
                foreach (var one in letters) Come(one, 0, 1, 0);
                break;
        }
    }

    /// <summary>1 字が現れる: 少し上から降りて、濃くなる。</summary>
    void Come(Letter one, double delay, double ms, float from)
    {
        var visual = one.Visual;
        foreach (var name in new[] { "Opacity", "Translation.Y" }) visual.StopAnimation(name);
        visual.Properties.InsertVector3("Translation", new Vector3(0, from, 0));
        visual.Opacity = 0;
        Run(visual, "Opacity", 1, ms, delay);
        if (from != 0) Run(visual, "Translation.Y", 0, ms * 1.4, delay);
    }

    /// <summary>まだ決まらない間は、同じ言葉の中の別の字や記号を通る。</summary>
    void Decide()
    {
        var now = _clock.ElapsedMilliseconds;
        foreach (var (letter, from, to) in _deciding)
            letter.Block.Text = now >= to ? letter.Text : now < from + 26 ? "■" : Random.Shared.Next(2) == 0 ? _deciding[Random.Shared.Next(_deciding.Count)].Letter.Text : Marks[Random.Shared.Next(Marks.Length)].ToString();
        if (_deciding.All(one => now >= one.To))
        {
            _decide.Stop();
            _deciding.Clear();
        }
    }

    /// <summary>印の点が、字の場所へ移って、字になる。</summary>
    void Fly(List<Letter> letters, IReadOnlyList<Point> from, double delay)
    {
        const double ms = 380;
        var (motes, dice) = (new List<Mote>(), new Random(7));
        for (var i = 0; i < letters.Count; i++)
        {
            var (one, late) = (letters[i], (float)delay + i * 9f);
            for (var k = 0; k < (one.Size > 18 ? 12 : 5); k++)
            {
                var start = from[dice.Next(from.Count)];
                var end = new Vector2((float)(one.At.X + (dice.NextDouble() - 0.5) * one.Size * 0.8), (float)(one.At.Y + (dice.NextDouble() - 0.5) * one.Size * 0.8));
                motes.Add(new(new Vector2((float)start.X, (float)start.Y), end, 0.6f + 0.4f * dice.NextSingle(), late + dice.Next(40)));
            }
            Come(one, late + ms * 0.7, 140, 0);
        }
        _dust.Fly(motes, ms);
    }
}
