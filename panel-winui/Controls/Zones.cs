using System.Numerics;
using Kasane.Panel.Services;
using Microsoft.UI.Composition;
using Microsoft.UI.Dispatching;
using Microsoft.UI.Input;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Controls.Primitives;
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
/// Word は、印の代わりに点の字で書く名前（名前そのものが印になる物）。
/// Draw は、印の代わりに、文の行に点で大きくかく字（2 つ以上なら、順に替わる）。
/// </summary>
public sealed record Choice(string Id, string Name, string Told, string? Shape = null, bool? Rest = null, bool? Pointed = null, string? Word = null, string[][]? Draw = null);

/// <summary>窓の区切り方: 文の 4 つの語ごと、それと同じで狭い窓では縦横 2 つずつ、同じ幅の列、文を境に上（この PC の外）と下（この PC の中）。</summary>
public enum Board { Quarters, Fours, Columns, Route }

/// <summary>
/// 選ぶ場面: 1 枚の画面をいくつかに分け、それぞれに違う設定を当てて見せる。
/// 仕切りは、画面を作っている点の格子そのもの。選んでいる所だけ点が元の色に変わっていて、縁は升ごとにばらけて点へ戻る。
/// 矢印が動くと、点の格子が水面のように波立って輪が広がり（Water）、その後ろを元の色が追いかけて、その設定が文の端から端まで効いた姿になる。動かしている間も止まらない。
/// 押すと、それに決めて閉じる。（ほかの広がり方も見比べている。Cells.Ways）
/// いくつでも入れられる場面（many）では、押すたびにその区切りの色が出たり引いたりして、閉じない。
/// ふだんは小さな印（Sign）だけで、名前は指したときに浮かび上がり、少し待つと短い説明が開く（Pop）。
/// </summary>
public sealed partial class Zones : UserControl
{
    /// <summary>区切り 1 つの置き方: 窓の中の場所、その中での絵の原点と拡大、原文と訳文を横にずらす量（絵の画素。区切りの真ん中に来るように）、印を上に置くか。</summary>
    public readonly record struct Place(Rect At, Vector2 Origin, float Zoom, float En = 0, float Ja = 0, bool Up = false);

    /// <summary>1 枚に戻ったときの絵の原点と拡大、区切りの置き方、縦に並べる狭い窓か。</summary>
    public sealed record Plan(Vector2 Origin, float Zoom, Place[] Places, bool Rows);

    /// <summary>文を区切る数。</summary>
    const int Pieces = 4;
    /// <summary>指した所のまわりに元の色が戻る広さ（Cells の段）。</summary>
    const float Near = 6;
    /// <summary>窓の上の題名の帯。</summary>
    const double Head = 40;

    // ---- 置き方 ----

    static (float Left, float Right)[] Slices(Rect words, float[] cuts)
    {
        var (x, right) = ((float)words.X, (float)words.Right);
        if (cuts.Length != Pieces - 1) cuts = [.. Enumerable.Range(1, Pieces - 1).Select(i => x + (right - x) * i / Pieces)];
        float[] ends = [x, .. cuts, right];
        return [.. Enumerable.Range(0, Pieces).Select(i => (ends[i], ends[i + 1]))];
    }

    internal static (float Left, float Right)[] PiecesOfEn(StageSet set) => Slices(set.En, set.Cuts);
    internal static (float Left, float Right)[] PiecesOfJa(StageSet set) => set.Ja.Width > 0 && set.JaCuts.Length == Pieces - 1 ? Slices(set.Ja, set.JaCuts) : PiecesOfEn(set);

    /// <summary>窓の大きさから、置き方を決める。1 枚に戻ったときの置き方は、どの区切り方でも同じで、World もここから取る（重ねても、ずれない）。</summary>
    public static Plan Lay(StageSet set, double w, double h, double scale, Board board = Board.Quarters, int count = Pieces)
    {
        var plan = Quarters(set, w, h, scale);
        if (board == Board.Quarters || board == Board.Fours && !plan.Rows) return plan;
        double Snap(double v) => Math.Round(v * scale) / scale;
        var ((x, y), zoom, places) = ((plan.Origin.X, plan.Origin.Y), plan.Zoom, new List<Place>());
        void Add(double left, double top, double right, double bottom, bool up = false)
        {
            (left, top, right, bottom) = (Snap(left), Snap(top), Snap(right), Snap(bottom));
            places.Add(new(new Rect(left, top, right - left, bottom - top), new((float)(x - left), (float)(y - top)), zoom, Up: up));
        }

        if (board == Board.Fours)
        {
            // 縦横 2 つずつ: それぞれ、自分の語のまわりへ寄る
            var (en, ja) = (PiecesOfEn(set), PiecesOfJa(set));
            var tall = (h - Head) / 2;
            var near = Math.Min((w / 2 - 30) / en.Concat(ja).Max(p => p.Right - p.Left), 1.4);
            if (set.Cell > 0) near = Math.Max(1, Math.Floor(set.Cell * near * scale + 0.02)) / (set.Cell * scale);
            for (var i = 0; i < Pieces; i++)
            {
                var (left, right) = (i % 2 == 0 ? 0 : Snap(w / 2), i % 2 == 0 ? Snap(w / 2) : w);
                var (top, bottom) = (i < 2 ? 0 : Snap(Head + tall), i < 2 ? Snap(Head + tall) : h);
                var centre = (en[i].Left + en[i].Right) / 2;
                places.Add(new(new Rect(left, top, right - left, bottom - top), new((float)Snap((right - left) / 2 - centre * near), (float)Snap((i < 2 ? Head : 0) + tall * 0.58 - (set.En.Y + set.En.Height / 2) * near)), (float)near, 0, centre - (ja[i].Left + ja[i].Right) / 2));
            }
            return plan with { Places = [.. places] };
        }
        if (board == Board.Route)
        {
            // 境目は、文のすぐ上。狭い窓では 2 列にして、上下とも 2 段に分ける
            var (edge, under) = (y + set.En.Y * zoom - (plan.Rows ? 16 : 30), y + set.En.Bottom * zoom);
            double[] rows = plan.Rows ? [0, Head + (edge - Head) / 2, edge, under + (h - under) / 2, h] : [0, edge, h];
            var across = plan.Rows ? 2 : count / 2;
            for (var row = 0; row < rows.Length - 1; row++)
                for (var i = 0; i < across; i++) Add(w * i / across, rows[row], w * (i + 1) / across, rows[row + 1], row < (rows.Length - 1) / 2);
        }
        else if (plan.Rows)
        {
            // 狭い窓は縦に並べる: 段ごとに、絵の少し違う所へ寄る
            var (tall, near) = ((h - Head) / count, plan.Places[0].Zoom);
            for (var i = 0; i < count; i++)
            {
                var (top, bottom) = (i == 0 ? 0 : Snap(Head + tall * i), i == count - 1 ? h : Snap(Head + tall * (i + 1)));
                var centre = set.En.X + set.En.Width * (i + 0.5) / count;
                places.Add(new(new Rect(0, top, w, bottom - top), new((float)Snap(w / 2 - centre * near), (float)Snap(Head + tall * i - top + tall * 0.4 - (set.En.Y + set.En.Height / 2) * near)), near));
            }
        }
        else for (var i = 0; i < count; i++) Add(w * i / count, 0, w * (i + 1) / count, h);
        return plan with { Places = [.. places] };
    }

    static Plan Quarters(StageSet set, double w, double h, double scale)
    {
        var (en, ja) = (PiecesOfEn(set), PiecesOfJa(set));
        var wide = en.Zip(ja, (a, b) => (double)Math.Max(a.Right - a.Left, b.Right - b.Left)).ToArray();
        var (row, middle) = (set.En.Y + set.En.Height / 2, set.En.X + set.En.Width / 2);
        var places = new Place[Pieces];
        double Snap(double v) => Math.Round(v * scale) / scale;
        // 点の間が画面の画素の数で割り切れる拡大にする（半端だと、点の大きさがばらついて見える）
        double Whole(double zoom) => set.Cell > 0 ? Math.Max(1, Math.Floor(set.Cell * zoom * scale + 0.02)) / (set.Cell * scale) : zoom;
        double Cover(double x, double zoom) => set.Screen.Width * zoom >= w ? Math.Clamp(x, w - set.Screen.Right * zoom, -set.Screen.X * zoom) : x;

        if (w >= 640 && w >= h * 0.95)
        {
            // 横に 4 つ: 絵は 1 枚のまま続き、字だけが区切りの真ん中へ少しずつ寄る
            var air = Math.Clamp(w * 0.013, 12, 26);
            var zoom = Whole(Math.Min((w - air * 2 * Pieces) / wide.Sum(), 1.4));
            air = (w - wide.Sum() * zoom) / 2 / Pieces;
            var x = Snap(Cover(w / 2 - middle * zoom, zoom));
            var y = h - Math.Clamp(h * 0.27, 150, 215) - row * zoom;
            y = Snap(set.Strip ? y : Math.Min(y, -set.Frame.Top * zoom)); // 絵の上の縁は、窓の中に入れない
            var (left, end) = (0.0, 0.0);
            for (var i = 0; i < Pieces; i++)
            {
                end += wide[i] * zoom + air * 2;
                var right = i == Pieces - 1 ? w : Snap(end);
                var centre = ((left + right) / 2 - x) / zoom;
                places[i] = new(new Rect(left, 0, right - left, h), new((float)(x - left), (float)y), (float)zoom, (float)(centre - (en[i].Left + en[i].Right) / 2), (float)(centre - (ja[i].Left + ja[i].Right) / 2));
                left = right;
            }
            return new(new((float)x, (float)y), (float)zoom, places, false);
        }

        // 狭い窓は縦に 4 段: 段ごとに、その語のまわりへ寄る
        var tall = (h - Head) / Pieces;
        var near = Whole(Math.Min(Math.Min((w - 40) / wide.Max(), 1.5), tall * 0.28 / set.En.Height));
        for (var i = 0; i < Pieces; i++)
        {
            var (top, bottom) = (i == 0 ? 0 : Snap(Head + tall * i), i == Pieces - 1 ? h : Snap(Head + tall * (i + 1)));
            var centre = (en[i].Left + en[i].Right) / 2;
            places[i] = new(new Rect(0, top, w, bottom - top), new((float)Snap(w / 2 - centre * near), (float)Snap(Head + tall * i - top + tall * 0.33 - row * near)), (float)near, 0, centre - (ja[i].Left + ja[i].Right) / 2);
        }
        var all = Math.Min(w / (set.En.Width + 58), 1.4);
        var (frame, high) = (set.Frame.Top * all, (set.Frame.Bottom - set.Frame.Top) * all);
        var over = high >= h ? Math.Clamp(h * 0.62 - row * all, h - high - frame, -frame) : (h - high) * 0.45 - frame;
        return new(new((float)Cover(w / 2 - middle * all, all), (float)over), (float)all, places, true);
    }

    // ---- 部品 ----

    sealed class Zone
    {
        public required Choice Choice { get; init; }
        /// <summary>点の絵（区切りの四角で切る）。</summary>
        public required ContainerVisual Dots { get; init; }
        public required ContainerVisual DotsFilm { get; init; }
        /// <summary>印が読めるように、印の側の縁で絵を暗くする影。</summary>
        public required SpriteVisual Foot { get; init; }
        /// <summary>載っている物（区切りの四角で切る）。</summary>
        public required ContainerVisual Box { get; init; }
        public required Act? Act { get; init; }
        public required ToggleButton Hit { get; init; }
        /// <summary>説明が、印のある所に重なって開くか。</summary>
        public bool Covered { get; set; }
        /// <summary>印と、その置き場所。</summary>
        public Canvas Spot { get; } = new() { Opacity = 0 };
        public Sign.Made? Sign { get; set; }
        /// <summary>錠の印と、それを押せる所（API キーが要る物だけ）。</summary>
        public FrameworkElement? Lock { get; set; }
        /// <summary>錠の印の点（錠の左上から）。</summary>
        public IReadOnlyList<Point> Gate { get; set; } = [];
        public Button? Unlock { get; set; }
        public Point Mark { get; set; }
        /// <summary>名前と説明と、その置き場所。</summary>
        public Pop Told { get; } = new();
        public Point Tip { get; set; }
        public Place At { get; set; }
        /// <summary>選んでいる・入れてある（元の色が見えている）。</summary>
        public bool On { get; set; }
        /// <summary>元の色の絵と、その縁でゆっくり出たり引いたりする升（はじめて要るときに作る）。</summary>
        public ContainerVisual? Real { get; set; }
        public SpriteVisual[] Colours { get; set; } = [];
        public LoadedImageSurface? Patch { get; set; }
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
        public required CompositionVisualSurface Film { get; init; }
        /// <summary>写した絵と、その少し先を行く、升 1 つずつの色。</summary>
        public required SpriteVisual Show { get; init; }
        public required SpriteVisual Pixels { get; init; }
        /// <summary>狭い窓で窓いっぱいの 1 枚にするときの、絵の上と下の黒。絵が引くより先に消える。</summary>
        public required SpriteVisual Hem { get; init; }
        /// <summary>載せる物（選べる物ごとに 1 度だけ作る）と、いま載っている物。</summary>
        public Dictionary<int, Act?> Acts { get; } = [];
        public Act? Act { get; set; }
        /// <summary>どの物の姿か、文が訳文か、向かっている段。</summary>
        public int For { get; set; } = -1;
        public bool Told { get; set; }
        public float Goal { get; set; }
        /// <summary>水の輪に付いて広がるとき（Wet）の、升ごとの時刻と、広がる中心・広がってよい所。</summary>
        public required Water.Front Front { get; init; }
        public bool Wet { get; set; }
        public Point Centre { get; set; }
        public Rect Within { get; set; }
    }

    readonly StageSet _set;
    readonly Cells _cells;
    readonly Board _board;
    readonly bool _many;
    readonly Func<Choice, int, Act?> _make;
    /// <summary>載せる物が画面の文ではない場面。開くときと閉じるときだけは、画面の文を載せた 1 枚を使う（後ろの場面とつながるように）。</summary>
    readonly bool _apart;
    readonly Route? _route;
    readonly Compositor _compositor = Tilt.Compositor;
    readonly List<Zone> _zones = [];
    readonly Sheet[] _sheets = new Sheet[3];
    readonly ContainerVisual _sheetHost, _realHost, _seamHost;
    /// <summary>窓いっぱいの絵の下にある物。絵ごと薄れる間は、透けて見えないように隠す（濃さは、重なった物の 1 つずつに掛かる）。</summary>
    readonly ContainerVisual _below;
    readonly Visual _whole;
    readonly SpriteVisual _head;
    /// <summary>絵の下の縁を隠す影。後ろの場面と入れ替わる間も、縁が硬い線で見えないように、この場面の絵より先に出て、後に消える。</summary>
    readonly SpriteVisual _dim;
    /// <summary>点どうしの区切り（1 列だけ、点を明るくそろえる）と、その両側。</summary>
    readonly List<(SpriteVisual Dots, Zone A, Zone B, bool Always)> _seams = [];
    readonly Canvas _marks = new() { IsHitTestVisible = false }, _tips = new() { IsHitTestVisible = false }, _hits = new();
    readonly DispatcherQueueTimer _wait, _flow;
    /// <summary>水面と、その高い所でふくらむ点。</summary>
    readonly Water _water = new();
    readonly SpriteVisual _rings;
    /// <summary>最後にしずくを落とした所と、その時刻。</summary>
    Point _drip;
    long _dripped;
    Plan? _plan;
    int _chosen = -1, _over = -1, _top;
    /// <summary>窓いっぱいに広げて見せている所か。</summary>
    bool _spread;
    /// <summary>_finger は指で触れている、_keyed はキーボードで指している。</summary>
    bool _open, _finger, _keyed;
    /// <summary>鍵を入れている間（指している所を変えない）。</summary>
    bool _held;
    Dress _dress = new("", false, 0.6f);
    Point _still;
    /// <summary>大きな字の、点の間。</summary>
    double _large = 1;

    public event Action<string>? Picked;
    /// <summary>いくつでも入れられる場面で、入れた・切った。</summary>
    public event Action<string, bool>? Toggled;
    public event Action? Closed;
    /// <summary>名前の横に出す、いまの様子と、説明の代わりに出す言葉（どちらも、無ければ null）。</summary>
    public Func<string, (string? State, string? Told)>? Now { get; set; }
    /// <summary>API キーが要る物か（要らなければ null）、要るならまだ無いか。まだ無い物を押すか、錠の印を押すと、選ぶ代わりに Wanted が呼ばれる（場所は、印のすぐ下）。</summary>
    public Func<string, bool?>? Locked { get; set; }
    public event Action<string, KeyEntry.Spot>? Wanted;
    /// <summary>窓の大きさが変わって、鍵を入れる場所が動いた。</summary>
    public event Action<KeyEntry.Spot>? Moved;

    /// <summary>make は、区切りに載せる物を作る（省けば、画面の文）。way は、翻訳エンジンの場面で、訳が出るまでの長さ。</summary>
    public Zones(StageSet set, Cells cells, IReadOnlyList<Choice> choices, Board board = Board.Quarters, bool many = false, Func<Choice, int, Act?>? make = null, Func<string, Route.Way>? way = null)
    {
        (_set, _cells, _board, _many) = (set, cells, board, many);
        _apart = make is not null;
        _make = make ?? ((choice, i) => new Words(set, i, choice.Shape));
        IsTabStop = false;
        var host = new Border { Background = new SolidColorBrush(Neo.GroundColor), IsHitTestVisible = false };
        var stack = _compositor.CreateContainerVisual();
        ElementCompositionPreview.SetElementChildVisual(host, stack);
        // 下から: 点、選んでいる所の色、区切りと印の側の影、載せる物、設定が効いた姿の絵（いくつでも入れられる場面では、載せる物が絵の上）、題名の影
        var layers = Enumerable.Range(0, 4).Select(_ => _compositor.CreateContainerVisual()).ToArray();
        (_realHost, _seamHost, _sheetHost) = (layers[1], _compositor.CreateContainerVisual(), _compositor.CreateContainerVisual());
        _below = _compositor.CreateContainerVisual();
        foreach (var layer in layers[..(many ? 3 : 4)]) _below.Children.InsertAtTop(layer);
        (_rings = _compositor.CreateSpriteVisual()).Clip = _compositor.CreateInsetClip();
        foreach (var layer in many ? [_below, _sheetHost, _rings, layers[3]] : new ContainerVisual[] { _below, _sheetHost, _rings }) stack.Children.InsertAtTop(layer);
        foreach (var choice in choices)
        {
            var zone = Make(choice, _zones.Count);
            layers[0].Children.InsertAtTop(zone.Dots);
            layers[2].Children.InsertAtTop(zone.Foot);
            layers[3].Children.InsertAtTop(zone.Box);
            _zones.Add(zone);
            _marks.Children.Add(zone.Spot);
            _tips.Children.Add(zone.Told);
            _hits.Children.Add(zone.Hit);
        }
        layers[2].Children.InsertAtTop(_seamHost);
        for (var i = 0; i < _sheets.Length; i++) _sheetHost.Children.InsertAtTop((_sheets[i] = MakeSheet()).All);
        _head = _compositor.CreateSpriteVisual();
        _head.Brush = board == Board.Route ? Shade([0, 0.42f, 1], [0xF0, 0xC4, 0]) : Shade([0, 0.45f, 1], [0xE0, 0x9A, 0]);
        stack.Children.InsertAtTop(_head);

        var films = new Canvas { IsHitTestVisible = false };
        foreach (var film in _sheets.Select(s => s.Front.Film).Append(_water.Rings)) films.Children.Add(film.Picture);
        var root = new Grid { Children = { films, host } };
        if (board == Board.Route) root.Children.Add(_route = new Route(set, way!));
        root.Children.Add(_marks);
        if (_route is not null) root.Children.Add(_route.Air);
        root.Children.Add(_tips);
        root.Children.Add(_hits);
        _whole = ElementCompositionPreview.GetElementVisual(root);
        _whole.Opacity = 0;
        var under = new Border { IsHitTestVisible = false };
        (_dim = _compositor.CreateSpriteVisual()).Opacity = 0;
        ElementCompositionPreview.SetElementChildVisual(under, _dim);
        Content = new Grid { Children = { under, root } };
        ProtectedCursor = InputSystemCursor.Create(InputSystemCursorShape.Hand);
        AddHandler(PointerPressedEvent, new PointerEventHandler((_, e) => _finger = e.Pointer.PointerDeviceType == PointerDeviceType.Touch), true);
        _wait = DispatcherQueue.CreateTimer();
        _wait.Interval = TimeSpan.FromMilliseconds(360);
        _wait.IsRepeating = false;
        _wait.Tick += (_, _) => Tell();
        _flow = DispatcherQueue.CreateTimer();
        _flow.Interval = TimeSpan.FromMilliseconds(110); // 通り過ぎるだけの区切りでは、輪だけが走る
        _flow.IsRepeating = false;
        _flow.Tick += (_, _) => Flood();
        SizeChanged += (_, _) =>
        {
            var held = _held ? _over : -1;
            foreach (var sheet in _sheets) Cut(sheet, 0);
            (_spread, _over, _held) = (false, -1, false);
            Put();
            if (held < 0) return;
            // 鍵を入れている間は、その区切りを指したままにする
            Over(held);
            Hold(_zones[held]);
            Moved?.Invoke(Below(_zones[held]));
        };
    }

    Zone Make(Choice choice, int at)
    {
        var (dots, film, box, act) = (_compositor.CreateContainerVisual(), _compositor.CreateContainerVisual(), _compositor.CreateContainerVisual(), _board == Board.Route || choice.Draw is not null ? null : _make(choice, at));
        dots.Clip = _compositor.CreateInsetClip();
        box.Clip = _compositor.CreateInsetClip();
        var grain = _set.Brush("grain");
        grain.BitmapInterpolationMode = CompositionBitmapInterpolationMode.Linear;
        var picture = Sprite(grain, _set.Screen);
        picture.Opacity = 0.74f; // 選んでいる所の色より、目立たない明るさ
        film.Children.InsertAtTop(picture);
        dots.Children.InsertAtTop(film);
        if (act is not null) box.Children.InsertAtTop(act.All);
        var zone = new Zone { Choice = choice, Dots = dots, DotsFilm = film, Foot = _compositor.CreateSpriteVisual(), Box = box, Act = act, Hit = Button(choice, at) };
        Reword(zone);
        return zone;
    }

    /// <summary>区切りの文を、いまの姿に合わせる。訳文になって色が付くのは選んでいる所だけで、点の所は元の文のまま（訳文の出し方を選ぶ場面では、選んだときに出る文）。</summary>
    void Reword(Zone zone)
    {
        if (zone.Act is not Words words) return;
        (words.Live, words.Told) = (zone.On, zone.Choice.Rest ?? zone.On);
        Lines(words, zone.Choice, 0);
        if (_dress.Shape.Length > 0) words.Wear(_dress); // 設定が届くまでは、まだ姿が決まらない
        if (_plan is not null) words.Put(zone.At, false);
    }

    /// <summary>背景の形を選ぶ場面では、塗る範囲も囲んで見せる（塗ってある所では、訳文のじゃまをしない濃さで）。</summary>
    static void Lines(Act? act, Choice choice, double ms)
    {
        if (act is Words words) words.Edge(choice.Shape is null ? 0 : words.Live ? 0.5f : 0.85f, ms);
    }

    Sheet MakeSheet()
    {
        var now = _compositor.CreatePropertySet();
        foreach (var name in new[] { "X", "Y", "T" }) now.InsertScalar(name, 0);
        // 絵に写す物は、窓とは別の所で組み立てる（画面の拡大率の分だけ大きく写して、字をぼかさない）
        var (outer, stage) = (_compositor.CreateContainerVisual(), _compositor.CreateContainerVisual());
        var (ground, foot, picture) = (_compositor.CreateSpriteVisual(), _compositor.CreateSpriteVisual(), Sprite(_set.Brush("bare"), _set.Screen));
        ground.Brush = _compositor.CreateColorBrush(Neo.GroundColor);
        foreach (var one in new Visual[] { ground, picture, foot }) stage.Children.InsertAtTop(one);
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
        var hem = _compositor.CreateSpriteVisual();
        var shut = _compositor.CreateExpressionAnimation("Clamp((now.T - last * 0.5) / (last * 0.4), 0, 1)");
        shut.SetReferenceParameter("now", now);
        shut.SetScalarParameter("last", Cells.Last);
        hem.StartAnimation("Opacity", shut);
        foreach (var one in new[] { pixels, show, hem }) all.Children.InsertAtTop(one);
        var lit = _compositor.CreateExpressionAnimation("now.T < 0.5 ? 0 : 1");
        lit.SetReferenceParameter("now", now);
        all.StartAnimation("Opacity", lit);
        return new Sheet { Now = now, All = all, Stage = stage, Base = ground, Picture = picture, Foot = foot, Film = film, Show = show, Pixels = pixels, Hem = hem, Front = _water.Make() };
    }

    static SpriteVisual Sprite(CompositionBrush brush, Rect rect)
    {
        var visual = Tilt.Compositor.CreateSpriteVisual();
        (visual.Brush, visual.Offset, visual.Size) = (brush, new Vector3((float)rect.X, (float)rect.Y, 0), new Vector2((float)rect.Width, (float)rect.Height));
        return visual;
    }

    ToggleButton Button(Choice choice, int at)
    {
        ToggleButton hit = _many ? new CheckBox() : new RadioButton { GroupName = "zones" + GetHashCode() };
        (hit.MinWidth, hit.MinHeight, hit.Padding, hit.UseSystemFocusVisuals, hit.FocusVisualMargin) = (0, 0, new Thickness(0), true, new Thickness(5));
        hit.Template = (ControlTemplate)XamlReader.Load($"<ControlTemplate xmlns='http://schemas.microsoft.com/winfx/2006/xaml/presentation' TargetType='{hit.GetType().Name}'><Grid Background='#01000000' /></ControlTemplate>");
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
        _plan = Lay(_set, w, h, XamlRoot?.RasterizationScale ?? 1, _board, _zones.Count);
        _head.Size = new Vector2(w, _board == Board.Route ? 150 : 64);
        if (_plan.Rows) Seal(_dim, w, h);
        else Feet(_dim, new Place(new Rect(0, 0, w, h), _plan.Origin, _plan.Zoom), h);
        for (var i = 0; i < _zones.Count; i++)
        {
            var zone = _zones[i];
            zone.At = _plan.Places[i];
            var at = zone.At.At;
            foreach (var box in new[] { zone.Dots, zone.Box }) (box.Offset, box.Size) = (new Vector3((float)at.X, (float)at.Y, 0), new Vector2((float)at.Width, (float)at.Height));
            (zone.DotsFilm.Offset, zone.DotsFilm.Scale) = (new Vector3(zone.At.Origin, 0), new Vector3(zone.At.Zoom, zone.At.Zoom, 1));
            Feet(zone.Foot, zone.At, h);
            zone.Act?.Put(zone.At, false);
            Canvas.SetLeft(zone.Hit, at.X);
            Canvas.SetTop(zone.Hit, at.Y);
            (zone.Hit.Width, zone.Hit.Height) = (at.Width, at.Height);
        }
        Perforate(w, h);
        foreach (var zone in _zones) Paint(zone);
        Marks();
        _route?.Lay(_plan.Origin, _plan.Zoom, new Vector2(w, h));
        Pool(Math.Max(0, _chosen));
    }

    /// <summary>水面を、点の格子に合わせる（窓いっぱい。区切りごとに寄り方が違う狭い窓では、その区切りの中だけ）。文と印の行では、波を静かにする。</summary>
    void Pool(int at)
    {
        if (!Flows || _plan is null) return;
        var size = new Vector2((float)ActualWidth, (float)ActualHeight);
        var place = _plan.Rows ? _zones[at].At : new Place(new Rect(0, 0, size.X, size.Y), _plan.Origin, _plan.Zoom);
        var (grid, cell) = Grid(place);
        var words = (From: place.At.Y + place.Origin.Y + _set.En.Y * place.Zoom, To: place.At.Y + place.Origin.Y + _set.En.Bottom * place.Zoom);
        var marks = _zones.Where(z => !_plan.Rows || z == _zones[at]).Select(z => (From: z.Mark.Y - 6, To: z.Mark.Y + z.Sign!.Tall + 6)).Append((-20, Head)).ToArray();
        float Off(float y, (double From, double To) row, double soft) => (float)Math.Clamp(Math.Max(row.From - y, y - row.To) / soft, 0, 1);
        _water.Lay(size, grid, cell, y => Off(y, words, cell * 4) * marks.Min(row => 0.3f + 0.7f * Off(y, row, cell * 4)));
        var glow = Cells.Fit(_set.Brush("glow"), size, grid, new Vector2((float)_set.Screen.Width, (float)_set.Screen.Height) * place.Zoom, place.Zoom);
        glow.BitmapInterpolationMode = CompositionBitmapInterpolationMode.Linear;
        var brush = _compositor.CreateMaskBrush();
        (brush.Source, brush.Mask) = (glow, _water.Brush(size));
        (_rings.Brush, _rings.Size) = (brush, size);
        var clip = (InsetClip)_rings.Clip;
        (clip.LeftInset, clip.TopInset, clip.RightInset, clip.BottomInset) = ((float)place.At.X, (float)place.At.Y, size.X - (float)place.At.Right, size.Y - (float)place.At.Bottom);
    }

    /// <summary>印と説明が読めるように、印の側の縁で絵を暗くする。絵の下の縁が見えないように、そこまでに真っ暗にする。</summary>
    void Feet(SpriteVisual foot, Place place, float h)
    {
        var at = place.At;
        if (place.Up)
        {
            // 上に印がある所: いちばん上の段は、題名の影が兼ねる
            foot.Brush = Shade([0, 0.5f, 1], [0xD0, 0x90, 0]);
            (foot.Offset, foot.Size, foot.IsVisible) = (new Vector3((float)at.X, (float)at.Y, 0), new Vector2((float)at.Width, (float)Math.Min(72, at.Height)), at.Y > 1);
            return;
        }
        var tall = at.Bottom < h - 1 || _plan!.Rows ? (float)at.Height * (_board == Board.Route ? 0.5f : _board == Board.Fours ? 0.44f : 0.62f) : Math.Min(h * 0.36f, 230);
        var top = (float)at.Height - tall;
        var end = Math.Clamp((place.Origin.Y + _set.Frame.Bottom * place.Zoom - top) / tall, 0.4f, 1);
        foot.Brush = Shade([0, 0.35f * end, 0.75f * end, end, 1], [0, 0x68, 0xD4, 0xFF, 0xFF]);
        (foot.Offset, foot.Size) = (new Vector3((float)at.X, (float)at.Y + top, 0), new Vector2((float)at.Width, tall));
    }

    /// <summary>狭い窓では、窓いっぱいの絵が、窓を横切る帯になる。その上と下を黒く閉じる（帯の縁も、硬い線にしない）。</summary>
    void Seal(SpriteVisual hem, float w, float h)
    {
        var (top, bottom) = (Math.Clamp((_plan!.Origin.Y + _set.Frame.Top * _plan.Zoom) / h, 0, 0.5f), Math.Clamp((_plan.Origin.Y + _set.Frame.Bottom * _plan.Zoom) / h, 0.5f, 1));
        var soft = 44 / h;
        hem.Brush = Shade([0, top, top + soft, bottom - soft, bottom, 1], [0xFF, 0xFF, 0, 0, 0xFF, 0xFF]);
        (hem.Offset, hem.Size) = (default, new Vector2(w, h));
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

    /// <summary>区切りに、点を 1 列だけ明るくそろえる（切り取り線のように）。線の代わりなので、点の格子の升に合わせる。</summary>
    void Perforate(float w, float h)
    {
        foreach (var (dots, _, _, _) in _seams) dots.Dispose();
        _seams.Clear();
        _seamHost.Children.RemoveAll();
        var faint = (byte)(_board == Board.Route && _plan!.Rows ? 0x52 : 0x8C); // 横の線がいくつも並ぶ狭い窓では、この PC の縁だけがはっきり見えるように
        foreach (var zone in _zones)
        {
            var (at, (grid, cell)) = (zone.At.At, Grid(zone.At));
            var dot = Math.Max(1.5f, cell * 0.36f);
            float Snap(float from, double edge) => from + (MathF.Floor(((float)edge - from) / cell) + 0.5f) * cell - dot / 2;
            var (first, last) = (at.X <= 1 ? cell : 0, at.Y <= 1 ? cell : 0);
            if (at.Right < w - 1) Add(new Point(at.Right + 4, at.Y + at.Height / 2), new Vector2(0, cell), new Vector3(Snap(grid.X, at.Right), Snap(grid.Y, at.Y) - last, 0), new Vector2(dot, (float)at.Height + last * 2), faint);
            if (at.Bottom < h - 1) Add(new Point(at.X + at.Width / 2, at.Bottom + 4), new Vector2(cell, 0), new Vector3(Snap(grid.X, at.X) - first, Snap(grid.Y, at.Bottom), 0), new Vector2((float)at.Width + first * 2, dot), _board == Board.Route && zone.At.Up != Under(zone) ? (byte)0xE0 : faint);

            void Add(Point beyond, Vector2 step, Vector3 from, Vector2 size, byte light)
            {
                if (Find(beyond) is not (>= 0 and var other)) return;
                var brush = _compositor.CreateLinearGradientBrush();
                (brush.MappingMode, brush.ExtendMode, brush.StartPoint, brush.EndPoint) = (CompositionMappingMode.Absolute, CompositionGradientExtendMode.Wrap, default, step);
                foreach (var (stop, alpha) in new (float, byte)[] { (0, light), (dot / cell, light), (dot / cell, 0), (1, 0) }) brush.ColorStops.Add(_compositor.CreateColorGradientStop(stop, Neo.White(alpha)));
                var row = _compositor.CreateSpriteVisual();
                (row.Brush, row.Offset, row.Size) = (brush, from, size);
                _seamHost.Children.InsertAtTop(row);
                // 翻訳エンジンの場面では、この PC の縁と、絵の無い暗い所の区切りは、選んでいる物の隣でも残す（色の変わり目が見えないので、区切りごと消えてしまう）
                _seams.Add((row, zone, _zones[other], _board == Board.Route && (_plan!.Rows || !(zone.At.Up && _zones[other].At.Up))));
            }
        }
        Seams();

        // すぐ下の区切りの印が、上にあるか（翻訳エンジンの場面で、この PC の縁になる所だけ明るくする）
        bool Under(Zone zone) => Find(new Point(zone.At.At.X + zone.At.At.Width / 2, zone.At.At.Bottom + 4)) is >= 0 and var i && _zones[i].At.Up;
    }

    /// <summary>色が変わる境目には、点の区切りは要らない。</summary>
    void Seams()
    {
        foreach (var (dots, a, b, always) in _seams) dots.IsVisible = always || a.On == b.On;
    }

    /// <summary>選んでいる所だけ、点を元の色にする。縁は、升ごとにばらけて点へ続く。</summary>
    void Paint(Zone zone, Action? done = null)
    {
        if (!zone.On || _plan is null)
        {
            if (zone.Real is { } old) old.IsVisible = false;
            return;
        }
        if (zone.Real is null)
        {
            _realHost.Children.InsertAtTop(zone.Real = _compositor.CreateContainerVisual());
            zone.Colours = [.. Enumerable.Range(0, 4).Select(i => Colour(zone.Real, i))];
        }
        zone.Real.IsVisible = true;
        var (at, (grid, cell)) = (zone.At.At, Grid(zone.At));
        // 窓の縁に届いている側には、縁のばらつきを付けない
        const float beyond = 1000;
        var left = at.X <= 1 ? -beyond : (float)((at.X - grid.X) / cell);
        var top = at.Y <= 1 ? -beyond : (float)((at.Y - grid.Y) / cell);
        var right = at.Right >= ActualWidth - 1 ? beyond * 9 : (float)((at.Right - grid.X) / cell);
        var bottom = at.Bottom >= ActualHeight - 1 ? beyond * 9 : (float)((at.Bottom - grid.Y) / cell);
        var spill = Math.Clamp((float)Math.Min(at.Width, at.Height) / cell * 0.12f, 1, 5.5f);
        float Inside(float x, float y) => Math.Min(Math.Min(x - left, right - x), Math.Min(y - top, bottom - y));
        (zone.Real.Offset, zone.Real.Scale) = (new Vector3((float)at.X + zone.At.Origin.X, (float)at.Y + zone.At.Origin.Y, 0), new Vector3(zone.At.Zoom, zone.At.Zoom, 1));
        var patch = zone.Patch = _cells.Patch(Inside, spill);
        for (var i = 0; i < zone.Colours.Length; i++)
        {
            var (real, made) = (zone.Colours[i], i == 0 ? patch : _cells.Patch(Inside, spill, i));
            // 読み終わってから替える（先に替えると、その間だけ色が消える）
            made.LoadCompleted += (_, _) =>
            {
                if (zone.Patch != patch) return;
                ((CompositionMaskBrush)real.Brush).Mask = Cells.Fit(_compositor.CreateSurfaceBrush(made), real.Size, default, real.Size, _cells.Size);
                real.IsVisible = true;
                if (made == patch) done?.Invoke();
            };
        }
    }

    /// <summary>元の色の絵。i が 1 以上なら、縁でゆっくり出たり引いたりする升だけ。</summary>
    SpriteVisual Colour(ContainerVisual film, int i)
    {
        var (bare, picture, real) = (_compositor.CreateMaskBrush(), _set.Brush("bare"), _compositor.CreateSpriteVisual());
        var grid = new Vector2(_cells.Across, _cells.Rows) * _cells.Size;
        picture.Scale = new Vector2((float)_set.Screen.Width, (float)_set.Screen.Height) / grid;
        bare.Source = picture;
        (real.Brush, real.Offset, real.Size) = (bare, new Vector3((float)_set.Screen.X, (float)_set.Screen.Y, 0), grid);
        real.IsVisible = false; // 型が読めるまでは出さない（型が無いと、窓いっぱいに色が出る）
        film.Children.InsertAtTop(real);
        if (i == 0) return real;
        var sway = _compositor.CreateExpressionAnimation(FormattableString.Invariant($"Clamp(0.45 + 0.75 * Sin(beat.S * {0.9 + (i - 1) * 0.27} + {(i - 1) * 2.1}), 0, 1)"));
        sway.SetReferenceParameter("beat", Pulse.At);
        real.StartAnimation("Opacity", sway);
        return real;
    }

    // ---- 設定が効いた姿の絵 ----

    /// <summary>重ねてある 2 枚のうち、下の 1 枚を上に持ってきて、その物の姿にする（まだ見えない）。whole は窓いっぱいの 1 枚にするか、told は文が訳文か、plain は後ろの場面と同じ姿か。</summary>
    Sheet Take(int at, bool whole, bool told, bool plain = false)
    {
        var sheet = _sheets[_top = (_top + 1) % _sheets.Length];
        Cut(sheet, 0);
        _sheetHost.Children.Remove(sheet.All);
        _sheetHost.Children.InsertAtTop(sheet.All);
        (sheet.For, sheet.Told) = (at, told);
        // いくつでも入れられる場面では、載せる物は絵より上にあるので、絵には写さない
        plain &= _apart;
        Act? act = null;
        var key = plain ? -1 : at;
        if (_route is null && (!_many || plain) && !sheet.Acts.TryGetValue(key, out act)) 
        {
            sheet.Acts[key] = act = plain ? new Words(_set) : _make(_zones[at].Choice, at);
            if (!plain && act is Words words && _zones[at].Choice is { Rest: { } rest, Pointed: { } pointed }) words.Points = (rest, pointed);
        }
        if (sheet.Act != act)
        {
            if (sheet.Act is { } old) sheet.Stage.Children.Remove(old.All);
            if (act is not null) sheet.Stage.Children.InsertAtTop(act.All);
            sheet.Act = act;
        }
        Wear(sheet);

        var size = new Vector2((float)ActualWidth, (float)ActualHeight);
        var place = whole ? new Place(new Rect(0, 0, size.X, size.Y), _plan!.Origin, _plan.Zoom) : _zones[at].At;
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
        // 載せる物は、区切りの中の位置で置かれる。窓の中の位置に直してから写す
        sheet.Act?.Put(place with { Origin = new Vector2(corner.X, corner.Y) }, whole);
        Lines(sheet.Act, _zones[at].Choice, 0);
        Feet(sheet.Foot, place, size.Y);
        sheet.Foot.StopAnimation("Opacity");
        sheet.Foot.Opacity = whole && _plan!.Rows ? 0 : 1;
        if (sheet.Hem.IsVisible = whole && _plan!.Rows) Seal(sheet.Hem, size.X, size.Y);

        var (grid, cell) = Grid(place);
        if (sheet.Wet = Flows)
        {
            sheet.Within = place.At;
            sheet.Pixels.IsVisible = false; // 先を行くのは、水の輪
            _water.Lay(sheet.Front, size, grid, cell);
            ((CompositionMaskBrush)sheet.Show.Brush).Mask = _water.Brush(sheet.Front, size);
            return sheet;
        }
        ((CompositionMaskBrush)sheet.Show.Brush).Mask = _cells.Wave(sheet.Now, size, grid, cell);
        var ahead = (CompositionMaskBrush)sheet.Pixels.Brush;
        ahead.Source = Cells.Fit(_set.Brush("pixel"), size, grid, new Vector2(_cells.Across, _cells.Rows) * cell, cell);
        ahead.Mask = _cells.Wave(sheet.Now, size, grid, cell, 2);
        return sheet;
    }

    void Wear(Sheet sheet)
    {
        if (sheet.Act is Words words) words.Told = sheet.Told;
        sheet.Act?.Wear(_dress);
    }

    /// <summary>水面のように広がるか（Windows で動きを切っていたら、ぱっと替える）。</summary>
    static bool Flows => Cells.Way == "water" && Motion.On;

    void Cut(Sheet sheet, float to)
    {
        sheet.Now.StopAnimation("T");
        sheet.Now.InsertScalar("T", sheet.Goal = to);
        if (sheet.Wet) _water.Cut(sheet.Front, to > 0);
        if (to <= 0) sheet.Act?.Play(false);
    }

    static void Centre(Sheet sheet, Point at)
    {
        sheet.Centre = at;
        sheet.Now.InsertScalar("X", (float)at.X);
        sheet.Now.InsertScalar("Y", (float)at.Y);
    }

    /// <summary>広げる・引く。水面のように広がるときは、輪の速さで進む（ms は、かけてよい長さの上限）。かかる長さ（ms）を返す。</summary>
    double Grow(Sheet sheet, float to, double ms, double delay = 0)
    {
        sheet.Goal = to;
        sheet.Act?.Play(to > Near); // まわりだけに出ている間は、まだ動かさない
        if (sheet.Wet)
        {
            if (to < Cells.Last) _water.Ebb(sheet.Front, sheet.Centre, ms);
            else
            {
                var need = _water.Flow(sheet.Front, sheet.Centre, sheet.Within);
                if (need > ms) _water.Hurry(sheet.Front, ms);
                else ms = need;
            }
        }
        else sheet.Pixels.IsVisible = ms > 200; // 短く替わるときは、先に行く色は出さない
        if (ms <= 0 && delay <= 0) Cut(sheet, to);
        else Motion.Slide(sheet.Now, "T", to, ms, delay);
        return ms;
    }

    Point Middle(int at) => new(_zones[at].At.At.X + _zones[at].At.At.Width / 2, _board == Board.Route ? _zones[at].At.At.Y + _zones[at].At.At.Height / 2 : _zones[at].At.At.Y + _zones[at].At.Origin.Y + (_set.En.Y + _set.En.Height / 2) * _zones[at].At.Zoom);

    // ---- 印と説明 ----

    void Marks()
    {
        Read();
        var rows = _plan!.Rows;
        var (pad, tall) = rows ? (16.0, 32.0) : (18, 44);
        // 点の字の名前は、いちばん長い物が収まる点の間にそろえる
        const double lockWide = 42;
        double Room(Zone zone) => zone.At.At.Width - pad * 2 - (Locked is null ? 0 : lockWide);
        var pitch = _zones.Where(z => z.Choice.Word is not null).Select(z => Room(z) / Sign.Letter(z.Choice.Word!)[0].Length).Append(rows ? 3.2 : 3.8).Min();
        var large = _large = rows ? 3.2 : Math.Min(6.6, _zones.Min(z => z.At.At.Width) * 0.66 / Sign.Door[0].Length);
        foreach (var zone in _zones)
        {
            var (at, word, draw, locked) = (zone.At.At, zone.Choice.Word, zone.Choice.Draw, Locked?.Invoke(zone.Choice.Id));
            var kind = (word ?? (draw is null ? Sign.Kind : ""), word is not null ? pitch : draw is not null ? large : tall, locked);
            if (zone.Sign is null || !kind.Equals(zone.Spot.Tag))
            {
                zone.Spot.Children.Clear();
                zone.Sign = draw is not null ? Sign.Draw(draw, large * (draw.Length > 1 && !rows ? 0.72 : 1), Neo.Ink) : word is null ? Sign.Make(zone.Choice.Id, _zones.IndexOf(zone), tall, Neo.Ink) : Sign.Spell(word, pitch, double.PositiveInfinity, Neo.Ink);
                zone.Spot.Children.Add(zone.Sign.Picture);
                foreach (var one in zone.Sign.Lit) one.Opacity = zone.On ? 1 : 0;
                zone.Lock = null;
                if (locked is { } shut)
                {
                    // まだ鍵が無い物は、名前のほうを暗くする
                    zone.Sign.Picture.Opacity = shut ? 0.5 : 1;
                    var key = Sign.Lock(shut, pitch, Neo.Ink);
                    (zone.Lock, zone.Gate, key.Picture.Opacity) = (key.Picture, key.Dots, shut ? 1 : 0.42);
                    Canvas.SetLeft(key.Picture, zone.Sign.Wide + pitch * 2.4);
                    zone.Spot.Children.Add(key.Picture);
                    zone.Unlock ??= Unlock(zone);
                    AutomationProperties.SetName(zone.Unlock, $"{zone.Choice.Name} の API キーを{(shut ? "入れる" : "替える")}");
                }
                zone.Spot.Tag = kind;
            }
            zone.Mark = draw is not null
                ? rows ? new Point(at.X + pad, Math.Max(at.Y, Head) + 14) : new Point(Math.Round(at.X + (at.Width - zone.Sign.Wide) / 2), Math.Round(Middle(_zones.IndexOf(zone)).Y - zone.Sign.Tall / 2))
                : new Point(at.X + pad, zone.At.Up ? Math.Max(at.Y + 14, Head + 18) : at.Bottom - (rows ? 13 : 20) - zone.Sign.Tall);
            Canvas.SetLeft(zone.Spot, zone.Mark.X);
            Canvas.SetTop(zone.Spot, zone.Mark.Y);
            if (zone.Lock is null || zone.Unlock is not { } unlock) continue;
            (unlock.Width, unlock.Height) = (Math.Max(44, pitch * 7), 44);
            Canvas.SetLeft(unlock, zone.Mark.X + Canvas.GetLeft(zone.Lock) + pitch * 2.5 - unlock.Width / 2);
            Canvas.SetTop(unlock, zone.Mark.Y + zone.Sign.Tall / 2 - 22);
        }
    }

    /// <summary>選んでいる・入れてある物の印を、点から詰まった升に替える（暗い所では、色が付いたことが見えないので）。</summary>
    static void Light(Zone zone)
    {
        foreach (var one in zone.Sign?.Lit ?? []) Fade.To(one, zone.On ? 1 : 0, 260);
    }

    /// <summary>錠の印を押せる所。指していても、その区切りを指しているのと同じに見せる。</summary>
    Button Unlock(Zone zone)
    {
        var button = new Button
        {
            MinWidth = 0, MinHeight = 0, Padding = new Thickness(0), UseSystemFocusVisuals = true, FocusVisualMargin = new Thickness(4),
            Template = (ControlTemplate)XamlReader.Load("<ControlTemplate xmlns='http://schemas.microsoft.com/winfx/2006/xaml/presentation' TargetType='Button'><Grid Background='#01000000' /></ControlTemplate>"),
        };
        var at = _zones.IndexOf(zone);
        button.Click += (_, _) => Want(zone);
        button.PointerEntered += (_, e) => Over(at, e.GetCurrentPoint(_hits).Position);
        button.PointerMoved += (_, e) => Follow(at, e.GetCurrentPoint(_hits).Position);
        button.PointerExited += (_, _) => { if (_over == at) Over(-1); };
        _hits.Children.Add(button);
        return button;
    }

    void Want(Zone zone)
    {
        if (_over != _zones.IndexOf(zone)) Over(_zones.IndexOf(zone));
        Hold(zone);
        Wanted?.Invoke(zone.Choice.Id, Below(zone));
    }

    void Hold(Zone zone)
    {
        _held = true;
        zone.Told.Hide();
        _wait.Stop();
        _flow.Stop();
        _route?.Hold();
    }

    /// <summary>鍵を入れ終わった・やめた。opened なら錠が開いて、文の点がはじめて通り抜ける。</summary>
    public void Release(bool opened)
    {
        if (!_held) return;
        _held = false;
        if (_over < 0) return;
        if (opened) Name(_over);
        Run(_over, opened ? 260 : 500);
    }

    /// <summary>点が錠に届いた: 錠が開いて、暗かった名前が明るくなる。</summary>
    public void Unlock()
    {
        if (_over < 0) return;
        Marks();
        var picture = _zones[_over].Sign!.Picture;
        picture.Opacity = 0.5;
        Fade.To(picture, 1, 300);
    }

    /// <summary>印のすぐ下の、点の格子の升にそろえた場所（狭い窓では、窓の幅いっぱい）。</summary>
    KeyEntry.Spot Below(Zone zone)
    {
        var (at, (grid, cell), rows) = (zone.At.At, Grid(zone.At), _plan!.Rows);
        double Up(double v, float from) => from + Math.Ceiling((v - from) / cell - 0.01) * cell;
        var (left, right) = rows ? (Up(16, grid.X), ActualWidth - 16) : (Up(zone.Mark.X - 2, grid.X), at.Right - 16);
        var (dx, dy) = (zone.Mark.X + (zone.Lock is null ? 0 : Canvas.GetLeft(zone.Lock)), zone.Mark.Y);
        return new(new Rect(left, Up(zone.Mark.Y + zone.Sign!.Tall + cell + 4, grid.Y), Math.Floor((right - left) / cell) * cell, 0), rows, cell, [.. zone.Gate.Select(p => new Vector2((float)(dx + p.X), (float)(dy + p.Y)))]);
    }

    /// <summary>印の種類や、使えるかどうかが替わった。</summary>
    public void Remark()
    {
        if (_plan is null) return;
        Marks();
        foreach (var zone in _zones) zone.Told.Hide(false);
        if (_over < 0) return;
        Name(_over);
        Wait();
    }

    /// <summary>読み上げの言葉: 名前と、いまの様子と、短い説明。</summary>
    void Read()
    {
        foreach (var zone in _zones)
        {
            var (state, instead) = Now?.Invoke(zone.Choice.Id) ?? (null, null);
            AutomationProperties.SetName(zone.Hit, string.Join("、", new[] { zone.Choice.Name, state, instead ?? zone.Choice.Told }.Where(one => !string.IsNullOrEmpty(one))));
        }
    }

    /// <summary>指している物の様子（読み込み中・使用中など）が替わっていたら、出ている名前の札もかき直す。</summary>
    public void Restate()
    {
        Read();
        if (_over < 0 || !_open || _held || _plan is null || !_zones[_over].Told.Shown) return;
        var told = _zones[_over].Told;
        if (Now?.Invoke(_zones[_over].Choice.Id).State is var state && state == told.Value) return;
        told.Hide(false);
        Name(_over);
        Wait();
    }

    /// <summary>
    /// 印の濃さ。選んでいる物は、ほかを試している間もそのまま。ほかは一段暗くし、窓いっぱいに広げている間は、もっと控えめにする。説明が重なる所は消える。
    /// 文の行にかいた大きな字は、広げている間、下へ小さくよけて、文に場所を譲る。
    /// </summary>
    void Spots()
    {
        for (var i = 0; i < _zones.Count; i++)
        {
            var zone = _zones[i];
            var shut = zone.Lock is not null && Locked?.Invoke(zone.Choice.Id) == true; // 鍵の無い物は、名前のほうがもう暗い
            Fade.To(zone.Spot, !_open || i == _over && zone.Told.Telling && zone.Covered ? 0 : i == _over || zone.On ? 1 : _spread ? 0.45 : shut ? 1 : _many ? 0.55 : 0.75, 160);
            if (zone.Choice.Draw is null || _plan!.Rows) continue;
            // どれも同じ粗さの点のまま小さくして、真ん中の高さをそろえる。右の端の物は、閉じる印の分だけ左へ
            var (at, sign, small) = (zone.At.At, zone.Sign!, 40 / (_large * Sign.DoorKo.Length));
            var free = at.Right > ActualWidth - 2 ? at.Width - 60 : at.Width;
            ElementCompositionPreview.SetIsTranslationEnabled(zone.Spot, true);
            var spot = ElementCompositionPreview.GetElementVisual(zone.Spot);
            var (x, y, size) = _open && _spread ? (at.X + (free - sign.Wide * small) / 2 - zone.Mark.X, at.Bottom - 44 - sign.Tall * small / 2 - zone.Mark.Y, small) : (0, 0, 1);
            foreach (var (name, to) in new[] { ("Translation.X", x), ("Translation.Y", y), ("Scale.X", size), ("Scale.Y", size) }) Motion.Slide(spot, name, (float)to, 260);
        }
    }

    void Wait()
    {
        _wait.Stop();
        _wait.Start();
    }

    /// <summary>名前を浮かび上がらせる: 小さな印では、横に並ぶ窓なら印の上に（説明は、印の所に開く）、縦に並ぶ狭い窓なら印の右に。点の字の名前では、下の段なら印の上、上の段なら印の下に。</summary>
    void Name(int over)
    {
        var (zone, rows) = (_zones[over], _plan!.Rows);
        var (told, word) = (zone.Told, zone.Choice.Word is not null || zone.Choice.Draw is not null && !rows);
        var (state, instead) = Now?.Invoke(zone.Choice.Id) ?? (null, null);
        told.Set(zone.Choice.Name, state, instead ?? zone.Choice.Told, big: rows ? 19 : word ? 22 : 25, beside: rows && zone.Choice.Draw is null && !word && !_many);
        PutTip(zone, false);
        told.Show(From(zone), rise: zone.At.Up ? -9 : 9);
    }

    /// <summary>ポップアップの場所を決める（glide は、出ている物を滑らせる）。印と、載せた物と、矢印の上には重ねない。</summary>
    void PutTip(Zone zone, bool glide)
    {
        var rows = _plan!.Rows;
        var (told, sign, word) = (zone.Told, zone.Sign!, zone.Choice.Word is not null || zone.Choice.Draw is not null && !rows);
        var (draw, beside) = (zone.Choice.Draw is not null, rows && !word && !_many);
        var (x, y) = beside ? (zone.Mark.X + sign.Wide + 12, zone.Mark.Y + (draw ? -4 : (sign.Tall - told.Tab.Height) / 2))
            : !word ? (zone.Mark.X, zone.Mark.Y - 10 - told.Height)
            : (Math.Max(12, Math.Min(zone.Mark.X, ActualWidth - 12 - told.Width)), zone.At.Up ? zone.Mark.Y + sign.Tall + 12 : zone.Mark.Y - 12 - told.Height);
        if (_many)
        {
            // 載せた物を隠さないように、同じ段の中でいちばん背の高い物の、さらに上へ
            var top = _zones.Where(z => z.At.At.Y == zone.At.At.Y).Min(z => z.Act?.Top ?? 0) + zone.At.At.Y;
            (x, y) = (Math.Max(12, Math.Min(zone.Mark.X, ActualWidth - 12 - told.Width)), Math.Max(Head + 4, top - 14 - told.Height));
        }
        // 右下の閉じる印の上には開かない。矢印の下になるなら、まず横へよけ（上や下には、文や印がある）、入らなければ上か下へ
        if (y + told.Height > ActualHeight - 60) x = Math.Min(x, ActualWidth - 64 - told.Width);
        if (!_keyed && _still != default && new Rect(x - 16, y - 16, told.Width + 32, told.Height + 32).Contains(_still))
        {
            var (right, left, above) = (_still.X + 28, _still.X - 20 - told.Width, _still.Y - 16 - told.Height);
            if (right + told.Width <= ActualWidth - 12) x = right;
            else if (left >= 12) x = left;
            else y = above >= Head + 4 ? above : _still.Y + 28;
        }
        zone.Covered = !beside && x < zone.Mark.X + sign.Wide && y < zone.Mark.Y + sign.Tall && y + told.Height > zone.Mark.Y;
        var to = new Point(Math.Round(x), Math.Round(y));
        if (glide && to == zone.Tip) return;
        zone.Tip = to;
        told.Move(new Vector2((float)to.X, (float)to.Y), glide);
    }

    /// <summary>印の点の場所（ポップアップの中の位置）。</summary>
    static IReadOnlyList<Point> From(Zone zone) => [.. zone.Sign!.Dots.Select(p => new Point(p.X + zone.Mark.X - zone.Tip.X, p.Y + zone.Mark.Y - zone.Tip.Y))];

    /// <summary>少し待った: 短い説明が開き、絵は窓いっぱいに広がる。</summary>
    void Tell()
    {
        if (_over < 0 || !_open) return;
        if (!_zones[_over].Told.Shown) Name(_over);
        else PutTip(_zones[_over], true); // 名前が出たあとに、矢印が上に乗っていれば、よける
        _zones[_over].Told.Tell(From(_zones[_over]));
        if (!_many) Spread(null);
        Spots();
    }

    // ---- 指す ----

    void Over(int at, Point? where = null)
    {
        if (_held || _over == at || at >= 0 && !_open) return;
        if (_over >= 0)
        {
            _zones[_over].Told.Hide();
            _zones[_over].Act?.Play(false);
        }
        _over = at;
        _wait.Stop();
        _flow.Stop();
        Run(at < 0 ? _chosen : at, at < 0 ? 900 : 160);
        if (at < 0)
        {
            Settle();
            Spots();
            return;
        }
        _still = where ?? default;
        if (_keyed) Name(at);
        else Motion.After(120, () => { if (_over == at && _open && !_held && !_zones[at].Told.Shown) Name(at); }); // 通り過ぎるだけでは、出さない
        _zones[at].Act?.Play(true);
        if (Flows)
        {
            if (_plan!.Rows) Pool(at);
            Drip(where ?? Middle(at), 1.4f, 3.2f, 0.2f);
            if (!_many) _flow.Start();
        }
        else if (_spread) Spread(where); // もう窓いっぱいに見せているので、そのまま次の物へ
        else
        {
            Shrink(_sheets[_top]);
            // 色が付いている所は、指しても姿が変わらない（指すと変わる設定を除く）
            if (!_zones[at].On || _zones[at].Choice.Pointed is not null)
            {
                var sheet = Take(at, Wide, _zones[at].Choice.Pointed ?? true);
                Centre(sheet, where ?? Middle(at));
                Grow(sheet, Near, Cells.Pace.Near);
            }
        }
        Spots();
        Wait();
    }

    /// <summary>広げるときに、窓いっぱいに広げるか（縦に並ぶ狭い窓・翻訳エンジンの場面・いくつでも入れられる場面では、その区切りの中だけ）。</summary>
    bool Wide => !_many && !_plan!.Rows && _board != Board.Route;

    /// <summary>指が動いた: まわりだけに出ている間は、ついて来る。</summary>
    void Follow(int at, Point where)
    {
        if (_held) return;
        if (_over != at)
        {
            Over(at, where);
            return;
        }
        var sheet = _sheets[_top];
        if (Flows) Stir(where);
        else if (sheet.For == at && sheet.Goal == Near) Centre(sheet, where);
        if (Math.Abs(where.X - _still.X) + Math.Abs(where.Y - _still.Y) < 12) return;
        _still = where;
        if (!_zones[at].Told.Telling) Wait(); // 動かしている間は、まだ説明を出さない
    }

    /// <summary>水面に、しずくを落とす。</summary>
    void Drip(Point at, float power, float wide = 2.7f, float beat = 0.15f)
    {
        (_drip, _dripped) = (at, Environment.TickCount64);
        _water.Drop(at, power, wide, beat);
    }

    /// <summary>矢印が動いた: 少し進むごとに、水面がゆれる（速いほど大きく）。色が広がっている途中なら、そこからも広がる。</summary>
    void Stir(Point to)
    {
        var far = Math.Sqrt((to.X - _drip.X) * (to.X - _drip.X) + (to.Y - _drip.Y) * (to.Y - _drip.Y));
        if (far < 34) return;
        Drip(to, (float)Math.Clamp(far / Math.Max(1, Environment.TickCount64 - _dripped) * 0.75, 0.32, 0.8));
        var sheet = _sheets[_top];
        if (sheet.Wet && sheet.For == _over && sheet.Goal == Cells.Last) _water.Flow(sheet.Front, to, sheet.Within, false);
    }

    /// <summary>輪の後ろを、指している物の姿が追いかける。</summary>
    void Flood()
    {
        if (_over < 0 || !_open || _held || _many) return;
        Spread(null);
        Spots();
    }

    /// <summary>指している物の姿を、端まで広げる（横に並ぶ窓では窓いっぱい、縦に並ぶ狭い窓ではその段いっぱい）。</summary>
    void Spread(Point? from)
    {
        var (sheet, swap) = (_sheets[_top], _spread);
        if (Flows && sheet.For == _over && sheet.Goal == Cells.Last) return; // もう広がっている
        if (sheet.For != _over || sheet.Goal <= 0)
        {
            sheet = Take(_over, Wide, _zones[_over].Choice.Pointed ?? true);
            Centre(sheet, from ?? (Flows ? _drip : _still != default ? _still : Middle(_over)));
        }
        Grow(sheet, Cells.Last, sheet.Wet ? double.PositiveInfinity : swap ? Cells.Pace.Swap : Cells.Pace.Wide);
        _spread = Wide;
    }

    void Shrink(Sheet sheet)
    {
        if (sheet.Goal > 0) Grow(sheet, 0, sheet.Goal > Near ? Cells.Pace.Wide * 0.72 : Cells.Pace.Near * 1.3);
    }

    /// <summary>指が離れた: 元の色が引いて、点に戻る。</summary>
    void Settle()
    {
        _flow.Stop();
        foreach (var sheet in _sheets)
        {
            if (sheet.Wet && _drip != default) Centre(sheet, _drip); // 水面のときは、最後に矢印があった所へ引く
            else if (_spread && sheet != _sheets[_top]) Cut(sheet, 0);
            Shrink(sheet);
        }
        _spread = false;
    }

    /// <summary>文が、その翻訳エンジンまで行って戻ってくる。</summary>
    void Run(int at, double delay)
    {
        if (_route is null || at < 0 || !_open || _plan is null) return;
        var zone = _zones[at];
        if (Locked?.Invoke(zone.Choice.Id) == true)
        {
            // まだ鍵が無い: 錠の所で止まる
            _route.Go(zone.Choice.Id, Below(zone).Gate, delay, true);
            return;
        }
        // 上の段は、印を通り抜けて窓の外へ。下の段は、印の点の上へ
        _route.Go(zone.Choice.Id, [.. zone.Sign!.Dots.Select(p => new Vector2((float)(zone.Mark.X + p.X), zone.At.Up ? (float)(p.Y - zone.Sign.Tall - 16) : (float)(zone.Mark.Y + p.Y)))], delay);
    }

    // ---- 選ぶ ----

    void Press(int at)
    {
        if (!_open) return;
        var zone = _zones[at];
        if (_many)
        {
            Switch(at, !zone.On, _still != default && _over == at ? _still : Middle(at));
            Toggled?.Invoke(zone.Choice.Id, zone.On);
            if (Now?.Invoke(zone.Choice.Id).State is { } state) zone.Told.Restate(state);
            return;
        }
        if (Locked?.Invoke(zone.Choice.Id) == true)
        {
            if (_chosen >= 0) _zones[_chosen].Hit.IsChecked = true;
            Want(zone);
            return;
        }
        var fresh = at != _chosen;
        if (fresh)
        {
            Pick(at);
            Picked?.Invoke(zone.Choice.Id);
        }
        if (_finger && fresh)
        {
            // 指で触れたときは、先に見せて、もう一度触れたら閉じる
            _over = at;
            Run(at, 160);
            Tell();
            return;
        }
        Closed?.Invoke();
    }

    /// <summary>いくつでも入れられる場面: その区切りを、押した所から色を広げて入れる・色を引いて切る。</summary>
    void Switch(int at, bool on, Point? from = null)
    {
        var zone = _zones[at];
        zone.Hit.IsChecked = on;
        if (zone.On == on) return;
        zone.On = on;
        Light(zone);
        zone.Act?.Switch(on, from is not null);
        Seams();
        if (from is not { } where || !_open || _plan is null)
        {
            Paint(zone);
            return;
        }
        var sheet = _sheets[_top];
        if (sheet.For != at || sheet.Goal <= 0) sheet = Take(at, false, true);
        Centre(sheet, where);
        if (Flows) Drip(where, 1.6f, 3.2f, 0.2f);
        if (on)
        {
            var ms = Grow(sheet, Cells.Last, sheet.Wet ? 640 : Cells.Pace.Wide);
            // 広がりきったら、下に同じ色を置いて、上の 1 枚を外す
            Motion.After(ms + 40, () => { if (zone.On) Paint(zone, () => { if (sheet.For == at && sheet.Goal == Cells.Last) Cut(sheet, 0); }); });
        }
        else
        {
            Cut(sheet, Cells.Last);
            Paint(zone);
            Grow(sheet, _over == at ? Near : 0, Cells.Pace.Wide * 0.72);
        }
    }

    public void Choose(string id)
    {
        if (_zones.FindIndex(z => z.Choice.Id == id) is >= 0 and var at) Pick(at);
    }

    /// <summary>いくつでも入れられる場面で、いまの設定に合わせる。</summary>
    public void Set(string id, bool on)
    {
        if (_zones.FindIndex(z => z.Choice.Id == id) is >= 0 and var at) Switch(at, on);
    }

    void Pick(int at)
    {
        _zones[at].Hit.IsChecked = true;
        if (at == _chosen) return;
        var last = _chosen;
        _chosen = at;
        if (last >= 0)
        {
            _zones[last].On = false;
            Light(_zones[last]);
            Paint(_zones[last]);
            Reword(_zones[last]);
        }
        _zones[at].On = true;
        Light(_zones[at]);
        Paint(_zones[at]);
        Reword(_zones[at]);
        Seams();
    }

    /// <summary>矢印キー: 隣の区切りを指す（決めるのは Enter か Space）。</summary>
    public void Step(int dx, int dy)
    {
        var at = Math.Max(0, _zones.FindIndex(z => z.Hit.FocusState != FocusState.Unfocused) is >= 0 and var held ? held : _chosen);
        var here = _zones[at].At.At;
        static Point Mid(Rect r) => new(r.X + r.Width / 2, r.Y + r.Height / 2);
        var next = _board is Board.Route or Board.Fours
            ? _zones.Select((z, i) => (i, By: new Vector2((float)(Mid(z.At.At).X - Mid(here).X), (float)(Mid(z.At.At).Y - Mid(here).Y))))
                .Where(z => dx != 0 ? Math.Sign(z.By.X) == dx && Math.Abs(z.By.Y) < here.Height / 2 : Math.Sign(z.By.Y) == dy && Math.Abs(z.By.X) < here.Width / 2)
                .OrderBy(z => z.By.Length()).Select(z => z.i).DefaultIfEmpty(at).First()
            : Math.Clamp(at + dx + dy, 0, _zones.Count - 1);
        if (next != at) _zones[next].Hit.Focus(FocusState.Keyboard);
    }

    /// <summary>Enter キー: 焦点のある区切りを押す（区切りに焦点が無ければ false）。</summary>
    public bool Commit()
    {
        if (_zones.FindIndex(z => z.Hit.FocusState != FocusState.Unfocused) is not (>= 0 and var at)) return false;
        Press(at);
        return true;
    }

    public void Enter(FocusState how) => _zones[Math.Max(0, _chosen)].Hit.Focus(how);

    /// <summary>いまの背景の形と、札の色・濃さ。</summary>
    public void Dress(string shape, bool light, float strength)
    {
        var dress = new Dress(shape, light, strength);
        if (_dress == dress) return;
        _dress = dress;
        foreach (var zone in _zones) zone.Act?.Wear(dress);
        foreach (var sheet in _sheets) if (sheet.For >= 0) Wear(sheet);
        _route?.Wear(dress);
        Put();
    }

    // ---- 開く・閉じる ----

    /// <summary>いくつでも入れられる場面では、載せる物が 1 枚の画面より上にある。1 枚に重なっている間は、隠しておく。</summary>
    static void Boxes(Zone zone, float to, double ms, double delay = 0) => Motion.Slide(zone.Box, "Opacity", to, ms, delay);

    /// <summary>開く前と閉じたあとの絵に出ているのは、訳文か（文が行って戻る場面だけで使う。まだ何も訳していなければ、元の文のまま始めて、元の文に戻る）。</summary>
    public bool Told { get; set; } = true;

    /// <summary>1 枚の画面の端から、元の色が点に戻っていき、選んでいる所にだけ色が残る。</summary>
    public void Open(double delay)
    {
        _wait.Stop();
        _flow.Stop();
        _drip = default;
        foreach (var one in _zones)
        {
            one.Told.Hide(false);
            Fade.To(one.Spot, 0, 1);
            if (_many) Boxes(one, 0, 1);
        }
        (_over, _spread, _still) = (-1, false, default);
        Put();
        _route?.Rest(Told);
        var at = Math.Max(0, _chosen);
        var sheet = Take(at, true, true, true);
        Centre(sheet, Middle(at));
        Cut(sheet, Cells.Last);
        foreach (var other in _sheets) if (other != sheet) Cut(other, 0);
        var pace = Cells.Pace.Wide;
        _dim.StopAnimation("Opacity");
        _dim.Opacity = delay > 0 ? 0 : 1;
        if (delay > 0) Motion.Slide(_dim, "Opacity", 1, 170, Math.Max(0, delay - 190));
        _whole.StopAnimation("Opacity");
        _whole.Opacity = 0;
        Motion.Slide(_whole, "Opacity", 1, delay > 0 ? 90 : 1, delay);
        _open = true;
        _below.IsVisible = false;
        Motion.After(delay + 100, () => { if (_open) _below.IsVisible = true; });
        Motion.After(delay + 90 + pace * 0.3, () => { if (_open && _over < 0 && sheet.Goal == Cells.Last) Shrink(sheet); });
        Motion.After(delay + 90 + pace * 0.6, Spots);
        if (_many) foreach (var one in _zones) Boxes(one, 1, 220, delay + 90 + pace * 0.55);
        Motion.After(delay + 90 + pace, () => { if (_open && _over < 0) Run(_chosen, 500); });
    }

    /// <summary>決めた設定が効いた姿が窓いっぱいに広がり、1 枚の画面に戻る。返すのは、後ろの場面が動き出してよくなるまでの長さ（ms）。</summary>
    public double Close(bool animate)
    {
        var ((over, still), at) = ((_over, _still), Math.Max(0, _chosen));
        _wait.Stop();
        _flow.Stop();
        (_open, _over) = (false, -1);
        _route?.Rest(Told);
        foreach (var one in _zones)
        {
            one.Told.Hide(animate);
            one.Act?.Play(false);
            if (_many) Boxes(one, 0, animate ? 110 : 1);
        }
        Spots();
        var (sheet, ms) = (_sheets[_top], 0.0);
        if (!animate) ms = 0;
        else if (!_spread || sheet.For != at || !sheet.Told || _apart)
        {
            sheet = Take(at, true, true, true);
            var from = over >= 0 && still != default ? still : Middle(at);
            Centre(sheet, from);
            if (Flows) Drip(from, 1.8f, 3.4f, 0.2f);
            ms = Grow(sheet, Cells.Last, sheet.Wet ? 430 : Cells.Pace.Wide * 0.6);
        }
        else if (sheet.Wet) _water.Hurry(sheet.Front, ms = 240); // まだ広がっている途中なら、急いで広げきる
        _spread = false;
        _below.IsVisible = true;
        sheet.Act?.Play(false);
        if (animate) (sheet.Act as Words)?.Edge(0, 140);
        var wait = animate ? Math.Max(ms, 130) : 0;
        Motion.Slide(_whole, "Opacity", 0, animate ? 80 : 1, wait);
        Motion.Slide(_dim, "Opacity", 0, animate ? 260 : 1, animate ? wait + 60 : 0);
        Motion.After(wait, () => { if (!_open) _below.IsVisible = false; });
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
