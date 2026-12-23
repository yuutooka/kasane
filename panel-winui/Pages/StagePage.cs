using System.Numerics;
using System.Text.Json.Nodes;
using Kasane.Panel.Controls;
using Kasane.Panel.Services;
using Microsoft.UI.Input;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Hosting;
using Microsoft.UI.Xaml.Input;
using Microsoft.UI.Xaml.Markup;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml.Shapes;
using Windows.Foundation;
using Windows.System;
using Lane = Kasane.Panel.Controls.World.Lane;

namespace Kasane.Panel.Pages;

/// <summary>
/// 試作の窓の中身。決まりは 1 つだけ:「押すと開く。もう一度押すと閉じる」。
/// 窓全体が 1 枚のアプリの画面で、言葉は絵の上に直接置く。画面を押すと、カメラが回り込んで中の段が見える。段を押すと、段が 1 枚に重なりながら正面へ戻り、
/// 同じ絵の上で選べるようになる。元の色が見えている所が、いま効いている物。指すと、押したらどうなるかが少しだけ見える。
/// </summary>
public sealed partial class StagePage : UserControl
{
    enum Scene { Home, Inside, Ground, Text }

    readonly StageSet _set = StageSet.Load();
    readonly Cells _cells;
    readonly World _world;
    /// <summary>下の両端の印: 左は起動・停止、右は中を見る・閉じる。言葉は、指したときだけ浮かび上がる。</summary>
    readonly DotMark _power = DotMark.Power(), _layers = DotMark.Layers();
    readonly Pop _powerTip = new(), _layersTip = new();
    /// <summary>段の名前。隣の段へ移ると、もう 1 枚と入れ替わる。</summary>
    readonly Pop[] _laneTips = [new(), new()];
    readonly Dictionary<Lane, string> _values = [];
    readonly Button _look;
    /// <summary>印の左右の余白と、印の並ぶ帯の高さ。</summary>
    const double Edge = 24, Foot = 76;
    /// <summary>題名と起動の言葉が読めるように、窓の上と下の縁だけ絵を暗くする。</summary>
    readonly Rectangle _above = Shade(84, true), _below = Shade(132, false);
    readonly Canvas _targets = new() { Visibility = Visibility.Collapsed };
    readonly Dictionary<Lane, Button> _lanes = [];
    readonly Dictionary<Scene, Zones> _choices = [];
    /// <summary>見比べる物を替えたとき、いまの名前を少しの間だけ出す。</summary>
    readonly TextBlock _note = new() { FontFamily = Plate.Face, FontSize = 13, Foreground = Neo.Ink, IsHitTestVisible = false, Opacity = 0, HorizontalAlignment = HorizontalAlignment.Right, VerticalAlignment = VerticalAlignment.Top, Margin = new Thickness(0, 52, 20, 0) };
    readonly Grid _stage = new();
    Scene _scene = Scene.Home;
    /// <summary>起動の言葉で替えた見え方（null は、本当の状態のまま）。</summary>
    bool? _preview;

    /// <summary>段か、ほかの頁の入口を押した（開く頁の名前）。</summary>
    public event Action<string>? Chosen;
    /// <summary>中を開いた（true）・いちばん手前にたたんだ（false）。2 つ目は、動かして見せるか。窓の側が大きさを変える。</summary>
    public event Action<bool, bool>? Folded;
    /// <summary>左上に出す、いまいる所の名前（開いていれば白い面）。</summary>
    public event Action<string, bool>? Titled;

    bool Running => _preview ?? Live.Running;

    public StagePage()
    {
        IsTabStop = false;
        _cells = new Cells(_set);
        _world = new World(_set, _cells);
        _look = Clear<Button>("kasane の中を見る");
        _look.HorizontalAlignment = HorizontalAlignment.Stretch;
        _look.VerticalAlignment = VerticalAlignment.Stretch;
        _look.Click += (_, _) => Go(Scene.Inside);
        _look.PointerEntered += (_, _) => Glow(true);
        _look.PointerExited += (_, _) => Glow(false);
        var keyed = false;
        _look.GotFocus += (_, _) => { if (keyed = _look.FocusState == FocusState.Keyboard) Glow(true); };
        _look.LostFocus += (_, _) => { if (keyed) Glow(false); };

        // 段の外を押すと、元の 1 枚に戻る。段は窓の端まで続くので、名前だけでなく帯のどこを押してもよい
        var around = new Grid { Background = new SolidColorBrush(Windows.UI.Color.FromArgb(1, 0, 0, 0)) };
        around.PointerMoved += (_, e) =>
        {
            var at = e.GetCurrentPoint(_world).Position;
            // 段が開いた直後は、矢印がたまたま乗っているだけなので、動かすまでは案内を続ける
            if (_touring && Math.Abs(at.X - (_since ??= at).X) + Math.Abs(at.Y - _since.Value.Y) < 8) return;
            _touring = false;
            Point(_world.At(at), at);
        };
        around.PointerExited += (_, _) => Point(null);
        around.Tapped += (_, e) =>
        {
            if (_world.At(e.GetPosition(_world)) is { } lane) Open(lane);
            else Go(Scene.Home);
        };
        _around = around;
        foreach (var lane in new[] { Lane.Text, Lane.Ground, Lane.Turn, Lane.Read, Lane.Screen })
        {
            var button = Clear<Button>("");
            button.Click += (_, _) => Open(lane);
            button.IsHitTestVisible = false; // 矢印と指は、帯のどこでも効く下の面（around）で受ける
            button.GotFocus += (_, _) => { if (button.FocusState == FocusState.Keyboard) Point(lane); };
            _targets.Children.Add(button);
            _lanes[lane] = button;
        }
        foreach (var (mark, right) in new[] { (_power, false), (_layers, true) })
        {
            (mark.Height, mark.VerticalAlignment, mark.Padding) = (Foot, VerticalAlignment.Bottom, new Thickness(Edge, 0, Edge, 0));
            mark.HorizontalAlignment = mark.HorizontalContentAlignment = right ? HorizontalAlignment.Right : HorizontalAlignment.Left;
        }
        _power.Click += (_, _) => Toggle();
        _power.Near += near =>
        {
            if (_scene == Scene.Home) _world.Peek(near);
            Tip(_powerTip, near, Running ? "停止" : "起動", false);
        };
        // 右の印は、画面を押すのと同じ（閉じている間は、画面そのものが押せる所）
        _layers.Click += (_, _) => Go(Scene.Home);
        _layers.Near += near => Tip(_layersTip, near, _scene == Scene.Home ? "中を見る" : "閉じる", true);
        _wait = DispatcherQueue.CreateTimer();
        (_wait.Interval, _wait.IsRepeating) = (TimeSpan.FromMilliseconds(520), false);
        _wait.Tick += (_, _) => _laneTips[_tip].Tell();

        foreach (var one in new UIElement[] { _world, _above, _below, _around, _look, _targets, _layers, _power, _laneTips[0], _laneTips[1], _powerTip, _layersTip, _note }) _stage.Children.Add(one);
        Closable(false);
        _around.Visibility = Visibility.Collapsed;
        Content = _stage;
        _world.Placed += Place;
        KeyDown += Key;
        // 右クリック（指では長押し）で、どこからでも 1 つ手前へ
        RightTapped += (_, e) =>
        {
            if (_scene == Scene.Home) return;
            e.Handled = true;
            Back();
        };
        Live.Changed += Say;
        Say();
        Loaded += (_, _) =>
        {
            Titled?.Invoke("kasane", false);
            _power.Focus(FocusState.Pointer); // 開いたときの焦点は、いちばんよく使う起動・停止
            Hello();
        };
        Try();
    }

    readonly Grid _around;

    /// <summary>窓を広げている間は、窓の縁が影より少し先に進む。明るい絵がのぞかないように、縁の外まで延ばしておく。</summary>
    static Rectangle Shade(double tall, bool top)
    {
        const double beyond = 160;
        var fill = new LinearGradientBrush { StartPoint = new Point(0, top ? 1 : 0), EndPoint = new Point(0, top ? 0 : 1) };
        foreach (var (at, alpha) in new (double, byte)[] { (0, 0), (0.35, 0x38), (0.7, 0xA4), (1, 0xD8) })
            fill.GradientStops.Add(new GradientStop { Offset = at * tall / (tall + beyond), Color = Windows.UI.Color.FromArgb(alpha, Neo.GroundColor.R, Neo.GroundColor.G, Neo.GroundColor.B) });
        return new Rectangle { Height = tall + beyond, Margin = top ? new Thickness(0, -beyond, 0, 0) : new Thickness(0, 0, 0, -beyond), VerticalAlignment = top ? VerticalAlignment.Top : VerticalAlignment.Bottom, IsHitTestVisible = false, Fill = fill };
    }

    /// <summary>見た目の無い、押せる所。</summary>
    static T Clear<T>(string name) where T : Control, new()
    {
        var control = new T
        {
            MinWidth = 0, MinHeight = 0, Padding = new Thickness(0), BorderThickness = new Thickness(0), UseSystemFocusVisuals = true, FocusVisualMargin = new Thickness(6),
            Template = (ControlTemplate)XamlReader.Load($"<ControlTemplate xmlns='http://schemas.microsoft.com/winfx/2006/xaml/presentation' TargetType='{typeof(T).Name}'><Grid Background='#01000000' /></ControlTemplate>"),
        };
        AutomationProperties.SetName(control, name);
        return control;
    }

    void Glow(bool on)
    {
        if (_scene != Scene.Home || _folding) on = false;
        _world.Glow(on);
        if (_scene == Scene.Home) _layers.Point(on);
    }

    void Toggle()
    {
        _powerTip.Hide();
        _preview = !Running;
        Say();
    }

    /// <summary>右の印は、開いている間だけ「閉じる」として押せる（閉じている間は、画面のどこを押しても開く）。</summary>
    void Closable(bool on) => (_layers.IsHitTestVisible, _layers.IsTabStop) = (on, on);

    // ---- 浮かび上がる言葉 ----

    /// <summary>下の印の横に、名前を出す・引っ込める。</summary>
    void Tip(Pop tip, bool near, string name, bool right)
    {
        if (!near || _folding || LaneOf.ContainsKey(_scene))
        {
            tip.Hide();
            return;
        }
        tip.Set(name, big: right ? 20 : 25, right: right);
        const double gap = 14;
        var x = right ? _stage.ActualWidth - Edge - DotMark.Side - gap - tip.Tab.Width : Edge + DotMark.Side + gap;
        tip.Move(Snap(x, _stage.ActualHeight - (Foot + tip.Tab.Height) / 2), false);
        var (dx, dy) = (right ? tip.Tab.Width + gap : -gap - DotMark.Side, (tip.Tab.Height - DotMark.Side) / 2);
        tip.Show([.. (right ? _layers : _power).Dots.Select(p => new Point(p.X + dx, p.Y + dy))], right ? 120 : 50);
    }

    Vector2 Snap(double x, double y)
    {
        var scale = XamlRoot?.RasterizationScale ?? 1;
        return new((float)(Math.Round(x * scale) / scale), (float)(Math.Round(y * scale) / scale));
    }

    /// <summary>はじめて開いたとき 1 度だけ、起動の印がひとりでに動いて、名前を見せる（指したときと同じ動き）。</summary>
    void Hello()
    {
        if (Running || Environment.GetEnvironmentVariable("KASANE_TEST_AT") is not null && !Environment.GetCommandLineArgs().Contains("--stage-hello")) return;
        Motion.After(900, () =>
        {
            if (_scene != Scene.Home || Running) return;
            _power.Point(true);
            Motion.After(2200, () => _power.Point(false));
        });
    }

    readonly Microsoft.UI.Dispatching.DispatcherQueueTimer _wait;
    int _tip;
    Lane? _pointed;
    bool _toured, _touring;
    Point? _since, _at;

    /// <summary>段を指す: ほかの段が暗くなり、その段から糸が立って、名前といまの値が出る。少し待つと、短い説明が開く。</summary>
    void Point(Lane? lane, Point? at = null)
    {
        if (_scene != Scene.Inside) return;
        ProtectedCursor = InputSystemCursor.Create(InputSystemCursorShape.Hand);
        if (lane == _pointed)
        {
            _at = at ?? _at;
            if (lane is not null && at is not null) _laneTips[_tip].Move(Over(lane.Value, at, _laneTips[_tip]), true);
            return;
        }
        (_pointed, _at) = (lane, at);
        _world.Mark(lane);
        _wait.Stop();
        _laneTips[_tip].Hide();
        if (lane is not { } fresh) return;
        var tip = _laneTips[_tip = 1 - _tip];
        tip.Hide(false);
        tip.Set(What(fresh), _values.GetValueOrDefault(fresh), Told(fresh), big: 22, stem: !Low(fresh));
        tip.Move(Over(fresh, at, tip), false);
        tip.Show([.. Enumerable.Range(0, 6).Select(i => new Point(tip.Cell / 2, tip.Tab.Height + i * tip.Cell))], 40, Low(fresh) ? -9 : 9);
        _wait.Start();
    }

    /// <summary>上に名前を出す場所が無い段（いちばん上など）は、下に出す。</summary>
    bool Low(Lane lane) => _world.Span(lane, _stage.ActualWidth / 2).Top < 40 + 82;

    Vector2 Over(Lane lane, Point? at, Pop tip)
    {
        var x = Math.Clamp((at?.X ?? _world.PlaceOf(lane).X + 60) + 4, 14, Math.Max(14, _stage.ActualWidth - tip.Width - 14));
        var (top, bottom) = _world.Span(lane, x);
        return Snap(x, Low(lane) ? _world.Span(lane, x + tip.Width / 2).Bottom + 12 : Math.Max(40, top - tip.Height - 2));
    }

    /// <summary>はじめて中を開いたとき 1 度だけ、本体が進む順に、下の段から名前を見せていく。指を動かしたら、そこでやめる。</summary>
    async void Tour()
    {
        if (_toured || !Motion.On) return;
        (_toured, _touring, _since) = (true, true, null);
        await Task.Delay(620);
        foreach (var lane in new[] { Lane.Screen, Lane.Read, Lane.Turn, Lane.Ground, Lane.Text })
        {
            if (!_touring || _scene != Scene.Inside) return;
            Point(lane);
            _wait.Stop();
            await Task.Delay(560);
        }
        if (!_touring || _scene != Scene.Inside) return;
        _touring = false;
        Point(null);
    }

    // ---- 言葉: 絵に語らせて、できるだけ減らす。どれも、それだけ見て何のことか分かる短い名前にし（続けて読まないと通じない言い方はしない）、指したときだけ出す ----

    /// <summary>段の名前。</summary>
    static string What(Lane lane) => lane switch { Lane.Screen => "画面", Lane.Read => "文字認識", Lane.Turn => "翻訳", Lane.Ground => "背景", _ => "訳文" };
    static string Told(Lane lane) => lane switch { Lane.Screen => "ここから字を探す", Lane.Read => "字の場所と中身を読む", Lane.Turn => "読んだ文を日本語にする", Lane.Ground => "元の字を消して塗る", _ => "同じ場所に訳を重ねる" };
    static string ShapeWord(string shape) => shape switch { "rect" => "矩形", "brush" => "広く覆う", "slip" => "札", _ => "字形" };
    static string ModeWord(string mode) => mode switch { "always" => "いつも訳文", "hover" => "指すと訳文", "off" => "原文のまま", _ => "指すと原文" };

    // ---- 場面 ----

    static readonly Dictionary<Scene, Lane> LaneOf = new() { [Scene.Ground] = Lane.Ground, [Scene.Text] = Lane.Text };

    void Open(Lane lane)
    {
        if (_scene != Scene.Inside) return;
        switch (lane)
        {
            case Lane.Ground: Go(Scene.Ground); break;
            case Lane.Text: Go(Scene.Text); break;
            default: Chosen?.Invoke(lane switch { Lane.Read => "recognition", Lane.Turn => "engine", _ => "home" }); break; // 中身がまだ無い段は、いまのパネルの頁
        }
    }

    /// <summary>1 つ手前へ戻る（左上の名前・Esc・右クリック・決めたとき）。いちばん手前では、中を見る。</summary>
    public void Back() => Go(_scene == Scene.Inside ? Scene.Home : Scene.Inside);

    void Go(Scene to, bool animate = true)
    {
        if (_scene == to) return;
        var from = _scene;
        _scene = to;
        var keyboard = _look.FocusState == FocusState.Keyboard || _lanes.Values.Any(b => b.FocusState == FocusState.Keyboard);
        var how = keyboard ? FocusState.Keyboard : FocusState.Pointer;
        _look.Visibility = to == Scene.Home ? Visibility.Visible : Visibility.Collapsed;
        _around.Visibility = _targets.Visibility = to == Scene.Inside ? Visibility.Visible : Visibility.Collapsed;
        _touring = false;
        _pointed = null;
        _wait.Stop();
        foreach (var tip in new[] { _laneTips[0], _laneTips[1], _powerTip, _layersTip }) tip.Hide(animate);
        if (to == Scene.Home || from == Scene.Home) Folded?.Invoke(to != Scene.Home, animate); // 窓の大きさを先に決めてから、カメラを動かす
        Glow(false);
        Titled?.Invoke(to switch { Scene.Ground => What(Lane.Ground), Scene.Text => What(Lane.Text), _ => "kasane" }, to != Scene.Home);

        // 選ぶ場面では、絵を窓の下まで使う（下の印は引っ込める）
        var choosing = LaneOf.ContainsKey(to);
        _layers.Show(to != Scene.Home, animate);
        Closable(to == Scene.Inside);
        _layers.Name("閉じる");
        _power.IsHitTestVisible = !choosing;
        foreach (var mark in new[] { _power, _layers })
        {
            if (!choosing) mark.Visibility = Visibility.Visible;
            Fade.To(mark, choosing ? 0 : 1, animate ? choosing ? 120 : 220 : 1);
            if (choosing) Motion.After(animate ? 140 : 1, () => { if (LaneOf.ContainsKey(_scene)) mark.Visibility = Visibility.Collapsed; });
        }
        if (LaneOf.TryGetValue(from, out var left))
        {
            var choices = _choices[from];
            var wait = choices.Close(animate);
            _world.Leave(left, animate, Motion.On ? wait : 0);
            Motion.After(animate ? wait + 120 : 1, () => { if (_scene != from) choices.Visibility = Visibility.Collapsed; });
        }
        if (LaneOf.TryGetValue(to, out var lane))
        {
            var choices = ChoicesOf(to);
            choices.Visibility = Visibility.Visible;
            choices.UpdateLayout();
            _world.Enter(lane, animate);
            choices.Open(animate ? 430 : 0); // カメラが正面に着いてから、同じ絵の上で点に戻っていく
            DispatcherQueue.TryEnqueue(() => choices.Enter(how));
        }
        else if (!LaneOf.ContainsKey(from)) _world.Split(to == Scene.Inside, animate);
        if (to == Scene.Inside && from == Scene.Home && animate) Tour();
        if (to == Scene.Inside) DispatcherQueue.TryEnqueue(() => _lanes[LaneOf.GetValueOrDefault(from, Lane.Text)].Focus(how));
        if (to == Scene.Home) DispatcherQueue.TryEnqueue(() => _look.Focus(how));
    }

    /// <summary>窓の大きさが変わり始めた（home はたたんだ大きさ）・決まった（null）。</summary>
    public void Fold(Vector2? home)
    {
        _folding = home is not null;
        _world.Fold(home);
        if (!_folding) Rim(0, 0);
        Glow(false);
    }

    /// <summary>窓の右と下の縁が、中身の縁よりどれだけ外にあるか（窓を広げている・たたんでいる間は負）。縁に付く物を、窓の縁に合わせる。</summary>
    public void Rim(double right, double down)
    {
        foreach (var (one, x) in new (UIElement, double)[] { (_power, 0), (_below, 0), (_layers, right) })
        {
            ElementCompositionPreview.SetIsTranslationEnabled(one, true);
            ElementCompositionPreview.GetElementVisual(one).Properties.InsertVector3("Translation", new Vector3((float)x, (float)down, 0));
        }
    }

    bool _folding;

    /// <summary>しまうとき: 次に開いたら、いちばん手前から始まるようにする。</summary>
    public void Rest() => Go(Scene.Home, false);

    /// <summary>選べる物と、その説明（指して少し待つと出る）。Idle と Pointed は、ふだんと指したときに訳文が出ているか。</summary>
    static readonly (string Id, string Told)[] Shapes =
    [
        ("soft", "字の形に沿って細く塗る"), ("rect", "行ごとに四角く塗る"), ("brush", "字のまわりまで広く塗る"), ("slip", "文ごとに色の札を敷く"),
    ];
    static readonly (string Id, bool Idle, bool Pointed, string Told)[] Modes =
    [
        ("always", true, true, "指しても変わらない"), ("replace", true, false, "ふだんは訳文"), ("hover", false, true, "ふだんは原文"), ("off", false, false, "訳文を重ねない"),
    ];

    Zones ChoicesOf(Scene scene)
    {
        if (_choices.TryGetValue(scene, out var choices)) return choices;
        choices = new Zones(_set, _cells, scene == Scene.Ground
            ? [.. Shapes.Select(s => new Choice(s.Id, ShapeWord(s.Id), s.Told, s.Id))]
            : [.. Modes.Select(m => new Choice(m.Id, ModeWord(m.Id), m.Told, null, m.Idle, m.Pointed))]);
        var key = scene == Scene.Ground ? "shape" : "mode";
        choices.Picked += id => Live.Set(key, id);
        choices.Closed += () => Go(Scene.Inside);
        _choices[scene] = choices;
        _stage.Children.Insert(_stage.Children.IndexOf(_note), choices);
        Say();
        return choices;
    }

    void Key(object sender, KeyRoutedEventArgs e)
    {
        if (e.Key == VirtualKey.Escape && _scene != Scene.Home) Back();
        else if (_choices.TryGetValue(_scene, out var choices) && e.Key is VirtualKey.Left or VirtualKey.Right or VirtualKey.Up or VirtualKey.Down) choices!.Step(e.Key is VirtualKey.Left or VirtualKey.Up ? -1 : 1);
        else if (e.Key is VirtualKey.M or VirtualKey.T or VirtualKey.L or VirtualKey.F) Compare(e.Key);
        else return;
        e.Handled = true;
    }

    /// <summary>見比べる: M で印、T で説明の出方、L で点の替わり方、F で中を見るときの字のまわりの外を替える（形が決まるまで）。</summary>
    void Compare(VirtualKey key)
    {
        if (key == VirtualKey.L) Cells.Way = Next(Cells.Ways, Cells.Way);
        else if (key == VirtualKey.F) _world.Ground(Next(World.Floors, World.Floor));
        else
        {
            if (key == VirtualKey.M) Sign.Kind = Next(Sign.Kinds, Sign.Kind);
            else Pop.Way = Next(Pop.Ways, Pop.Way);
            foreach (var choices in _choices.Values) choices.Remark();
            if (_pointed is { } lane)
            {
                Point(null);
                Point(lane, _at);
            }
            foreach (var mark in new[] { _power, _layers })
                if (mark.IsNear)
                {
                    mark.Point(false);
                    mark.Point(true);
                }
        }
        _note.Text = key switch
        {
            VirtualKey.L => Cells.Way switch { "wave" => "替わり方: いつもぱらぱら", "short" => "替わり方: 短く控えめ", "cut" => "替わり方: 動かさずにぱっと", _ => "替わり方: はじめだけぱらぱら" },
            VirtualKey.F => World.Floor switch { "melt" => "字のまわりの外: 溶かして無くす", "dots" => "字のまわりの外: 点の絵", _ => "字のまわりの外: 輪郭の線だけ" },
            VirtualKey.M => Sign.Kind switch { "letters" => "印: 点の A〜D", "lines" => "印: 線の A〜D", "serif" => "印: 大きな A〜D", _ => "印: 点の形" },
            _ => Pop.Way switch { "thread" => "言葉: 細い糸から面が開く", "fall" => "言葉: 1 字ずつ降りてくる", "dust" => "言葉: 点がほどけて字になる", _ => "言葉: 升が灯って札になる" },
        };
        Fade.To(_note, 1, 80);
        var said = ++_said;
        Motion.After(1500, () => { if (_said == said) Fade.To(_note, 0, 400); });

        static string Next(string[] all, string now) => all[(Array.IndexOf(all, now) + 1) % all.Length];
    }

    int _said;

    // ---- いまの設定と状態 ----

    void Say()
    {
        var running = Running;
        _power.Show(running);
        _power.Name(running ? "kasane を停止" : "kasane を起動");
        _world.Power(running);
        var windows = (Live.Status?["windows"] as JsonArray)?.Count ?? 0;
        var engine = Live.Str(Live.Status, "engine", Live.Str(Live.Settings, "engine", "deepl"));
        var mode = Live.Str(Live.Settings, "mode", "replace");
        var shape = Live.Str(Live.Settings, "shape", "soft");
        var light = Live.Str(Live.Settings, "slip_tone", "auto") == "light";
        var strength = (float)(Live.Settings["slip_opacity"] is JsonValue v && v.TryGetValue<double>(out var given) ? given : 0.6);
        Name(Lane.Screen, windows > 0 ? $"{windows} つの窓" : "アプリの画面");
        Name(Lane.Read, Live.Str(Live.Settings, "source_lang", "en") switch { "ko" => "韓国語", "zh-Hans" => "中国語（簡体字）", "zh-Hant" => "中国語（繁体字）", "auto" => "言語は自動", _ => "英語" });
        Name(Lane.Turn, Engines.Label(engine));
        Name(Lane.Ground, ShapeWord(shape));
        Name(Lane.Text, ModeWord(mode));
        _world.Shape(shape, light, strength);
        foreach (var choices in _choices.Values) choices.Dress(shape, light, strength);
        if (_choices.TryGetValue(Scene.Ground, out var ground)) ground.Choose(shape);
        if (_choices.TryGetValue(Scene.Text, out var text)) text.Choose(mode);

        void Name(Lane lane, string value)
        {
            _values[lane] = value;
            AutomationProperties.SetName(_lanes[lane], $"{What(lane)}、{value}。{Told(lane)}");
        }
    }

    void Place()
    {
        foreach (var (lane, button) in _lanes)
        {
            var at = _world.PlaceOf(lane);
            Canvas.SetLeft(button, at.X);
            Canvas.SetTop(button, at.Y);
            (button.Width, button.Height) = (Math.Max(44, at.Width), at.Height);
        }
        _power.Width = Math.Max(160, _stage.ActualWidth * 0.5); // 左下は、広い所を押しても効く
    }

    // ---- 確かめる用 ----

    /// <summary>
    /// --stage home|inside|ground|text（その場面で開く）、--stage-on（動いているときの見え方）、--stage-mark 0〜4（その段に触れた見え方）、
    /// --stage-glow（正面で指した見え方）、--stage-hello（はじめて開いたときの、起動の案内）、
    /// --stage-do 手順（下の Act。本物のマウスは動かさずに、触った動きを見る）
    /// </summary>
    void Try()
    {
        var given = Environment.GetCommandLineArgs();
        string? Text(string name) => Array.IndexOf(given, name) is >= 0 and var i && i + 1 < given.Length ? given[i + 1] : null;
        if (given.Contains("--stage-on")) _preview = true;
        Say();
        Loaded += (_, _) => DispatcherQueue.TryEnqueue(() =>
        {
            if (Enum.TryParse<Scene>(Text("--stage"), true, out var scene) && scene != Scene.Home)
            {
                Go(Scene.Inside, false);
                if (scene != Scene.Inside) Go(scene, false);
            }
            if (int.TryParse(Text("--stage-mark"), out var mark)) Point((Lane)mark);
            if (given.Contains("--stage-glow")) Glow(true);
            if (Text("--stage-do") is { } steps) Act(steps);
        });
    }

    /// <summary>
    /// 手順を順に行う。1 つは「待つミリ秒:動作:引数」で、, で続ける。
    /// move:横:縦:ミリ秒（矢印をそこまで動かす。位置は絵の面の中の割合）、click（矢印の所を押す）、out（矢印が外へ出る）、go:場面、back、key:M|T|L|F|Left|Right、power。
    /// </summary>
    async void Act(string steps)
    {
        var arrow = (Microsoft.UI.Xaml.Shapes.Path)XamlReader.Load("<Path xmlns='http://schemas.microsoft.com/winfx/2006/xaml/presentation' Data='M0,0 L0,16.2 L3.9,12.6 L6.5,18.4 L9,17.3 L6.4,11.6 L11.6,11.4 Z' Fill='White' Stroke='Black' StrokeThickness='1' />");
        var over = new Canvas { IsHitTestVisible = false, Children = { arrow }, Visibility = Visibility.Collapsed };
        _stage.Children.Add(over);
        var at = new Point(_stage.ActualWidth * 0.5, _stage.ActualHeight * 0.9);
        foreach (var step in steps.Split(','))
        {
            var part = step.Split(':');
            await Task.Delay(int.Parse(part[0]));
            switch (part[1])
            {
                case "move":
                    over.Visibility = Visibility.Visible;
                    var (from, to, ms) = (at, new Point(_stage.ActualWidth * double.Parse(part[2]), _stage.ActualHeight * double.Parse(part[3])), part.Length > 4 ? double.Parse(part[4]) : 0);
                    var clock = System.Diagnostics.Stopwatch.StartNew();
                    for (var t = 0.0; t < 1;)
                    {
                        t = ms > 0 ? Math.Min(1, clock.ElapsedMilliseconds / ms) : 1;
                        var eased = t * t * (3 - 2 * t);
                        at = new Point(from.X + (to.X - from.X) * eased, from.Y + (to.Y - from.Y) * eased);
                        Canvas.SetLeft(arrow, at.X);
                        Canvas.SetTop(arrow, at.Y);
                        Hover(at);
                        await Task.Delay(12);
                    }
                    break;
                case "click":
                    if (_scene is Scene.Home or Scene.Inside && OnPower(at))
                        Toggle();
                    else if (_scene == Scene.Home) Go(Scene.Inside);
                    else if (_scene == Scene.Inside && OnLayers(at)) Go(Scene.Home);
                    else if (_scene == Scene.Inside) { if (_world.At(at) is { } lane) Open(lane); else Go(Scene.Home); }
                    else _choices[_scene].PressUnder(at);
                    break;
                case "out":
                    over.Visibility = Visibility.Collapsed;
                    Hover(null);
                    break;
                case "go": Go(Enum.Parse<Scene>(part[2], true)); break;
                case "back": Back(); break;
                case "power": Toggle(); break;
                case "key" when part[2] is "Left" or "Right": _choices[_scene].Step(part[2] == "Left" ? -1 : 1); break;
                case "key": Compare(Enum.Parse<VirtualKey>(part[2])); break;
            }
        }

        bool OnPower(Point p) => p.Y > _stage.ActualHeight - Foot && p.X < _power.Width;
        bool OnLayers(Point p) => p.Y > _stage.ActualHeight - Foot && p.X > _stage.ActualWidth - _layers.ActualWidth;

        void Hover(Point? p)
        {
            if (_scene != Scene.Inside && _scene != Scene.Home) _choices[_scene].PointUnder(p);
            else
            {
                var (power, layers) = (p is { } a && OnPower(a), _scene == Scene.Inside && p is { } b && OnLayers(b));
                _power.Point(power);
                if (_scene == Scene.Home) Glow(p is not null && !power);
                else
                {
                    _layers.Point(layers);
                    _touring = false;
                    Point(p is { } q && !power && !layers ? _world.At(q) : null, p);
                }
            }
        }
    }
}
