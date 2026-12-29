using System.Numerics;
using Kasane.Panel.Services;
using Microsoft.UI.Composition;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Automation.Peers;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Hosting;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml.Shapes;
using Windows.Foundation;
using Color = Windows.UI.Color;

namespace Kasane.Panel.Controls;

/// <summary>
/// 試作の窓の世界。ふだんは、アプリの画面（見本の絵）が窓いっぱいにあり、真正面から見ている。止まっている間は点の絵で、
/// 起動すると字のある所から輪郭の線が浮かび、その線の中へ元の色が流れ込んで（Cells）、原文の字が点にほどけて訳文に集まる。
/// 中を見るときはカメラが斜め上へ回り込み、kasane の段（画面・読んだ字・翻訳・消した背景・訳文）に分かれ、傾いた画面の色は、輪郭の線だけを残して手前へすべり落ちる。字に焦点を当てる場面なので、
/// 文は後ろ半分だけを大きく見せ、絵は字のまわりだけを残して外側を溶かす（外側を輪郭の線だけで残す見せ方も見比べている）。
/// </summary>
public sealed partial class World : UserControl
{
    /// <summary>下から順の段（本体が進む順と同じ）。</summary>
    public enum Lane { Screen, Read, Turn, Ground, Text }
    const int Count = 5;

    /// <summary>帯が左右に伸びる先（窓より十分に外）と、上の題名・下の起動の言葉のために空けておく高さ。</summary>
    const float Far = 3200;
    const double Head = 40, Tail = 76;

    /// <summary>斜めから見る場面で、字のまわりの外をどう見せるか（窓では F で替わる。KASANE_STAGE_FLOOR でも選べる）。lines は輪郭と薄い元絵、melt は溶かして無くす、dots は点の絵。</summary>
    public static readonly string[] Floors = ["lines", "melt", "dots"];
    public static string Floor { get; private set; } = Environment.GetEnvironmentVariable("KASANE_STAGE_FLOOR") is { Length: > 0 } given ? given : Floors[0];

    readonly StageSet _set;
    readonly Cells _cells;
    readonly Compositor _compositor = Tilt.Compositor;
    readonly Camera _camera = new();
    readonly Canvas _floor = new(), _air = new();
    readonly Border _lanes = new();
    readonly Rectangle _dusk;
    readonly Dust _dust = new();
    /// <summary>On は訳が出ている割合、T は元の色が広がった段（X・Y は、その中心）、
    /// S は画面の色がすべり落ちた割合、Keep はそのとき字のまわりの色を残すか、Rest は止まって休んでいる割合、Gap は段の間、Edge と Grain は斜めのときの輪郭の線・点の絵の濃さ、L0〜L4 は段の明るさ（ほかの段に触れている間は暗い）。</summary>
    readonly CompositionPropertySet _state;
    /// <summary>動いている間に、字の所から広がる輪（X・Y は中心、T は広がった段）。起動を頼んでから動き出すまでの間に、字の所から広がる輪郭の線（同じ値と、E は濃さ）。</summary>
    readonly CompositionPropertySet _ring, _wake;
    readonly ContainerVisual[] _lane = new ContainerVisual[Count];
    readonly SpriteVisual?[] _fill = new SpriteVisual?[Count];
    readonly SpriteVisual[][] _rails = new SpriteVisual[Count][];
    /// <summary>段を選んだとき、帯から縦にこぼれる色。</summary>
    readonly SpriteVisual _streak;
    readonly InsetClip _streakClip;
    /// <summary>背景の段の、塗る形・塗った地・札。いちばん上の段の、訳文。</summary>
    readonly SpriteVisual _outline, _ground, _plate, _ja, _closed, _board;
    readonly SpriteVisual _lit; // 消した字の、うすい光
    readonly Weave _weave;
    int _weaving;
    readonly InsetClip _jaClip;
    string _shapeName = "";
    bool _light;
    float _strength = 0.6f, _gap;
    /// <summary>動いているか、訳が出ているか。</summary>
    bool _on, _told;
    Lane? _marked;
    /// <summary>翻訳の段の、原文が訳文に替わっていく絵。文字認識の段の、語ごとの囲みの光（段の面と、その下の写真の同じ所）。</summary>
    readonly Turning _turning;
    readonly SpriteVisual[][] _words;
    /// <summary>段の間を昇る点と、その大きさ。</summary>
    readonly List<(SpriteVisual One, float Wide)> _mist = [];
    int _gazed = -1;
    Shot _flat, _split, _upper;
    readonly ContainerVisual _original;
    /// <summary>止まっている間に文を指すと、字のまわりに戻る色。</summary>
    readonly Stain _preview;
    readonly Tide _tide;
    /// <summary>訳し始めに、点が色へ替わる所。</summary>
    readonly Onset _onset;

    /// <summary>いま段が離れているか。</summary>
    public bool Apart { get; private set; }

    public World(StageSet set, Cells cells)
    {
        (_set, _cells) = (set, cells);
        IsTabStop = false;
        IsHitTestVisible = false;
        AutomationProperties.SetAccessibilityView(this, AccessibilityView.Raw);
        _state = _compositor.CreatePropertySet();
        _state.InsertScalar("Wove", 0);
        _state.InsertScalar("Board", 0);
        _state.InsertScalar("Lit", 1);
        foreach (var name in new[] { "On", "T", "X", "Y", "S", "Keep", "Rest", "Gap" }) _state.InsertScalar(name, 0);
        _state.InsertScalar("Rest", 1);
        for (var i = 0; i < Count; i++) _state.InsertScalar("L" + i, 1);
        _state.InsertScalar("Edge", Floor == "lines" ? 1 : 0);
        _state.InsertScalar("Grain", Floor == "dots" ? 1 : 0);
        _state.InsertScalar("B", 0);

        // ---- 床: 点の格子、画面の光が落ちた所、アプリの画面 ----
        var ground = Host(_floor);
        var dots = set.Brush("dots");
        const float tile = 320;
        var (cx, cy) = (set.Middle, (set.Frame.Top + set.Frame.Bottom) / 2);
        for (var i = -5; i < 7; i++)
            for (var k = -5; k < 6; k++)
            {
                var one = Sprite(dots, cx + i * tile - tile / 2, cy + k * tile - tile / 2, tile, tile);
                Follow(one, "Opacity", "0.34 + 0.4 * cam.Rise");
                ground.Children.InsertAtTop(one);
            }
        if (set.Wall.Width > 0)
        {
            var wall = Sprite(set.Brush("wall"), set.Wall);
            Follow(wall, "Opacity", $"Clamp(state.T / {Cells.Last}, 0, 1) * Max(1 - state.S, state.B) * (1 - {Crop})");
            ground.Children.InsertAtTop(wall);
        }
        // 元の色は、字のある所から、輪郭の線の中へ流れ込む。先に線が浮かび、升 1 つずつの色が続き、元の絵になる
        var (row, whole) = ((float)(set.En.Y + set.En.Height / 2), new Vector2((float)set.Screen.Width, (float)set.Screen.Height));
        _state.InsertScalar("X", (float)(set.En.X + set.En.Width / 2 - set.Screen.X));
        _state.InsertScalar("Y", row - (float)set.Screen.Y);
        var falls = set.Has("fall");
        CompositionSurfaceBrush Flood(CompositionPropertySet now, int ahead = 0) => falls ? cells.Fall(set, now, ahead) : cells.Wave(now, whole, default, cells.Size, ahead);
        CompositionMaskBrush Through(CompositionBrush source, CompositionBrush mask)
        {
            var brush = _compositor.CreateMaskBrush();
            (brush.Source, brush.Mask) = (source, mask);
            return brush;
        }
        CompositionMaskBrush Pixels(CompositionSurfaceBrush mask) => Through(Cells.Fit(set.Brush("pixel"), whole, default, new Vector2(cells.Across, cells.Rows) * cells.Size, cells.Size), mask);
        // 元の絵から升の絵へは、少しかけて移る（1 コマで入れ替えると、急に粗く明るくなって見える）
        const string Slid = "Clamp(state.S * 4.5, 0, 1)", Lit = $"(state.T < 0.5 ? 0 : 1) * Max({Slid} < 1 ? 1 : 0, state.B)";
        // 止まっている間は、眠っている元の色が、字に近い所ほど多く、点の所々でともっては消える
        var embers = Enumerable.Range(0, Cells.Embers).Select(i => Full(Through(set.Brush("glow"), cells.Sparks(i, _state, whole, default, cells.Size)), $"0.8 * state.Rest * Clamp(1 - state.T / 6, 0, 1) * (1 - {Crop}) * {Cells.Spark(i)}")).ToArray();
        // 動いている間は、字の所から升の輪がときどき広がる（画面を見張っている）
        (_ring, _wake) = (_compositor.CreatePropertySet(), _compositor.CreatePropertySet());
        foreach (var one in new[] { _ring, _wake })
        {
            foreach (var name in new[] { "X", "Y" })
            {
                _state.TryGetScalar(name, out var v);
                one.InsertScalar(name, v);
            }
            one.InsertScalar("T", 0);
        }
        _wake.InsertScalar("E", 0);
        Follow(_ring, "T", $"Floor(Clamp((Mod(beat.S / 9, 1) * 9 - 0.8) / 2.6, 0, 1) * {Cells.Last} + 0.5)");
        const string Ring = $"(state.T > 24.5 ? 1 : 0) * (ring.T > 0.5 ? 1 : 0) * (ring.T < 24.5 ? 1 : 0) * (state.S > 0.001 ? 0 : 1) * (1 - {Crop}) * beat.Go"; // 時計が止まっている間は、広がりかけの輪を残さない
        // 下から: 無地、止まっている間の点の絵、斜めのときの輪郭の線と、字のまわりだけの絵、動いている間の元の色の絵、原文の字
        SpriteVisual Full(CompositionBrush brush, string opacity)
        {
            var visual = Sprite(brush, 0, 0, (float)set.Screen.Width, (float)set.Screen.Height);
            Follow(visual, "Opacity", opacity);
            return visual;
        }
        var said = Sprite(set.Ink("en", Neo.InkColor), (float)(set.Part.X - set.Screen.X), (float)(set.Part.Y - set.Screen.Y), (float)set.Part.Width, (float)set.Part.Height);
        Follow(said, "Opacity", "state.L0");
        said.Clip = Cut(set.Half?.En, true);
        _onset = new Onset(set, cells);
        foreach (var layer in new[] { _onset.Cover, _onset.Buds }) Follow(layer, "Opacity", $"1 - {Crop}");
        ground.Children.InsertAtTop(Window(Full(_compositor.CreateColorBrush(Neo.GroundColor), $"1 - {Crop}"), Full(set.Brush(set.Has("rest") ? "rest" : "grain"), $"0.82 * (1 - {Crop}) + 0.5 * state.Grain * {Crop} * (0.4 + 0.6 * state.L0)"), _onset.Cover,
            // 段を開いたときだけ、輪郭のすぐ下に、字を抜いた元絵の色をわずかに残す。
            Full(set.Brush("bare"), $"0.02 * state.Edge * {Seen}"),
            Full(set.Brush("edges"), $"0.85 * state.Edge * Max({Crop}, {Slid} * Clamp((1 - state.S) * 4, 0, 1)) * (0.4 + 0.6 * state.L0)"), embers[0], embers[1], embers[2],
            Full(Through(set.Brush("edges"), Flood(_wake)), $"wake.E * (wake.T > 0.5 ? 1 : 0) * (0.7 + 0.25 * Sin(beat.S * 3.4)) * (1 - {Crop})"), _onset.Buds,
            Full(Through(set.Brush("edges"), Flood(_state, 6)), $"0.8 * {Lit} * (state.T < 24.5 ? 1 : 0)"), Full(Pixels(Flood(_state, 2)), Lit), Full(Through(set.Brush("bare"), Flood(_state)), Lit),
            Full(Pixels(Flood(_ring, 3)), Ring), Full(Through(set.Brush("bare"), Flood(_ring)), Ring)));
        // 傾いた画面から、色がすべり落ちる。字のまわりだけは残り、そこから床へ、少しずつこぼれ続ける
        if (set.Slide.Frames > 0) ground.Children.InsertAtTop(Reel("slide", set.Slide, $"Floor(state.S * {set.Slide.Frames - 1} + 0.5)", $"{Slid} * Clamp((1 - state.S) * 5, 0, 1) * Clamp(state.T / 20, 0, 1)"));
        ground.Children.InsertAtTop(Window(Full(Through(set.Brush("bare"), set.Brush("near")), $"Max({Crop}, {Slid} * state.Keep) * state.L0")));
        if (set.Drip.Frames > 0) ground.Children.InsertAtTop(Reel("drip", set.Drip, $"Floor(Mod(beat.S / 4.4, 1) * {set.Drip.Frames})", $"Clamp(state.S * 4 - 3, 0, 1) * {Crop} * (0.2 + 0.8 * state.L0)"));
        // 停止の印を指すと、手元から絵が点に戻りかける
        _tide = new Tide(set, cells);
        var shore = Window();
        shore.Children.InsertAtTop(_tide.All);
        Follow(shore, "Opacity", $"1 - {Crop}");
        ground.Children.InsertAtTop(shore);
        // 停止中に戻るのは字を消した地だけ。本体の起動や訳文の状態には触れない。
        _preview = new Stain(set, cells, paint: true);
        _ = set.LoadTurns(cells.Across, cells.Rows, Cells.Last);
        _ = set.LoadHollow();
        var hint = Window();
        hint.Children.InsertAtTop(_preview.All);
        Follow(hint, "Opacity", $"1 - {Crop}");
        ground.Children.InsertAtTop(hint);
        _original = Window();
        _original.Children.InsertAtTop(Voice(said, set));
        ground.Children.InsertAtTop(_original);

        // 升で描いた短いアニメ: こまを縦に並べた絵を、1 こまずつずらして見せる。frame は、いまのこまの番号の式
        SpriteVisual Reel(string name, (int Top, int Rows, int Frames) reel, string frame, string opacity)
        {
            var (size, cell) = (new Vector2(cells.Across, reel.Rows) * cells.Size, (float)cells.Size);
            var brush = Cells.Fit(set.Brush(name), size, default, size * new Vector2(1, reel.Frames), cell);
            Follow(brush, "Offset", FormattableString.Invariant($"Vector2({cell / 2}, {cell / 2} - {frame} * {size.Y})"));
            var sprite = Sprite(brush, (float)set.Screen.X, (float)set.Screen.Y + reel.Top * cell, size.X, size.Y);
            Follow(sprite, "Opacity", opacity);
            return sprite;
        }

        // ---- 段 ----
        var air = Host(_lanes);
        for (var i = 0; i < Count; i++)
        {
            var lane = _lane[i] = _compositor.CreateContainerVisual();
            if (i > 0)
            {
                var fill = _fill[i] = _compositor.CreateSpriteVisual();
                fill.Brush = _compositor.CreateColorBrush(Color.FromArgb(0xC4, 0x20, 0x20, 0x24)); // 下の段が、うっすら透ける面
                Follow(fill, "Opacity", Seen);
                lane.Children.InsertAtTop(fill);
            }
            _rails[i] = [Line(), Line()];
            foreach (var rail in _rails[i])
            {
                Follow(rail, "Opacity", i == 0 ? "cam.Rise * 0.5" : $"{Seen} * 0.5");
                lane.Children.InsertAtTop(rail);
            }
            Follow(lane, "Opacity", "state.L" + i);
            air.Children.InsertAtTop(lane);
            if (i < Count - 1) air.Children.InsertAtTop(Mist(i));
        }
        // 文字認識の段: 語の囲み（指すと、その下の写真の色で光る）の上に、読んだ字
        var (glow, under) = (_compositor.CreateContainerVisual(), _compositor.CreateContainerVisual());
        foreach (var (host, seen) in new[] { (glow, Seen), (under, Crop) }) Follow(host, "Opacity", seen);
        _words = [.. set.Words.Select(word => Glow(word.At, word.Under))];
        foreach (var pair in _words)
        {
            glow.Children.InsertAtTop(pair[0]);
            under.Children.InsertAtTop(pair[1]);
        }
        _lane[(int)Lane.Read].Children.InsertAtTop(glow);
        ground.Children.InsertAtTop(under);
        Put(Lane.Read, Sprite(set.Brush("read"), set.Part), Seen).Clip = Cut(set.Half?.En, false);
        // 翻訳の段: ほどけた原文の点が流れて、訳文に集まる
        _turning = new Turning(set, _lane[(int)Lane.Turn], _state, Seen, Follow);
        _ground = Put(Lane.Ground, Sprite(set.Brush("ground-soft"), set.Part), Laid);
        _plate = Put(Lane.Ground, Sprite(set.Ink("plate", Neo.BlackColor), set.Part), null);
        _ground.Clip = _plate.Clip = Cut(set.Half?.En, true);
        // 斜めの段に見えている後ろ半分だけで閉じた、塗りと札（広く覆う・四角・札のとき）
        _closed = Put(Lane.Ground, _compositor.CreateSpriteVisual(), "state.Wove");
        _board = Put(Lane.Ground, _compositor.CreateSpriteVisual(), "0");
        // 「背景」の段: ふだんは、消す字のうすい光と、塗る範囲の縁だけ。指すと、背景を端から織る
        _weave = new Weave(set);
        Follow(_weave.All, "Opacity", Seen);
        _lane[(int)Lane.Ground].Children.InsertAtTop(_weave.All);
        _outline = Put(Lane.Ground, Sprite(set.Brush("trace-soft"), set.Part), $"{Seen} * (0.3 + 0.3 * state.Lit)");
        _lit = Put(Lane.Ground, Sprite(set.Has("lit") ? set.Brush("lit") : set.Ink("en", Neo.InkColor), set.Part), $"{Seen} * 0.36 * state.Lit");
        (_outline.Clip, _lit.Clip) = (Cut(set.Half?.En, false), Cut(set.Half?.En, false)); // 別々に持つ（Enclose が、点線の切り抜きだけを外す）
        _ja = Put(Lane.Text, Sprite(set.Ink("ja", Neo.InkColor), set.Part), $"Max(state.On, {Seen})");
        _ja.Clip = _jaClip = Cut(set.Half?.Ja, true);
        if (set.Half is { } half) Follow(_ja, "Offset", FormattableString.Invariant($"Vector3({set.Part.X} + {half.Shift} * cam.Cut, {set.Part.Y}, 0)"));

        _streak = Sprite(set.Brush("streak"), set.Screen);
        _streak.Clip = _streakClip = _compositor.CreateInsetClip();
        _streak.Opacity = 0;

        _air.Children.Add(_lanes);
        _air.Children.Add(_dust);

        // 奥は闇に溶ける（床と段の間に置くので、段は暗くならない）
        _dusk = new Rectangle
        {
            Opacity = 0, IsHitTestVisible = false,
            Fill = new LinearGradientBrush
            {
                StartPoint = new Point(0, 0), EndPoint = new Point(0, 1),
                GradientStops =
                {
                    new GradientStop { Offset = 0, Color = Neo.GroundColor }, new GradientStop { Offset = 0.08, Color = Color.FromArgb(0xEC, 0x0F, 0x0F, 0x11) },
                    new GradientStop { Offset = 0.42, Color = Color.FromArgb(0, 0x0F, 0x0F, 0x11) },
                },
            },
        };
        _camera.Film(_floor);
        _camera.Film(_air);
        var films = new Canvas();
        foreach (var picture in _preview.Pictures.Concat(_onset.Pictures).Concat(_tide.Pictures).Concat(_weave.Pictures)) films.Children.Add(picture);
        Content = new Grid { Background = new SolidColorBrush(Neo.GroundColor), Children = { films, _floor, _dusk, _air } };
        SizeChanged += (_, _) => Lay();

        ContainerVisual Host(UIElement element)
        {
            var host = _compositor.CreateContainerVisual();
            host.BorderMode = CompositionBorderMode.Soft; // 斜めにした縁を、なめらかに写す
            ElementCompositionPreview.SetElementChildVisual(element, host);
            return host;
        }
        // 段から 1 つ上の段へ昇る点: 字の所から出て、上の段に吸い込まれる（本体が進む向き）
        ContainerVisual Mist(int i)
        {
            var mist = _compositor.CreateContainerVisual();
            Follow(mist, "Offset", $"Vector3(0, 0, cam.Rise * state.Gap * {i})");
            var (dice, soft) = (new Random(31 + i), Tilt.Dot(Color.FromArgb(255, 0xD8, 0xD8, 0xDC)));
            var from = set.Motes.Select(m => m.From).Where(p => set.Half is not { } half || p.X >= half.En).ToArray();
            for (var k = 0; k < (from.Length > 0 ? 13 : 0); k++)
            {
                var (at, wide) = (from[dice.Next(from.Length)], 3.4f + 1.6f * dice.NextSingle());
                var e = FormattableString.Invariant($"Mod(beat.S / {5.2 + dice.NextDouble() * 3.4} + {(k + dice.NextDouble()) / 13 - i * 0.2 + 1}, 1)");
                var dot = Sprite(soft, 0, 0, wide * Turning.Scale, wide * Turning.Scale);
                dot.AnchorPoint = new Vector2(0.5f);
                _mist.Add((dot, wide));
                Follow(dot, "Offset", FormattableString.Invariant($"Vector3({at.X}, {at.Y}, cam.Rise * state.Gap * {e})"));
                Follow(dot, "Opacity", $"{Seen} * Min(state.L{i}, state.L{i + 1}) * 0.95 * Sin({e} * 3.1416)");
                mist.Children.InsertAtTop(dot);
            }
            return mist;
        }
        // アプリの画面
        ContainerVisual Window(params SpriteVisual[] pictures)
        {
            var window = _compositor.CreateContainerVisual();
            (window.Offset, window.Size) = (new Vector3((float)set.Screen.X, (float)set.Screen.Y, 0), new Vector2((float)set.Screen.Width, (float)set.Screen.Height));
            var clip = _compositor.CreateInsetClip();
            (clip.TopInset, clip.BottomInset) = (set.Frame.Top - (float)set.Screen.Y, (float)(set.Screen.Y + set.Screen.Height) - set.Frame.Bottom);
            window.Clip = clip;
            foreach (var picture in pictures) window.Children.InsertAtTop(picture);
            return window;
        }
        // 止まっている文（読む言語が「自動」のときは、ほかの言語の文も並べて持つ）
        ContainerVisual Voice(SpriteVisual line, StageSet from) => this.Voice(line, from);
        // 文の後ろ半分だけにする切り方（moving は、カメラの Cut に合わせて切る）
        InsetClip Cut(float? from, bool moving)
        {
            var clip = _compositor.CreateInsetClip();
            if (from is not { } x) return clip;
            var left = x - (float)set.Part.X;
            if (moving) Follow(clip, "LeftInset", FormattableString.Invariant($"{left} * cam.Cut"));
            else clip.LeftInset = left;
            return clip;
        }
        SpriteVisual[] Glow(Rect at, Color under)
        {
            // 写真の色のまま、暗い所でも見える明るさにする（暗い紺が、きつい青にならないように、少しだけ灰色へ寄せる）
            var (most, grey) = (Math.Max(1f, Math.Max(under.R, Math.Max(under.G, under.B))), (under.R + under.G + under.B) / 3f);
            byte Lift(byte v, float to) => (byte)Math.Clamp((v * 0.8f + grey * 0.2f) / most * to, 0, 255);
            Color Tone(float to, byte alpha) => Color.FromArgb(alpha, Lift(under.R, to), Lift(under.G, to), Lift(under.B, to));
            var fill = _compositor.CreateLinearGradientBrush();
            (fill.StartPoint, fill.EndPoint) = (new Vector2(0, 1), new Vector2(0, 0));
            foreach (var (stop, alpha) in new (float, byte)[] { (0, 0xC8), (0.55f, 0x86), (1, 0x5A) }) fill.ColorStops.Add(_compositor.CreateColorGradientStop(stop, Tone(196, alpha)));
            var halo = _compositor.CreateDropShadow();
            (halo.BlurRadius, halo.Opacity, halo.Color) = (26, 0.9f, Tone(214, 255));
            var (box, spot) = (Sprite(fill, at), Sprite(_compositor.CreateColorBrush(Tone(255, 0x4C)), at));
            box.Shadow = halo;
            box.Opacity = spot.Opacity = 0;
            return [box, spot];
        }

        SpriteVisual Put(Lane lane, SpriteVisual visual, string? opacity)
        {
            if (opacity is not null) Follow(visual, "Opacity", opacity);
            _lane[(int)lane].Children.InsertAtTop(visual);
            return visual;
        }
    }

    /// <summary>段が離れてから見え始める濃さ。</summary>
    const string Seen = "Clamp(cam.Rise * 1.8 - 0.35, 0, 1)";
    /// <summary>塗った背景の濃さ。段が離れるにつれて引き、織り終わった所だけに出る。</summary>
    const string Laid = $"Max(state.On * (1 - {Seen}), state.Wove)";
    /// <summary>斜めになるにつれて、字のまわりだけになる割合。</summary>
    const string Crop = "Clamp(cam.Rise * 1.5, 0, 1)";

    SpriteVisual Sprite(CompositionBrush brush, Rect at) => Sprite(brush, (float)at.X, (float)at.Y, (float)at.Width, (float)at.Height);

    SpriteVisual Sprite(CompositionBrush brush, float x, float y, float w, float h)
    {
        var visual = _compositor.CreateSpriteVisual();
        visual.Brush = brush;
        visual.Offset = new Vector3(x, y, 0);
        visual.Size = new Vector2(w, h);
        return visual;
    }

    /// <summary>細い線。上下に透ける余りのある面で描く（細い四角のまま傾けると、点線のように欠ける）。</summary>
    SpriteVisual Line()
    {
        var brush = _compositor.CreateLinearGradientBrush();
        brush.StartPoint = new Vector2(0, 0);
        brush.EndPoint = new Vector2(0, 1);
        foreach (var (at, alpha) in new (float, byte)[] { (0, 0), (0.28f, 0), (0.44f, 255), (0.56f, 255), (0.72f, 0), (1, 0) })
            brush.ColorStops.Add(_compositor.CreateColorGradientStop(at, Neo.White(alpha)));
        var line = _compositor.CreateSpriteVisual();
        line.Brush = brush;
        return line;
    }

    void Follow(CompositionObject target, string property, string expression)
    {
        var run = _compositor.CreateExpressionAnimation(expression);
        if (expression.Contains("cam.")) run.SetReferenceParameter("cam", _camera.At);
        if (expression.Contains("state.")) run.SetReferenceParameter("state", _state);
        if (expression.Contains("ring.")) run.SetReferenceParameter("ring", _ring);
        if (expression.Contains("wake.")) run.SetReferenceParameter("wake", _wake);
        if (expression.Contains("beat.")) run.SetReferenceParameter("beat", Pulse.At);
        if (expression.Contains("strength")) run.SetScalarParameter("strength", _strength);
        target.StartAnimation(property, run);
    }

    // ---- 置き場所 ----

    float Z(int lane) => lane * _gap;

    void Lay()
    {
        var (w, h) = ((float)ActualWidth, (float)ActualHeight);
        if (w < 40 || h < 40) return;
        var narrow = w < 640;
        var (top, bottom) = _set.Band;
        var wide = (float)_set.Screen.Width + Far * 2;
        // 斜め: 5 段が窓に収まる所まで寄り、余った高さは段の間に回す。段どうしは重ねない
        var (left, right) = _set.Half is { } half ? (half.Left, half.Right) : ((float)_set.En.X, (float)_set.En.Right);
        var (across, down) = (w * (narrow ? 0.93f : 0.86f), (float)(h - Head - Tail) * 0.96f);
        var (lean, turn) = narrow ? (40f, -9f) : (52f, -12f); // 回り込む角度（度）。狭い窓では、字がつぶれないように浅く
        Shot At(float zoom) => new(new Vector3((left + right) / 2, (top + bottom) / 2, Z(2)), zoom, lean, turn, Vector2.Zero, 1, 1);
        Rect Box(float zoom) => Bounds(At(zoom), left, right);
        var least = (bottom - top) * (_set.Strip ? 0.8f : 0.98f);
        _gap = least;
        // 段の間を広げると、手前の段ほど大きく写って横にはみ出す。寄り方と段の間を、交互に決め直す
        var low = 2.1f;
        for (var turns = 0; turns < 4; turns++)
        {
            var (near, far) = (0.05f, low);
            for (var i = 0; i < 20; i++)
            {
                var mid = (near + far) / 2;
                var b = Box(mid);
                if (b.Width <= across && b.Height <= down) near = mid;
                else far = mid;
            }
            low = near;
            if (turns == 3) break;
            var (tight, loose) = (least, least * 3f);
            for (var i = 0; i < 16; i++)
            {
                _gap = (tight + loose) / 2;
                if (Box(low).Height <= down) tight = _gap;
                else loose = _gap;
            }
            _gap = tight;
        }
        _state.InsertScalar("Gap", _gap);
        for (var i = 0; i < Count; i++)
        {
            if (_fill[i] is { } fill) (fill.Offset, fill.Size) = (new Vector3(-Far, top, 0), new Vector2(wide, bottom - top));
            Follow(_lane[i], "Offset", $"Vector3(0, 0, cam.Rise * {Z(i)})");
        }

        _flat = _home is { } home ? Front(home.X, home.Y) : Front(w, h);
        // 選ぶ場面: 上に重なる部品（Zones）と、同じ置き方
        var plan = Zones.Lay(_set, w, h, XamlRoot?.RasterizationScale ?? 1);
        var eye = new Vector2(_set.Middle, (float)(_set.En.Y + _set.En.Height / 2));
        _upper = new Shot(new Vector3(eye, 0), plan.Zoom, 0, 0, plan.Origin + eye * plan.Zoom, 0);

        var box = Box(low);
        _split = At(low) with { Anchor = new Vector2(w / 2 - (float)(box.X + box.Width / 2), (float)(Head + (h - Head - Tail) * 0.5 - (box.Y + box.Height / 2))) };
        foreach (var (rail, y) in _rails.SelectMany(r => new[] { (r[0], top), (r[1], bottom) }))
            (rail.Offset, rail.Size) = (new Vector3(-Far, y - 4 / Math.Min(1, low * 1.3f), 0), new Vector2(wide, 8 / Math.Min(1, low * 1.3f)));
        if (_home is null) _camera.Go(_opened ? _upper : Apart ? _split : _glow ? Hint : _flat, 0);
        Placed?.Invoke();
    }

    /// <summary>
    /// 正面の構え: 絵を窓いっぱいに。ただし字の幅が窓に入る所まで。小さい窓・狭い窓では、文の後ろ半分だけにして大きく見せる
    /// （中を見るときと同じ半分なので、窓が広がっても、同じ字がそのまま段に分かれる）。
    /// </summary>
    Shot Front(float w, float h)
    {
        var small = w < 640 ? _set.Small : null;
        var half = w < 640 && small is null ? _set.Half : null;
        var (left, right) = half is { } cut ? (cut.Left, cut.Right) : ((float)_set.En.X, (float)_set.En.Right);
        var (row, high) = ((float)(_set.En.Y + _set.En.Height / 2), _set.Frame.Bottom - _set.Frame.Top);
        var zoom = w / (right - left + 58);
        if (small is { } seen) zoom = w / (seen.Right - seen.Left);
        else if (half is null) zoom = MathF.Min(MathF.Max(w / (float)_set.Screen.Width, h / high), zoom);
        // 字を真ん中に。ただし、絵の端が窓の中に入らない所まで
        var (reach, x0, x1) = (w / 2 / zoom, (float)_set.Screen.X, (float)_set.Screen.Right);
        var middle = x1 - x0 > reach * 2 ? Math.Clamp(small is { } view ? (view.Left + view.Right) / 2 : half is null ? _set.Middle : (left + right) / 2, x0 + reach, x1 - reach) : (x0 + x1) / 2;
        var centre = (_set.Frame.Top + _set.Frame.Bottom) / 2;
        if (_set.Strip) return new Shot(new Vector3(middle, centre, 0), zoom, 0, 0, new Vector2(w / 2, MathF.Round(h * 0.47f)), 0);
        // 字の高さは、大きい窓では下のほう（字幕の所）、低い窓では題名と起動の言葉の真ん中
        var low = ((float)(Head + h - Tail) / 2 + 4) / h;
        var at = small?.At ?? low + (0.7f - low) * Math.Clamp((h - 360) / 260, 0, 1);
        if (high * zoom > h) centre = Math.Clamp(row - (h * at - h / 2) / zoom, Math.Min(centre, _set.Frame.Top + h / 2 / zoom), _set.Frame.Bottom - h / 2 / zoom);
        return new Shot(new Vector3(middle, centre, 0), zoom, 0, 0, new Vector2(w / 2, h / 2), 0, half is null ? 0 : 1);
    }

    /// <summary>
    /// 窓を広げている・たたんでいる間のたたんだ大きさ。その間は、絵を広いほうの大きさで 1 度だけ並べておき、カメラはこの大きさの正面から動き出す・ここへ戻る。
    /// null に戻すと、次に大きさが変わったときから、いまの大きさに合わせる。
    /// </summary>
    public void Fold(Vector2? home)
    {
        _home = home;
        if (home is not null) Lay();
    }

    Vector2? _home;

    Rect Bounds(Shot shot, float left, float right)
    {
        var points = new List<Vector2>();
        for (var i = 0; i < Count; i++)
            foreach (var x in new[] { left, right })
                foreach (var y in new[] { _set.Band.Top, _set.Band.Bottom }) points.Add(shot.See(new Vector3(x, y, Z(i))));
        var (x0, y0) = (points.Min(p => p.X), points.Min(p => p.Y));
        return new Rect(x0, y0, points.Max(p => p.X) - x0, points.Max(p => p.Y) - y0);
    }

    /// <summary>大きさが決まり、物の場所が変わった。</summary>
    public event Action? Placed;

    /// <summary>斜めから見ているときの、段の字がある所（画面の位置の四角）。</summary>
    public Rect PlaceOf(Lane lane)
    {
        var (left, right) = _set.Half is { } half ? (half.Left, half.Right) : ((float)_set.En.X, (float)_set.En.Right);
        var points = new[] { left, right }.SelectMany(x => new[] { _set.Band.Top, _set.Band.Bottom }.Select(y => _split.See(new Vector3(x, y, Z((int)lane))))).ToArray();
        var (x0, y0) = (points.Min(p => p.X), points.Min(p => p.Y));
        return new Rect(x0, y0, points.Max(p => p.X) - x0, points.Max(p => p.Y) - y0);
    }

    /// <summary>斜めから見ているとき、画面の横の位置 x で、その段の帯の上と下の縁が来る高さ。</summary>
    public (double Top, double Bottom) Span(Lane lane, double x)
    {
        return (Along(_set.Band.Top), Along(_set.Band.Bottom));

        double Along(float y)
        {
            var (low, high) = (_set.Middle - Far, _set.Middle + Far);
            for (var i = 0; i < 24; i++)
            {
                var mid = (low + high) / 2;
                if (_split.See(new Vector3(mid, y, Z((int)lane))).X < x) low = mid;
                else high = mid;
            }
            return _split.See(new Vector3(low, y, Z((int)lane))).Y;
        }
    }

    /// <summary>画面のその位置に見えている段（手前の段から）。</summary>
    public Lane? At(Point at)
    {
        var p = new Vector2((float)at.X, (float)at.Y);
        for (var i = Count - 1; i >= 0; i--)
        {
            var y = _split.Under(p, Z(i)).Y;
            if (y >= _set.Band.Top - 6 && y <= _set.Band.Bottom + 6) return (Lane)i;
        }
        return null;
    }

    // ---- 場面 ----

    /// <summary>段を選んで開いた場面か（正面の 1 枚の絵に、選ぶ物が重なる）。</summary>
    bool _opened;

    /// <summary>中を見る（段に分かれる）・元の 1 枚に戻す。</summary>
    public void Split(bool apart, bool animate = true)
    {
        (Apart, _opened, _glow) = (apart, false, false);
        Mark(null);
        _camera.Go(apart ? _split : _flat, animate ? Camera.Ms : 0);
        Slip(apart, animate);
        Fade.To(_dusk, apart ? 1 : 0, animate ? 420 : 1);
    }

    /// <summary>
    /// 画面の色が、傾いた向きへすべり落ちる（字のまわりだけは残る）・元に戻る。
    /// 戻るときは、落ちた色を升ごとに巻き戻さず、残りを落としきりながら、絵をそのまま浮かび上がらせる（B）。窓の縁やカメラも動いている間は、升の動きはかくついて見える。
    /// </summary>
    void Slip(bool off, bool animate)
    {
        var (turn, since) = (++_slips, Environment.TickCount64 - _slipped);
        _slipped = Environment.TickCount64;
        if (off) Set("Keep", 1);
        if (!animate)
        {
            Set("S", off ? 1 : 0);
            Set("B", 0);
        }
        else if (off && _back)
        {
            Motion.Slide(_state, "B", 0, 160); // 戻りかけていたら、浮かび上がった絵を、また引くだけ
        }
        else if (off)
        {
            Set("B", 0);
            Motion.Slide(_state, "S", 1, Slide, even: true);
        }
        else if (since < 260) Motion.Slide(_state, "S", 0, 220, even: true); // こぼれ始めたばかりなら、そのまま戻す
        else
        {
            Motion.Slide(_state, "S", 1, Math.Max(1, Slide - since), even: true);
            Motion.Slide(_state, "B", 1, Back);
            _back = true;
            Motion.After(Back + 40, () => { if (turn == _slips) Land(); });
            return;
        }
        _back = false;
    }

    /// <summary>色が戻っている途中なら、戻りきったことにする。</summary>
    void Land()
    {
        if (!_back) return;
        (_back, _slips) = (false, _slips + 1);
        Set("S", 0);
        Set("B", 0);
    }

    bool _back;
    int _slips;
    long _slipped;

    /// <summary>色がすべり落ちきるまで・絵が浮かび上がるまでの長さ（ms）。</summary>
    const double Slide = 900, Back = 440;

    void Set(string name, float to)
    {
        _state.StopAnimation(name);
        _state.InsertScalar(name, to);
    }

    /// <summary>いま出ているのは、訳文か。</summary>
    public bool Told => _told;

    /// <summary>段を選んだ: 画面の色がその帯に走り、段が 1 枚に重なりながらカメラが正面へ戻ると、色が縦にこぼれて窓を埋める。その中から、上に重なる部品（Zones）の絵が出る。</summary>
    public void Enter(Lane lane, bool animate = true, bool told = true)
    {
        (Apart, _opened) = (true, true);
        Mark(lane);
        if (animate && Motion.On) Spill(lane);
        // 暗くしたほかの段は、正面に着くまでに戻しておく（選ぶ場面に替わるコマで、文が急に明るくならないように）
        for (var i = 0; i < Count; i++) Motion.Slide(_state, "L" + i, 1, animate ? 230 : 1, animate ? 170 : 0);
        _camera.Go(_upper, animate ? 420 : 0, animate ? 60 : 0);
        Slip(false, animate);
        Fade.To(_dusk, 0, animate ? 200 : 1);
        Motion.Slide(_state, "On", told ? 1 : 0, animate ? 120 : 1);
        Motion.Slide(_state, "T", Cells.Last, animate ? 300 : 1);
        _jaClip.StopAnimation("RightInset");
        _jaClip.RightInset = 0;
    }

    void Spill(Lane lane)
    {
        var ((top, bottom), (first, last)) = (_set.Band, _set.Frame);
        _streak.Parent?.Children.Remove(_streak);
        _lane[(int)lane].Children.InsertAtTop(_streak);
        foreach (var name in new[] { "Opacity", "Offset.Y", "Size.Y" }) _streak.StopAnimation(name);
        foreach (var name in new[] { "LeftInset", "RightInset" }) _streakClip.StopAnimation(name);
        (_streak.Opacity, _streak.Offset, _streak.Size) = (1, new Vector3((float)_set.Screen.X, top, 0), new Vector2((float)_set.Screen.Width, bottom - top));
        var middle = (_set.Half is { } half ? (half.Left + half.Right) / 2 : _set.Middle) - (float)_set.Screen.X;
        (_streakClip.LeftInset, _streakClip.RightInset) = (middle, (float)_set.Screen.Width - middle);
        Motion.Slide(_streakClip, "LeftInset", 0, 260);
        Motion.Slide(_streakClip, "RightInset", 0, 260);
        Motion.Slide(_streak, "Offset.Y", first, 250, 230);
        Motion.Slide(_streak, "Size.Y", last - first, 250, 230);
        Motion.Slide(_streak, "Opacity", 0, 210, 220, even: true); // 広がりながら、下の絵に溶けていく（窓を埋めきってから外すと、帯と絵が急に入れ替わる）
    }

    /// <summary>選んだ段から、斜めの全体へ戻る（delay は、区切った絵が 1 枚に戻るのを待つ間）。</summary>
    public void Leave(Lane lane, bool animate = true, double delay = 0)
    {
        _opened = false;
        _camera.Go(_split, animate ? Camera.Ms : 0, delay);
        Mark(null);
        if (delay > 0) Motion.After(delay, Dusk);
        else Dusk();

        void Dusk()
        {
            if (_opened) return;
            // 待っている間に、続けて閉じられて手前まで戻っていたら、もう斜めの全体ではない。色を落とさず、選ぶ場面で変えた値だけを戻す
            if (Apart)
            {
                Fade.To(_dusk, 1, animate ? 420 : 1);
                Slip(true, animate);
            }
            Motion.Slide(_state, "On", _told ? 1 : 0, animate ? 200 : 1, animate ? 240 : 0); // 層が離れてから（同じ所で 2 つの文が重なって見えないように）
            if (!_on) Motion.Slide(_state, "T", 0, animate && !Apart ? 420 : 1, animate && Apart ? Slide : 0);
            Motion.Slide(_state, "Rest", _on ? 0 : 1, animate ? 200 : 1); // 選ぶ場面の間に、動き出した・止まったとき
        }
    }

    /// <summary>触れている段だけを残して、ほかの段を暗くする。</summary>
    public void Mark(Lane? lane)
    {
        if (_marked == lane) return;
        if (lane == Lane.Turn || _marked == Lane.Turn) _turning.Sweep(lane == Lane.Turn);
        if (lane == Lane.Ground || _marked == Lane.Ground) Spin(lane == Lane.Ground);
        _marked = lane;
        for (var i = 0; i < Count; i++) Motion.Slide(_state, "L" + i, lane is null || lane == (Lane)i ? 1 : 0.34f, lane is null ? 220 : 120);
    }

    /// <summary>「背景」の段で、背景を端から織る・ほどく。織り終わったら 1 枚の絵に替え、字の光を引く。</summary>
    void Spin(bool on)
    {
        var turn = ++_weaving;
        if (!Motion.On)
        {
            Set("Wove", on ? 1 : 0);
            Set("Board", on ? 1 : 0);
            Set("Lit", on ? 0.2f : 1);
            return;
        }
        if (!on)
        {
            if (_woven) _weave.Full();
            Motion.Slide(_state, "Lit", 1, 300);
            Motion.Slide(_state, "Board", 0, 160);
        }
        _weave.Run(on, () =>
        {
            if (turn != _weaving) return;
            _woven = on;
            Set("Wove", on ? 1 : 0);
            _weave.All.IsVisible = false;
            if (!on) return;
            Motion.Slide(_state, "Lit", 0.2f, 620);
            Motion.Slide(_state, "Board", 1, 460, 80); // 札は、消した所を塗ったあとに敷く
        });
        if (_woven && !on)
        {
            _woven = false;
            Set("Wove", 0);
        }
    }

    bool _woven;

    /// <summary>文字認識の段で、指した語の囲みが光る（at は画面の位置。null は、指していない）。なぞると、通った所が少しのあいだ残る。</summary>
    public void Gaze(Point? at)
    {
        var word = -1;
        if (at is { } p && Apart)
        {
            var on = _split.Under(new Vector2((float)p.X, (float)p.Y), Z((int)Lane.Read));
            word = Array.FindIndex(_set.Words, w => on.X >= w.At.X - 5 && on.X <= w.At.Right + 5 && on.Y >= w.At.Y - 9 && on.Y <= w.At.Bottom + 9);
        }
        if (word == _gazed) return;
        foreach (var (one, light, ms) in new[] { (_gazed, 0f, 520.0), (word, 1f, 110.0) })
            if (one >= 0) foreach (var glow in _words[one]) Motion.Slide(glow, "Opacity", light, ms);
        _gazed = word;
    }

    /// <summary>窓を訳しているか（翻訳の段は、訳していない間は原文のまま、訳している間は点が流れ続ける）と、これまでに訳した文の数（増えるたびに、点が 1 度渡る）。</summary>
    public void Work(bool on, int count) => _turning.Work(on, count, Apart && !_opened);

    /// <summary>翻訳の段の点と、段の間を昇る点の大きさを、選んだ物に合わせる（見比べる用）。</summary>
    public void Dots()
    {
        _turning.Resize();
        foreach (var (one, wide) in _mist) one.Size = new Vector2(wide * Turning.Scale);
    }

    /// <summary>正面から見ているとき、「中を見る」の印を指している間だけ、カメラが少し回り込み、字が絵から浮く（押すと段に分かれることの、さわりだけ）。</summary>
    public void Glow(bool on)
    {
        if (Apart || _glow == on) return;
        (_glow, _tilts) = (on, _tilts + 1);
        _camera.Go(on ? Hint : _flat, on ? 520 : 620);
    }

    bool _glow;
    Shot Hint => _flat with { Zoom = _flat.Zoom * 1.05f, Lean = 8, Turn = -1.8f, Rise = 0.09f };

    /// <summary>斜めのときの、字のまわりの外の見せ方を替える（見比べる用）。</summary>
    public void Ground(string floor)
    {
        Floor = floor;
        Motion.Slide(_state, "Edge", floor == "lines" ? 1 : 0, 240);
        Motion.Slide(_state, "Grain", floor == "dots" ? 1 : 0, 240);
    }

    // ---- 起動と停止 ----

    int _tilts;
    long _began;
    /// <summary>流れ込む途中で止まり、色が来た道を引いたか（ふつうの停止では、色は手前へこぼれる）。</summary>
    bool _ebbing;

    void Settle(bool on, double ms)
    {
        if (!on) _onset.Clear();
        _tide.Clear();
        Motion.Slide(_state, "On", _told ? 1 : 0, ms);
        Motion.Slide(_state, "T", on ? Cells.Last : 0, 1, on ? 0 : ms);
        Motion.Slide(_state, "Rest", on ? 0 : 1, ms);
        if (!Apart) Set("S", 0);
    }

    /// <summary>窓の中の位置を、見本の絵の升で。</summary>
    Vector2 CellAt(Point at) => (_flat.Under(new Vector2((float)at.X, (float)at.Y), 0) - new Vector2((float)_set.Screen.X, (float)_set.Screen.Y)) / _cells.Size;

    /// <summary>動作中に停止の印（at）を指すと、そこから水が引くように、絵が点に戻りかける。離すと満ちて戻る。</summary>
    public void Peek(bool on, Point at)
    {
        if (!_on || !Motion.On) return;
        if (!on) _tide.Fill();
        else if (!Apart)
        {
            Land();
            _tide.Draw(CellAt(at), 0.24f * (CellAt(new Point(ActualWidth, 0)) - CellAt(default)).X);
        }
        _peek = at;
    }

    Point _peek;

    /// <summary>いま、動いているときの見え方か。</summary>
    public bool Lit => _on;

    /// <summary>停止を頼んでから本当に終わるまで: 引いた縁が、止まらずに少しずつ広がり続ける（Power(false) が来たら、その速さのまま端まで引く）。</summary>
    public void Yield(bool on)
    {
        if (!_on || !Motion.On || Apart || _opened) return;
        _tide.Yield(on, 0.62f * (CellAt(new Point(ActualWidth, 0)) - CellAt(default)).X);
    }

    /// <summary>起動を頼んで、動き出すのを待っている間: 字のある所から輪郭の線だけが広がって、待っている。動き出すと、その線の中へ色が流れ込む。動き出さなかったら、線は来た道を引く。</summary>
    public void Wake(bool on)
    {
        if (_waking == on) return;
        _waking = on;
        if (on)
        {
            _wake.InsertScalar("T", 0);
            Motion.Slide(_wake, "E", 1, 120);
            Motion.Slide(_wake, "T", Cells.Last, 900, 40, even: true);
        }
        else if (_on)
        {
            Motion.Slide(_wake, "E", 0, 400, _flow);
        }
        else
        {
            Motion.Slide(_wake, "T", 0, 460, even: true);
            Motion.Slide(_wake, "E", 0, 120, 420);
        }
    }

    bool _waking;

    // ---- 起動・停止のときの傾き ----

    public static readonly string[] Tilts = ["light", "deep", "none"];
    /// <summary>傾き方: 軽く振れて収まる・前からの大きな傾き・傾けない（見比べる用）。</summary>
    public static string Tilting { get; set; } = Environment.GetEnvironmentVariable("KASANE_STAGE_TILT") is { } way && Tilts.Contains(way) ? way : "light";

    /// <summary>頼んでからこの間（ミリ秒）に終われば、こらえる動きは出さない。</summary>
    const double Patience = 680;
    /// <summary>こらえる間に押し込む回数。1 回ごとに進む幅が小さく、間が長くなって、止まる。</summary>
    const int Shoves = 9;

    int _strains;
    bool _straining;
    /// <summary>いま、どこまで押し込んでこらえているか（0 は、こらえていない）。</summary>
    float _held;

    Shot Tipped(float by) => _flat with { Zoom = _flat.Zoom * (1 + 0.045f * by), Lean = 7.5f * by, Turn = -1.6f * by };

    /// <summary>起動・停止が終わった: 軽く傾いて戻る。こらえていたなら、ふっと抜ける。</summary>
    void Sway()
    {
        var tilt = ++_tilts;
        if (_held > 0) Loose();
        else if (Tilting == "light") _camera.Swing(Tipped(0.72f), _glow ? Hint : _flat, 720);
        else if (Tilting == "deep")
        {
            _camera.Go(_flat with { Zoom = _flat.Zoom * 1.09f, Lean = 15, Turn = -3.4f }, 340);
            Motion.After(330, () => { if (tilt == _tilts && !Apart && !_opened) _camera.Go(_glow ? Hint : _flat, 700); });
        }
    }

    /// <summary>起動・停止を頼んだのに、なかなか終わらない間: ぐっ、ぐっと押し込んで、だんだん進まなくなり、こらえたまま止まる。</summary>
    public void Strain(bool on)
    {
        if (_straining == on) return;
        _straining = on;
        var turn = ++_strains;
        if (!on) Loose();
        else if (Motion.On && Tilting == "light") Motion.After(Patience, () => Shove(turn, 0));
    }

    void Shove(int turn, int step)
    {
        if (turn != _strains || step >= Shoves || Apart || _opened) return;
        var before = _held;
        _held = 1 - MathF.Pow(0.68f, step + 1);
        _camera.Shove(Tipped(_held), Tipped(_held -= (_held - before) * 0.22f), 190 + step * 14);
        Motion.After(205 + step * 42, () => Shove(turn, step + 1));
    }

    /// <summary>こらえるのをやめる。</summary>
    void Loose()
    {
        _strains++;
        if (_held > 0 && !Apart && !_opened) _camera.Swing(null, _glow ? Hint : _flat, 640, Tipped(_held));
        _held = 0;
    }

    /// <summary>
    /// 動いているときの見え方にする。画面が少し傾き、字のある所から、輪郭の線の中へ元の色が流れ込む。
    /// 止めると、また傾いて、色だけが手前へこぼれ落ち、点の絵が残る。told は、訳している窓があるか（あれば、続けて訳が出る）。
    /// </summary>
    public void Power(bool on, bool told, bool animate = true)
    {
        told &= on;
        if (_on == on)
        {
            Speak(told, animate);
            return;
        }
        _on = on;
        if (_opened)
        {
            _told = told;
            return; // 選ぶ場面では、いつも動いているときの見え方
        }
        if (!animate || Apart || !Motion.On)
        {
            _told = told;
            if (on) _jaClip.RightInset = 0;
            Settle(on, animate ? 200 : 1);
            return;
        }
        Land();
        var since = Environment.TickCount64 - _began;
        _began = Environment.TickCount64;
        Sway();
        if (!on)
        {
            (_told, _ebbing) = (false, false);
            Motion.Slide(_state, "On", 0, 160);
            if (since < _flow)
            {
                // まだ流れ込んでいる途中なら、来た道を引く
                _ebbing = true;
                _onset.Back();
                _tide.Fill();
                Motion.Slide(_state, "T", 0, 420);
                Motion.Slide(_state, "Rest", 1, 900, 300);
                return;
            }
            var began = _began;
            if (_tide.All.IsVisible)
            {
                // 印を指していたなら、引きかけた所から続けて、端まで引ききる（止まった姿の点が、引いたあとに残る）
                _tide.Run(CellAt(_peek), () =>
                {
                    if (_on || _opened || began != _began) return;
                    Set("T", 0);
                    Motion.Slide(_state, "Rest", 1, 1400);
                    Motion.After(120, () => { if (!_on && began == _began) _tide.Clear(); });
                });
                return;
            }
            Set("Keep", 0);
            Motion.Slide(_state, "S", 1, Slide * 0.9, 60, even: true);
            Motion.After(Slide * 0.9 + 90, () =>
            {
                if (_on || _opened || began != _began) return;
                Set("T", 0);
                if (!Apart) Set("S", 0);
                Motion.Slide(_state, "Rest", 1, 1400);
            });
            return;
        }
        Motion.Slide(_state, "Rest", 0, 240);
        if (_tide.Leaving)
        {
            _tide.Fill(); // 引いている途中で始め直した: 絵はまだ下にあるので、満ちて戻るだけ
            Speak(told, true);
            return;
        }
        _tide.Fill();
        if (_ebbing && since < Slide)
        {
            // 流れ込む途中で止まり、色が来た道を引いている: 残っている色から、また流れ込む
            Set("S", 0);
            _flow = Pour;
            Motion.Slide(_state, "T", Cells.Last, Pour, even: true);
        }
        else if (since < 260) Motion.Slide(_state, "S", 0, 220, even: true); // こぼれ始めたばかりなら、そのまま戻す
        else
        {
            if (since < Slide) Set("T", 0);
            Set("S", 0);
            var wait = _onset.Go(Pour);
            _flow = wait + Pour;
            Motion.Slide(_state, "T", Cells.Last, Pour, wait, even: true);
        }
        _ebbing = false;
        Speak(told, true);
    }

    /// <summary>訳が出る（原文の字が点にほどけて、訳文に集まる）・原文に戻る（訳文の点が、来た道を戻る）。</summary>
    public void Speak(bool told, bool animate = true)
    {
        told &= _on;
        if (_told == told) return;
        _told = told;
        if (_opened) return;
        if (!animate || Apart || !Motion.On)
        {
            _jaClip.StopAnimation("RightInset");
            _jaClip.RightInset = 0;
            Motion.Slide(_state, "On", told ? 1 : 0, animate ? 200 : 1);
            return;
        }
        var (first, wide) = ((float)_set.En.X, (float)_set.En.Width);
        // 文の後ろ半分だけを見せているときは、点もその分だけ
        var (from, to, shift) = _set.Half is { } half && _flat.Cut > 0 ? (half.En, half.Ja, new Vector2(half.Shift, 0)) : (float.MinValue, float.MinValue, default);
        _dust.Fly([.. _set.Motes.Where(m => m.From.X >= from && m.To.X >= to).Select((m, i) =>
        {
            var (a, b) = told ? (m.From, m.To + shift) : (m.To + shift, m.From);
            return new Mote(a, b, 0.55f + 0.45f * (i % 7) / 6, (told ? 60 : 0) + (a.X - first) / wide * 150);
        })], 430);
        if (!told)
        {
            Motion.Slide(_state, "On", 0, 220, 160);
            return;
        }
        _jaClip.StopAnimation("RightInset");
        _jaClip.RightInset = (float)_set.Part.Width;
        Motion.Slide(_jaClip, "RightInset", 0, 380, 330);
        Motion.Slide(_state, "On", 1, 170, 150);
    }

    /// <summary>もう見せない場面が、作った絵を手放す。</summary>
    public void Forget() => _preview.Forget();

    /// <summary>動き出してから、窓の中のその場所に色が届くまでの長さ（ms）。待たずに替わるときは 0。</summary>
    public double Arrive(Point at)
    {
        if (!Motion.On || !_on || Apart || _opened) return 0;
        var cell = CellAt(at);
        var (x, y) = (Math.Clamp((int)cell.X, 0, _cells.Across - 1), Math.Clamp((int)cell.Y, 0, _cells.Rows - 1));
        var turn = _set.Turns.Length == _cells.Across * _cells.Rows ? _set.Turns[y * _cells.Across + x] : Cells.Last * 0.7;
        return _flow - Pour + Pour * turn / Cells.Last;
    }

    /// <summary>「RUN」の点（窓の中の位置）が、文の字へ昇って入る。着く頃に、文から色が流れ出す。</summary>
    public void Drink(IReadOnlyList<Point> dots)
    {
        if (!Motion.On || Apart || _opened || dots.Count == 0) return;
        var least = _set.Half is { } half && _flat.Cut > 0 ? half.En : float.MinValue;
        var into = _set.Motes.Where(m => m.From.X >= least).Select(m => m.From).OrderBy(p => p.X).ToArray();
        if (into.Length == 0) return;
        var from = dots.Select(p => _flat.Under(new Vector2((float)p.X, (float)p.Y), 0)).OrderBy(p => p.X).ToArray();
        // 1 つの点が 3 つに分かれて、左の点は左の字へ、右の点は右の字へ
        var count = Math.Min(into.Length, from.Length * 3);
        _dust.Fly([.. Enumerable.Range(0, count).Select(i => new Mote(from[i * from.Length / count], into[(int)((i + 0.5) * into.Length / count)], 0.6f + 0.4f * (i % 5) / 4, i * 7 % 11 * 9))], 300, size: 3.4f);
    }

    /// <summary>中を見ている間、文の字の点が、下の段から次の段へ昇っていく（本体が進む順を見せる案内）。</summary>
    public void Rise(Lane from, Lane to)
    {
        if (!Motion.On || !Apart) return;
        var (en, ja, shift, left, wide) = _set.Half is { } half ? (half.En, half.Ja, half.Shift, half.Left, half.Right - half.Left) : (float.MinValue, float.MinValue, 0, (float)_set.En.X, (float)_set.En.Width);
        var motes = _set.Motes.Where(m => m.From.X >= en && m.To.X >= ja).ToArray();
        var every = Math.Max(1, motes.Length / 170);
        // 点は高さ 0 の面の上に置くので、画面で同じ所に見える点へ移す
        Vector2 At(Lane lane, (Vector2 From, Vector2 To) m) => _split.Under(_split.See(new Vector3(lane == Lane.Text ? m.To + new Vector2(shift, 0) : m.From, Z((int)lane))), 0);
        _dust.Fly([.. motes.Where((_, i) => i % every == 0).Select((m, i) => new Mote(At(from, m), At(to, m), 0.6f + 0.4f * (i % 7) / 6, (m.From.X - left) / wide * 220))], 460, 30, 4.2f);
    }

    /// <summary>正面から見ているとき、文の上（右寄りの、字の下の縁）が来る画面の位置。矢印で指して見せる所。</summary>
    public Vector2 Hand
    {
        get
        {
            var (left, right) = _set.Half is { } half && _flat.Cut > 0 ? (half.Left, half.Right) : ((float)_set.En.X, (float)_set.En.Right);
            return _flat.See(new Vector3(left + (right - left) * 0.7f, (float)(_set.En.Y + _set.En.Height * 0.62), 0));
        }
    }

    /// <summary>正面に見えている原文の中央。小さい窓では表示中の部分だけを使う。</summary>
    public Vector2 LineCentre
    {
        get
        {
            var x = _set.Half is { } half && _flat.Cut > 0
                ? (half.Left + half.Right) / 2 : (float)(_set.En.X + _set.En.Width / 2);
            return _flat.See(new Vector3(x, (float)(_set.En.Y + _set.En.Height / 2), 0));
        }
    }

    /// <summary>
    /// 文のまわりに、指した所（at）から絵が戻り、指したままなら色だけが抜ける。離すと、手元へ引いて元の点に戻る。
    /// </summary>
    public void PreviewStopped(bool on, Point at)
    {
        var pace = Tempo.Now;
        Motion.Slide(_original, "Opacity", on ? 0.5f : 1, on ? pace.Spread * 800 : pace.Leave * 650, on ? 60 : 0);
        if (!Motion.On || _on) // 動き出すときは、窓いっぱいの色が同じ所に来る
        {
            if (!on) _preview.Clear();
            return;
        }
        _ = _preview.SetPaint(_set, _shapeName);
        if (on) _preview.Pour(_set.Turns, _flat.Cut > 0 ? 4 : 8, CellAt(at));
        else _preview.ReleasePaint(CellAt(at));
    }

    // ---- 読む言語が「自動」の間、止まっている文が、ほかの言語の同じ文に替わる ----

    readonly List<(ContainerVisual All, InsetClip Clip, float Left, float Right)> _voices = [];

    /// <summary>止まっている文が、いまどの言語か（0 は、この場面を焼いた言語）。</summary>
    public int Uttered { get; private set; }
    public int Voices => _voices.Count;

    ContainerVisual Voice(SpriteVisual line, StageSet from)
    {
        var (all, clip) = (_compositor.CreateContainerVisual(), _compositor.CreateInsetClip());
        (all.Size, all.Clip) = (new Vector2((float)_set.Screen.Width, (float)_set.Screen.Height), clip);
        all.Children.InsertAtTop(line);
        _voices.Add((all, clip, (float)(from.En.X - _set.Screen.X), (float)(from.En.Right - _set.Screen.X)));
        return all;
    }

    /// <summary>ほかの言語の文を足す（空なら、足した物を外す）。</summary>
    public void Offer(IReadOnlyList<StageSet> others)
    {
        Utter(0, false);
        foreach (var (all, _, _, _) in _voices.Skip(1)) _original.Children.Remove(all);
        _voices.RemoveRange(1, _voices.Count - 1);
        foreach (var one in others)
        {
            var line = Sprite(one.Ink("en", Neo.InkColor, (int)one.Part.Width), (float)(one.Part.X - one.Screen.X), (float)(one.Part.Y - one.Screen.Y), (float)one.Part.Width, (float)one.Part.Height);
            var voice = Voice(line, one);
            voice.IsVisible = false;
            _original.Children.InsertAtTop(voice);
        }
    }

    /// <summary>止まっている文を、その言語に替える。左から右へ塗り替わる。</summary>
    public void Utter(int to, bool animate = true, double ms = 760)
    {
        if (to == Uttered || to >= _voices.Count) return;
        var (old, fresh) = (_voices[Uttered], _voices[to]);
        Uttered = to;
        var turn = ++_utter;
        var wide = (float)_set.Screen.Width;
        foreach (var one in _voices)
        {
            foreach (var name in new[] { "LeftInset", "RightInset" }) one.Clip.StopAnimation(name);
            one.All.IsVisible = one.All == fresh.All || animate && Motion.On && one.All == old.All;
        }
        (fresh.Clip.LeftInset, fresh.Clip.RightInset, old.Clip.LeftInset, old.Clip.RightInset) = (0, 0, 0, 0);
        if (!animate || !Motion.On) return;
        var (left, right) = (Math.Min(old.Left, fresh.Left) - 8, Math.Max(old.Right, fresh.Right) + 8);
        (fresh.Clip.RightInset, old.Clip.LeftInset) = (wide - left, left);
        Motion.Slide(fresh.Clip, "RightInset", wide - right, ms, even: true);
        Motion.Slide(old.Clip, "LeftInset", right, ms, even: true);
        Motion.After(ms + 40, () => { if (turn == _utter) old.All.IsVisible = false; }, true);
    }

    int _utter;

    // 警告は動かさず、下の原文だけを一度揺らす。画面の縮尺が違っても振幅は同じ。
    public void NudgeOriginal(bool clicked)
    {
        if (!Motion.On || _flat.Zoom <= 0) return;
        var x = (float)_set.Screen.X;
        var d = (clicked ? 2.1f : 1.15f) / _flat.Zoom;
        var shake = _compositor.CreateScalarKeyFrameAnimation();
        shake.InsertKeyFrame(0, x);
        shake.InsertKeyFrame(0.2f, x - d);
        shake.InsertKeyFrame(0.48f, x + d * 0.72f);
        shake.InsertKeyFrame(0.73f, x - d * 0.28f);
        shake.InsertKeyFrame(1, x);
        shake.Duration = TimeSpan.FromMilliseconds(clicked ? 210 : 175);
        _original.StartAnimation("Offset.X", shake);
    }

    /// <summary>
    /// 訳そうとして、原文の字がごく小さく震え始め、ms の間に少しずつ強くなる（ため）。fail なら、そこで訳せずに一度大きく揺れて、元の所に収まる。
    /// 訳せるときは、ため終わりに Speak を呼ぶと、震えていた字がそのままほどけていく。
    /// </summary>
    public void Brace(double ms, bool fail)
    {
        if (!Motion.On || _flat.Zoom <= 0) return;
        var (x, one, whole) = ((float)_set.Screen.X, 1 / _flat.Zoom, ms + (fail ? 420 : 0));
        var shake = _compositor.CreateScalarKeyFrameAnimation();
        var straight = _compositor.CreateLinearEasingFunction();
        shake.InsertKeyFrame(0, x);
        var beats = Math.Max(3, (int)(ms / 42));
        for (var i = 1; i < beats; i++)
        {
            var k = i / (float)beats;
            shake.InsertKeyFrame((float)(k * ms / whole), x + (i % 2 == 0 ? 1 : -1) * (0.15f + 0.95f * k * k) * one, straight);
        }
        if (fail)
            foreach (var (at, d) in new[] { (0f, -1.4f), (0.16f, 3f), (0.34f, -2.1f), (0.52f, 1.2f), (0.72f, -0.5f) }) shake.InsertKeyFrame((float)((ms + at * 420) / whole), x + d * one);
        shake.InsertKeyFrame(1, x);
        shake.Duration = TimeSpan.FromMilliseconds(whole);
        _original.StartAnimation("Offset.X", shake);
    }

    /// <summary>震えかけていた字を、元の所に戻す。</summary>
    public void Ease()
    {
        if (Motion.On) Motion.Slide(_original, "Offset.X", (float)_set.Screen.X, 90);
    }

    /// <summary>この場面を、文の左から右へ拭き取る（下に、ほかの言語の文の同じ場面を置いてある。景色は同じなので、文だけが塗り替わって見える）。</summary>
    public void Wipe(double ms)
    {
        var (en, ja) = (_set.En, _set.Ja is { Width: > 0 } told ? told : _set.En);
        float At(double x) => _flat.See(new Vector3((float)x, (float)(en.Y + en.Height / 2), 0)).X;
        var clip = _compositor.CreateInsetClip();
        clip.LeftInset = Math.Max(0, At(Math.Min(en.X, ja.X)) - 40);
        ElementCompositionPreview.GetElementVisual(this).Clip = clip;
        Motion.Slide(clip, "LeftInset", Math.Min((float)ActualWidth, At(Math.Max(en.Right, ja.Right)) + 40), ms, even: true);
    }

    /// <summary>正面から見ているとき、画面のその位置に、文（原文か訳文）があるか。</summary>
    public bool Has(Point at)
    {
        if (Apart || _opened) return false;
        var p = _flat.Under(new Vector2((float)at.X, (float)at.Y), 0);
        var (left, right) = _set.Half is { } half && _flat.Cut > 0 ? (half.Left, half.Right) : ((float)_set.En.X, (float)_set.En.Right);
        var (top, bottom) = ((float)_set.En.Y, (float)_set.En.Bottom);
        if (_set.Ja is { Width: > 0 } ja) (left, right, top, bottom) = (_flat.Cut > 0 ? left : MathF.Min(left, (float)ja.X), _flat.Cut > 0 ? right : MathF.Max(right, (float)ja.Right), MathF.Min(top, (float)ja.Y), MathF.Max(bottom, (float)ja.Bottom));
        const float near = 12;
        return p.X > left - near && p.X < right + near && p.Y > top - near && p.Y < bottom + near;
    }

    /// <summary>色が流れ込んで、画面を満たすまでの長さ（ms）。</summary>
    const double Pour = 1000;
    /// <summary>始めてから満たすまで（流れ込む前に、点が色へ変わる間・引く間も含む）。</summary>
    double _flow = Pour;

    // ---- 背景の形 ----

    /// <summary>札の色と、明るい札に載る字の色。</summary>
    internal static Color PlateColor(bool light) => light ? Color.FromArgb(255, 0xEC, 0xEC, 0xEA) : Color.FromArgb(255, 0x1C, 0x1C, 0x20);
    internal static readonly Color DarkInk = Color.FromArgb(255, 0x16, 0x16, 0x19);

    /// <summary>「背景」の段の塗り・札・囲みを、そこに見えている言葉だけで閉じた形にする（字形は、もともと言葉ごとに閉じている）。</summary>
    async void Enclose(string shape, bool light)
    {
        var patch = _set.Half is { } half && _set.Inked(half.En, _set.En.Right) is var tail ? await _set.Close(shape, tail.Left, tail.Right) : null;
        if (_shapeName != shape || _light != light) return;
        var part = patch?.At ?? _set.Part;
        (_outline.Offset, _outline.Size) = (new Vector3((float)part.X, (float)part.Y, 0), new Vector2((float)part.Width, (float)part.Height));
        ((InsetClip)_outline.Clip).LeftInset = patch is null && _set.Half is { } from ? from.En - (float)_set.Part.X : 0;
        _outline.Brush = patch?.Trace(true) ?? _set.Brush("trace-" + shape);
        _closed.IsVisible = patch is not null;
        _board.IsVisible = patch is not null && shape == "slip";
        // 窓いっぱいの 1 枚に戻っていくときは、文の端から端までの形
        Follow(_ground, "Opacity", patch is null ? Laid : $"state.On * (1 - {Seen})");
        Follow(_plate, "Opacity", patch is null ? $"Max(state.On * (1 - {Seen}), state.Board) * strength" : $"state.On * (1 - {Seen}) * strength");
        if (patch is null) return;
        (_closed.Brush, _closed.Offset, _closed.Size) = (patch.Ground(), _outline.Offset, _outline.Size);
        (_board.Brush, _board.Offset, _board.Size) = (_compositor.CreateColorBrush(PlateColor(light)), new Vector3((float)patch.Inner.X, (float)patch.Inner.Y, 0), new Vector2((float)patch.Inner.Width, (float)patch.Inner.Height));
        Follow(_board, "Opacity", "state.Board * strength");
    }

    /// <summary>いまの背景の形と、札の色・濃さ。</summary>
    public void Shape(string shape, bool light, float strength)
    {
        if (_shapeName == shape && _light == light && _strength == strength) return;
        // 停止中の絵は、開くのを遅らせないように、少したってから作っておく
        Motion.After(1200, () => { if (!_on) _ = _preview.SetPaint(_set, _shapeName); });
        (_shapeName, _light, _strength) = (shape, light, strength);
        var slip = shape == "slip";
        _ = _weave.Shape(shape);
        _plate.IsVisible = slip;
        ((CompositionColorBrush)((CompositionMaskBrush)_plate.Brush).Source).Color = PlateColor(light);
        _ground.Brush = _set.Brush("ground-" + shape);
        Enclose(shape, light);
        _ja.Brush = _set.Ink(_set.Of("ja", shape), slip && light ? DarkInk : Neo.InkColor);
    }
}
