using System.Numerics;
using Kasane.Panel.Services;
using Microsoft.UI.Composition;
using Microsoft.UI.Dispatching;
using Microsoft.UI.Input;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Hosting;
using Microsoft.UI.Xaml.Input;
using Microsoft.UI.Xaml.Markup;
using Microsoft.UI.Xaml.Media;
using Windows.Foundation;
using Color = Windows.UI.Color;

namespace Kasane.Panel.Controls;

/// <summary>
/// 選べる物 1 つ: 設定の値、名前、説明。Shape は消す形（null なら、いまの設定の形）。
/// Rest と Pointed は、ふだんと指したときに訳文が出ているか（null なら、いつも訳文が出ている）。
/// </summary>
public sealed record Choice(string Id, string Name, string Told, string? Shape = null, bool? Rest = null, bool? Pointed = null);

/// <summary>
/// 選ぶ場面: 1 枚の画面と 1 つの文を 4 つに分け、それぞれに違う設定を当てて見せる。
/// 仕切りは、画面を作っている点の格子そのもの。選んでいる所だけ点が元の色に変わっていて、縁は升ごとにばらけて点へ戻る。
/// 指すと、そこから点がぱらぱらと元の色に変わり（Cells）、少し待つと窓いっぱいに広がって、その設定が文の端から端まで効いた姿になる。押すと、それに決めて閉じる。
/// ふだんは小さな印（Sign）だけで、名前は指したときに浮かび上がり、少し待つと短い説明が開く（Pop）。
/// </summary>
public sealed partial class Zones : UserControl
{
    /// <summary>区切り 1 つの置き方: 窓の中の場所、その中での絵の原点と拡大、原文と訳文を横にずらす量（絵の画素。区切りの真ん中に来るように）。</summary>
    public readonly record struct Place(Rect At, Vector2 Origin, float Zoom, float En, float Ja);

    /// <summary>1 枚に戻ったときの絵の原点と拡大、区切りの置き方、縦に 4 段か。</summary>
    public sealed record Plan(Vector2 Origin, float Zoom, Place[] Places, bool Rows);

    const int Count = 4;
    /// <summary>指した所のまわりに元の色が戻る広さ（Cells の段）。</summary>
    const float Near = 6;

    // ---- 置き方 ----

    static (float Left, float Right)[] Slices(Rect words, float[] cuts)
    {
        var (x, right) = ((float)words.X, (float)words.Right);
        if (cuts.Length != Count - 1) cuts = [.. Enumerable.Range(1, Count - 1).Select(i => x + (right - x) * i / Count)];
        float[] ends = [x, .. cuts, right];
        return [.. Enumerable.Range(0, Count).Select(i => (ends[i], ends[i + 1]))];
    }

    static (float Left, float Right)[] SlicesOfEn(StageSet set) => Slices(set.En, set.Cuts);
    static (float Left, float Right)[] SlicesOfJa(StageSet set) => set.Ja.Width > 0 && set.JaCuts.Length == Count - 1 ? Slices(set.Ja, set.JaCuts) : SlicesOfEn(set);

    /// <summary>窓の大きさから、置き方を決める。World も、1 枚に戻ったときの置き方をここから取る（重ねても、ずれない）。</summary>
    public static Plan Lay(StageSet set, double w, double h, double scale)
    {
        var (en, ja) = (SlicesOfEn(set), SlicesOfJa(set));
        var wide = en.Zip(ja, (a, b) => (double)Math.Max(a.Right - a.Left, b.Right - b.Left)).ToArray();
        var (row, middle) = (set.En.Y + set.En.Height / 2, set.En.X + set.En.Width / 2);
        var places = new Place[Count];
        double Snap(double v) => Math.Round(v * scale) / scale;
        // 点の間が画面の画素の数で割り切れる拡大にする（半端だと、点の大きさがばらついて見える）
        double Whole(double zoom) => set.Cell > 0 ? Math.Max(1, Math.Floor(set.Cell * zoom * scale + 0.02)) / (set.Cell * scale) : zoom;
        double Cover(double x, double zoom) => set.Screen.Width * zoom >= w ? Math.Clamp(x, w - set.Screen.Right * zoom, -set.Screen.X * zoom) : x;

        if (w >= 640 && w >= h * 0.95)
        {
            // 横に 4 つ: 絵は 1 枚のまま続き、字だけが区切りの真ん中へ少しずつ寄る
            var air = Math.Clamp(w * 0.013, 12, 26);
            var zoom = Whole(Math.Min((w - air * 2 * Count) / wide.Sum(), 1.4));
            air = (w - wide.Sum() * zoom) / 2 / Count;
            var x = Snap(Cover(w / 2 - middle * zoom, zoom));
            var y = h - Math.Clamp(h * 0.27, 150, 215) - row * zoom;
            y = Snap(set.Strip ? y : Math.Min(y, -set.Frame.Top * zoom)); // 絵の上の縁は、窓の中に入れない
            var (left, end) = (0.0, 0.0);
            for (var i = 0; i < Count; i++)
            {
                end += wide[i] * zoom + air * 2;
                var right = i == Count - 1 ? w : Snap(end);
                var centre = ((left + right) / 2 - x) / zoom;
                places[i] = new(new Rect(left, 0, right - left, h), new((float)(x - left), (float)y), (float)zoom, (float)(centre - (en[i].Left + en[i].Right) / 2), (float)(centre - (ja[i].Left + ja[i].Right) / 2));
                left = right;
            }
            return new(new((float)x, (float)y), (float)zoom, places, false);
        }

        // 狭い窓は縦に 4 段: 段ごとに、その語のまわりへ寄る
        const double head = 40;
        var tall = (h - head) / Count;
        var near = Whole(Math.Min(Math.Min((w - 40) / wide.Max(), 1.5), tall * 0.28 / set.En.Height));
        for (var i = 0; i < Count; i++)
        {
            var (top, bottom) = (i == 0 ? 0 : Snap(head + tall * i), i == Count - 1 ? h : Snap(head + tall * (i + 1)));
            var centre = (en[i].Left + en[i].Right) / 2;
            places[i] = new(new Rect(0, top, w, bottom - top), new((float)Snap(w / 2 - centre * near), (float)Snap(head + tall * i - top + tall * 0.33 - row * near)), (float)near, 0, centre - (ja[i].Left + ja[i].Right) / 2);
        }
        var all = Math.Min(w / (set.En.Width + 58), 1.4);
        var (frame, high) = (set.Frame.Top * all, (set.Frame.Bottom - set.Frame.Top) * all);
        var over = high >= h ? Math.Clamp(h * 0.62 - row * all, h - high - frame, -frame) : (h - high) * 0.45 - frame;
        return new(new((float)Cover(w / 2 - middle * all, all), (float)over), (float)all, places, true);
    }

    // ---- 部品 ----

    /// <summary>画面の上の文のひとそろい（位置の単位は絵の画素）: 塗った地・札・塗った範囲の線と訳文、または原文。</summary>
    sealed class Words
    {
        readonly StageSet _set;
        readonly SpriteVisual _ground, _plate, _line, _en, _ja;
        public ContainerVisual All { get; } = Tilt.Compositor.CreateContainerVisual();

        public Words(StageSet set)
        {
            _set = set;
            _ground = Sprite(set.Brush("ground-soft"), set.Part);
            _plate = Sprite(set.Ink("plate", Neo.BlackColor), set.Part);
            _line = Sprite(set.Brush("line-soft"), set.Part);
            _en = Sprite(set.Ink("en", Neo.InkColor), set.Part);
            _ja = Sprite(set.Ink("ja", Neo.InkColor), set.Part);
            foreach (var one in new[] { _ground, _plate, _line, _en, _ja })
            {
                one.Clip = Tilt.Compositor.CreateInsetClip();
                All.Children.InsertAtTop(one);
            }
        }

        /// <summary>背景の形、訳文が出ているか、札の色と濃さ。</summary>
        public void Wear(string form, bool told, bool light, float strength)
        {
            var slip = form == "slip";
            _ground.Brush = _set.Brush("ground-" + form);
            _line.Brush = _set.Brush("line-" + form);
            ((CompositionColorBrush)((CompositionMaskBrush)_plate.Brush).Source).Color = World.PlateColor(light);
            _plate.Opacity = strength;
            _ja.Brush = _set.Ink(_set.Of("ja", form), slip && light ? World.DarkInk : Neo.InkColor);
            (_ground.IsVisible, _ja.IsVisible, _line.IsVisible, _plate.IsVisible, _en.IsVisible) = (told, told, told, told && slip, !told);
        }

        /// <summary>塗った範囲の線の濃さ。</summary>
        public void Edge(float to, double ms) => Motion.Slide(_line, "Opacity", to, ms);

        /// <summary>文をそのまま置く。</summary>
        public void Whole()
        {
            foreach (var one in new[] { _ground, _plate, _line, _en, _ja }) Put(one, 0, 0, 0);
        }

        /// <summary>区切り 1 つ分: その語だけを残して、真ん中に寄せる。字の形に沿って塗るときは地もその語だけ、ほかの形は文の端から端まで続いている。</summary>
        public void Only(Place place, (float Left, float Right) en, (float Left, float Right) ja, string form)
        {
            var (x, right) = ((float)_set.Part.X, (float)_set.Part.Right);
            var soft = form == "soft";
            var slip = form == "slip" ? Math.Max(0, (float)(_set.En.Right - (_set.Ja.Width > 0 ? _set.Ja.Right : _set.En.Right))) : 0;
            foreach (var (one, more) in new[] { (_ground, 0f), (_plate, slip), (_line, slip) }) Put(one, place.En + more, soft ? en.Left - x : 0, soft ? right - en.Right : 0);
            Put(_en, place.En, en.Left - x, right - en.Right);
            Put(_ja, place.Ja, ja.Left - x, right - ja.Right);
        }

        void Put(SpriteVisual one, float shift, float left, float right)
        {
            one.Offset = new Vector3((float)_set.Part.X + shift, (float)_set.Part.Y, 0);
            var clip = (InsetClip)one.Clip;
            (clip.LeftInset, clip.RightInset) = (Math.Max(0, left), Math.Max(0, right));
        }
    }

    sealed class Zone
    {
        public required Choice Choice { get; init; }
        /// <summary>点の絵（区切りの四角で切る）。</summary>
        public required ContainerVisual Dots { get; init; }
        public required ContainerVisual DotsFilm { get; init; }
        public required SpriteVisual Foot { get; init; }
        /// <summary>文（区切りの四角で切る）。</summary>
        public required ContainerVisual Box { get; init; }
        public required Words Words { get; init; }
        public required RadioButton Hit { get; init; }
        public Canvas Spot { get; } = new() { Opacity = 0 };
        public Pop Told { get; } = new();
        public Sign.Made? Sign { get; set; }
        public string Form { get; set; } = "soft";
        public Place At { get; set; }
    }

    /// <summary>設定が効いた姿の絵 1 枚。Stage に描いた物を 1 枚の絵に写し、点の格子の升ごとに、下の姿と入れ替える。</summary>
    sealed class Sheet
    {
        /// <summary>X・Y は広がる中心（窓の中の位置）、T は広がった段。</summary>
        public required CompositionPropertySet Now { get; init; }
        public required ContainerVisual All { get; init; }
        public required ContainerVisual Stage { get; init; }
        public required SpriteVisual Base { get; init; }
        public required SpriteVisual Picture { get; init; }
        public required SpriteVisual Foot { get; init; }
        public required Words Words { get; init; }
        public required CompositionVisualSurface Film { get; init; }
        /// <summary>写した絵と、その少し先を行く、升 1 つずつの色。</summary>
        public required SpriteVisual Show { get; init; }
        public required SpriteVisual Pixels { get; init; }
        /// <summary>どの物の姿か、文が訳文か、窓いっぱいの 1 枚か（狭い窓の 1 段だけなら false）、向かっている段。</summary>
        public int For { get; set; } = -1;
        public bool Told { get; set; }
        public bool Whole { get; set; }
        public float Goal { get; set; }
    }

    readonly StageSet _set;
    readonly Cells _cells;
    readonly Compositor _compositor = Tilt.Compositor;
    readonly List<Zone> _zones = [];
    readonly Sheet[] _sheets = new Sheet[2];
    readonly ContainerVisual _sheetHost;
    readonly Visual _whole;
    readonly SpriteVisual _head;
    /// <summary>選んでいる所の、元の色の絵。</summary>
    readonly SpriteVisual _real;
    /// <summary>その縁で、ゆっくり出たり引いたりする升。</summary>
    readonly SpriteVisual[] _fringe = new SpriteVisual[3];
    readonly ContainerVisual _realFilm;
    /// <summary>点どうしの区切り（1 列だけ、点を明るくそろえる）。</summary>
    readonly SpriteVisual[] _rows = new SpriteVisual[Count - 1];
    readonly Canvas _marks = new() { IsHitTestVisible = false }, _hits = new();
    readonly DispatcherQueueTimer _wait;
    readonly bool _making;
    Plan? _plan;
    LoadedImageSurface? _patch;
    int _chosen = -1, _over = -1, _top;
    /// <summary>窓いっぱいに広げて見せている所か。</summary>
    bool _spread;
    /// <summary>_finger は指で触れている、_keyed はキーボードで指している。</summary>
    bool _open, _light, _finger, _keyed;
    float _strength = 0.6f;
    string _shape = "";
    Point _still;

    public event Action<string>? Picked;
    public event Action? Closed;

    public Zones(StageSet set, Cells cells, IReadOnlyList<Choice> choices)
    {
        (_set, _cells, _making) = (set, cells, choices[0].Rest is null);
        IsTabStop = false;
        var host = new Border { Background = new SolidColorBrush(Neo.GroundColor), IsHitTestVisible = false };
        var stack = _compositor.CreateContainerVisual();
        ElementCompositionPreview.SetElementChildVisual(host, stack);
        var layers = Enumerable.Range(0, 4).Select(_ => _compositor.CreateContainerVisual()).ToArray(); // 点、選んでいる所の色、足元の影と区切り、文
        foreach (var layer in layers) stack.Children.InsertAtTop(layer);
        foreach (var choice in choices)
        {
            var zone = Make(choice, _zones.Count);
            layers[0].Children.InsertAtTop(zone.Dots);
            layers[2].Children.InsertAtTop(zone.Foot);
            layers[3].Children.InsertAtTop(zone.Box);
            _zones.Add(zone);
            foreach (var one in new UIElement[] { zone.Spot, zone.Told }) _marks.Children.Add(one);
            _hits.Children.Add(zone.Hit);
        }
        var grid = new Vector2(cells.Across, cells.Rows) * cells.Size;
        _realFilm = _compositor.CreateContainerVisual();
        SpriteVisual Real()
        {
            var (bare, picture, real) = (_compositor.CreateMaskBrush(), set.Brush("bare"), _compositor.CreateSpriteVisual());
            picture.Scale = new Vector2((float)set.Screen.Width, (float)set.Screen.Height) / grid;
            bare.Source = picture;
            (real.Brush, real.Offset, real.Size) = (bare, new Vector3((float)set.Screen.X, (float)set.Screen.Y, 0), grid);
            _realFilm.Children.InsertAtTop(real);
            return real;
        }
        _real = Real();
        for (var i = 0; i < _fringe.Length; i++)
        {
            var sway = _compositor.CreateExpressionAnimation(FormattableString.Invariant($"Clamp(0.45 + 0.75 * Sin(beat.S * {0.9 + i * 0.27} + {i * 2.1}), 0, 1)"));
            sway.SetReferenceParameter("beat", Pulse.At);
            (_fringe[i] = Real()).StartAnimation("Opacity", sway);
        }
        layers[1].Children.InsertAtTop(_realFilm);
        for (var i = 0; i < _rows.Length; i++) layers[2].Children.InsertAtTop(_rows[i] = _compositor.CreateSpriteVisual());

        _sheetHost = _compositor.CreateContainerVisual();
        stack.Children.InsertAtTop(_sheetHost);
        for (var i = 0; i < _sheets.Length; i++) _sheetHost.Children.InsertAtTop((_sheets[i] = MakeSheet()).All);
        _head = _compositor.CreateSpriteVisual();
        _head.Brush = Shade([0, 0.45f, 1], [0xE0, 0x9A, 0]);
        stack.Children.InsertAtTop(_head);

        var root = new Grid { Children = { host, _marks, _hits } };
        _whole = ElementCompositionPreview.GetElementVisual(root);
        _whole.Opacity = 0;
        Content = root;
        ProtectedCursor = InputSystemCursor.Create(InputSystemCursorShape.Hand);
        AddHandler(PointerPressedEvent, new PointerEventHandler((_, e) => _finger = e.Pointer.PointerDeviceType == PointerDeviceType.Touch), true);
        _wait = DispatcherQueue.CreateTimer();
        _wait.Interval = TimeSpan.FromMilliseconds(360);
        _wait.IsRepeating = false;
        _wait.Tick += (_, _) => Tell();
        SizeChanged += (_, _) =>
        {
            foreach (var sheet in _sheets) Cut(sheet, 0);
            (_spread, _over) = (false, -1);
            Put();
        };
    }

    Zone Make(Choice choice, int at)
    {
        var (dots, film, box, words) = (_compositor.CreateContainerVisual(), _compositor.CreateContainerVisual(), _compositor.CreateContainerVisual(), new Words(_set));
        dots.Clip = _compositor.CreateInsetClip();
        box.Clip = _compositor.CreateInsetClip();
        var grain = _set.Brush("grain");
        grain.BitmapInterpolationMode = CompositionBitmapInterpolationMode.Linear;
        var picture = Sprite(grain, _set.Screen);
        picture.Opacity = 0.74f; // 選んでいる所の色より、目立たない明るさ
        film.Children.InsertAtTop(picture);
        dots.Children.InsertAtTop(film);
        box.Children.InsertAtTop(words.All);
        words.Edge(_making ? 0.8f : 0, 0);
        return new Zone { Choice = choice, Dots = dots, DotsFilm = film, Foot = _compositor.CreateSpriteVisual(), Box = box, Words = words, Hit = Button(choice, at) };
    }

    Sheet MakeSheet()
    {
        var now = _compositor.CreatePropertySet();
        foreach (var name in new[] { "X", "Y", "T" }) now.InsertScalar(name, 0);
        // 絵に写す物は、窓とは別の所で組み立てる（画面の拡大率の分だけ大きく写して、字をぼかさない）
        var (outer, stage) = (_compositor.CreateContainerVisual(), _compositor.CreateContainerVisual());
        var (ground, foot, picture, words) = (_compositor.CreateSpriteVisual(), _compositor.CreateSpriteVisual(), Sprite(_set.Brush("bare"), _set.Screen), new Words(_set));
        ground.Brush = _compositor.CreateColorBrush(Neo.GroundColor);
        foreach (var one in new Visual[] { ground, picture, foot, words.All }) stage.Children.InsertAtTop(one);
        outer.Children.InsertAtTop(stage);
        var film = _compositor.CreateVisualSurface();
        film.SourceVisual = outer;
        var (all, show, pixels) = (_compositor.CreateContainerVisual(), _compositor.CreateSpriteVisual(), _compositor.CreateSpriteVisual());
        var seen = _compositor.CreateMaskBrush();
        var whole = _compositor.CreateSurfaceBrush(film);
        whole.Stretch = CompositionStretch.Fill;
        seen.Source = whole;
        show.Brush = seen;
        pixels.Brush = _compositor.CreateMaskBrush();
        all.Clip = _compositor.CreateInsetClip();
        foreach (var one in new[] { pixels, show }) all.Children.InsertAtTop(one);
        var lit = _compositor.CreateExpressionAnimation("now.T < 0.5 ? 0 : 1");
        lit.SetReferenceParameter("now", now);
        all.StartAnimation("Opacity", lit);
        return new Sheet { Now = now, All = all, Stage = stage, Base = ground, Picture = picture, Foot = foot, Words = words, Film = film, Show = show, Pixels = pixels };
    }

    static SpriteVisual Sprite(CompositionBrush brush, Rect rect)
    {
        var visual = Tilt.Compositor.CreateSpriteVisual();
        (visual.Brush, visual.Offset, visual.Size) = (brush, new Vector3((float)rect.X, (float)rect.Y, 0), new Vector2((float)rect.Width, (float)rect.Height));
        return visual;
    }

    RadioButton Button(Choice choice, int at)
    {
        var hit = new RadioButton
        {
            GroupName = "zones" + GetHashCode(), MinWidth = 0, MinHeight = 0, Padding = new Thickness(0), UseSystemFocusVisuals = true, FocusVisualMargin = new Thickness(5),
            Template = (ControlTemplate)XamlReader.Load("<ControlTemplate xmlns='http://schemas.microsoft.com/winfx/2006/xaml/presentation' TargetType='RadioButton'><Grid Background='#01000000' /></ControlTemplate>"),
        };
        AutomationProperties.SetName(hit, $"{choice.Name}、{choice.Told}");
        hit.Click += (_, _) => Press(at);
        hit.PointerEntered += (_, e) => Over(at, e.GetCurrentPoint(_hits).Position);
        hit.PointerMoved += (_, e) => Follow(at, e.GetCurrentPoint(_hits).Position);
        hit.PointerExited += (_, _) => { if (_over == at) Over(-1); };
        hit.GotFocus += (_, _) => { if (_keyed = hit.FocusState == FocusState.Keyboard) Over(at); };
        hit.LostFocus += (_, _) => { if (_keyed && _over == at) Over(-1); };
        return hit;
    }

    // ---- 置く ----

    void Put()
    {
        var (w, h) = ((float)ActualWidth, (float)ActualHeight);
        if (w < 40 || h < 40) return;
        _plan = Lay(_set, w, h, XamlRoot?.RasterizationScale ?? 1);
        _head.Size = new Vector2(w, 64);
        for (var i = 0; i < Count; i++)
        {
            var zone = _zones[i];
            zone.At = _plan.Places[i];
            var at = zone.At.At;
            foreach (var box in new[] { zone.Dots, zone.Box }) (box.Offset, box.Size) = (new Vector3((float)at.X, (float)at.Y, 0), new Vector2((float)at.Width, (float)at.Height));
            foreach (var film in new[] { zone.DotsFilm, zone.Words.All }) (film.Offset, film.Scale) = (new Vector3(zone.At.Origin, 0), new Vector3(zone.At.Zoom, zone.At.Zoom, 1));
            Feet(zone.Foot, zone.At, h);
            zone.Words.Only(zone.At, SlicesOfEn(_set)[i], SlicesOfJa(_set)[i], zone.Form);
            Canvas.SetLeft(zone.Hit, at.X);
            Canvas.SetTop(zone.Hit, at.Y);
            (zone.Hit.Width, zone.Hit.Height) = (at.Width, at.Height);
        }
        for (var i = 0; i < _rows.Length; i++) Perforate(_rows[i], _zones[i].At, w, h);
        Patch();
        Marks();
    }

    /// <summary>印と説明が読めるように、足元で絵を暗くする。絵の下の縁が見えないように、そこまでに真っ暗にする。</summary>
    void Feet(SpriteVisual foot, Place place, float h)
    {
        var tall = _plan!.Rows ? (float)place.At.Height * 0.62f : Math.Min(h * 0.36f, 230);
        var top = (float)place.At.Height - tall;
        var end = Math.Clamp((place.Origin.Y + _set.Frame.Bottom * place.Zoom - top) / tall, 0.4f, 1);
        foot.Brush = Shade([0, 0.35f * end, 0.75f * end, end, 1], [0, 0x68, 0xD4, 0xFF, 0xFF]);
        (foot.Offset, foot.Size) = (new Vector3((float)place.At.X, (float)place.At.Y + top, 0), new Vector2((float)place.At.Width, tall));
    }

    /// <summary>上から下への影（黒の濃さの並び）。</summary>
    static CompositionLinearGradientBrush Shade(ReadOnlySpan<float> at, ReadOnlySpan<byte> alpha)
    {
        var dark = Tilt.Compositor.CreateLinearGradientBrush();
        (dark.StartPoint, dark.EndPoint) = (new Vector2(0, 0), new Vector2(0, 1));
        for (var i = 0; i < at.Length; i++) dark.ColorStops.Add(Tilt.Compositor.CreateColorGradientStop(at[i], Color.FromArgb(alpha[i], Neo.GroundColor.R, Neo.GroundColor.G, Neo.GroundColor.B)));
        return dark;
    }

    /// <summary>窓の中の、点の格子の左上と升の大きさ。</summary>
    (Vector2 At, float Cell) Grid(Place place) =>
        (new Vector2((float)(place.At.X + place.Origin.X + _set.Screen.X * place.Zoom), (float)(place.At.Y + place.Origin.Y + _set.Screen.Y * place.Zoom)), _set.Cell * place.Zoom);

    /// <summary>区切りの終わりに、点を 1 列だけ明るくそろえる（切り取り線のように）。線の代わりなので、点の格子の升に合わせる。</summary>
    void Perforate(SpriteVisual row, Place place, float w, float h)
    {
        var (grid, cell) = Grid(place);
        var dot = Math.Max(1.5f, cell * 0.36f);
        var brush = _compositor.CreateLinearGradientBrush();
        (brush.MappingMode, brush.ExtendMode, brush.StartPoint, brush.EndPoint) = (CompositionMappingMode.Absolute, CompositionGradientExtendMode.Wrap, default, _plan!.Rows ? new Vector2(cell, 0) : new Vector2(0, cell));
        foreach (var (at, alpha) in new (float, byte)[] { (0, 0x8C), (dot / cell, 0x8C), (dot / cell, 0), (1, 0) }) brush.ColorStops.Add(_compositor.CreateColorGradientStop(at, Neo.White(alpha)));
        row.Brush = brush;
        float Snap(float from, double edge) => from + (MathF.Floor(((float)edge - from) / cell) + 0.5f) * cell - dot / 2;
        (row.Offset, row.Size) = _plan.Rows
            ? (new Vector3(Snap(grid.X, 0) - cell, Snap(grid.Y, place.At.Bottom), 0), new Vector2(w + cell * 2, dot))
            : (new Vector3(Snap(grid.X, place.At.Right), Snap(grid.Y, 0) - cell, 0), new Vector2(dot, h + cell * 2));
    }

    /// <summary>選んでいる所だけ、点を元の色にする。縁は、升ごとにばらけて点へ続く。</summary>
    void Patch()
    {
        if (_plan is null || _chosen < 0) return;
        var place = _zones[_chosen].At;
        var (grid, cell) = Grid(place);
        var (first, last) = (_chosen == 0 ? -1000f : 0, _chosen == Count - 1 ? 1000f : 0);
        var (from, to) = _plan.Rows ? ((float)((place.At.Top - grid.Y) / cell), (float)((place.At.Bottom - grid.Y) / cell)) : ((float)((place.At.Left - grid.X) / cell), (float)((place.At.Right - grid.X) / cell));
        var spill = Math.Clamp((to - from) * 0.12f, 1, 5.5f);
        float Inside(float x, float y) => Math.Min((_plan.Rows ? y : x) - from - first, to + last - (_plan.Rows ? y : x));
        var patch = _cells.Patch(Inside, spill);
        (_realFilm.Offset, _realFilm.Scale) = (new Vector3((float)place.At.X + place.Origin.X, (float)place.At.Y + place.Origin.Y, 0), new Vector3(place.Zoom, place.Zoom, 1));
        _patch = patch;
        Wear(_real, patch);
        for (var i = 0; i < _fringe.Length; i++) Wear(_fringe[i], _cells.Patch(Inside, spill, i + 1));

        // 読み終わってから替える（先に替えると、その間だけ色が消える）
        void Wear(SpriteVisual real, LoadedImageSurface made) => made.LoadCompleted += (_, _) =>
        {
            if (_patch == patch) ((CompositionMaskBrush)real.Brush).Mask = Cells.Fit(_compositor.CreateSurfaceBrush(made), real.Size, default, real.Size, _cells.Size);
        };
        for (var i = 0; i < _rows.Length; i++) _rows[i].IsVisible = i != _chosen && i + 1 != _chosen;
    }

    // ---- 設定が効いた姿の絵 ----

    /// <summary>重ねてある 2 枚のうち、下の 1 枚を上に持ってきて、その物の姿にする（まだ見えない）。whole は窓いっぱいの 1 枚にするか、told は文が訳文か。</summary>
    Sheet Take(int at, bool whole, bool told)
    {
        var sheet = _sheets[_top = 1 - _top];
        Cut(sheet, 0);
        _sheetHost.Children.Remove(sheet.All);
        _sheetHost.Children.InsertAtTop(sheet.All);
        (sheet.For, sheet.Whole, sheet.Told) = (at, whole, told);
        Wear(sheet);

        var size = new Vector2((float)ActualWidth, (float)ActualHeight);
        var place = whole ? new Place(new Rect(0, 0, size.X, size.Y), _plan!.Origin, _plan.Zoom, 0, 0) : _zones[at].At;
        var corner = new Vector3((float)place.At.X + place.Origin.X, (float)place.At.Y + place.Origin.Y, 0);
        var scale = (float)(XamlRoot?.RasterizationScale ?? 1);
        sheet.Stage.Scale = new Vector3(scale, scale, 1);
        sheet.Film.SourceSize = size * scale;
        foreach (var one in new[] { sheet.Base, sheet.Show, sheet.Pixels }) one.Size = size;
        sheet.All.Size = size;
        var clip = (InsetClip)sheet.All.Clip;
        (clip.LeftInset, clip.TopInset, clip.RightInset, clip.BottomInset) = ((float)place.At.X, (float)place.At.Y, size.X - (float)place.At.Right, size.Y - (float)place.At.Bottom);
        sheet.Picture.Scale = new Vector3(place.Zoom, place.Zoom, 1);
        sheet.Picture.Offset = corner + new Vector3((float)_set.Screen.X, (float)_set.Screen.Y, 0) * place.Zoom;
        (sheet.Words.All.Offset, sheet.Words.All.Scale) = (corner, new Vector3(place.Zoom, place.Zoom, 1));
        if (whole) sheet.Words.Whole();
        else sheet.Words.Only(place, SlicesOfEn(_set)[at], SlicesOfJa(_set)[at], _zones[at].Form);
        sheet.Words.Edge(_making ? 0.8f : 0, 0);
        Feet(sheet.Foot, place, size.Y);
        sheet.Foot.StopAnimation("Opacity");
        sheet.Foot.Opacity = whole && _plan!.Rows ? 0 : 1;

        var (grid, cell) = Grid(place);
        ((CompositionMaskBrush)sheet.Show.Brush).Mask = _cells.Wave(sheet.Now, size, grid, cell);
        var ahead = (CompositionMaskBrush)sheet.Pixels.Brush;
        ahead.Source = Cells.Fit(_set.Brush("pixel"), size, grid, new Vector2(_cells.Across, _cells.Rows) * cell, cell);
        ahead.Mask = _cells.Wave(sheet.Now, size, grid, cell, 2);
        return sheet;
    }

    void Wear(Sheet sheet) => sheet.Words.Wear(_zones[sheet.For].Form, sheet.Told, _light, _strength);

    static void Cut(Sheet sheet, float to)
    {
        sheet.Now.StopAnimation("T");
        sheet.Now.InsertScalar("T", sheet.Goal = to);
    }

    static void Centre(Sheet sheet, Point at)
    {
        sheet.Now.InsertScalar("X", (float)at.X);
        sheet.Now.InsertScalar("Y", (float)at.Y);
    }

    static void Grow(Sheet sheet, float to, double ms, double delay = 0)
    {
        sheet.Goal = to;
        sheet.Pixels.IsVisible = ms > 200; // 短く替わるときは、先に行く色は出さない
        if (ms <= 0 && delay <= 0) Cut(sheet, to);
        else Motion.Slide(sheet.Now, "T", to, ms, delay);
    }

    Point Middle(int at) => new(_zones[at].At.At.X + _zones[at].At.At.Width / 2, _zones[at].At.At.Y + _zones[at].At.Origin.Y + (_set.En.Y + _set.En.Height / 2) * _zones[at].At.Zoom);

    // ---- 印と説明 ----

    double _pad = 18, _tall = 44;

    void Marks()
    {
        var rows = _plan!.Rows;
        (_pad, _tall) = rows ? (16, 32) : (18, 44);
        for (var i = 0; i < Count; i++)
        {
            var (zone, at) = (_zones[i], _zones[i].At.At);
            if (zone.Sign is null || zone.Spot.Tag is not (string kind, double tall) || kind != Sign.Kind || tall != _tall)
            {
                zone.Spot.Children.Clear();
                zone.Sign = Sign.Make(zone.Choice.Id, i, _tall, Neo.Ink);
                zone.Spot.Children.Add(zone.Sign.Picture);
                zone.Spot.Tag = (Sign.Kind, _tall);
            }
            Canvas.SetLeft(zone.Spot, at.X + _pad);
            Canvas.SetTop(zone.Spot, at.Bottom - Bottom - _tall);
        }
    }

    double Bottom => _plan!.Rows ? 13 : 20;

    /// <summary>印の種類が替わった（見比べる用）。</summary>
    public void Remark()
    {
        if (_plan is null) return;
        Marks();
        foreach (var zone in _zones) zone.Told.Hide(false);
        if (_over < 0) return;
        Name(_over);
        Wait();
    }

    /// <summary>印の濃さ: 説明が出ている所は消え、窓いっぱいに広げている間は、ほかの印を控えめにする。</summary>
    void Spots()
    {
        for (var i = 0; i < Count; i++) Fade.To(_zones[i].Spot, !_open || i == _over && _zones[i].Told.Telling && !_plan!.Rows ? 0 : _spread && i != _over ? 0.45 : 1, 160);
    }

    void Wait()
    {
        _wait.Stop();
        _wait.Start();
    }

    /// <summary>名前を浮かび上がらせる: 横に並ぶ窓では印の上に（説明は、印の所に開く）、縦に並ぶ狭い窓では印の右に。</summary>
    void Name(int over)
    {
        var (zone, rows) = (_zones[over], _plan!.Rows);
        var (at, told) = (zone.At.At, zone.Told);
        told.Set(zone.Choice.Name, told: zone.Choice.Told, big: rows ? 19 : 25, beside: rows);
        var top = at.Bottom - Bottom - _tall;
        told.Move(rows ? new Vector2((float)(at.X + _pad + zone.Sign!.Wide + 12), (float)Math.Round(top + (_tall - told.Tab.Height) / 2)) : new Vector2((float)(at.X + _pad), (float)Math.Round(top - 8 - told.Tab.Height)), false);
        told.Show(From(zone));
    }

    /// <summary>印の点の場所（ポップアップの中の位置）。</summary>
    IReadOnlyList<Point> From(Zone zone)
    {
        var (dx, dy) = _plan!.Rows ? (-zone.Sign!.Wide - 12, 0.0) : (0, zone.Told.Tab.Height + 8);
        return [.. zone.Sign!.Dots.Select(p => new Point(p.X + dx, p.Y + dy))];
    }

    /// <summary>少し待った: 短い説明が開き、絵は窓いっぱいに広がる。</summary>
    void Tell()
    {
        if (_over < 0 || !_open) return;
        if (!_zones[_over].Told.Shown) Name(_over);
        _zones[_over].Told.Tell(From(_zones[_over]));
        Spread(null);
        Spots();
    }

    // ---- 指す ----

    void Over(int at, Point? where = null)
    {
        if (_over == at || at >= 0 && !_open) return;
        if (_over >= 0) _zones[_over].Told.Hide();
        _over = at;
        _wait.Stop();
        if (at < 0)
        {
            Settle();
            Spots();
            return;
        }
        _still = where ?? default;
        Name(at);
        if (_spread) Spread(where); // もう窓いっぱいに見せているので、そのまま次の物へ
        else
        {
            Shrink(_sheets[_top]);
            if (!_making || at != _chosen)
            {
                var sheet = Take(at, !_plan!.Rows, _zones[at].Choice.Pointed ?? true);
                Centre(sheet, where ?? Middle(at));
                Grow(sheet, Near, Cells.Pace.Near);
            }
        }
        Spots();
        Wait();
    }

    /// <summary>指が動いた: まわりだけに出ている間は、ついて来る。</summary>
    void Follow(int at, Point where)
    {
        if (_over != at)
        {
            Over(at, where);
            return;
        }
        var sheet = _sheets[_top];
        if (sheet.For == at && sheet.Goal == Near) Centre(sheet, where);
        if (Math.Abs(where.X - _still.X) + Math.Abs(where.Y - _still.Y) < 12) return;
        _still = where;
        if (!_zones[at].Told.Telling) Wait(); // 動かしている間は、まだ説明を出さない
    }

    /// <summary>指している物の姿を、端まで広げる（横に並ぶ窓では窓いっぱい、縦に並ぶ狭い窓ではその段いっぱい）。</summary>
    void Spread(Point? from)
    {
        var (sheet, swap, whole) = (_sheets[_top], _spread, !_plan!.Rows);
        if (sheet.For != _over || sheet.Goal <= 0)
        {
            sheet = Take(_over, whole, _zones[_over].Choice.Pointed ?? true);
            Centre(sheet, from ?? (_still != default ? _still : Middle(_over)));
        }
        Grow(sheet, Cells.Last, swap ? Cells.Pace.Swap : Cells.Pace.Wide);
        _spread = whole;
    }

    static void Shrink(Sheet sheet)
    {
        if (sheet.Goal > 0) Grow(sheet, 0, sheet.Goal > Near ? Cells.Pace.Wide * 0.72 : Cells.Pace.Near * 1.3);
    }

    /// <summary>指が離れた: 元の色が引いて、点に戻る。</summary>
    void Settle()
    {
        if (_spread) Cut(_sheets[1 - _top], 0);
        _spread = false;
        foreach (var sheet in _sheets) Shrink(sheet);
    }

    // ---- 選ぶ ----

    void Press(int at)
    {
        if (!_open) return;
        var fresh = at != _chosen;
        if (fresh)
        {
            Pick(at);
            Picked?.Invoke(_zones[at].Choice.Id);
        }
        if (_finger && fresh)
        {
            // 指で触れたときは、先に見せて、もう一度触れたら閉じる
            _over = at;
            Tell();
            return;
        }
        Closed?.Invoke();
    }

    public void Choose(string id)
    {
        if (_zones.FindIndex(z => z.Choice.Id == id) is >= 0 and var at) Pick(at);
    }

    void Pick(int at)
    {
        _zones[at].Hit.IsChecked = true;
        if (at == _chosen) return;
        _chosen = at;
        Patch();
    }

    public void Step(int by)
    {
        var at = Math.Clamp(_chosen + by, 0, Count - 1);
        if (at == _chosen) return;
        Pick(at);
        Picked?.Invoke(_zones[at].Choice.Id);
        _zones[at].Hit.Focus(FocusState.Keyboard);
    }

    public void Enter(FocusState how) => _zones[Math.Max(0, _chosen)].Hit.Focus(how);

    /// <summary>いまの背景の形と、札の色・濃さ。</summary>
    public void Dress(string shape, bool light, float strength)
    {
        if ((_shape, _light, _strength) == (shape, light, strength)) return;
        (_shape, _light, _strength) = (shape, light, strength);
        foreach (var zone in _zones)
        {
            zone.Form = zone.Choice.Shape ?? shape;
            zone.Words.Wear(zone.Form, zone.Choice.Rest ?? true, light, strength);
        }
        foreach (var sheet in _sheets) if (sheet.For >= 0) Wear(sheet);
        Put();
    }

    // ---- 開く・閉じる ----

    /// <summary>1 枚の画面の端から、元の色が点に戻っていき、選んでいる所にだけ色が残る。</summary>
    public void Open(double delay)
    {
        _wait.Stop();
        foreach (var one in _zones)
        {
            one.Told.Hide(false);
            Fade.To(one.Spot, 0, 1);
        }
        (_over, _spread, _still) = (-1, false, default);
        Put();
        var at = Math.Max(0, _chosen);
        var sheet = Take(at, true, true);
        Centre(sheet, Middle(at));
        Cut(sheet, Cells.Last);
        Cut(_sheets[1 - _top], 0);
        var pace = Cells.Pace.Wide;
        if (!_plan!.Rows)
        {
            sheet.Foot.Opacity = 0;
            Motion.Slide(sheet.Foot, "Opacity", 1, Math.Max(1, pace * 0.5), delay + 60);
        }
        _whole.StopAnimation("Opacity");
        _whole.Opacity = 0;
        Motion.Slide(_whole, "Opacity", 1, delay > 0 ? 90 : 1, delay);
        _open = true;
        Motion.After(delay + 90 + pace * 0.3, () => { if (_open && _over < 0 && sheet.Goal == Cells.Last) Shrink(sheet); });
        Motion.After(delay + 90 + pace * 0.6, Spots);
    }

    /// <summary>決めた設定が効いた姿が窓いっぱいに広がり、1 枚の画面に戻る。返すのは、後ろの場面が動き出してよくなるまでの長さ（ms）。</summary>
    public double Close(bool animate)
    {
        var ((over, still), at) = ((_over, _still), Math.Max(0, _chosen));
        _wait.Stop();
        (_open, _over) = (false, -1);
        foreach (var one in _zones) one.Told.Hide(animate);
        Spots();
        var (sheet, ms) = (_sheets[_top], 0.0);
        if (!animate) ms = 0;
        else if (!_spread || sheet.For != at || !sheet.Told)
        {
            sheet = Take(at, true, true);
            Centre(sheet, over >= 0 && still != default ? still : Middle(at));
            Grow(sheet, Cells.Last, ms = Cells.Pace.Wide * 0.6);
        }
        _spread = false;
        if (animate)
        {
            Motion.Slide(sheet.Foot, "Opacity", 0, 140, ms * 0.5);
            sheet.Words.Edge(0, 140);
        }
        var wait = animate ? Math.Max(ms, 130) : 0;
        Motion.Slide(_whole, "Opacity", 0, animate ? 80 : 1, wait);
        return wait;
    }

    // ---- 確かめる用 ----

    /// <summary>その場所を指す（null は、離れた）・押す。</summary>
    public void PointUnder(Point? at)
    {
        if (at is { } p && Find(p) is >= 0 and var zone) Follow(zone, p);
        else Over(-1);
    }

    public void PressUnder(Point at)
    {
        if (Find(at) is >= 0 and var zone) Press(zone);
    }

    int Find(Point at) => _zones.FindIndex(z => z.At.At.Contains(at));
}
