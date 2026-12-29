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
/// 指した所と、矢印の通った道から、点に色が戻る（ColourTrail）。手が止まると端まで広がり、離れるとすぐに引く。縦に並ぶ狭い窓では、指した段がすぐに満ちる。
/// 押すと、それに決まる。閉じないので、見くらべながら選び直せる。選んでいる物をもう一度押すと閉じる。（ほかの広がり方も見比べている。Cells.Ways）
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

    /// <summary>絵の端が区切りの中に入って、横が空かないように、絵の原点を寄せる（room は区切りの幅）。</summary>
    static double Cover(StageSet set, double x, double zoom, double room) => set.Screen.Width * zoom >= room ? Math.Clamp(x, room - set.Screen.Right * zoom, -set.Screen.X * zoom) : x;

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
                places.Add(new(new Rect(0, top, w, bottom - top), new((float)Snap(Cover(set, w / 2 - centre * near, near, w)), (float)Snap(Head + tall * i - top + tall * 0.4 - (set.En.Y + set.En.Height / 2) * near)), near));
            }
        }
        else for (var i = 0; i < count; i++) Add(w * i / count, 0, w * (i + 1) / count, h);
        return plan with { Places = [.. places] };
    }

    static Plan Quarters(StageSet set, double w, double h, double scale)
    {
        var (en, ja) = (PiecesOfEn(set), PiecesOfJa(set));
        var wide = en.Zip(ja, (a, b) => (double)Math.Max(a.Right - a.Left, b.Right - b.Left)).ToArray();
        // 訳文のほうが長い言語もあるので、原文と訳文を合わせた幅の真ん中で置く（原文だけで決めると、訳文の端が窓に触れる）
        var (row, middle) = (set.En.Y + set.En.Height / 2, set.Ja.Width > 0 ? (Math.Min(set.En.X, set.Ja.X) + Math.Max(set.En.Right, set.Ja.Right)) / 2 : set.En.X + set.En.Width / 2);
        var places = new Place[Pieces];
        double Snap(double v) => Math.Round(v * scale) / scale;
        // 点の間が画面の画素の数で割り切れる拡大にする（半端だと、点の大きさがばらついて見える）
        double Whole(double zoom) => set.Cell > 0 ? Math.Max(1, Math.Floor(set.Cell * zoom * scale + 0.02)) / (set.Cell * scale) : zoom;

        if (w >= 640 && w >= h * 0.95)
        {
            // 横に 4 つ: 絵は 1 枚のまま続き、字だけが区切りの真ん中へ少しずつ寄る
            var air = Math.Clamp(w * 0.013, 12, 26);
            var zoom = Whole(Math.Min((w - air * 2 * Pieces) / wide.Sum(), 1.4));
            // 切り捨てで一段小さくなったときは、字の間がまだ空くなら、一段大きいほうにする（絵が窓より細くなって、横が空くときは、少し詰まっても）
            var next = zoom + (set.Cell > 0 ? 1 / (set.Cell * scale) : 0);
            var spare = (w - wide.Sum() * next) / 2 / Pieces;
            if (next <= 1.4 && spare >= (set.Screen.Width * zoom < w ? 6 : 11)) zoom = next;
            air = (w - wide.Sum() * zoom) / 2 / Pieces;
            var x = Snap(Cover(set, w / 2 - middle * zoom, zoom, w));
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
            var centre = (en[i].Left + en[i].Right) / 2; // 文の端の語では、絵の端が段の中に入る（Feet が闇に溶かす）
            places[i] = new(new Rect(0, top, w, bottom - top), new((float)Snap(w / 2 - centre * near), (float)Snap(Head + tall * i - top + tall * 0.33 - row * near)), (float)near, 0, centre - (ja[i].Left + ja[i].Right) / 2);
        }
        var all = Math.Min(w / (set.En.Width + 58), 1.4);
        var (frame, high) = (set.Frame.Top * all, (set.Frame.Bottom - set.Frame.Top) * all);
        var over = high >= h ? Math.Clamp(h * 0.62 - row * all, h - high - frame, -frame) : (h - high) * 0.45 - frame;
        return new(new((float)Cover(set, w / 2 - middle * all, all, w), (float)over), (float)all, places, true);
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
        public (double X, double Y, double Scale)? Destination { get; set; }
        /// <summary>名前と説明と、その置き場所。</summary>
        public Point Tip { get; set; }
        public Place At { get; set; }
        /// <summary>選んでいる・入れてある（元の色が見えている）。</summary>
        public bool On { get; set; }
        /// <summary>色が落ち始めた（同じ絵をもう一度落とさない）。</summary>
        public bool Dropped { get; set; }
        public bool ShowsTranslation => On || Act is Words { PreviewShape: not null };
        /// <summary>元の色の絵と、その縁でゆっくり出たり引いたりする升（はじめて要るときに作る）。</summary>
        public ContainerVisual? Real { get; set; }
        public Shore? Shore { get; set; }
        /// <summary>色の縁のばらけ方。選ぶたびに替わる。</summary>
        public int Grain { get; set; } = Random.Shared.Next(1, 100000);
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
        public required SpriteVisual Grey { get; init; }
        public required SpriteVisual Foot { get; init; }
        public required CompositionVisualSurface Film { get; init; }
        /// <summary>写した絵と、その少し先を行く、升 1 つずつの色。</summary>
        public required SpriteVisual Show { get; init; }
        public required SpriteVisual Pixels { get; init; }
        /// <summary>狭い窓で窓いっぱいの 1 枚にするときの、絵の上と下の黒。絵が引くより先に消える。</summary>
        public required SpriteVisual Hem { get; init; }
        /// <summary>窓いっぱいに広がる 1 枚では、載せる物を絵に写さず、その上に置いて、色とは別に 1 度で替える（Apart）。丸の縁で、訳文と原文が混ざらないように。</summary>
        public required ContainerVisual Words { get; init; }
        public bool Apart { get; set; }
        /// <summary>使い回すたびに増える番号。</summary>
        public int Turn { get; set; }
        /// <summary>載せる物（選べる物ごとに 1 度だけ作る）と、いま載っている物。</summary>
        public Dictionary<int, Act?> Acts { get; } = [];
        public Act? Act { get; set; }
        /// <summary>どの物の姿か、文が訳文か、向かっている段。</summary>
        public int For { get; set; } = -1;
        public bool Told { get; set; }
        public float Goal { get; set; }
        /// <summary>水の輪に付いて広がるとき（Wet）の、升ごとの時刻と、広がる中心・広がってよい所。</summary>
        public required Water.Front Front { get; init; }
        public ColourTrail? Trail { get; set; }
        public bool Tracing { get; set; }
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
    readonly Canvas _films = new() { IsHitTestVisible = false };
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
    bool _parked;
    /// <summary>1 枚の絵から開いている途中か・その間に指された所（無ければ null）・何度目に開いたか。</summary>
    bool _opening;
    (int At, Point? Where)? _due;
    int _openings;
    bool LanguageColumns => _board == Board.Columns && _plan is { Rows: false };
    /// <summary>手が止まるまで、端まで広げるのを待つか（待つ間は、通った道だけに色が付く）。縦に並ぶ狭い窓では、段が低くて道が見えるほどの広さが無いので、待たない。</summary>
    bool WaitForRest => !Flows && _plan is { Rows: false } && (_board == Board.Columns || Cells.Way == "first");
    /// <summary>通った道から広がるときの、端まで広がる・引く長さ（ms）。区切りの中だけで済む所は、短く。</summary>
    (double Out, double Back) Trace => Stains ? (Wide ? 1500 : 800, 340) : Wide ? (460, 340) : (300, 220);
    /// <summary>_finger は指で触れている、_keyed はキーボードで指している。</summary>
    bool _open, _finger, _keyed;
    /// <summary>鍵を入れている間（指している所を変えない）。</summary>
    bool _held;
    Dress _dress = new("", false, 0.6f);
    Point _still;
    /// <summary>大きな字の、点の間。</summary>
    double _large = 1;

    public event Action<string>? Picked;
    /// <summary>指しただけでは原文と輪郭を残す。選んだ時にその形で隣へ順に訳を広げる。</summary>
    public bool SelectionOnly { get; init; }
    /// <summary>指しても押しても、色を窓いっぱいには広げない。指すと、文がその出し方で動いて見せる（訳文の出し方を選ぶ場面）。</summary>
    public bool Quiet { get; init; }
    /// <summary>いくつでも入れられる場面で、入れた・切った。</summary>
    public event Action<string, bool>? Toggled;
    public event Action? Closed;
    /// <summary>どれかを指して、名前が出た。</summary>
    public event Action? Named;
    /// <summary>名前の横に出す、いまの様子と、説明の代わりに出す言葉（どちらも、無ければ null）。</summary>
    public Func<string, (string? State, string? Told)>? Now { get; set; }
    /// <summary>API キーが要る物か（要らなければ null）、要るならまだ無いか。まだ無い物を押すか、錠の印を押すと、選ぶ代わりに Wanted が呼ばれる（場所は、印のすぐ下）。</summary>
    public Func<string, bool?>? Locked { get; set; }
    public event Action<string, KeyEntry.Spot>? Wanted;
    /// <summary>錠の印の、読み上げの名前（物の名前のあとに続ける）。</summary>
    public Func<string, string> Key { get; set; } = _ => "の API キーを入れる";
    /// <summary>窓の大きさが変わって、鍵を入れる場所が動いた。</summary>
    public event Action<KeyEntry.Spot>? Moved;

    /// <summary>make は、区切りに載せる物を作る（省けば、画面の文）。way は、翻訳エンジンの場面で、訳が出るまでの長さ。</summary>
    public Zones(StageSet set, Cells cells, IReadOnlyList<Choice> choices, Board board = Board.Quarters, bool many = false, Func<Choice, int, Act?>? make = null, Func<string, Route.Way>? way = null)
    {
        (_set, _cells, _board, _many) = (set, cells, board, many);
        _stain = new Stain(set, cells);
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
            _hits.Children.Add(zone.Hit);
        }
        _tips.Children.Add(_told);
        layers[1].Children.InsertAtBottom(_stain.All); // 選んでいる所の色の下（道の点が、その上に乗らないように）
        layers[2].Children.InsertAtTop(_seamHost);
        layers[2].Children.InsertAtTop(_dye); // 文のすぐ下
        for (var i = 0; i < _sheets.Length; i++) _sheetHost.Children.InsertAtTop((_sheets[i] = MakeSheet()).All);
        _head = _compositor.CreateSpriteVisual();
        _head.Brush = board == Board.Route ? Shade([0, 0.42f, 1], [0xF0, 0xC4, 0]) : Shade([0, 0.45f, 1], [0xE0, 0x9A, 0]);
        stack.Children.InsertAtTop(_head);

        var films = _films;
        foreach (var film in _sheets.Select(s => s.Front.Film).Append(_water.Rings)) films.Children.Add(film.Picture);
        foreach (var picture in _stain.Pictures) films.Children.Add(picture);
        var root = new Grid { Children = { films, host } };
        if (board == Board.Route) root.Children.Add(_route = new Route(set, way!));
        root.Children.Add(_marks);
        if (_route is not null) root.Children.Add(_route.Air);
        root.Children.Add(_tips);
        root.Children.Add(_hits);
        _hits.PointerExited += (_, _) => { if ((LanguageColumns || Stains) && !_keyed) Over(-1); };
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
        _flow.IsRepeating = false;
        _flow.Tick += (_, _) => Flood();
        SizeChanged += (_, _) =>
        {
            var held = _held ? _over : -1;
            foreach (var sheet in _sheets) Cut(sheet, 0);
            Fragments(1, 1);
            (_spread, _over, _held) = (false, -1, false);
            Put();
            if (held < 0) return;
            // 鍵を入れている間は、その区切りを指したままにする
            Over(held);
            Hold(_zones[held]);
            Moved?.Invoke(Below(_zones[held]));
        };
    }

    internal void Halt()
    {
        _wait.Stop();
        _flow.Stop();
    }

    Zone Make(Choice choice, int at)
    {
        var (dots, film, box, act) = (_compositor.CreateContainerVisual(), _compositor.CreateContainerVisual(), _compositor.CreateContainerVisual(), _board == Board.Route || choice.Draw is not null ? null : _make(choice, at));
        dots.Clip = _compositor.CreateInsetClip();
        box.Clip = _compositor.CreateInsetClip();
        var grain = _set.Brush(_set.Has("rest") ? "rest" : "grain"); // 文の後ろにも点が続く（はじめの画面と同じ）
        grain.BitmapInterpolationMode = CompositionBitmapInterpolationMode.Linear;
        var picture = Sprite(grain, _set.Screen);
        picture.Opacity = 0.74f; // 選んでいる所の色より、目立たない明るさ
        film.Children.InsertAtTop(picture);
        dots.Children.InsertAtTop(film);
        if (act is not null) box.Children.InsertAtTop(act.All);
        if (act is Words words) words.Slow = true;
        var zone = new Zone { Choice = choice, Dots = dots, DotsFilm = film, Foot = _compositor.CreateSpriteVisual(), Box = box, Act = act, Hit = Button(choice, at) };
        Reword(zone);
        return zone;
    }

    /// <summary>
    /// 区切りの文を、いまの姿に合わせる。訳文になって色が付くのは選んでいる所だけで、ほかは元の文のまま。
    /// 訳文の出し方を選ぶ場面でも、選んでいる所だけが、その出し方で訳文を見せる（Idle）。
    /// </summary>
    void Reword(Zone zone)
    {
        if (zone.Act is not Words words) return;
        words.Play(false);
        (words.Live, words.Told) = (zone.ShowsTranslation, zone.ShowsTranslation && (zone.Choice.Rest ?? true));
        words.Points = zone.On && zone.Choice is { Rest: { } usual, Pointed: { } pointed } ? (usual, pointed) : null;
        Lines(words, zone.Choice, 0);
        if (_dress.Shape.Length > 0) words.Wear(_dress); // 設定が届くまでは、まだ姿が決まらない
        if (_plan is not null) PlaceAct(zone);
    }

    bool Continuous => _board == Board.Quarters && _plan is { Rows: false };

    void PlaceAct(Zone zone)
    {
        if (zone.Act is Words words)
        {
            words.Continuous = Continuous;
            words.Films = _plan is { Rows: true } ? _films : null; // 段ごとに言葉が切れているので、塗りも段ごとに閉じる
            // 訳文の出し方は選択中の一文だけを動かす。背景では同じ一文の各区画へ順に訳を通す。
            if (Continuous && !SelectionOnly)
            {
                zone.Box.IsVisible = zone.On;
                zone.Box.Offset = default;
                zone.Box.Size = new Vector2((float)ActualWidth, (float)ActualHeight);
                words.Put(zone.At with { Origin = _plan!.Origin }, false);
                return;
            }
            zone.Box.IsVisible = true;
        }
        zone.Act?.Put(zone.At, false);
    }

    /// <summary>どこも指していない間は、選んでいる所だけが、その出し方をゆっくりくり返して見せる（訳文の出し方を選ぶ場面。指している間は、窓に広がった 1 枚が見せる）。</summary>
    void Idle(bool on)
    {
        if (on && _over >= 0) return; // 待っている間に指されたら、そちらが動いて見せている（止めない）
        if (_chosen >= 0 && _zones[_chosen].Act is Words words) words.Play(on && _open && _over < 0);
    }

    /// <summary>
    /// 画面の文が、指している物の出し方で動いて見せる（at が負なら、選んでいる物の出し方に戻す）。
    /// 横に並ぶ窓では、文は選んでいる物の 1 つだけ。縦に並ぶ狭い窓では、段ごとの文がそれぞれ動く。
    /// </summary>
    void Demonstrate(int at)
    {
        var of = Continuous && at < 0 ? _chosen : at;
        if (of < 0 || _zones[Continuous ? _chosen : of] is not { Act: Words words } || _zones[of].Choice is not { Rest: { } usual, Pointed: { } pointed }) return;
        words.Play(false);
        (words.Points, words.Slow, words.Told) = ((usual, pointed), at < 0, usual);
        words.Turn(usual ? 1 : 0, usual ? 0 : 1, 200);
        if (at >= 0) words.Play(true);
    }

    /// <summary>指したときに、はじめに見せるのは訳文か（指している間だけ、またはふだんだけでも訳文が出る物は、訳文から始める）。</summary>
    static bool Begins(Choice choice) => choice.Rest is not { } usual || usual || choice.Pointed == true;

    /// <summary>背景の形を選ぶ場面では、塗る範囲も囲んで見せる（塗ってある所では、訳文のじゃまをしない濃さで）。</summary>
    static void Lines(Act? act, Choice choice, double ms)
    {
        if (act is Words words) words.Edge(choice.Shape is null ? 0 : words.Live ? 0.5f : 0.38f, ms);
    }

    Sheet MakeSheet()
    {
        var now = _compositor.CreatePropertySet();
        foreach (var name in new[] { "X", "Y", "T" }) now.InsertScalar(name, 0);
        // 絵に写す物は、窓とは別の所で組み立てる（画面の拡大率の分だけ大きく写して、字をぼかさない）
        var (outer, stage) = (_compositor.CreateContainerVisual(), _compositor.CreateContainerVisual());
        var (ground, foot, picture) = (_compositor.CreateSpriteVisual(), _compositor.CreateSpriteVisual(), Sprite(_set.Brush("bare"), _set.Screen));
        ground.Brush = _compositor.CreateColorBrush(Neo.GroundColor);
        var grey = Sprite(_set.Grey(), _set.Screen);
        grey.Opacity = 0;
        foreach (var one in new Visual[] { ground, picture, grey, foot }) stage.Children.InsertAtTop(one);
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
        var words = _compositor.CreateContainerVisual();
        foreach (var one in new Visual[] { pixels, show, words, hem }) all.Children.InsertAtTop(one);
        var lit = _compositor.CreateExpressionAnimation("now.T < 0.5 ? 0 : 1");
        lit.SetReferenceParameter("now", now);
        all.StartAnimation("Opacity", lit);
        return new Sheet { Now = now, All = all, Stage = stage, Base = ground, Picture = picture, Grey = grey, Foot = foot, Film = film, Show = show, Words = words, Pixels = pixels, Hem = hem, Front = _water.Make() };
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
        hit.PointerEntered += (_, e) => { See(e.GetCurrentPoint(_hits).Position); Over(at, _seen); };
        hit.PointerMoved += (_, e) => { See(e.GetCurrentPoint(_hits).Position); Follow(at, _seen!.Value); };
        hit.PointerExited += (_, _) => { if (!LanguageColumns && !Stains && _over == at) Over(-1); }; // 横に並ぶ窓では、隣へ移っただけなら離れたことにしない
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
        if (_laid != (w, h, _plan.Zoom)) Still(); // 升の置き場所が変わる。設定が替わっただけなら、動いている色はそのまま続ける
        _laid = (w, h, _plan.Zoom);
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
            PlaceAct(zone);
            Canvas.SetLeft(zone.Hit, at.X);
            Canvas.SetTop(zone.Hit, at.Y);
            (zone.Hit.Width, zone.Hit.Height) = (at.Width, at.Height);
        }
        Perforate(w, h);
        foreach (var zone in _zones) Paint(zone);
        Marks();
        _route?.Lay(_plan.Origin, _plan.Zoom, new Vector2(w, h));
        Pool(Math.Max(0, _chosen));
        var (grid, _) = Whole();
        (_stain.All.Offset, _stain.All.Scale, _stain.All.IsVisible) = (new Vector3(grid, 0), new Vector3(_plan.Zoom, _plan.Zoom, 1), !_plan.Rows);
        Soak(-1);
    }

    (float, float, float) _laid;

    /// <summary>通った道の色と、列に宿る・列から落ちる色を、すぐに片付ける。</summary>
    void Still()
    {
        _stain.Clear();
        foreach (var one in _falls) one.Stop();
        foreach (var one in _swells) one.Stop();
        foreach (var zone in _zones) if (zone.Real is { } real) real.IsVisible = zone.On;
    }

    // ---- 選んだ形の色: 選んだ列の背景から、隣の列の塗る範囲へ流れて宿る ----

    readonly ContainerVisual _dye = Tilt.Compositor.CreateContainerVisual();
    readonly List<Weave> _cloth = [];
    /// <summary>いまの形の色。ほかは、消えていく途中か、空いている。</summary>
    Weave? _worn;
    (Vector2, float, string, int) _soaked;

    /// <summary>
    /// 選んでいる形の色を、選んでいる列の外の、塗る範囲に出す。from は選び直す前の列で、負ならすぐに出す。
    /// 選び直したときは、選んだ列の縁から左右へ同時に流れ、前の形の色を塗り替えていく。reached は、それぞれの列に色が届いたとき。
    /// </summary>
    async void Soak(int from, Action<int>? reached = null)
    {
        if (!SelectionOnly || _plan is null) return;
        if (!(_dye.IsVisible = Continuous && _chosen >= 0)) return;
        var at = _chosen;
        var (shape, now) = (_zones[at].Choice.Shape!, (_plan.Origin, _plan.Zoom, _zones[at].Choice.Shape!, at));
        if (from < 0 && _soaked == now) return;
        var (moved, had) = (_soaked != default && (_soaked.Item1, _soaked.Item2) != (_plan.Origin, _plan.Zoom), _soaked != default);
        _soaked = now;
        (_dye.Offset, _dye.Scale) = (new Vector3(_plan.Origin, 0), new Vector3(_plan.Zoom, _plan.Zoom, 1));
        var fresh = _cloth.Find(one => one != _worn && !one.All.IsVisible) ?? Make();
        fresh.All.IsVisible = true; // 読んでいる間に、ほかで使わない
        fresh.Blank();
        await fresh.Shape(shape);
        if (_soaked != now)
        {
            fresh.Hide();
            return;
        }
        // 選んだ列の縁は、升ごとにばらけて内へ引いている所がある。隣から続く色を、その下まで敷いておく（境目に穴があかない）
        var (left, right) = Edges(at);
        var under = _plan.Rows ? 0 : Math.Min((Rough * Edge(_zones[at]).Spill + 1) * _cells.Size, (right - left) * 0.4f);
        (left, right) = (left + under, right - under);
        fresh.From(left, right, 14, Flowed);
        if (from < 0 || !had || moved || !Motion.On || !_open)
        {
            foreach (var one in _cloth) if (one != fresh) one.Hide();
            (_worn = fresh).Show();
            for (var i = 0; i < _zones.Count; i++) reached?.Invoke(i);
            return;
        }
        _dye.Children.Remove(fresh.All);
        _dye.Children.InsertAtTop(fresh.All);
        // 列に色が満ち始めて、縁に届く頃に、隣へ流れ出す
        Motion.After(60, () =>
        {
            if (!_open || _soaked != now)
            {
                if (_worn != fresh) fresh.Hide();
                return;
            }
            var old = _worn;
            (_worn = fresh).Pour(false, () => { });
            // 前の色は、選び直した列の縁から同じ速さで消える。前に選んでいた列には、もともと敷いていない
            old?.From(left, right, 14, Flowed);
            old?.Pour(true, () => old.Hide());
            for (var i = 0; i < _zones.Count; i++)
            {
                if (i == at) continue;
                var (one, middle) = (i, Edges(i) is var e ? (e.Left + e.Right) / 2 : 0);
                Motion.After(fresh.Until(middle) * 1000, () => { if (_open && _soaked == now) reached?.Invoke(one); });
            }
        });

        Weave Make()
        {
            var made = new Weave(_set, true);
            _cloth.Add(made);
            foreach (var picture in made.Pictures) _films.Children.Add(picture);
            _dye.Children.InsertAtTop(made.All);
            return made;
        }
        (float Left, float Right) Edges(int i)
        {
            var place = _zones[i].At.At;
            float In(double x) => (float)((x - _plan!.Origin.X) / _plan.Zoom - _set.Part.X);
            return (In(place.X), In(place.Right));
        }
    }

    /// <summary>いちばん遠い列まで流れきる長さ（秒）。</summary>
    const float Flowed = 0.38f;

    /// <summary>選んだ列に色が満ちて、前の列の色が落ちる速さ。1 つの文を通して見せる所では、次々に見くらべるので速い。</summary>
    float Hurry => SelectionOnly ? 1.75f : 1;

    // ---- 通った道 ----

    /// <summary>窓に 1 枚だけの、矢印の通った道の色。区切りをまたいでも途切れず、離れたあとも広がって、点に固まりながら乾く。</summary>
    readonly Stain _stain;
    (Point At, long When)? _trod;

    /// <summary>道の色を、窓に 1 枚で見せるか（縦に並ぶ狭い窓は、段ごとに絵の寄り方が違うので、段の中だけで広げる）。</summary>
    bool Stains => Cells.Way == "first" && Motion.On && _plan is { Rows: false };

    /// <summary>1 枚に戻ったときの、点の格子の左上と升の大きさ。</summary>
    (Vector2 At, float Cell) Whole() => Grid(new Place(new Rect(0, 0, ActualWidth, ActualHeight), _plan!.Origin, _plan.Zoom));

    /// <summary>矢印が通った。</summary>
    void Tread(Point to)
    {
        var (grid, cell) = Whole();
        Vector2 Cell(Point p) => new(((float)p.X - grid.X) / cell - 0.5f, ((float)p.Y - grid.Y) / cell - 0.5f);
        var now = Environment.TickCount64;
        var from = _trod is { } last && now - last.When < 400 ? last.At : to;
        _trod = (to, now);
        _stain.Wet(Cell(from), Cell(to), 11);
    }

    /// <summary>広がっていた 1 枚を、同じ色のまま道の色に渡して、そこから乾かす。文は先に、元の文へ戻す。more は、一緒に乾かす、まわりの升。</summary>
    void Dry(Sheet sheet, float linger = 1.6f, Func<int, int, bool>? more = null)
    {
        if (sheet.Goal <= 0) return;
        if (sheet != _sheets[_top])
        {
            Cut(sheet, 0); // 上の 1 枚に隠れている
            return;
        }
        var (grid, cell) = Whole();
        _stain.Ebb((x, y) => sheet.Trail!.Covers(grid + new Vector2(x + 0.5f, y + 0.5f) * cell) || more?.Invoke(x, y) == true, new Vector2((float)sheet.Centre.X - grid.X, (float)sheet.Centre.Y - grid.Y) / cell, linger);
        sheet.Goal = 0;
        sheet.Act?.Play(false);
        // 下に置いてある文が同じなら、上の絵が外れて下の文が見えてから引く（先に引くと、同じ文が一度うすくなる）
        var same = sheet.Apart && Continuous && sheet.For == _chosen;
        Motion.Slide(sheet.Words, "Opacity", 0, 160, same ? 110 : 0);
        if (sheet.Apart) Fragments(1, same ? 1 : 220, same ? 0 : 60);
        var turn = sheet.Turn;
        Motion.After(60, () => { if (turn == sheet.Turn) sheet.Show.IsVisible = false; }); // 道の色が、確かに出てから外す
        Motion.After(same ? 300 : 200, () => { if (turn == sheet.Turn) Cut(sheet, 0); });
    }

    /// <summary>区切りごとの、元の文。窓いっぱいの 1 枚の文が出ている間は、隠す。</summary>
    void Fragments(float to, double ms, double delay = 0)
    {
        if (!_many) foreach (var zone in _zones) Boxes(zone, to, ms, delay);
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
        // 文の後ろは暗くしない（はじめの画面と同じ）。影は、文のすぐ下から
        if (_board is Board.Quarters or Board.Columns) tall = Math.Min(tall, (float)at.Height - place.Origin.Y - (float)(_set.En.Bottom + _set.En.Height * 0.3) * place.Zoom);
        var top = (float)at.Height - tall;
        var end = Math.Clamp((place.Origin.Y + _set.Frame.Bottom * place.Zoom - top) / tall, 0.4f, 1);
        foot.Brush = Shade([0, 0.35f * end, 0.75f * end, end, 1], [0, 0x68, 0xD4, 0xFF, 0xFF]);
        (foot.Offset, foot.Size) = (new Vector3((float)at.X, (float)at.Y + top, 0), new Vector2((float)at.Width, tall));

        // 絵の横の端が区切りの中に見える所は、端を闇に溶かす
        foot.Children.RemoveAll();
        const float soft = 110;
        var (left, right, wide) = (place.Origin.X + (float)_set.Screen.X * place.Zoom, place.Origin.X + (float)_set.Screen.Right * place.Zoom, (float)at.Width);
        if (left > 0.5f) Melt(0, left + soft, left, false);
        if (right < wide - 0.5f) Melt(right - soft, wide - right + soft, wide - right, true);

        void Melt(float x, float length, float shut, bool back)
        {
            var (side, dark) = (_compositor.CreateSpriteVisual(), Shade([0, shut / length, (shut + (length - shut) * 0.5f) / length, 1], [0xFF, 0xFF, 0x70, 0]));
            (dark.StartPoint, dark.EndPoint) = (new Vector2(back ? 1 : 0, 0), new Vector2(back ? 0 : 1, 0));
            (side.Brush, side.Offset, side.Size) = (dark, new Vector3(x, -top, 0), new Vector2(length, (float)at.Height));
            foot.Children.InsertAtTop(side);
        }
    }

    /// <summary>はじめて入ったときの短い説明（高さ tall）を出してよい高さ（窓の中の、上の縁）。題名の帯のすぐ下は、縦に並ぶ段では 1 段目の文にかかるので、その段の下の縁へ。low は、下の並び（この PC の中）のそば。</summary>
    public double Spare(double tall, bool low = false)
    {
        var rows = _plan is { Rows: true };
        if (_board == Board.Route) return !low ? 104 - tall / 2 : rows ? _zones[^1].At.At.Y + 10 : ActualHeight - 104 - tall / 2;
        return rows && _board is Board.Quarters or Board.Columns ? _zones[0].At.At.Bottom - tall - 8 : Head;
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
        var line = _set.En.Height * _plan!.Zoom;
        var over = _plan.Origin.Y + _set.En.Y * _plan.Zoom - line * 0.6;
        var under = over + line * 2.2;
        foreach (var zone in _zones)
        {
            var (at, (grid, cell)) = (zone.At.At, Grid(zone.At));
            var dot = Math.Max(1.5f, cell * 0.36f);
            float Snap(float from, double edge) => from + (MathF.Floor(((float)edge - from) / cell) + 0.5f) * cell - dot / 2;
            var (first, last) = (at.X <= 1 ? cell : 0, at.Y <= 1 ? cell : 0);
            if (at.Right < w - 1)
            {
                // 1 つの文が列を通して続く所では、字に重ねない（文の上と下に分けて置く）
                double[] ends = Continuous ? [at.Y, over, under, at.Bottom] : [at.Y, at.Bottom];
                for (var i = 0; i < ends.Length; i += 2)
                    Add(new Point(at.Right + 4, at.Y + at.Height / 2), new Vector2(0, cell), new Vector3(Snap(grid.X, at.Right), Snap(grid.Y, ends[i]) - (i == 0 ? last : 0), 0), new Vector2(dot, (float)(ends[i + 1] - ends[i]) + last * 2), faint);
            }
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
                var always = _board == Board.Route && (_plan!.Rows || !(zone.At.Up && _zones[other].At.Up));
                row.Opacity = always || zone.On == _zones[other].On ? 1 : 0; // 窓の大きさを変えている間に、消えているはずの列がちらつかないように
                _seams.Add((row, zone, _zones[other], always));
            }
        }
        // すぐ下の区切りの印が、上にあるか（翻訳エンジンの場面で、この PC の縁になる所だけ明るくする）
        bool Under(Zone zone) => Find(new Point(zone.At.At.X + zone.At.At.Width / 2, zone.At.At.Bottom + 4)) is >= 0 and var i && _zones[i].At.Up;
    }

    /// <summary>色が変わる境目には、点の区切りは要らない。fresh なら、無い所から順に浮かび上がる。</summary>
    void Seams(double delay = 0, bool fresh = false)
    {
        var i = 0;
        foreach (var (dots, a, b, always) in _seams)
        {
            if (fresh)
            {
                dots.StopAnimation("Opacity");
                dots.Opacity = 0;
            }
            Motion.Slide(dots, "Opacity", always || a.On == b.On ? 1 : 0, _open ? 240 : 1, delay + (fresh ? i++ * 45 : 0));
        }
    }

    /// <summary>選んでいる所だけ、点を元の色にする。縁は、升ごとにばらけて点へ続く（縦に並ぶ狭い窓では、升が大きくて隣の段の字にかかるので、段の四角で切る）。</summary>
    void Paint(Zone zone, Action? done = null)
    {
        if (!zone.On || _plan is null)
        {
            zone.Shore?.Run(false);
            if (zone.Dropped) return;
            if ((zone.Real?.IsVisible == true || Rising(zone) is not null) && Drop(zone)) return;
            if (zone.Real is { IsVisible: true } old && zone.Shore?.Faded is { } grey)
            {
                Motion.Slide(grey, "Opacity", 1, 160, even: true);
                Motion.Slide(old, "Opacity", 0, 240, 130, even: true);
                Motion.After(400, () => { if (!zone.On) old.IsVisible = false; });
            }
            return;
        }
        if (zone.Real is null)
        {
            _realHost.Children.InsertAtTop(zone.Real = _compositor.CreateContainerVisual());
            zone.Shore = new Shore(_set, _cells);
            _films.Children.Add(zone.Shore.Picture);
            zone.Real.Children.InsertAtTop(zone.Shore.All);
            zone.Real.Children.InsertAtTop(zone.Shore.Faded);
        }
        zone.Real.StopAnimation("Opacity");
        zone.Real.Opacity = 1;
        zone.Shore!.Faded.StopAnimation("Opacity");
        zone.Shore.Faded.Opacity = 0;
        zone.Dropped = false;
        zone.Real.IsVisible = Rising(zone) is null; // 広がっている間は、広がりきるまで待つ
        var (inside, spill) = Edge(zone);
        Fit(zone.Real, zone);
        zone.Shore.Lay(inside, spill, zone.Grain, Motion.On);
        if (Motion.On) Lap();
        if (done is not null) Motion.After(34, done); // 描いた形が画面に出てから
    }

    /// <summary>色の縁の波は、開いている間の、選んでいる所だけで動かす。</summary>
    void Lap()
    {
        foreach (var zone in _zones) zone.Shore?.Run(_open && zone.On && Motion.On);
    }

    /// <summary>その区切りの縁から、何升だけ内側か（外なら負）と、縁のばらつきの広さ。</summary>
    (Func<float, float, float> Inside, float Spill) Edge(Zone zone)
    {
        var (at, (grid, cell)) = (zone.At.At, Grid(zone.At));
        // 窓の縁に届いている側には、縁のばらつきを付けない
        const float beyond = 1000;
        var rows = _plan!.Rows;
        var left = rows || at.X <= 1 ? -beyond : (float)((at.X - grid.X) / cell);
        var top = rows || at.Y <= 1 ? -beyond : (float)((at.Y - grid.Y) / cell);
        var right = rows || at.Right >= ActualWidth - 1 ? beyond * 9 : (float)((at.Right - grid.X) / cell);
        var bottom = rows || at.Bottom >= ActualHeight - 1 ? beyond * 9 : (float)((at.Bottom - grid.Y) / cell);
        var spill = Spill(at);
        foreach (var next in Beside(zone))
        {
            // 隣も選ばれている側は、つながった 1 つの色。どちらの縁も内へ引いた所に穴があかないように、隣の中まで重ねる
            if (!next.On) continue;
            var over = Math.Min(Rough * (spill + Spill(next.At.At)) + 1, (float)next.At.At.Width / cell * 0.8f);
            if (next.At.At.X < at.X) left -= over;
            else right += over;
        }
        // 縁は、まっすぐではなく、選ぶたびに違う形にゆるくうねる
        var (grain, sway) = (zone.Grain, spill * 0.8f);
        return ((x, y) => Math.Min(Math.Min(x - left + sway * Cells.Wander(y, grain), right - x + sway * Cells.Wander(y, grain + 1)),
            Math.Min(y - top + sway * Cells.Wander(x, grain + 2), bottom - y + sway * Cells.Wander(x, grain + 3))), spill);

        float Spill(Rect box) => Math.Clamp((float)Math.Min(box.Width, box.Height) / cell * 0.12f, 1, 5.5f);
    }

    /// <summary>縁から内側へ、升が抜けうるいちばん深い所（縁のばらつきの広さに対する割合。うねりの 0.8 と、Cells.Odds が 1 になる深さ）。</summary>
    const float Rough = 1.43f;

    /// <summary>いくつでも入れられる場面で、横に接している区切り。</summary>
    IEnumerable<Zone> Beside(Zone zone) => !_many || _plan is not { Rows: false } ? [] : _zones.Where(one => one != zone
        && (Math.Abs(one.At.At.Right - zone.At.At.X) < 1 || Math.Abs(one.At.At.X - zone.At.At.Right) < 1)
        && one.At.At.Y < zone.At.At.Bottom - 1 && one.At.At.Bottom > zone.At.At.Y + 1);

    /// <summary>入れた・切った区切りの隣の縁を、つながり方に合わせて描き直す。</summary>
    void Join(Zone zone)
    {
        foreach (var next in Beside(zone)) if (next.On && next.Real?.IsVisible == true) Paint(next);
    }

    /// <summary>絵の画素の単位で描く入れ物を、その区切りの絵に合わせる。縦に並ぶ狭い窓では、段の四角で切る。</summary>
    void Fit(ContainerVisual film, Zone zone)
    {
        var at = zone.At.At;
        (film.Offset, film.Scale) = (new Vector3((float)at.X + zone.At.Origin.X, (float)at.Y + zone.At.Origin.Y, 0), new Vector3(zone.At.Zoom, zone.At.Zoom, 1));
        var (corner, zoom) = (zone.At.Origin / -zone.At.Zoom, zone.At.Zoom);
        film.Clip = _plan!.Rows ? _compositor.CreateRectangleClip(corner.X, corner.Y, corner.X + (float)at.Width / zoom, corner.Y + (float)at.Height / zoom) : null;
    }

    // ---- 列に宿る色と、列から落ちる色 ----

    readonly List<Fall> _falls = [];
    readonly List<Swell> _swells = [];
    long _turns;

    /// <summary>その区切りに、いま広がっている途中の色。</summary>
    Swell? Rising(Zone zone) => _swells.Find(one => one.Busy && one.For == zone);

    /// <summary>1 つしか選べない場面で、動きを切っていないとき。</summary>
    bool Flowing => !_many && _open && Motion.On && _plan is not null && ActualWidth >= 40;

    /// <summary>続けて選び直したときは、それぞれ別に動かす。多すぎるときは、いちばん古い物を使い回す。</summary>
    T Next<T>(List<T> all, int most, Func<T> make) where T : Ink
    {
        if (all.Find(one => !one.Busy) is { } free) return free;
        if (all.Count >= most) return all.MinBy(one => one.Began)!;
        var made = make();
        all.Add(made);
        foreach (var picture in made.Pictures) _films.Children.Add(picture);
        return made;
    }

    /// <summary>その区切りの四角を、升で。</summary>
    (int Left, int Top, int Right, int Bottom) Box(Zone zone)
    {
        var (at, (grid, cell)) = (zone.At.At, Grid(zone.At));
        int In(double v, float from, int most) => Math.Clamp((int)Math.Round((v - from) / cell), 0, most);
        return (In(at.X, grid.X, _cells.Across), In(at.Y, grid.Y, _cells.Rows), In(at.Right, grid.X, _cells.Across), In(at.Bottom, grid.Y, _cells.Rows));
    }

    /// <summary>その区切りの升と、窓に 1 枚の道の色の升との、ずれ。</summary>
    (int X, int Y) Shift(Zone zone)
    {
        var ((grid, cell), (whole, _)) = (Grid(zone.At), Whole());
        return ((int)MathF.Round((grid.X - whole.X) / cell), (int)MathF.Round((grid.Y - whole.Y) / cell));
    }

    /// <summary>選んだ区切りに残っている色を、列いっぱいまで広げる。先に Paint を呼ぶと、広がりきる前の姿が見えない。</summary>
    void Swelling(Zone zone)
    {
        if (!Flowing || Rising(zone) is not null || zone.Real?.IsVisible == true) return;
        var (swell, (inside, spill), (grid, cell)) = (Next(_swells, 4, () => new Swell(_set, _cells)), Edge(zone), Grid(zone.At));
        var (dx, dy) = Shift(zone);
        var falls = _falls.Where(one => one.Busy && (one.For == zone || !_plan!.Rows && one.For is Zone { } other && Vector2.Distance(Grid(other.At).At, grid) < 1)).ToArray();
        var cloths = Continuous && _dye.IsVisible ? _cloth.Where(one => one.All.IsVisible).ToArray() : [];
        float Have(int x, int y)
        {
            var most = _plan!.Rows ? 0 : _stain.At(x + dx, y + dy);
            foreach (var one in falls) most = Math.Max(most, one.At(x, y));
            foreach (var one in cloths) most = Math.Max(most, one.At((float)(_set.Screen.X + (x + 0.5f) * _cells.Size - _set.Part.X), (float)(_set.Screen.Y + (y + 0.5f) * _cells.Size - _set.Part.Y)));
            if (_plan!.Rows && zone.Act is Words words) most = Math.Max(most, words.At(_set.Screen.X + (x + 0.5) * _cells.Size, _set.Screen.Y + (y + 0.5) * _cells.Size));
            return most;
        }
        // 色が残っていなければ、矢印の所から（キーで選んだときは、印の所から）
        var from = _still != default && !_keyed && zone.At.At.Contains(_still) ? _still : new Point(zone.Mark.X + (zone.Sign?.Wide ?? 0) / 2, zone.Mark.Y + (zone.Sign?.Tall ?? 0) / 2);
        Fit(swell.All, zone);
        Above(swell.All);
        swell.Rate = Hurry;
        swell.Start(zone, Box(zone), inside, spill, zone.Grain, Have, new Vector2(((float)from.X - grid.X) / cell, ((float)from.Y - grid.Y) / cell), ++_turns, () => { if (zone.On && zone.Real is { } real) real.IsVisible = true; });
    }

    void Above(Visual one)
    {
        if (one.Parent is not null) _realHost.Children.Remove(one);
        _realHost.Children.InsertAtTop(one);
    }

    /// <summary>選び直した前の所の色を、いま見えている姿から、下へ落とす。</summary>
    bool Drop(Zone zone)
    {
        if (!Flowing) return false;
        var (fall, rising) = (Next(_falls, 5, () => new Fall(_set, _cells)), Rising(zone));
        Fit(fall.All, zone);
        Above(fall.All);
        // いま選んでいる所の色は、落ちる色より上に
        if (_chosen >= 0)
        {
            if (_zones[_chosen].Real is { } real) Above(real);
            if (Rising(_zones[_chosen]) is { } swell) Above(swell.All);
        }
        // 指していたときの色が下に残っていたら、一緒に落とす
        var ((dx, dy), box) = (Shift(zone), Box(zone));
        var trod = !_plan!.Rows;
        fall.Rate = Hurry;
        fall.Start(zone, box, (x, y) => Math.Max(trod && x >= box.Left - 1 && x <= box.Right && y >= box.Top - 1 && y <= box.Bottom ? _stain.At(x + dx, y + dy) : 0, rising?.At(x, y) ?? zone.Shore?.At(x, y) ?? 0), trod, ++_turns);
        // 落ちる絵が確かに出てから、同じ色の、元の絵を外す
        zone.Dropped = true;
        Motion.After(50, () =>
        {
            if (rising?.For == zone) rising.Stop();
            if (zone.On) return;
            if (trod)
            {
                _stain.Give(box.Left + dx - 1, box.Top + dy - 1, box.Right + dx + 1, box.Bottom + dy + 1);
                _stain.Loosen(box.Left + dx - 1, box.Right + dx + 1);
            }
            if (zone.Real is { } old) old.IsVisible = false;
            zone.Dropped = false;
        });
        return true;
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
        sheet.Turn++;
        sheet.Show.IsVisible = true;
        sheet.Apart = whole && Stains;
        if (sheet.Act?.All is { } old) old.Parent?.Children.Remove(old);
        (sheet.Act = act)?.All.Parent?.Children.Remove(act!.All);
        if (act is not null) Host(sheet).InsertAtTop(act.All);
        sheet.Words.StopAnimation("Opacity");
        sheet.Words.Opacity = 0;
        if (act is Speech fresh)
        {
            fresh.All.StopAnimation("Opacity");
            fresh.All.Opacity = 1;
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
        foreach (var side in new[] { "TopInset", "BottomInset" }) clip.StopAnimation(side);
        (clip.LeftInset, clip.TopInset, clip.RightInset, clip.BottomInset) = ((float)place.At.X, (float)place.At.Y, size.X - (float)place.At.Right, size.Y - (float)place.At.Bottom);
        sheet.Picture.Scale = new Vector3(place.Zoom, place.Zoom, 1);
        sheet.Picture.Offset = corner + new Vector3((float)_set.Screen.X, (float)_set.Screen.Y, 0) * place.Zoom;
        (sheet.Grey.Offset, sheet.Grey.Scale) = (sheet.Picture.Offset, sheet.Picture.Scale);
        // 載せる物は、区切りの中の位置で置かれる。窓の中の位置に直してから写す
        sheet.Act?.Put(place with { Origin = new Vector2(corner.X, corner.Y) }, whole);
        Lines(sheet.Act, _zones[at].Choice, 0);
        Feet(sheet.Foot, place, size.Y);
        sheet.Foot.StopAnimation("Opacity");
        sheet.Foot.Opacity = whole && _plan!.Rows ? 0 : 1;
        if (sheet.Hem.IsVisible = whole && _plan!.Rows) Seal(sheet.Hem, size.X, size.Y);

        var (grid, cell) = Grid(place);
        sheet.Tracing = Cells.Way == "first" && Motion.On;
        if (sheet.Tracing)
        {
            sheet.Wet = false;
            sheet.Pixels.IsVisible = false;
            sheet.Trail ??= new ColourTrail(sheet.Front.Film) { Gone = () => { if (sheet.Goal <= 0) Cut(sheet, 0); } };
            ((CompositionMaskBrush)sheet.Show.Brush).Mask = sheet.Trail.Lay(size, grid, cell, place.At);
            return sheet;
        }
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

    /// <summary>縦に並ぶ狭い窓では、1 枚の絵の上と下に余白がある。余白を一度に外す・かぶせる代わりに、絵の側へ畳む・絵の側から広げる。</summary>
    void Roll(Sheet sheet, bool away, double ms)
    {
        if (_plan is not { Rows: true } || !Motion.On) return;
        var clip = (InsetClip)sheet.All.Clip;
        foreach (var (side, room) in new[] { ("TopInset", _plan.Origin.Y + _set.Screen.Y * _plan.Zoom), ("BottomInset", ActualHeight - _plan.Origin.Y - _set.Screen.Bottom * _plan.Zoom) })
        {
            clip.StopAnimation(side);
            var far = (float)Math.Max(0, room);
            if (side == "TopInset") clip.TopInset = away ? 0 : far;
            else clip.BottomInset = away ? 0 : far;
            Motion.Slide(clip, side, away ? far : 0, ms);
        }
    }

    static VisualCollection Host(Sheet sheet) => (sheet.Apart ? sheet.Words : sheet.Stage).Children;

    void Wear(Sheet sheet)
    {
        if (sheet.Act is Words words) words.Told = sheet.Told;
        sheet.Act?.Wear(_dress);
    }

    /// <summary>水面のように広がるか（Windows で動きを切っていたら、ぱっと替える）。</summary>
    static bool Flows => Cells.Way == "water" && Motion.On;

    void Cut(Sheet sheet, float to)
    {
        sheet.Grey.StopAnimation("Opacity");
        sheet.Grey.Opacity = 0;
        sheet.Now.StopAnimation("T");
        sheet.Now.InsertScalar("T", sheet.Goal = to);
        if (sheet.Wet) _water.Cut(sheet.Front, to > 0);
        if (sheet.Tracing) sheet.Trail!.Cut(to > 0);
        if (sheet.Apart)
        {
            sheet.Words.StopAnimation("Opacity");
            sheet.Words.Opacity = to > 0 ? 1 : 0;
            if (to > 0) Fragments(0, 1);
        }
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
        if (to <= Near && sheet.Act is Words words) words.Halt();
        else sheet.Act?.Play(to > Near); // まわりだけに出ている間は、まだ動かさない
        if (sheet.Tracing)
        {
            // 引くときは、色が先に抜けて灰色になり、点に戻る
            Motion.Slide(sheet.Grey, "Opacity", to == 0 ? 1 : 0, to == 0 ? ms * 0.46 : 120, even: to == 0);
            if (ms <= 0) { Cut(sheet, to); return 0; }
            if (to > 0) sheet.Now.InsertScalar("T", to); // 引くときは、消えきってから 0 にする（先に 0 にすると、途中で絵ごと消える）
            sheet.Trail!.Start(sheet.Centre, to == Cells.Last, to == 0, ms);
            if (sheet.Apart)
            {
                // 色が広がり始めてから、文が 1 度で替わる
                var (wait, fade) = (Math.Min(260, ms * 0.17), Math.Min(300, ms * 0.6));
                Motion.Slide(sheet.Words, "Opacity", 1, fade, wait);
                Fragments(0, fade * 0.7, wait);
            }
            return ms;
        }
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
                    AutomationProperties.SetName(zone.Unlock, zone.Choice.Name + Key(zone.Choice.Id));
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
        _told.Hide();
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
        _told.Hide(false);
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
        if (_over < 0 || !_open || _held || _plan is null || !Carries(_zones[_over])) return;
        if (Now?.Invoke(_zones[_over].Choice.Id).State is var state && state == _told.Value) return;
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
            Fade.To(zone.Spot, !_open || i == _over && Carries(zone) && _told.Telling && zone.Covered ? 0 : i == _over || zone.On ? 1 : _spread ? 0.45 : shut ? 1 : _many ? 0.55 : 0.75, 160);
            if (zone.Choice.Draw is null) continue;
            // どれも同じ粗さの点のまま小さくして、真ん中の高さをそろえる。右の端の物は、閉じる印の分だけ左へ
            var (at, sign, small) = (zone.At.At, zone.Sign!, 40 / (_large * Sign.DoorKo.Length));
            var free = at.Right > ActualWidth - 2 ? at.Width - 60 : at.Width;
            ElementCompositionPreview.SetIsTranslationEnabled(zone.Spot, true);
            var spot = ElementCompositionPreview.GetElementVisual(zone.Spot);
            var (x, y, size) = _parked && LanguageColumns ? (at.X + (free - sign.Wide * small) / 2 - zone.Mark.X, at.Bottom - 44 - sign.Tall * small / 2 - zone.Mark.Y, small) : (0, 0, 1);
            if (zone.Destination == (x, y, size)) continue;
            zone.Destination = (x, y, size);
            foreach (var (name, to) in new[] { ("Translation.X", x), ("Translation.Y", y), ("Scale.X", size), ("Scale.Y", size) }) Motion.Slide(spot, name, (float)to, 260);
        }
    }

    void Wait()
    {
        _wait.Stop();
        _wait.Start();
    }

    /// <summary>名前の札は 1 枚だけで、指している物の間を移っていく。_named は、いまその札が指している物。</summary>
    readonly Pop _told = new();
    Zone? _named;

    bool Carries(Zone zone) => _named == zone && _told.Shown;

    /// <summary>名前を浮かび上がらせる: 小さな印では、横に並ぶ窓なら印の上に（説明は、印の所に開く）、縦に並ぶ狭い窓なら印の右に。点の字の名前では、下の段なら印の上、上の段なら印の下に。</summary>
    void Name(int over)
    {
        var (zone, rows) = (_zones[over], _plan!.Rows);
        var (told, word) = (_told, zone.Choice.Word is not null || zone.Choice.Draw is not null && !rows);
        var (state, instead) = Now?.Invoke(zone.Choice.Id) ?? (null, null);
        var (big, beside) = (rows ? 19 : word ? 22 : 25, rows && zone.Choice.Draw is null && !word && !_many);
        _named = zone;
        if (told.Turn(zone.Choice.Name, state, instead ?? zone.Choice.Told, big, beside: beside)) PutTip(zone, true, 240); // もう出ているので、閉じずに滑って、この物の札になる
        else
        {
            told.Hide(false);
            told.Set(zone.Choice.Name, state, instead ?? zone.Choice.Told, big, beside: beside);
            PutTip(zone, false);
            told.Show(From(zone), rise: zone.At.Up ? -9 : 9);
        }
        Named?.Invoke();
    }

    /// <summary>ポップアップの場所を決める（glide は、出ている物を滑らせる）。印と、載せた物と、矢印の上には重ねない。</summary>
    void PutTip(Zone zone, bool glide, double ms = 0)
    {
        var rows = _plan!.Rows;
        var (told, sign, word) = (_told, zone.Sign!, zone.Choice.Word is not null || zone.Choice.Draw is not null && !rows);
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
            if (right + told.Width <= ActualWidth - (y + told.Height > ActualHeight - 60 ? 64 : 12)) x = right;
            else if (left >= (beside ? zone.Mark.X + sign.Wide + 8 : 12)) x = left;
            else if (beside)
            {
                // 段の中では、すぐ上に文がある。下にも入らなければ、動かさない
                if (_still.Y + 28 + told.Height <= Math.Min(zone.At.At.Bottom + 16, ActualHeight - 8)) y = _still.Y + 28;
            }
            else y = above >= Head + 4 ? above : _still.Y + 28;
        }
        zone.Covered = !beside && x < zone.Mark.X + sign.Wide && y < zone.Mark.Y + sign.Tall && y + told.Height > zone.Mark.Y;
        var to = new Point(Math.Round(x), Math.Round(y));
        if (glide && ms == 0 && to == zone.Tip) return;
        zone.Tip = to;
        told.Move(new Vector2((float)to.X, (float)to.Y), glide, ms);
    }

    /// <summary>印の点の場所（ポップアップの中の位置）。</summary>
    static IReadOnlyList<Point> From(Zone zone) => [.. zone.Sign!.Dots.Select(p => new Point(p.X + zone.Mark.X - zone.Tip.X, p.Y + zone.Mark.Y - zone.Tip.Y))];

    /// <summary>少し待った: 短い説明が開き、絵は窓いっぱいに広がる。</summary>
    void Tell()
    {
        if (_over < 0 || !_open) return;
        if (!Carries(_zones[_over])) Name(_over);
        else PutTip(_zones[_over], true); // 名前が出たあとに、矢印が上に乗っていれば、よける
        _told.Tell(From(_zones[_over]));
        Spots();
    }

    // ---- 指す ----

    /// <summary>矢印が最後にいた所。</summary>
    Point? _seen;

    /// <summary>矢印が本当に動いたら、キーボードで指していたことは終わり（中身の側が動いただけの知らせでは、変えない）。</summary>
    void See(Point at)
    {
        if (_keyed && _seen is { } last && Math.Abs(at.X - last.X) + Math.Abs(at.Y - last.Y) > 3) _keyed = false;
        _seen = at;
    }

    void Over(int at, Point? where = null)
    {
        if (_opening)
        {
            _due = at < 0 ? null : (at, where); // 押して入ったときは、矢印がもう区切りの上にある。開き終わってから、改めて指したことにする
            return;
        }
        if (_held || _over == at || at >= 0 && !_open) return;
        var current = _sheets[_top];
        var across = LanguageColumns && !Flows && at >= 0 && _over >= 0 &&
            current.For == _over && current.Act is Speech && current.Goal > 0;
        if (_over >= 0)
        {
            var previous = _zones[_over];
            previous.Act?.Play(false);
            if (SelectionOnly && !Continuous)
            {
                Lines(previous.Act, previous.Choice, 180);
                (previous.Act as Words)?.Outline(null);
            }
            if (Quiet && !Continuous && previous.Act is Words shown)
            {
                shown.Slow = true;
                Reword(previous);
            }
        }
        _over = at;
        // 説明は先に閉じる。名前の札は、隣の物へ移るなら閉じない（どこも指さなくなって、少したったら閉じる）
        var kept = _told.Shown;
        _told.Hush(90);
        if (at < 0) Motion.After(120, () => { if (_over < 0 && _open) _told.Hide(); });
        _wait.Interval = TimeSpan.FromMilliseconds(kept ? 290 : 360);
        _wait.Stop();
        _flow.Stop();
        Run(at < 0 ? _chosen : at, at < 0 ? 900 : 160);
        if (at < 0)
        {
            if (SelectionOnly && Continuous) Outline(null);
            if (Quiet) Demonstrate(-1);
            Settle();
            Spots();
            Motion.After(900, () => Idle(true));
            return;
        }
        Idle(false);
        _still = where ?? default;
        if (_keyed) Name(at);
        else Motion.After(kept ? 60 : 120, () => { if (_over == at && _open && !_held && !Carries(_zones[at])) Name(at); }); // 通り過ぎるだけでは、出さない
        if (SelectionOnly)
        {
            if (Continuous) Outline(_zones[at].Choice.Shape);
            else if (_zones[at].Act is Words words)
            {
                // 段の文は、選んである形で塗られている。指した所にだけ、その形の囲みを重ねて見せる
                words.Outline(_zones[at].Choice.Shape);
                if (_zones[at].Choice.Shape is { } own) foreach (var one in _zones) (one.Act as Words)?.Prepare(own);
            }
            if (Stains) Tread(where ?? Middle(at));
            Spots();
            Wait();
            return;
        }
        if (Quiet)
        {
            Demonstrate(at);
            if (Stains) Tread(where ?? Middle(at));
            Spots();
            Wait();
            return;
        }
        if (_zones[at].Act is not Words) _zones[at].Act?.Play(true); // 画面の文は、広がった 1 枚のほうが動いて見せる
        if (across)
        {
            // 隣の言語も下絵は同じ。広がりと光の中心はそのままに、読む文だけ替える。
            current.Act!.Play(false);
            Host(current).Remove(current.Act.All);
            if (!current.Acts.TryGetValue(at, out var next))
                current.Acts[at] = next = _make(_zones[at].Choice, at);
            current.For = at;
            current.Act = next!;
            Host(current).InsertAtTop(next!.All);
            next.Put(new Place(new Rect(0, 0, ActualWidth, ActualHeight), _plan!.Origin, _plan.Zoom), true);
            next.Play(_spread);
            _aim = where ?? Middle(at);
            if (Tracking(current)) Frames.Run(TrackCentre);
        }
        else if (Flows)
        {
            if (!_many)
                foreach (var sheet in _sheets)
                {
                    if (!sheet.Wet || sheet.For == at || sheet.Goal != Cells.Last) continue;
                    _water.Halt(sheet.Front); // 通り過ぎた物の色は、もう広がらない
                    if (sheet.Act is Speech old) Motion.Slide(old.All, "Opacity", 0, 160); // 読む言語の場面は、物ごとに文が違う。前の文が、次の文と混ざって見えないように
                }
            if (_plan!.Rows) Pool(at);
            Drip(where ?? Middle(at), 1.4f, 3.2f, 0.2f);
        }
        else if (_spread) Spread(where); // もう窓いっぱいに見せているので、そのまま次の物へ
        else if (Stains) Dry(_sheets[_top]); // 通っている間は、道に色が付くだけ。手が止まったら、そこから広がって、文が替わる
        else
        {
            Shrink(_sheets[_top]);
            // 色が付いている所は、指しても姿が変わらない（指すと変わる設定を除く）
            if (LanguageColumns || !_zones[at].On || _zones[at].Choice.Pointed is not null)
            {
                var sheet = Take(at, Wide, Begins(_zones[at].Choice));
                Centre(sheet, _aim = where ?? Middle(at));
                Grow(sheet, Near, Cells.Pace.Near);
            }
        }
        if (Stains) Tread(where ?? Middle(at));
        // 手が動いている間は道だけを延ばす。説明を少し先に出し、ひと呼吸おいて広げる。
        if (!_many && (Flows || !_spread))
        {
            _flow.Interval = TimeSpan.FromMilliseconds(WaitForRest ? Stains ? 520 : 240 : Flows || _plan!.Rows ? 110 : 160);
            _flow.Start();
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
        if (Stains && sheet.Goal != Cells.Last) Tread(where);
        if (Flows) Stir(where);
        else if (sheet.For == at && Tracking(sheet))
        {
            _aim = where;
            if (Motion.On) Frames.Run(TrackCentre);
            else Centre(sheet, where);
        }
        if (Math.Abs(where.X - _still.X) + Math.Abs(where.Y - _still.Y) < 12) return;
        _still = where;
        if (WaitForRest && _flow.IsRunning)
        {
            _flow.Stop();
            _flow.Start();
        }
        if (!_told.Telling) Wait(); // 動かしている間は、まだ説明を出さない
    }

    Point _aim;

    static bool Tracking(Sheet sheet) => sheet.Goal == Near ||
        sheet.Tracing && sheet.Trail!.Spreading;

    /// <summary>広がりきるまで、画面が更新されるたびに、いまの矢印の位置へ寄せる。</summary>
    bool TrackCentre(float seconds)
    {
        var sheet = _sheets[_top];
        if (!_open || _held || _over < 0 || sheet.For != _over || !Tracking(sheet) || sheet.Wet) return false;
        var dx = _aim.X - sheet.Centre.X;
        var dy = _aim.Y - sheet.Centre.Y;
        var moving = dx * dx + dy * dy > 0.25;
        var k = 1 - Math.Exp(-seconds / 0.045);
        var next = moving ? new Point(sheet.Centre.X + dx * k, sheet.Centre.Y + dy * k) : _aim;
        if (sheet.Tracing) sheet.Trail!.Stroke(sheet.Centre, next);
        Centre(sheet, next);
        return moving;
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
        if (_over < 0 || !_open || _held || _many || SelectionOnly || Quiet) return;
        Spread(null);
        if (LanguageColumns) _parked = true;
        Spots();
    }

    /// <summary>指している物の姿を、端まで広げる（横に並ぶ窓では窓いっぱい、縦に並ぶ狭い窓ではその段いっぱい）。</summary>
    void Spread(Point? from)
    {
        var (sheet, swap) = (_sheets[_top], _spread);
        if (Flows && sheet.For == _over && sheet.Goal == Cells.Last)
        {
            if (sheet.Front.Halted) _water.Flow(sheet.Front, _drip, sheet.Within, false); // 途中で止めてあったら、続きから
            if (sheet.Act is Speech again) Motion.Slide(again.All, "Opacity", 1, 160);
            _spread = Wide;
            return;
        }
        if (sheet.For != _over || sheet.Goal <= 0)
        {
            sheet = Take(_over, Wide, Begins(_zones[_over].Choice));
            Centre(sheet, from ?? (Flows ? _drip : _still != default ? _still : Middle(_over)));
        }
        Grow(sheet, Cells.Last, sheet.Wet ? double.PositiveInfinity : swap ? Cells.Pace.Swap : sheet.Tracing ? Trace.Out : Cells.Pace.Wide);
        _spread = Wide;
    }

    void Shrink(Sheet sheet)
    {
        if (sheet.Tracing && Stains) Dry(sheet);
        else if (sheet.Goal > 0) Grow(sheet, 0, sheet.Tracing ? Trace.Back : sheet.Goal > Near ? Cells.Pace.Wide * 0.72 : Cells.Pace.Near * 1.3);
    }

    /// <summary>指が離れた: 元の色が引いて、点に戻る。</summary>
    void Settle()
    {
        _flow.Stop();
        foreach (var sheet in _sheets)
        {
            if (sheet.Wet && _drip != default) Centre(sheet, _drip); // 水面のときは、最後に矢印があった所へ引く
            else if (_spread && sheet != _sheets[_top] && !sheet.Tracing) Cut(sheet, 0);
            Shrink(sheet);
        }
        _spread = false;
    }

    /// <summary>本当に、いま窓を訳しているか（文が行って戻る場面だけで使う）。訳していない間は、エンジンを指すまで、文は止まったまま。</summary>
    public bool Busy
    {
        get => _busy;
        set
        {
            if (_busy == value) return;
            _busy = value;
            if (_over < 0 && !_held) Run(_chosen, 200);
        }
    }

    bool _busy;

    /// <summary>文が、その翻訳エンジンまで行って戻ってくる。</summary>
    void Run(int at, double delay)
    {
        if (_route is null || at < 0 || !_open || _plan is null) return;
        if (_over < 0 && !_busy)
        {
            _route.Rest(Told);
            return;
        }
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
            if (Now?.Invoke(zone.Choice.Id).State is { } state && Carries(zone)) _told.Restate(state);
            return;
        }
        if (Locked?.Invoke(zone.Choice.Id) == true)
        {
            if (_chosen >= 0) _zones[_chosen].Hit.IsChecked = true;
            Want(zone);
            return;
        }
        // 一つだけ選ぶ場面では、その場で何度でも選び直せる。選択中の物を押すと戻る。
        if (at == _chosen)
        {
            Closed?.Invoke();
            return;
        }
        var before = _chosen;
        Pick(at);
        if (SelectionOnly) SpreadChoice(at, before);
        Picked?.Invoke(zone.Choice.Id);
        if (Quiet && _over == at) Demonstrate(at);
        _decided = at;
        foreach (var one in zone.Sign?.Lit ?? []) Fade.To(one, 1, 80);
        if (_finger)
        {
            _over = at;
            Run(at, 160);
            Tell();
        }
        if (_over == at && _flow.IsRunning)
        {
            _flow.Stop();
            Flood();
        }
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
            Join(zone);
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
            Motion.After(ms * 0.6, () => { if (zone.On) Join(zone); }); // 広がる色が境目を越える頃に、隣の縁もつなぐ
        }
        else
        {
            Cut(sheet, Cells.Last);
            if (Stains)
            {
                if (zone.Real is { } real) real.IsVisible = false;
                // 隣の縁が引いた分も、同じ色のまま一緒に乾かす
                var held = Beside(zone).Where(one => one.On && one.Shore is not null).Select(one => (Shift(one), Was: one.Shore!.Now())).ToArray();
                Join(zone);
                Dry(sheet, 0.6f, (x, y) => held.Any(one => one.Was(x - one.Item1.X, y - one.Item1.Y))); // 切ったことが、すぐ見て分かるように
                return;
            }
            Join(zone);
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

    int _previewTurn;

    void ResetPreview()
    {
        _previewTurn++;
        foreach (var zone in _zones)
        {
            if (zone.Act is not Words { PreviewShape: not null } words) continue;
            words.PreviewShape = null;
            Reword(zone);
        }
    }

    /// <summary>1 つの文を通して見せる所: 指した形の輪郭だけを、文のまわりに出す（訳と塗りが替わるのは、選んだとき）。</summary>
    void Outline(string? shape)
    {
        foreach (var zone in _zones) (zone.Act as Words)?.Outline(shape);
    }

    /// <summary>選んだ形を、隣の列へ通す: 横に並ぶ窓では、流れてきた色が届いた列から。縦に並ぶ狭い窓では、近い段から順に。</summary>
    void SpreadChoice(int at, int from)
    {
        var turn = ++_previewTurn;
        var shape = _zones[at].Choice.Shape;
        if (Continuous)
        {
            Soak(Math.Max(0, from), Wear);
            return;
        }
        // 縦に並ぶ段では、選んだ段の縁から、隣の段へ。遠い段は、手前の段を流れているうちに続く
        for (var i = 0; i < _zones.Count; i++)
        {
            var one = i;
            if (i != at) Motion.After(Math.Abs(i - at) * 70, () => Wear(one));
        }

        void Wear(int i)
        {
            if (i == at || !_open || turn != _previewTurn || at != _chosen || _zones[i].Act is not Words words) return;
            var told = words.Told && words.PreviewShape is not null;
            words.PreviewShape = shape;
            if (!Continuous) words.Pouring = (i > at, 0.28f);
            Reword(_zones[i]);
            if (!told) words.RevealTranslation();
        }
    }

    void Pick(int at)
    {
        _zones[at].Hit.IsChecked = true;
        if (at == _chosen) return;
        var last = _chosen;
        // 文は訳のまま、色だけが塗り替わっていく
        if (SelectionOnly && last >= 0 && _zones[last].Act is Words old) old.PreviewShape = _zones[last].Choice.Shape;
        _chosen = at;
        if (_zones[at].Act is Words now) now.PreviewShape = null;
        if (last >= 0)
        {
            _zones[last].On = false;
            Light(_zones[last]);
            Reword(_zones[last]);
        }
        _zones[at].On = true;
        if (Rising(_zones[at]) is null) _zones[at].Grain = Random.Shared.Next(1, 100000);
        Light(_zones[at]);
        Swelling(_zones[at]);
        // 前の区切りの色は、次の色が出てから落とす（先に落とすと、どこにも色の無い間ができる）
        Paint(_zones[at], () => { if (last >= 0 && !_zones[last].On) Paint(_zones[last]); });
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

    /// <summary>キーボードで使っているか。</summary>
    public bool Keyboard => _zones.Any(z => z.Hit.FocusState == FocusState.Keyboard);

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
        if (SelectionOnly) ResetPreview();
        _wait.Stop();
        _flow.Stop();
        _drip = default;
        _told.Hide(false);
        foreach (var one in _zones)
        {
            Fade.To(one.Spot, 0, 1);
            if (_many) Boxes(one, 0, 1);
        }
        (_over, _spread, _still) = (-1, false, default);
        _parked = false;
        Still();
        Put();
        _route?.Rest(Told);
        var at = Math.Max(0, _chosen);
        var single = SelectionOnly && _plan is { Rows: false }; // 狭い窓では、ほかの場面と同じく 1 枚の絵から開く
        var sheet = single ? _sheets[_top] : Take(at, true, true, true);
        if (SelectionOnly && _chosen >= 0)
        {
            foreach (var zone in _zones)
            {
                if (zone.On || zone.Act is not Words words) continue;
                words.PreviewShape = _zones[_chosen].Choice.Shape;
                Reword(zone);
            }
        }
        if (single)
        {
            Cut(sheet, 0);
            Fragments(1, 1);
            _trod = null;
        }
        else
        {
            Centre(sheet, Middle(at));
            Cut(sheet, Cells.Last);
            if (Continuous) Fragments(1, 1); // 1 枚の文と同じ文なので、先に出しておく（消えてから出直すと、同じ文が一度またたく）
        }
        foreach (var other in _sheets) if (other != sheet) Cut(other, 0);
        var pace = Cells.Pace.Wide;
        var turn = ++_openings;
        (_opening, _due) = (delay > 0 && Motion.On, null);
        _dim.StopAnimation("Opacity");
        _dim.Opacity = delay > 0 ? 0 : 1;
        if (delay > 0) Motion.Slide(_dim, "Opacity", 1, 120, delay + 60); // 絵が載りきってから（先に暗くすると、入れ替わるコマだけ暗く沈む）
        _whole.StopAnimation("Opacity");
        _whole.Opacity = 0;
        _open = true;
        // 下と同じ絵なので、1 コマで替わってよい（重ねて透かすと、間のコマだけ暗く沈む）。「背景」では、色の付いた姿で始めて、選んでいない所の色が点へ乾いていく
        if (delay > 0 && Motion.On) Motion.After(delay, () =>
        {
            if (!_open) return;
            if (SelectionOnly && Stains && _plan is not null)
            {
                var (grid, cell) = Whole();
                var middle = Middle(at);
                _stain.Ebb((_, _) => true, new Vector2((float)middle.X - grid.X, (float)middle.Y - grid.Y) / cell, 0.9f);
            }
            _whole.StopAnimation("Opacity");
            _whole.Opacity = 1;
        });
        else Motion.Slide(_whole, "Opacity", 1, 1);
        Seams(delay > 0 ? delay + (SelectionOnly ? 200 : 90 + pace * 0.3) : 0, true);
        _below.IsVisible = SelectionOnly;
        Motion.After(delay + 100, () => { if (_open) _below.IsVisible = true; });
        Motion.After(delay + 90 + pace * 0.3, () =>
        {
            if (!_open || turn != _openings) return;
            if (_opening) Motion.After(170, () =>
            {
                if (!_open || turn != _openings) return;
                var due = _due;
                (_opening, _due) = (false, null);
                if (due is { } one) Over(one.At, one.Where);
            });
            if ((_over < 0 || Quiet) && sheet.Goal == Cells.Last)
            {
                Shrink(sheet);
                Roll(sheet, true, 260);
            }
            if (_many) foreach (var one in _zones) Boxes(one, 1, 220, 70); // 1 枚の文が消えてから
        });
        Motion.After(delay + 90 + pace * 0.6, Spots);
        Motion.After(delay + 90 + pace, () => { if (_open && _over < 0) Run(_chosen, 500); });
        Motion.After(delay + 90 + pace, () => Idle(true));
    }

    /// <summary>選び直したばかりの物（無ければ -1）。閉じるときに、決まったことが見て分かるようにする。</summary>
    int _decided = -1;

    /// <summary>
    /// 決めた設定が効いた姿が窓いっぱいに広がり、1 枚の画面に戻る。返すのは、後ろの場面が動き出してよくなるまでの長さ（ms）。
    /// 選び直したときは、決めた物の印（詰まった升に替わる）と名前だけが、一拍残る（指しただけのときとの違い）。
    /// </summary>
    public double Close(bool animate)
    {
        _previewTurn++;
        var ((over, still), at) = ((_over, _still), Math.Max(0, _chosen));
        var kept = animate && Motion.On && _decided == at ? _zones[at] : null;
        _decided = -1;
        _wait.Stop();
        _flow.Stop();
        (_open, _over, _opening, _due) = (false, -1, false, null);
        Lap();
        if (LanguageColumns) _parked = true;
        _route?.Rest(Told);
        if (kept is not null && Carries(kept)) _told.Hush();
        else _told.Hide(animate);
        foreach (var one in _zones)
        {
            one.Act?.Play(false);
            if (_many) Boxes(one, 0, animate ? 110 : 1);
        }
        Spots();
        if (kept is not null)
        {
            Fade.To(kept.Spot, 1, 60);
            if (Flows) Drip(new Point(kept.Mark.X + kept.Sign!.Wide / 2, kept.Mark.Y + kept.Sign.Tall / 2), 2.4f, 3.6f, 0.2f);
        }
        var (sheet, ms) = (_sheets[_top], 0.0);
        if (!animate) ms = 0;
        else if (!_spread || sheet.For != at || !sheet.Told || _apart)
        {
            sheet = Take(at, true, true, true);
            var from = SelectionOnly ? Middle(at) : over >= 0 && still != default ? still : Middle(at);
            Centre(sheet, from);
            if (Flows) Drip(from, 1.8f, 3.4f, 0.2f);
            ms = Grow(sheet, Cells.Last, SelectionOnly && sheet.Tracing ? 260 : sheet.Wet ? 430 : Cells.Pace.Wide * 0.6);
            Roll(sheet, false, ms * 0.8);
            if (sheet.Apart && Continuous && (SelectionOnly || _zones[at].Act is Words { Told: true })) Motion.Slide(sheet.Words, "Opacity", 1, 1); // 同じ文を、先に上へ出しておく
        }
        else if (sheet.Wet) _water.Hurry(sheet.Front, ms = 240); // まだ広がっている途中なら、急いで広げきる
        _spread = false;
        _below.IsVisible = true;
        sheet.Act?.Play(false);
        if (animate) (sheet.Act as Words)?.Edge(0, 140);
        var wait = animate ? Math.Max(ms, kept is null ? 130 : 460) : 0;
        if (kept is not null) Motion.After(wait, () =>
        {
            if (_open) return;
            _told.Hide();
            Fade.To(kept.Spot, 0, 120);
        });
        Motion.Slide(_dim, "Opacity", 0, 1, animate ? Math.Max(0, wait - 40) : 0); // 絵が載っているうちに外す
        Motion.Slide(_whole, "Opacity", 0, animate ? 80 : 1, wait);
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
