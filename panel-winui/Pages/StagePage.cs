using System.Numerics;
using Kasane.Panel.Controls;
using Kasane.Panel.Services;
using Microsoft.UI.Input;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Automation.Peers;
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
    enum Scene { Home, Inside, Screen, Read, Turn, Ground, Text }

    StageSet _set = StageSet.Load(); // 読む言語を替えると、文だけが違う組に替わる（StagePage.Tongue.cs）
    readonly Cells _cells;
    World _world;
    /// <summary>下の両端の印: 左は起動・停止、右は中を見る・閉じる。言葉は、指したときだけ浮かび上がる。</summary>
    readonly DotMark _power = DotMark.Power(), _layers = DotMark.Layers();
    readonly Pop _powerTip = new(), _layersTip = new();
    /// <summary>段の名前。隣の段へ移ると、もう 1 枚と入れ替わる。</summary>
    readonly Pop _laneTip = new();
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
    /// <summary>中を開いた（true）・いちばん手前にたたんだ（false）。2 つ目は、動かして見せるか。窓の側が大きさを変える。</summary>
    public event Action<bool, bool>? Folded;
    /// <summary>左上に出す、いまいる所の名前（開いていれば白い面）。</summary>
    public event Action<string, bool>? Titled;
    /// <summary>題名の帯の左上の印を指した・離れた（確かめる用）。</summary>
    public event Action<bool>? Headed;

    public StagePage()
    {
        IsTabStop = false;
        _cells = new Cells(_set);
        _world = new World(_set, _cells);
        _look = Clear<Button>("kasane の中を見る");
        _look.HorizontalAlignment = HorizontalAlignment.Stretch;
        _look.VerticalAlignment = VerticalAlignment.Stretch;
        _look.Click += (_, _) => ClickHome();
        Tools();
        _look.AddHandler(PointerPressedEvent, new PointerEventHandler((_, _) => _touched = true), true);
        _stage.SizeChanged += (_, _) => { if (_stoppedTip.Shown) PlaceStoppedTip(); };
        _look.PointerEntered += (_, e) => Look(e.GetCurrentPoint(_stage).Position);
        _look.PointerMoved += (_, e) => Look(e.GetCurrentPoint(_stage).Position);
        _look.PointerExited += (_, _) => { _touched = false; Look(null); }; // 押したまま外へ出て離したときは、押したことにしない
        _look.PointerCanceled += (_, _) => Look(null);
        var keyed = false;
        _look.GotFocus += (_, _) => { if (keyed = _look.FocusState == FocusState.Keyboard) Glow(true); };
        _look.LostFocus += (_, _) =>
        {
            if (!keyed) return;
            Glow(false);
            if (_scene == Scene.Home) _layers.Point(false);
        };

        // 段の外を押すと、元の 1 枚に戻る。段は窓の端まで続くので、名前だけでなく帯のどこを押してもよい
        var around = new Field { Background = new SolidColorBrush(Windows.UI.Color.FromArgb(1, 0, 0, 0)) };
        around.PointerMoved += (_, e) =>
        {
            var at = e.GetCurrentPoint(_world).Position;
            // 段が開いた直後は、矢印がたまたま乗っているだけなので、動かすまでは案内を続ける
            if (_touring && Math.Abs(at.X - (_since ??= at).X) + Math.Abs(at.Y - _since.Value.Y) < 8) return;
            _touring = false;
            Aim(at);
            _world.Gaze(_pointed == Lane.Read ? at : null);
        };
        around.PointerExited += (_, _) =>
        {
            Point(null);
            _world.Gaze(null);
        };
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
            button.GotFocus += (_, _) => { if (button.FocusState == FocusState.Keyboard) { _aim = null; Point(lane); } };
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
            Speak();
            PowerTip(near);
        };
        // 矢印が印のそばを通ると、点が引きずられる（速いほど大きく揺れる）
        AddHandler(PointerMovedEvent, new PointerEventHandler((_, e) => Pass(e.GetCurrentPoint(this) is var p ? p.Position : default, p.Timestamp / 1000.0)), true);
        // 右の印は、画面を押すのと同じ（閉じている間は、画面そのものが押せる所）。いくつでも入れられる場面でも、これで 1 つ戻る
        _layers.Click += (_, _) => Back();
        _layers.Near += near => { if (_scene != Scene.Home) Tip(_layersTip, near, "閉じる", true, rise: 0); }; // いちばん手前では、Look が決める
        _wait = DispatcherQueue.CreateTimer();
        (_wait.Interval, _wait.IsRepeating) = (TimeSpan.FromMilliseconds(520), false);
        _wait.Tick += (_, _) => _laneTip.Tell();

        foreach (var one in (UIElement[])[_layers, _layersTip, _cornerTip, _badgeTip, .. _notes]) Canvas.SetZIndex(one, 1); // 選ぶ場面より上
        foreach (var one in (UIElement[])[_world, _above, _below, _around, _look, _targets, _hand, _layers, _power, _cue, _laneTip, _powerTip, _layersTip, _cornerTip, _badgeTip, _cueTip, _stoppedTip, .. _notes, _note]) _stage.Children.Add(one);
        Closable(false);
        AutomationProperties.SetAccessibilityView(_note, AccessibilityView.Raw);
        _around.Visibility = Visibility.Collapsed;
        Content = _stage;
        _world.Placed += Place;
        PreviewKeyDown += Key; // 選ぶ所の部品が、矢印キーで勝手に選ばないように、先に受ける
        // 押している間は右下の印だけを動かす。戻るのは従来どおり RightTapped の 1 回だけ。
        AddHandler(PointerPressedEvent, new PointerEventHandler((_, e) =>
        {
            if (e.GetCurrentPoint(this).Properties.IsRightButtonPressed && CanGoBack(e.OriginalSource))
                RightDown(e.Pointer.PointerId);
        }), true);
        AddHandler(PointerReleasedEvent, new PointerEventHandler(RightUp), true);
        AddHandler(PointerCanceledEvent, new PointerEventHandler(RightUp), true);
        AddHandler(PointerCaptureLostEvent, new PointerEventHandler(RightUp), true);
        PointerExited += RightUp;
        Unloaded += (_, _) => EndRightPress();
        RightTapped += (_, e) =>
        {
            if (!CanGoBack(e.OriginalSource)) return;
            e.Handled = true;
            Back();
        };
        Begin();
        Live.Changed += Say;
        Say();
        Engines.RefreshVariables(DispatcherQueue, Say); // 起動できない訳が「API キーが要る」なのかを、いちばん手前でも言えるように
        LocalEngines.Changed += Modelled; // 同じく「モデルが要る」
        LocalEngines.Refresh(DispatcherQueue);
        Loaded += (_, _) =>
        {
            Titled?.Invoke("kasane", false);
            _power.Focus(FocusState.Pointer); // 開いたときの焦点は、いちばんよく使う起動・停止
            Hello();
        };
        Try();
    }

    // しまっただけなら、次に開いたときも同じ頁を使う。窓を閉じたときだけ止める。
    bool _closed;
    internal void Halt()
    {
        if (_closed) return;
        _closed = true;
        _touring = false;
        _rightPointer = null;
        _wait.Stop();
        foreach (var choices in _choices.Values) choices.Halt();
        Motion.Halt();
        Live.Changed -= Say;
        LocalEngines.Changed -= Modelled;
    }

    // 鍵の欄の右クリックは貼り付けに使う。
    bool CanGoBack(object source) => _scene != Scene.Home && (_keys?.For is null || !Within(source as DependencyObject, _keys));

    uint? _rightPointer;

    void RightDown(uint id)
    {
        _rightPointer = id;
        _layers.PressLayers(true);
    }

    void RightUp(object sender, PointerRoutedEventArgs e)
    {
        if (_rightPointer == e.Pointer.PointerId) EndRightPress();
    }

    void EndRightPress()
    {
        if (_rightPointer is null) return;
        _rightPointer = null;
        _layers.PressLayers(false);
    }

    static bool Within(DependencyObject? one, DependencyObject whole)
    {
        while (one is not null && one != whole) one = Microsoft.UI.Xaml.Media.VisualTreeHelper.GetParent(one);
        return one is not null;
    }

    readonly Grid _around;

    /// <summary>段を指す面。どこも押せるので、矢印を手の形にする。</summary>
    sealed partial class Field : Grid
    {
        public Field() => ProtectedCursor = InputSystemCursor.Create(InputSystemCursorShape.Hand);
    }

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

    /// <summary>
    /// いちばん手前の画面の、どこを指しているか（null は、離れた）。文の上なら、その場で訳になる。右下の印の上なら、絵が少し傾いて、押すと段に分かれることのさわりを見せる。
    /// 止まっている間は、右下の印の上のほかは、どこを押しても起動する（Call）。
    /// </summary>
    void Look(Point? at)
    {
        if (_scene != Scene.Home || _folding) at = null;
        if (at is { } seen) _seen = seen;
        Glow(at is { } p && OnLayers(p));
        if (_scene == Scene.Home) _layers.Point(at is not null);
        Over(at is not null);
        Read(at is { } q && _world.Has(q));
        Call(at is { } r && !OnLayers(r));
    }

    /// <summary>いちばん手前の場面で、矢印が最後にいた所。</summary>
    Point _seen;

    /// <summary>「中を見る」の印を指した・離れた。</summary>
    void Glow(bool on)
    {
        if (_scene != Scene.Home || _folding) on = false;
        _world.Glow(on);
        if (_glow == on) return;
        _glow = on;
        if (_scene != Scene.Home) return;
        if (on) _layers.Point(true);
        Tip(_layersTip, on, "中を見る", true);
    }

    bool _glow;

    bool OnLayers(Point p) => p.Y > _stage.ActualHeight - Foot && p.X > _stage.ActualWidth - _layers.ActualWidth;

    /// <summary>右の印は、開いている間だけ「閉じる」として押せる（閉じている間は、画面のどこを押しても開く）。</summary>
    void Closable(bool on)
    {
        (_layers.IsHitTestVisible, _layers.IsTabStop) = (on, on);
        AutomationProperties.SetAccessibilityView(_layers, on ? AccessibilityView.Control : AccessibilityView.Raw);
    }

    // ---- 浮かび上がる言葉 ----

    /// <summary>印の点の、左上の場所。</summary>
    Point Seat(bool right) => new(right ? _stage.ActualWidth - Edge - DotMark.Side : Edge, _stage.ActualHeight - (Foot + DotMark.Side) / 2);

    void Pass(Point at, double time)
    {
        foreach (var (mark, right) in new[] { (_power, false), (_layers, true) })
            if (mark.IsHitTestVisible && Seat(right) is var seat) mark.Pass(new Vector2((float)(at.X - seat.X), (float)(at.Y - seat.Y)), time);
    }

    void Tip(Pop tip, bool near, string name, bool right, string? told = null, string? value = null, float rise = 9)
    {
        if (!near || _folding || LaneOf.ContainsKey(_scene) && !right)
        {
            tip.Hide();
            Dim(false);
            return;
        }
        tip.Set(name, value, told, big: right || name.Length == 0 ? 20 : 25, right: right, beside: true);
        const double gap = 14;
        // ふつうは印の横に。選ぶ場面では、横にほかの印が並ぶので、上に
        var over = LaneOf.ContainsKey(_scene);
        var mark = Seat(right);
        var x = over ? mark.X + DotMark.Side - tip.Tab.Width : right ? mark.X - gap - tip.Tab.Width : mark.X + DotMark.Side + gap;
        var y = over ? mark.Y - 10 - tip.Tab.Height : _stage.ActualHeight - (Foot + tip.Tab.Height) / 2;
        tip.Move(Snap(x, y), false);
        Dim(x + tip.Width > _cue.Margin.Left && x < _cue.Margin.Left + _cue.Width);

        // 狭い窓では、真ん中の物が言葉の下になるので、その間だけ引っ込める
        void Dim(bool on)
        {
            if (_cue.IsHitTestVisible) Fade.To(_cue, on ? 0 : 1, 120);
        }
        var (dx, dy) = (mark.X - x, mark.Y - y);
        tip.Show([.. (right ? _layers : _power).Dots.Select(p => new Point(p.X + dx, p.Y + dy))], right ? 120 : 50, rise);
        if (told is not null) Motion.After(520, () => tip.Tell());
    }

    readonly Pop _cornerTip = new();

    /// <summary>題名の帯の左上の印を指した: 右下の印と同じ言葉を、名前の右どなりに出す（することも同じ）。帯の中なら、どの場面でも絵や文にかぶらない。beside は、印と名前の右の端。</summary>
    public void Corner(bool near, double beside = 0)
    {
        if (!near || _folding)
        {
            _cornerTip.Hide();
            return;
        }
        _cornerTip.Set(_scene == Scene.Home ? "中を見る" : "閉じる", big: 20);
        _cornerTip.Move(Snap(beside, (NeoWindow.BarHeight - _cornerTip.Tab.Height) / 2), false);
        _cornerTip.Show([new((float)(27 - beside), 12), new((float)(35 - beside), 19)], 120, -9);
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
            Motion.After(2200, () => _power.Point(false), true);
        });
    }

    readonly Microsoft.UI.Dispatching.DispatcherQueueTimer _wait;
    Lane? _pointed;
    bool _toured, _touring;
    Point? _since;

    /// <summary>段を指す: ほかの段が暗くなり、その段から糸が立って、名前といまの値が出る。少し待つと、短い説明が開く。場所は段ごとに決まっていて、矢印にはついて行かない。</summary>
    void Point(Lane? lane, bool brief = false)
    {
        if (_scene != Scene.Inside || lane == _pointed) return;
        _pointed = lane;
        _world.Mark(lane);
        _wait.Stop();
        var tip = _laneTip;
        tip.Hush(90);
        if (lane is not { } fresh)
        {
            Motion.After(120, () => { if (_pointed is null) tip.Hide(); }); // すぐ隣の段へ移るだけなら、閉じない
            return;
        }
        var (value, told) = (brief ? null : _values.GetValueOrDefault(fresh), brief ? null : Telling(fresh));
        _wait.Start();
        if (tip.Turn(What(fresh), value, told, 22, !Low(fresh)))
        {
            Seat(fresh, true);
            return;
        }
        tip.Hide(false);
        tip.Set(What(fresh), value, told, big: 22, stem: !Low(fresh));
        Seat(fresh, false);
        tip.Show([.. Enumerable.Range(0, 6).Select(i => new Point(tip.Cell / 2, tip.Tab.Height + i * tip.Cell))], 40, Low(fresh) ? -9 : 9);
    }

    /// <summary>段の名前を出す横の位置: 文の始まりから、少し入った所。</summary>
    double Start(Lane lane) => _world.PlaceOf(lane).X + 64;

    /// <summary>上に名前を出す場所が無い段（いちばん上など）は、下に出す。</summary>
    bool Low(Lane lane) => _world.Span(lane, Start(lane)).Top < 40 + 82;

    /// <summary>はじめて中を開いたとき 1 度だけ、本体が進む順に、下の段から名前を見せていく。指を動かしたら、そこでやめる。</summary>
    async void Tour()
    {
        if (_toured || !Motion.On) return;
        (_toured, _touring, _since, _aim) = (true, true, null, null);
        await Task.Delay(620);
        Lane? last = null;
        foreach (var lane in new[] { Lane.Screen, Lane.Read, Lane.Turn, Lane.Ground, Lane.Text })
        {
            if (!_touring || _scene != Scene.Inside) return;
            if (last is { } below) _world.Rise(below, lane);
            Point(lane, brief: true);
            _wait.Stop();
            last = lane;
            await Task.Delay(700);
        }
        if (!_touring || _scene != Scene.Inside) return;
        _touring = false;
        Point(null);
    }

    // ---- 場面 ----

    void Open(Lane lane)
    {
        if (_scene == Scene.Inside) Go(SceneOf(lane));
    }

    /// <summary>1 つ手前へ戻る（左上の名前・Esc・右クリック・決めたとき）。いちばん手前では、中を見る。</summary>
    public void Back() => Go(_scene == Scene.Inside ? Scene.Home : Scene.Inside);

    /// <summary>広げる・縮める（キーから）: はじめの小さい姿なら中まで開き、どの場面からでも 1 回で小さい姿に戻る。</summary>
    public void Widen() => Go(_scene == Scene.Home ? Scene.Inside : Scene.Home);

    void Go(Scene to, bool animate = true)
    {
        if (_scene == to) return;
        EndRightPress();
        Cover(); // 言語を替えた直後なら、前の絵を待たずに外す
        var keyboard = _look.FocusState == FocusState.Keyboard || _lanes.Values.Any(b => b.FocusState == FocusState.Keyboard) || _choices.TryGetValue(_scene, out var used) && used.Keyboard;
        _keys?.Hide();
        var from = _scene;
        _scene = to;
        HideStoppedTip();
        var how = keyboard ? FocusState.Keyboard : FocusState.Pointer;
        _look.Visibility = to == Scene.Home ? Visibility.Visible : Visibility.Collapsed;
        _around.Visibility = _targets.Visibility = to == Scene.Inside ? Visibility.Visible : Visibility.Collapsed;
        _touring = false;
        _pointed = null;
        _wait.Stop();
        foreach (var tip in new[] { _laneTip, _powerTip, _layersTip, _cornerTip, _badgeTip, _cueTip }) tip.Hide(animate && to != Scene.Home && from != Scene.Home); // 窓の大きさが変わるときは、置いてきぼりにならないように、すぐ消す
        _cue.Show(false, false); // 窓が広がる前に消す（広がると、真ん中の場所が変わる）
        Teach(false);
        if (to == Scene.Home || from == Scene.Home) Folded?.Invoke(to != Scene.Home, animate); // 窓の大きさを先に決めてから、カメラを動かす
        Look(null);
        Titled?.Invoke(LaneOf.TryGetValue(to, out var named) ? What(named) : "kasane", to != Scene.Home);

        // 選ぶ場面では、絵を窓の下まで使う（起動の印は引っ込める。右下の閉じる印は、どこでも同じ所に残る）
        var choosing = LaneOf.ContainsKey(to);
        _layers.Show(to != Scene.Home, animate: animate);
        Closable(to != Scene.Home);
        _layers.Name("閉じる");
        _power.IsHitTestVisible = !choosing;
        if (!choosing) _power.Visibility = Visibility.Visible;
        Fade.To(_power, choosing ? 0 : 1, animate ? choosing ? 120 : 220 : 1);
        if (choosing) Motion.After(animate ? 140 : 1, () => { if (LaneOf.ContainsKey(_scene)) _power.Visibility = Visibility.Collapsed; });
        if (LaneOf.TryGetValue(from, out var left))
        {
            var choices = _choices[from];
            choices.Told = from != Scene.Turn || _world.Told;
            var wait = choices.Close(animate);
            _world.Leave(left, animate, Motion.On && to != Scene.Home ? wait : 0); // いちばん手前へ直接行くときは、すぐ後の Split が続きを決める
            Motion.After(animate ? wait + 120 : 1, () =>
            {
                if (_scene == from) return;
                choices.Visibility = Visibility.Collapsed;
                Shed(from, choices);
            });
        }
        if (LaneOf.TryGetValue(to, out var lane))
        {
            var choices = ChoicesOf(to);
            Check(to, choices);
            choices.Visibility = Visibility.Visible;
            choices.UpdateLayout();
            choices.Told = to != Scene.Turn || _world.Told;
            _world.Enter(lane, animate, choices.Told);
            choices.Open(animate ? 430 : 0); // カメラが正面に着いてから、同じ絵の上で点に戻っていく
            DispatcherQueue.TryEnqueue(() => { if (!_closed) choices.Enter(how); });
        }
        else if (!LaneOf.ContainsKey(from) || to == Scene.Home) _world.Split(to == Scene.Inside, animate);
        if (to == Scene.Inside && from == Scene.Home && animate) Tour();
        // はじめて入った場面では、何を選ぶ所かを。2 度目からの翻訳の場面では、訳がいま動いているかを知らせる
        if (!Meet(to) && to == Scene.Turn) Motion.After(animate ? 900 : 300, () => { if (_scene == Scene.Turn) BadgeTip(true, brief: true); });
        if (to == Scene.Inside) DispatcherQueue.TryEnqueue(() => { if (!_closed) _lanes[LaneOf.GetValueOrDefault(from, Lane.Text)].Focus(how); });
        if (to == Scene.Home) DispatcherQueue.TryEnqueue(() => { if (!_closed) _look.Focus(how); });
        Say();
    }

    /// <summary>窓の大きさが変わり始めた（home はたたんだ大きさ）・決まった（null）。</summary>
    public void Fold(Vector2? home)
    {
        _folding = home is not null;
        _world.Fold(home);
        if (!_folding) Rim(0, 0);
        Look(null);
        if (!_folding) Guide();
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

    void Key(object sender, KeyRoutedEventArgs e)
    {
        if (_keys?.For is not null)
        {
            // 欄に打っている間は、場面を動かさない。Tab で欄の外へ出たあとも、Esc で閉じられる
            if (e.Key == VirtualKey.Escape) _keys.Hide();
            e.Handled |= e.Key == VirtualKey.Escape;
            return;
        }
        if (e.Key is VirtualKey.Control or VirtualKey.Menu) Feel();
        if (Down(0x11) || Down(0x12)) return; // 訳しはじめるキーの並びの途中（T だけを、見比べるキーと取り違えない）
        if (e.Key == VirtualKey.Escape && _scene != Scene.Home) Back();
        else if (_choices.TryGetValue(_scene, out var choices) && e.Key is VirtualKey.Left or VirtualKey.Right or VirtualKey.Up or VirtualKey.Down)
            choices!.Step(e.Key == VirtualKey.Left ? -1 : e.Key == VirtualKey.Right ? 1 : 0, e.Key == VirtualKey.Up ? -1 : e.Key == VirtualKey.Down ? 1 : 0);
        else if (e.Key == VirtualKey.Enter && choices?.Commit() == true) { }
        else if (Knobs is not null && e.Key is VirtualKey.M or VirtualKey.T or VirtualKey.L or VirtualKey.F or VirtualKey.D or VirtualKey.K or VirtualKey.O or VirtualKey.S or VirtualKey.H or VirtualKey.G or VirtualKey.W or VirtualKey.R or VirtualKey.N) Compare(e.Key);
        else return;
        e.Handled = true;
    }

    /// <summary>見比べる: M で印、T で説明の出方、L で点の替わり方、F で中を見るときの字のまわりの外、D で翻訳の段の点の大きさ、K で起動の印の点が当たるか、O で止まっているときの左上の印、S で訳し始めの動き、H で指したときの間合い、G で起動・停止のときの傾き、W で試しの起動・停止をいつも遅れさせるか、R で起動のとき先に「RUN」を出すかを替える（形が決まるまで。S だけは、次に開いても残る）。</summary>
    void Compare(VirtualKey key)
    {
        if (key == VirtualKey.O)
        {
            One = !One;
            Woken?.Invoke(Running || Starting);
        }
        else if (key == VirtualKey.L) Cells.Way = Next(Cells.Ways, Cells.Way);
        else if (key == VirtualKey.F) _world.Ground(Next(World.Floors, World.Floor));
        else if (key == VirtualKey.H) Tempo.Now = Tempo.All[(Array.IndexOf(Tempo.All, Tempo.Now) + 1) % Tempo.All.Length];
        else if (key == VirtualKey.K) DotMark.Touch = !DotMark.Touch;
        else if (key == VirtualKey.G) World.Tilting = Next(World.Tilts, World.Tilting);
        else if (key == VirtualKey.W) _heavy = !_heavy;
        else if (key == VirtualKey.R) Herald = !Herald;
        else if (key == VirtualKey.N)
        {
            Prefs.NeoFollow = !Prefs.NeoFollow; // これも残る
            if (_pointed is { } here) Seat(here, true);
        }
        else if (key == VirtualKey.S) Prefs.NeoStart = Next([.. Onset.Ways.Select(w => w.Name)], Prefs.NeoStart); // これと N は、次に開いても残る
        else if (key == VirtualKey.D)
        {
            Turning.Dot = Next(Turning.Dots, Turning.Dot);
            _world.Dots();
        }
        else
        {
            if (key == VirtualKey.M) Sign.Kind = Next(Sign.Kinds, Sign.Kind);
            else Pop.Way = Next(Pop.Ways, Pop.Way);
            foreach (var choices in _choices.Values) choices.Remark();
            if (_pointed is { } lane)
            {
                Point(null);
                Point(lane);
            }
            foreach (var mark in new[] { _power, _layers })
                if (mark.IsNear)
                {
                    mark.Point(false);
                    mark.Point(true);
                }
        }
        Naming(key);
        var said = ++_said;
        Motion.After(1500, () => { if (_said == said) Fade.To(_note, 0, 400); }, true);

        static string Next(string[] all, string now) => all[(Array.IndexOf(all, now) + 1) % all.Length];
    }

    /// <summary>見比べる物の、いまの見た目の名前を出す。</summary>
    void Naming(VirtualKey key)
    {
        _note.Text = key switch
        {
            VirtualKey.L => Cells.Way switch { "water" => "替わり方: 水の輪", "wave" => "替わり方: いつもぱらぱら", "short" => "替わり方: 短く控えめ", "cut" => "替わり方: 動かさずにぱっと", _ => "替わり方: はじめだけぱらぱら" },
            VirtualKey.F => World.Floor switch { "melt" => "字のまわりの外: 溶かして無くす", "dots" => "字のまわりの外: 点の絵", _ => "字のまわりの外: 輪郭と薄い背景" },
            VirtualKey.D => Turning.Dot switch { "small" => "翻訳の点: 小さめ", "fine" => "翻訳の点: もっと小さめ", _ => "翻訳の点: はじめの大きさ" },
            VirtualKey.O => One ? "止まっているときの印: 四角 1 枚" : "止まっているときの印: 2 枚のまま",
            VirtualKey.S => "訳し始め: " + Onset.Ways.First(w => w.Name == Prefs.NeoStart).Label,
            VirtualKey.H => "指したときの間合い: " + Tempo.Now.Label,
            VirtualKey.G => World.Tilting switch { "deep" => "傾き: 前からの大きさ", "none" => "傾き: 傾けない", _ => "傾き: 軽く。遅れたら、こらえる" },
            VirtualKey.W => _heavy ? "試しの起動・停止: いつも遅れる（6.5 秒）" : "試しの起動・停止: ふつう",
            VirtualKey.R => Herald ? "起動: 「RUN」を出してから動き出す" : "起動: すぐに動き出す",
            VirtualKey.N => Follows ? "中を見るときの名札: 矢印の左右に付いてくる" : "中を見るときの名札: 決まった場所",
            VirtualKey.K => DotMark.Touch ? "印の点: ぶつかって押し合う" : "印の点: すり抜ける",
            VirtualKey.M => Sign.Kind switch { "letters" => "印: 点の A〜D", "lines" => "印: 線の A〜D", "serif" => "印: 大きな A〜D", _ => "印: 点の形" },
            _ => Pop.Way switch { "thread" => "言葉: 細い糸から面が開く", "fall" => "言葉: 1 字ずつ降りてくる", "dust" => "言葉: 点がほどけて字になる", _ => "言葉: 升が灯って札になる" },
        };
        _said++;
        Fade.To(_note, 1, 80);
    }

    /// <summary>作っている間だけ、題名の帯に並べる、見比べるキーと同じ印（出していないときは null。Knobs.Shown）。</summary>
    public Knobs? Knobs { get; private set; }

    /// <summary>見比べる印を、設定に合わせて作る・外す。帯に置くのは窓の側。替わったら true。</summary>
    public bool Tools()
    {
        if (Controls.Knobs.Shown == Knobs is not null) return false;
        if (Knobs is not null)
        {
            Knobs = null;
            _said++;
            Fade.To(_note, 0, 80);
            return true;
        }
        Knobs = new Knobs([('M', "印", "選ぶ所の印"), ('T', "言葉", "説明の出方"), ('L', "点", "点の替わり方"), ('F', "外", "中を見るときの、字のまわりの外"), ('D', "粒", "翻訳の段の点の大きさ"), ('K', "当り", "印の点が当たるか"),
            ('O', "四角", "止まっているときの左上の印"), ('S', "始め", "訳し始めの動き"), ('H', "間", "指したときの間合い"), ('N', "名札", "中を見るときの名札の場所"), ('G', "傾き", "起動・停止のときの傾き"), ('R', "run", "起動のとき、先に「RUN」を出すか"), .. Trial ? [('W', "遅れ", "試しの起動・停止を遅れさせる")] : Array.Empty<(char, string, string)>()]);
        Knobs.Turned += key => Compare((VirtualKey)key);
        Knobs.Near += key =>
        {
            if (key is { } on) Naming((VirtualKey)on);
            else
            {
                _said++;
                Fade.To(_note, 0, 300);
            }
        };
        return true;
    }

    int _said;

    /// <summary>止まっている間の左上の印を、四角 1 枚にするか（動くと、もう 1 枚が重なる）。</summary>
    public static bool One { get; private set; } = Environment.GetEnvironmentVariable("KASANE_STAGE_OFF") != "two";

    void Place()
    {
        foreach (var (lane, button) in _lanes)
        {
            var at = _world.PlaceOf(lane);
            Canvas.SetLeft(button, at.X);
            Canvas.SetTop(button, at.Y);
            (button.Width, button.Height) = (Math.Max(44, at.Width), at.Height);
        }
        Guide();
    }

    // ---- 確かめる用 ----

    /// <summary>
    /// --stage home|inside|turn|ground|text（その場面で開く）、--stage-on（窓を訳しているときの見え方）、--stage-ready（動いていて、訳している窓がまだ無いときの見え方）、--stage-mark 0〜4（その段に触れた見え方）、
    /// --stage-glow（正面で指した見え方）、--stage-hello（はじめて開いたときの、起動の案内）、
    /// --stage-do 手順（下の Act。本物のマウスは動かさずに、触った動きを見る）
    /// </summary>
    void Try()
    {
        var given = Environment.GetCommandLineArgs();
        string? Text(string name) => Array.IndexOf(given, name) is >= 0 and var i && i + 1 < given.Length ? given[i + 1] : null;
        if (given.Contains("--stage-on")) _pretend = Pretend(1);
        if (given.Contains("--stage-ready")) _pretend = Pretend();
        Say();
        Loaded += (_, _) => DispatcherQueue.TryEnqueue(() =>
        {
            if (_closed) return;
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
    /// move:横:縦:ミリ秒（矢印をそこまで動かす。位置は絵の面の中の割合）、click（矢印の所を押す）、out（矢印が外へ出る）、go:場面、back、rest、key:M|T|L|F|Left|Right|Up|Down、power、
    /// click:ミリ秒（右下の「閉じる」をその間押してから離す）、right:ミリ秒（右クリック）、right:ミリ秒:cancel（取り消し）、
    /// bar:0か1:0か1（題名の帯の、前のパネルの印・設定の印を、離す・指す）、
    /// chord:ミリ秒（訳しはじめるキーを本当に押したことにして、その間押し続ける）、
    /// 本体の様子を替える windows:数・load:翻訳エンジン・trouble:知らせ、cue（下の真ん中の物を押す）、鍵の欄に type:字数・save・ask（どれも、書き込まない試しの間だけ）。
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
            if (_closed) return;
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
                        if (_closed) return;
                    }
                    break;
                case "right":
                    if (_scene == Scene.Home || _keys?.For is not null || part.Length < 3 || !int.TryParse(part[2], out var msRight) || msRight < 0) break;
                    RightDown(0);
                    await Task.Delay(msRight);
                    if (_closed) return;
                    if (_rightPointer != 0) break;
                    EndRightPress();
                    if (part.Length < 4 || part[3] != "cancel") Back();
                    break;
                case "click":
                    if (OnCue(at)) Answer();
                    else if (_scene is Scene.Home or Scene.Inside && OnPower(at))
                        Toggle();
                    else if (_scene == Scene.Home)
                    {
                        _touched = true;
                        ClickHome();
                    }
                    else if (OnLayers(at))
                    {
                        if (part.Length > 2 && int.TryParse(part[2], out var hold) && hold > 0)
                        {
                            _layers.PressLayers(true);
                            await Task.Delay(hold);
                            if (_closed) return;
                            _layers.PressLayers(false);
                        }
                        Back();
                    }
                    else if (_scene == Scene.Inside) { if (_world.At(at) is { } lane) Open(lane); else Go(Scene.Home); }
                    else _choices[_scene].PressUnder(at);
                    break;
                case "out":
                    over.Visibility = Visibility.Collapsed;
                    Hover(null);
                    break;
                case "go": Go(Enum.Parse<Scene>(part[2], true)); break;
                case "back": Back(); break;
                case "rest": Rest(); break; // 窓をしまうときと同じ戻り方
                case "power": Toggle(); break;
                case "windows": _pretend = Pretend(int.Parse(part[2])); Say(); break;
                case "say": Live.Set("source_lang", part[2]); break; // 読む言語を替える
                case "load": _pretend = Pretend(0, "loading", part[2]); Say(); break;
                case "trouble": _pretend = Pretend(0, "error", null, part[2]); Say(); break;
                case "corner": // 題名の帯の左上の印を指す・離す
                    Headed?.Invoke(!_cornerTip.Shown);
                    break;
                case "bar": (part[2] == "0" ? _panel : _dials).Point(part[3] == "1"); break; // 題名の帯の右の印を指す・離す
                case "cue": Answer(); break;
                case "chord":
                    var (held, since) = (int.Parse(part[2]), System.Diagnostics.Stopwatch.StartNew());
                    Feel(() => since.ElapsedMilliseconds is var ms && ms < held + 240 ? (true, ms > 110, ms > 220) : default);
                    break;
                case "type" when Trial: _keys?.Try(new string('x', int.Parse(part[2]))); break;
                case "save" when Trial: _keys?.Press(); break;
                case "ask" when Trial: _keys?.Tell(); break;
                case "key" when part[2] is "Left" or "Right" or "Up" or "Down": _choices[_scene].Step(part[2] == "Left" ? -1 : part[2] == "Right" ? 1 : 0, part[2] == "Up" ? -1 : part[2] == "Down" ? 1 : 0); break;
                case "key" when part[2] == "Enter": _choices[_scene].Commit(); break;
                case "key": Compare(Enum.Parse<VirtualKey>(part[2])); break;
            }
        }

        bool OnPower(Point p) => p.Y > _stage.ActualHeight - Foot && p.X < _power.Width;
        bool OnCue(Point p) => _scene == Scene.Home && _cue.IsHitTestVisible && new Rect(_cue.Margin.Left, _cue.Margin.Top, _cue.Width, _cue.Height).Contains(p);
        void Hover(Point? p)
        {
            if (p is { } passed) Pass(passed, Environment.TickCount64);
            if (_scene != Scene.Inside && _scene != Scene.Home)
            {
                var close = p is { } o && OnLayers(o);
                _layers.Point(close);
                _choices[_scene].PointUnder(close ? null : p);
            }
            else
            {
                var cue = p is { } c && OnCue(c);
                var (power, layers) = (!cue && p is { } a && OnPower(a), _scene == Scene.Inside && p is { } b && OnLayers(b));
                if (power || !_calling) _power.Point(power);
                _cue.Point(cue);
                if (_scene == Scene.Home) Look(power || cue ? null : p);
                else
                {
                    _layers.Point(layers);
                    _touring = false;
                    if (p is { } q && !power && !layers) Aim(q);
                    else Point(null);
                    _world.Gaze(_pointed == Lane.Read ? p : null);
                }
            }
        }
    }
}
