using System.Runtime.InteropServices;
using Kasane.Panel.Controls;
using Kasane.Panel.Services;
using Microsoft.UI.Input;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Automation.Peers;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Controls.Primitives;
using Microsoft.UI.Xaml.Hosting;
using Microsoft.UI.Xaml.Input;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml.Media.Imaging;
using Windows.Graphics;
using Path = Microsoft.UI.Xaml.Shapes.Path;

namespace Kasane.Panel.Pages;

/// <summary>
/// 見本 2 枚（横長と縦長）の置き場所と動き。並びは <see cref="SampleLayout"/>、引く・戻すは <see cref="Pull"/>、帯とつながる形は <see cref="Melt"/> が決め、
/// ここは 1 コマごとに部品を置く。
/// - 横長の − は 2 枚ともしまい、もう一度で出す。縦長の × は縦長だけをしまう。縦長の ⌄ は、横長もしまってあれば一緒に出す。しまっても帯は残る。
/// - 帯をつかんで引くと、はじめは帯とつながったまま付いてきて、離れると別の窓になる。設定の切り替えが載る帯のどこかに重ねて放すと、元の所へ戻る
///   （横長は、重ねた所で帯につながり、帯に沿って滑る。縦長は、窓のまま自分の帯へ戻る）。
/// - 切り離した見本の帯には「戻す」が出る。窓の − はその窓をたたみ、□ は元の所へ戻し、× は戻してしまう。中身はどこをつかんでも動かせる。
/// - しまう・出すで、印の場所は動かない（同じ所を続けて押せる）。
/// </summary>
public sealed partial class DisplayPage
{
    const double Reach = SampleLayout.Reach;

    static readonly Windows.UI.ViewManagement.UISettings Motion = new();

    Stand _left = null!, _tall = null!;
    SampleLayout _at = new();
    /// <summary>横長をしまってあるか（縦長も一緒にしまう）と、縦長だけをしまってあるか。次に開いたときも同じ。</summary>
    bool _folded, _tallShut;

    void MakeFloat()
    {
        (_folded, _tallShut) = (Prefs.SampleFolded, Prefs.TallFolded);
        _left = new Stand(this, "見本", false, new(LeftBarShade, LeftShade, LeftFrame, Slot, LeftBody, LeftLine, TitleRow, WindowMarks, TitleBack, Contents));
        _tall = new Stand(this, "縦長の見本", true, new(TallBarShade, TallShade, TallFrame, TallSlot, TallBody, TallLine, TallTitle, TallMarks, TallBack, TallContents));
        Canvas.SetZIndex(TabLine, 6);
        foreach (var tab in new[] { HowItem, LookItem, FitItem })
        {
            tab.Checked += (_, _) => MoveLine();
            tab.SizeChanged += (_, _) => Arrange();
        }
        NameRow.SizeChanged += (_, _) => Arrange();
        SideCard.SizeChanged += (_, _) => Put();
        Front.PointerWheelChanged += OnWheel;
        // ほかの頁を見ている間は、切り離した窓も隠し、動きは終わらせておく
        RegisterPropertyChangedCallback(VisibilityProperty, (_, _) =>
        {
            var shown = Visibility == Visibility.Visible;
            if (!shown) Finish();
            foreach (var one in new[] { _left, _tall }) one.ShowWindow(shown);
        });
        MakeBands();
    }

    /// <summary>
    /// はみ出した中身を見せないように、部品の大きさで切る。合成の側の切り抜きなので、大きさには自分で付いてくる。
    /// UIElement.Clip を使い、しまう・出すの 1 コマごとに枠を変えると、続けて押したあとに
    /// Microsoft.UI.Xaml.dll の中で落ちた（枠を作り直しても、使い回しても。2026-12-26）。
    /// </summary>
    static void CutToSize(UIElement one) => ElementCompositionPreview.GetElementVisual(one).Clip = Tilt.Compositor.CreateInsetClip();

    /// <summary>パネルを閉じるときに、切り離した窓も閉じる（残すとパネルが終わらない）。</summary>
    public void CloseFloat()
    {
        Sleep();
        _left.Close();
        _tall.Close();
    }

    // ---- しまう・出す ----

    void Put(bool folded, bool tallShut)
    {
        if (_folded != folded) Prefs.SampleFolded = _folded = folded;
        if (_tallShut != tallShut) Prefs.TallFolded = _tallShut = tallShut;
        Arrange();
    }

    /// <summary>横長の − で、縦長も一緒に動くか（どちらも元の所にあり、縦長だけをしまってはいないとき）。</summary>
    bool Both => _left.AtHome && _tall.AtHome && _at.HasTall && !_tallShut;

    // ---- 並べる ----

    /// <summary>つないで動かす値の、行き先と、そこからのずれ。</summary>
    struct Rest
    {
        public double At, Speed;
    }

    double[]? _goal;
    readonly Rest[] _rest = new Rest[Enum.GetValues<SampleLayout.Flow>().Length];
    (SampleLayout.Kind, bool, bool, bool, bool)? _key;
    double _tabs;

    double Now(SampleLayout.Flow part) => _goal![(int)part] + _rest[(int)part].At;

    /// <summary>
    /// 頁の大きさと、見本のしまい方から並べ直す。しまい方や形が変わったときは、いまの見え方からばねでつなぐ。大きさだけが変わったときは、そのまま付いていく。
    /// </summary>
    void Arrange()
    {
        if (_left is null || !(ActualWidth > 0)) return;
        var small = ActualWidth < 600;
        NameRow.Padding = new Thickness(small ? 16 : 36, small ? 10 : 14, _goal is null ? small ? 16 : 40 : _at.Right, small ? 10 : 12);
        if (!(NameRow.ActualHeight > 0)) return;
        _tabs = new[] { HowItem, LookItem, FitItem }.Sum(t => Math.Max(0, t.DesiredSize.Width - t.Padding.Left - t.Padding.Right + 24));
        var (folded, shut) = (_folded && !_left.Opens && !_tall.Opens, _tallShut && !_tall.Opens);
        var (away, tallAway) = (_left.Pull.Mode == Hold.Free, _tall.Pull.Mode == Hold.Free);
        var next = SampleLayout.Solve(new(ActualWidth, ActualHeight, NameRow.ActualHeight, _ratio, _goal is null ? null : _at.Shape)
        {
            Folded = folded, TallShut = shut, Out = away, TallOut = tallAway, Tabs = _tabs + 134, Text = Motion.TextScaleFactor,
        });
        var key = (next.Shape, folded, shut, away, tallAway);
        var to = next.Values();
        var (had, had0) = (_at.HasTall, _goal);
        if (had0 is not null && _key != key && Motion.AnimationsEnabled && Visibility == Visibility.Visible)
        {
            for (var i = 0; i < to.Length; i++) _rest[i].At += had0[i] - to[i];
            Wake();
        }
        if (had != next.HasTall)
        {
            // 縦長の見本は、場所ができたときに、それだけが少し右から入ってくる
            foreach (var part in new[] { SampleLayout.Flow.TallX, SampleLayout.Flow.TallY, SampleLayout.Flow.TallWidth, SampleLayout.Flow.TallHeight }) _rest[(int)part] = default;
            if (next.HasTall && !_fresh && had0 is not null && Motion.AnimationsEnabled)
            {
                _rest[(int)SampleLayout.Flow.TallX].At = 24;
                Wake();
            }
        }
        (_goal, _at, _key) = (to, next, key);
        NameRow.Padding = new Thickness(next.Left, small ? 10 : 14, next.Right, small ? 10 : 12);
        Body.Padding = new Thickness(next.ListX, 4, 0, small ? 32 : 40);
        Scale.Width = next.ListWidth < 480 ? 150 : 240; // 狭いときも「既定に戻す」まで入るように
        FitNote();
        FitTabs();
        ShowStage();
        ShowBands();
        Put();
        ShowMarks();
    }

    /// <summary>一言の出る所: 横（広い頁では下）に場所があればそこ、無ければ絵のすぐ下の段。</summary>
    void FitNote()
    {
        if (_at.Side is { } side)
        {
            _side = side;
            Canvas.SetLeft(SideNote, side.X);
            (SideNote.Width, SideNote.Height) = (Math.Max(0, side.Width), Math.Max(0, side.Height));
            // 横では下の端を見本にそろえ、行が増えたら上へ伸びる。広い頁では、見本の下から下へ
            var hangs = _at.Shape == SampleLayout.Kind.Stage;
            SideCard.VerticalAlignment = hangs ? VerticalAlignment.Top : VerticalAlignment.Bottom;
            // 横の狭い所では、長い説明も入るように小さめの字で
            var slim = !hangs && side.Width < 236;
            (SideText.FontSize, SideText.LineHeight) = slim ? (12, 18) : (14, 21);
            SideCard.Padding = slim ? new Thickness(10, 8, 10, 9) : new Thickness(12, 10, 12, 11);
            // 2 行分の高さは、はじめから取っておく（たいていの説明は、替わっても高さが変わらない。長い説明では、動きを付けずに伸びる）
            SideText.MinHeight = SideText.LineHeight * 2 * Motion.TextScaleFactor;
        }
        var beside = _at.Side is not null;
        Microsoft.UI.Xaml.Controls.Panel to = beside ? SideInner : NoteBox;
        if (SampleTools.Parent is Microsoft.UI.Xaml.Controls.Panel from && from != to)
        {
            from.Children.Remove(SampleTools);
            to.Children.Add(SampleTools);
        }
        Grid.SetRow(SampleTools, beside ? 1 : 0);
        Grid.SetColumn(SampleTools, beside ? 0 : 1);
        SampleTools.Margin = beside ? new Thickness(0, 8, 0, 0) : new Thickness(12, 0, 0, 0);
    }

    /// <summary>帯の幅に合わせて、題の印・□ と ×・タブの余白の順に減らし、3 つのタブを入れる。</summary>
    void FitTabs()
    {
        var room = _at.BarWidth;
        WindowMark.Visibility = room < _tabs + 134 ? Visibility.Collapsed : Visibility.Visible;
        _left.Tight = room < _tabs + 100;
        var pad = room < _tabs + 36 ? 7 : 12;
        foreach (var tab in new[] { HowItem, LookItem, FitItem })
            if (tab.Padding.Left != pad) tab.Padding = new Thickness(pad, 0, pad, 0);
    }

    void ShowMarks()
    {
        _left.ShowMarks();
        _tall.ShowMarks();
    }

    // ---- 1 コマ ----

    bool _running;
    TimeSpan _last;

    void Wake()
    {
        if (_running) return;
        (_running, _last) = (true, TimeSpan.Zero);
        CompositionTarget.Rendering += Tick;
    }

    void Sleep()
    {
        if (!_running) return;
        _running = false;
        CompositionTarget.Rendering -= Tick;
    }

    void Tick(object? sender, object e)
    {
        var time = ((RenderingEventArgs)e).RenderingTime;
        var dt = _last == TimeSpan.Zero ? 1 / 60.0 : Math.Clamp((time - _last).TotalSeconds, 0, 0.05);
        _last = time;
        if (!Move(dt)) Sleep();
    }

    /// <summary>動きを 1 歩進めて、置き直す。まだ動くなら true。</summary>
    bool Move(double dt)
    {
        var live = false;
        for (var i = 0; i < _rest.Length; i++)
        {
            if (_rest[i] is { At: 0, Speed: 0 }) continue;
            // 縦長は、少し遅れて付いてくる
            var pace = (SampleLayout.Flow)i switch { SampleLayout.Flow.TallHeight => 12, SampleLayout.Flow.TallY or SampleLayout.Flow.TallWidth => 14, SampleLayout.Flow.TallX => 15, _ => 17 };
            live |= Settle(ref _rest[i], pace, 1, 0.15);
        }
        live |= Settle(ref _lineX, 20, 0.8, 0.1) | Settle(ref _lineWidth, 20, 0.8, 0.1);
        live |= _left.Step(dt) | _tall.Step(dt);
        Put();
        return live;

        bool Settle(ref Rest one, double pace, double stop, double small)
        {
            if (one is { At: 0, Speed: 0 }) return false;
            Pull.Spring(ref one.At, ref one.Speed, pace, stop, dt);
            if (Math.Abs(one.At) >= small || Math.Abs(one.Speed) >= 2) return true;
            one = default;
            return false;
        }
    }

    /// <summary>途中の動きを、最後まで進める。</summary>
    void Finish()
    {
        if (!_running) return;
        _left.Drop();
        _tall.Drop();
        _left.Echoes.Clear();
        _tall.Echoes.Clear();
        for (var i = 0; i < 400 && Move(0.02); i++) { }
        Sleep();
    }

    /// <summary>いまの値で、部品を置く。</summary>
    void Put()
    {
        if (_goal is null) return;
        Stage.Height = Math.Max(0, Now(SampleLayout.Flow.Cut));
        Ground.Height = Math.Max(0, Now(SampleLayout.Flow.Ground));
        Body.Width = Math.Max(0, _at.ListX + Now(SampleLayout.Flow.ListWidth));
        // 一言の矩形は、しまう間も横長の見本の下の端に付いて上がり、先に薄れる
        var side = Math.Clamp(Now(SampleLayout.Flow.Side) * 2 - 1, 0, 1);
        SideNote.Opacity = side;
        SideNote.Visibility = side > 0.01 ? Visibility.Visible : Visibility.Collapsed;
        var rise = _at.Shape == SampleLayout.Kind.Pillar ? Now(SampleLayout.Flow.WideHeight) - _at.Wide.Full : 0;
        Canvas.SetTop(SideNote, _side.Y + rise);
        PutScene(rise);
        _left.Put(new(Now(SampleLayout.Flow.BarX), Now(SampleLayout.Flow.WideY), Math.Max(0, Now(SampleLayout.Flow.BarWidth))), _left.HomeNow);
        var tall = _tall.HomeNow;
        _tall.Put(_at.HasTall ? new(tall.X, tall.Y, tall.Width) : null, tall);
        Well.Visibility = _at.Keeps ? Visibility.Visible : Visibility.Collapsed;
        if (_at.Keeps) Place(Well, tall.X, tall.Y, tall.Width, SampleLayout.Bar + _at.Tall.Full);
        PutLine();
    }

    // ---- 背景の桟橋 ----

    /// <summary>一言の場所（しまっている間も、最後の場所）。</summary>
    SampleLayout.Area _side;
    (double X, double Y)? _pier;

    /// <summary>
    /// 一言の矩形の上の端を、水面にする。桟橋は動かさない（タブを替えても同じ所）。
    /// 水面がなめらかに動くのは、見本をしまう・出すときだけ（2027-01-02、ユーザー: よく行う操作に動きを付けない）。
    /// </summary>
    void PutScene(double rise)
    {
        if (_at.Pier is not null) _pier = _at.Pier;
        // しまい終わった・置く幅が無い形になった
        else if (!_running || _at.Shape != SampleLayout.Kind.Pillar || _at.Side is not null) _pier = null;
        Scene.Put(_pier, _side.Y + _side.Height + rise - SideCard.ActualHeight - 3);
    }

    static void Place(FrameworkElement one, double x, double y, double width, double height)
    {
        Canvas.SetLeft(one, x);
        Canvas.SetTop(one, y);
        (one.Width, one.Height) = (Math.Max(0, width), Math.Max(0, height));
    }

    // ---- 選んだタブの線 ----

    Rest _lineX, _lineWidth;
    (double X, double Width)? _line;
    readonly RotateTransform _lean = new();

    /// <summary>選んだタブの字の左端（帯の左から）と幅。</summary>
    (double X, double Width) Chosen()
    {
        var tab = LookItem.IsChecked == true ? LookItem : FitItem.IsChecked == true ? FitItem : HowItem;
        var at = tab.TransformToVisual(TitleRow).TransformPoint(new(0, 0)).X;
        return (at + tab.Padding.Left, Math.Max(0, tab.ActualWidth - tab.Padding.Left - tab.Padding.Right));
    }

    void MoveLine()
    {
        if (_line is not { } from || !(HowItem.ActualWidth > 0)) return;
        var to = Chosen();
        _line = to;
        if (Motion.AnimationsEnabled)
        {
            _lineX.At += from.X - to.X;
            _lineWidth.At += from.Width - to.Width;
        }
        Wake();
    }

    void PutLine()
    {
        if (!(HowItem.ActualWidth > 0)) return;
        var (x, width) = (_line = Chosen()).Value;
        (x, width) = (x + _lineX.At, width + _lineWidth.At);
        var bar = Now(SampleLayout.Flow.BarX);
        var middle = bar + x + width / 2;
        var low = _left.Lower;
        Place(TabLine, bar + x, Now(SampleLayout.Flow.WideY) + SampleLayout.Bar - 2 + (low?.Invoke(middle) ?? 0), width, 2);
        TabLine.RenderTransform ??= _lean;
        _lean.Angle = low is null ? 0 : Math.Atan((low(middle + 16) - low(middle - 16)) / 32) * 180 / Math.PI;
    }

    // ---- 見本の上のホイール ----

    (double To, long At) _wheel;

    /// <summary>見本は設定の横にも立つので、その上でホイールを回しても設定が送られるようにする。</summary>
    void OnWheel(object sender, PointerRoutedEventArgs e)
    {
        var turned = e.GetCurrentPoint(Front).Properties;
        if (turned.IsHorizontalMouseWheel) return;
        var now = Environment.TickCount64;
        var from = now - _wheel.At < 200 ? _wheel.To : PageScroller.VerticalOffset;
        _wheel = (Math.Clamp(from - turned.MouseWheelDelta * 0.8, 0, PageScroller.ScrollableHeight), now);
        PageScroller.ChangeView(null, _wheel.To, null);
        e.Handled = true;
    }

    // ---- 確かめる用（本物のカーソルは動かさない） ----

    /// <summary>帯をつかんで (dx, dy) だけ引いて放したときと同じ道を通る。</summary>
    public void PreviewDrag(int dx, int dy, bool tall = false) => (tall ? _tall : _left).PreviewDrag(dx, dy);

    public void PreviewHome(bool tall = false) => (tall ? _tall : _left).GoHome(put: false);
    public void PreviewGrab(bool tall = false) => (tall ? _tall : _left).PreviewGrab();
    public void PreviewMove(double dx, double dy, bool tall = false) => (tall ? _tall : _left).PreviewMove(dx, dy);
    public void PreviewRelease(bool tall = false) => (tall ? _tall : _left).PreviewRelease();

    // ---- 帯の色 ----

    BandGround.Edges? _leftEdges, _tallEdges;

    async void MakeBands()
    {
        Prefs.Changed += ShowBands;
        Look.Applied += ShowBands;
        try
        {
            // 字を消した絵から取る（帯の色に、字の色が混ざらないように）
            if ((_samples.PathOf("rect-erased") ?? _samples.PathOf("before")) is { } path) _leftEdges = await BandGround.ReadAsync(path);
            _tallEdges = await BandGround.ReadAsync(TallPath("-erased"));
            ShowBands();
        }
        catch (Exception)
        {
            // 帯に絵の色を混ぜるのは飾り。読めなければ、窓の地の色のまま
        }
    }

    /// <summary>帯と一言の段に、絵の縁の色を混ぜて敷く（混ぜる濃さは開発者向けの頁）。</summary>
    void ShowBands()
    {
        if (_left is null) return;
        var ground = Look.Brush("MiniWindowBrush") is SolidColorBrush mini ? mini.Color : Look.ContentColor();
        var strength = Prefs.SampleBand / 100.0;
        var (wide, tall) = (_at.Wide, _at.Tall);
        LeftBody.Fill = BandGround.Across(_leftEdges?.Top, ground, strength, wide.X, wide.Width);
        TallBody.Fill = BandGround.Across(_tallEdges?.Top, ground, strength, tall.X, tall.Width);
        NoteBox.Background = BandGround.Across(_leftEdges?.Bottom, ground, strength);
        _left.Ground = BandGround.Across(_leftEdges?.Top, ground, strength);
        _tall.Ground = BandGround.Across(_tallEdges?.Top, ground, strength);
    }

    // ---- 1 枚の見本 ----

    /// <summary>頁の側の部品: 帯の影・見本の影・絵の枠・その中の置き場所・帯の形と線・帯に載る物・3 つの印・「戻す」・中身。</summary>
    sealed record Parts(Border BarShade, Border Shade, Grid Frame, Grid Slot, Path Body, Path Line, Grid Title, StackPanel Marks, Button Back, FrameworkElement Contents);

    /// <summary>
    /// 見本 1 枚。中身（絵と一言）は作り直さず、頁と別の窓の間で移すだけ。帯とつながっている間は頁の中に、離れている間は窓にある。
    /// </summary>
    sealed class Stand
    {
        /// <summary>つかんでから動き出すまでの遊び（DIP）。タブを押したときは、選ぶつもりの手ぶれで動かないように広く。</summary>
        const double Slop = 3, TabSlop = 8;

        readonly DisplayPage _page;
        readonly string _name;
        readonly bool _isTall;
        readonly Parts _at;
        readonly List<(Button? Fold, Button Apart, Button Shut)> _marks = [];
        /// <summary>引いている間に見せる、見本の側の帯（離れたあとの窓と同じ物）。</summary>
        readonly SampleTitle _pulled;
        SampleFloat? _float;
        Button? _pressed;
        RectInt32? _lastPlace;
        Brush? _ground;
        /// <summary>中身の今の大きさ: 幅・絵の高さ・見えている高さ（絵と一言）。</summary>
        double _width, _full, _high;
        /// <summary>切り離した窓をたたんであるか・離れたあとで元の所に付いたか。</summary>
        bool _rolled, _returned;
        /// <summary>
        /// 出したばかりの窓を、頁に最後に描いた見本の上に重ねておくか。窓の場所は次の合成で、頁の中身はその 1 つ後の合成で画面に出るので、
        /// すぐに手の所へ動かすと、見本が 1 コマだけ 2 か所に見える。戻るときは逆に、窓を 1 コマ前に頁に描いた場所へ置く（<see cref="Step"/>）。
        /// </summary>
        bool _overPage;
        int _copy;
        /// <summary>つかんだ所: 頁の x と、見本の左端からの離れ。</summary>
        double _grip, _reach;
        Strip? _bar;
        /// <summary>もう 1 枚の見本が、この帯に重なっているときの縁の寄り（頁の x と強さ）。放せば戻ることを伝える。</summary>
        (double X, double Lean) _guest;

        /// <summary>帯の下の縁に残っている動き（新しい物ほど後）。</summary>
        public List<Echo> Echoes { get; } = [];

        public Pull Pull { get; } = new();
        /// <summary>帯が狭く、□ と × を置けないか。</summary>
        public bool Tight { get; set; }
        /// <summary>帯の下の縁のずれ（頁の x から。平らなら null）。</summary>
        public Func<double, double>? Lower { get; private set; }
        public bool AtHome => Pull.Mode == Hold.Home;
        /// <summary>元の所に付いたら開くか（離れていた見本を戻すときは、しまってあっても開いて迎える）。</summary>
        public bool Opens => _returned && !AtHome;
        public StackPanel WindowMarks => _float!.Title.Marks;
        /// <summary>切り離した窓が、画面に出ているか。</summary>
        public bool WindowShown => _float is { Seen: true };
        public SampleFloat? Window => _float;
        /// <summary>頁に最後に描いた見本（頁の DIP。左メニューの開閉やパネルの移動で、画面の上の場所は変わる）。</summary>
        (double X, double Y, double Width, double Height) _drawn;
        /// <summary>頁に最後に描いた見本の、今の場所と大きさ（画面の画素）。</summary>
        public RectInt32 Drawn
        {
            get
            {
                var origin = Origin();
                return new(origin.X + Pixels(_drawn.X), origin.Y + Pixels(_drawn.Y), Pixels(_drawn.Width), Pixels(_drawn.Height));
            }
        }
        /// <summary>窓の下地に、中身の写しが描いてあるか。</summary>
        public bool Copied { get; private set; }

        public Brush? Ground
        {
            set
            {
                _ground = value;
                if (_float is { } window) window.Title.Row.Background = value;
            }
        }

        public Stand(DisplayPage page, string name, bool tall, Parts at)
        {
            (_page, _name, _isTall, _at) = (page, name, tall, at);
            _pulled = new SampleTitle(name);
            _pulled.Row.IsHitTestVisible = false;
            _pulled.Row.Visibility = Visibility.Collapsed;
            AutomationProperties.SetAccessibilityView(_pulled.Row, AccessibilityView.Raw);
            page.Front.Children.Add(_pulled.Row);
            AddMarks(at.Marks, docked: true);
            AddMarks(_pulled.Marks, docked: false);
            foreach (var mark in _pulled.Marks.Children) ((Button)mark).IsTabStop = false;
            at.Back.Content = "";
            Tip.Set(at.Back, $"{name}を元の所へ戻す");
            AutomationProperties.SetName(at.Back, $"{name}を元の所へ戻す");
            at.Back.Click += (_, _) => GoHome(put: false);
            CutToSize(at.Slot);
            Attach(at.Title, docked: true);
            AttachPicture();
            Stack(false);
        }

        public void Close()
        {
            _float?.Close();
            _float = null;
        }

        /// <summary>頁を出し入れしたとき、切り離した窓も出し入れする。</summary>
        public void ShowWindow(bool shown)
        {
            if (!Pull.Apart) return;
            if (shown) _float!.AppWindow.Show(false);
            else _float!.AppWindow.Hide();
        }

        // ---- 3 つの印 ----

        void AddMarks(StackPanel row, bool docked)
        {
            Button Mark(string glyph, Action act)
            {
                var button = new Button
                {
                    Width = 32, Height = 28, Padding = new Thickness(0), Background = new SolidColorBrush(Microsoft.UI.Colors.Transparent), BorderThickness = new Thickness(0),
                    VerticalAlignment = VerticalAlignment.Center, Content = new FontIcon { Glyph = glyph, FontSize = 9, Foreground = Look.Brush("Text2Brush") },
                };
                button.Click += (_, _) =>
                {
                    _pressed = button;
                    act();
                };
                row.Children.Add(button);
                return button;
            }
            var fold = _isTall && docked ? null : Mark("\uE921", Fold);
            var apart = Mark("\uE922", () =>
            {
                if (Pull.Apart) GoHome(put: false);
                else LeaveHome();
            });
            _marks.Add((fold, apart, Mark("\uE8BB", Shut)));
        }

        /// <summary>しまってあるか（窓なら、たたんであるか）。</summary>
        bool Folded => Pull.Apart ? _rolled : _page._folded || _isTall && _page._tallShut;

        public void ShowMarks()
        {
            var (apart, home) = (Pull.Apart, AtHome);
            for (var i = 0; i < _marks.Count; i++)
            {
                var (fold, away, shut) = _marks[i];
                var docked = i == 0;
                var closed = docked && Folded && !apart;
                var turn = ((_isTall ? _page._folded && _page._left.AtHome : _page.Both) && !apart ? "見本を両方" : $"{_name}を") + (Folded ? "出す" : "しまう");
                if (fold is not null) Set(fold, Folded ? "\uE70D" : "\uE921", turn);
                Set(away, docked ? "\uE922" : "\uE923", docked ? $"{_name}を別の窓に切り離す" : $"{_name}を元の所へ戻す");
                if (fold is null && closed) Set(shut, "\uE70D", turn);
                else Set(shut, "\uE8BB", docked ? $"{_name}をしまう" : "元の所へ戻して、しまう");
                // しまってあるときの横長の × は働く先が無いので、場所だけ残して見せない
                if (fold is not null && docked) Rest(shut, closed, fold);
                if (docked) away.Visibility = shut.Visibility = Tight && !_isTall ? Visibility.Collapsed : Visibility.Visible;
            }
            // 引いている間は、印も見本の側に付いていく
            _at.Marks.Visibility = apart ? Visibility.Collapsed : Visibility.Visible;
            _at.Marks.Opacity = home ? 1 : 0;
            _at.Marks.IsHitTestVisible = home;
            _at.Back.Visibility = apart ? Visibility.Visible : Visibility.Collapsed;

            static void Rest(Button button, bool rest, Button next)
            {
                if (button.IsHitTestVisible == !rest) return;
                // キーで押したときは、焦点を ⌄ へ渡す
                if (rest && button.FocusState != FocusState.Unfocused) next.Focus(button.FocusState);
                button.Opacity = rest ? 0 : 1;
                button.IsHitTestVisible = button.IsTabStop = !rest;
                AutomationProperties.SetAccessibilityView(button, rest ? AccessibilityView.Raw : AccessibilityView.Content);
            }
            static void Set(Button button, string glyph, string name)
            {
                var icon = (FontIcon)button.Content;
                if (icon.Glyph != glyph) icon.Glyph = glyph;
                AutomationProperties.SetName(button, name);
                Tip.Set(button, name);
            }
        }

        /// <summary>− と ⌄。窓ならその窓をたたむ・広げる。元の所なら、2 枚ともしまう・出す。</summary>
        void Fold()
        {
            if (Pull.Apart)
            {
                _rolled = !_rolled;
                _page.Wake();
                _page.ShowMarks();
            }
            else _page.Put(!_page._folded, _page._tallShut);
        }

        void Shut()
        {
            if (Pull.Apart) GoHome(put: true);
            else if (!_isTall) _page.Put(true, _page._tallShut);
            else if (Folded) _page.Put(false, false);
            else _page.Put(_page._folded, true);
        }

        // ---- 切り離す・戻す ----

        double Scale1 => _page.XamlRoot?.RasterizationScale ?? 1;
        int Pixels(double dip) => (int)Math.Round(dip * Scale1);

        SampleLayout.Spot Goal => _isTall ? _page._at.Tall : _page._at.Wide;

        /// <summary>動いている途中の、元の所。</summary>
        public SampleLayout.Spot HomeNow => _isTall
            ? new(_page.Now(SampleLayout.Flow.TallX), _page.Now(SampleLayout.Flow.TallY), Math.Max(0, _page.Now(SampleLayout.Flow.TallWidth)), Math.Max(0, _page.Now(SampleLayout.Flow.TallHeight)), Goal.Full)
            : new(_page.Now(SampleLayout.Flow.WideX), _page.Now(SampleLayout.Flow.WideY), Math.Max(0, _page.Now(SampleLayout.Flow.WideWidth)), Math.Max(0, _page.Now(SampleLayout.Flow.WideHeight)), Goal.Full, Math.Max(0, _page.Now(SampleLayout.Flow.WideNote)));

        /// <summary>元の所が頁にあるか（縦長の見本は、頁が狭いと場所ごと無くなる）。</summary>
        bool HasHome => !_isTall || _page._at.HasTall;

        /// <summary>窓になったときに、絵の下に付く一言の段。</summary>
        double Note => _isTall ? 0 : SampleLayout.NoteHeight;

        IntPtr Panel() => Microsoft.UI.Win32Interop.GetWindowFromWindowId(_page.XamlRoot.ContentIslandEnvironment.AppWindowId);

        /// <summary>頁の座標の始まりの、画面での場所（画素）。</summary>
        PointInt32 Origin()
        {
            var at = _page.Front.TransformToVisual(null).TransformPoint(new(0, 0));
            var origin = new PointInt32(0, 0);
            ClientToScreen(Panel(), ref origin);
            return new(origin.X + Pixels(at.X), origin.Y + Pixels(at.Y));
        }

        /// <summary>元の所（画面の画素。中身を出したときの大きさ）。</summary>
        RectInt32 Dock()
        {
            var (origin, home) = (Origin(), Goal);
            return new(origin.X + Pixels(home.X), origin.Y + Pixels(home.Y), Pixels(home.Width), Pixels(SampleLayout.Bar + home.Full + Note));
        }

        /// <summary>□: 手元か、パネルの横へ切り離す。</summary>
        async void LeaveHome()
        {
            var from = Dock();
            // 場所は、押した今のマウスで決める（切り離すと頁の並びが動くので、その前に）
            var to = Prefs.SamplePlace == "mouse" ? AtHand(from) : _lastPlace is { } last ? @from with { X = last.X, Y = last.Y } : Beside(from);
            _lastPlace = to;
            Ready();
            await Copy();
            After(2, Go);

            void Go()
            {
                if (!AtHome || _float is null) return; // 待つ間に、つかまれたり、パネルが閉じられたりした
                var origin = Origin();
                Pull.Begin(Goal.X, Goal.Y, home: false);
                Pull.GoTo((to.X - origin.X) / Scale1, (to.Y - origin.Y) / Scale1);
                Depart();
                _page.Arrange();
                _page.Wake();
            }
        }

        /// <summary>元の所へ戻す。put なら、戻してしまう。</summary>
        public void GoHome(bool put)
        {
            if (AtHome) return;
            Sync();
            _grab = null;
            var (folded, shut) = (_page._folded, _page._tallShut);
            if (put) (folded, shut) = _isTall ? (folded, true) : (true, shut);
            else if (Pull.Apart || _returned) (folded, shut) = _isTall ? (false, false) : (false, shut);
            _returned = false;
            _ = Copy();
            var home = HomeNow;
            Pull.GoHome(home.X, home.Y);
            _page.Put(folded, shut);
            if (!HasHome) Settled();
            _page.Wake();
        }

        /// <summary>切り離した窓を、いつでも出せるようにしておく（作るのに時間がかかるので、つかんだ時点で作り、見えないまま出しておく）。</summary>
        void Ready()
        {
            Make();
            if (_float!.AppWindow.IsVisible) return;
            _float.Cloaked = true;
            _float.Root.RequestedTheme = _page.ActualTheme;
            _float.Unit = Scale1;
            _float.Lay(Goal.Width, SampleLayout.Bar + Goal.Full + Note);
            _float.Place = Dock();
            _float.AppWindow.Show(false);
        }

        /// <summary>切り離した窓を作っておく。作るのに 0.2 秒かかるので、帯にマウスが来た時点で作る（押してからだと、動き出しが遅れる）。</summary>
        public void Make()
        {
            if (_float is not null) return;
            _float = new SampleFloat(Panel(), _name);
            _float.Title.Row.Background = _ground;
            AddMarks(_float.Title.Marks, docked: false);
            Attach(_float.Title.Row, docked: false);
        }

        /// <summary>
        /// 中身の写しを、窓の下地に描いておく。窓を見せる・隠すのと、中身が画面に出るのとは、コマが長引くと 1 コマずれる。
        /// 下地に同じ絵があれば、どちらが先になっても、空の窓や、見本がどこにも無いコマは見えない。
        /// 前の写しは、新しい写しができるまで残す（近くから元の所へ戻すと、写し終える前に着く）。
        /// </summary>
        async Task Copy()
        {
            var (turn, contents) = (++_copy, _at.Contents);
            if (_float is not { } window || Folded || contents.ActualHeight < 1) return;
            var picture = new RenderTargetBitmap();
            try
            {
                await picture.RenderAsync(contents);
            }
            catch (Exception e) when (e is ArgumentException or COMException)
            {
                return; // 頁が隠れたときなど。写しが無ければ、中身が画面に出るのを待ってから見せる
            }
            if (turn != _copy || _float != window || picture.PixelWidth == 0) return;
            (window.Still.Source, window.Still.Height) = (picture, contents.ActualHeight);
            After(2, () => Copied |= window.Still.Source is not null);
        }

        /// <summary>中身を窓へ移す。窓は、下地に写しがあればすぐに、無ければ中身が画面に出るときに見せる。</summary>
        void Depart()
        {
            Ready();
            (_width, _full) = (Goal.Width, Goal.Full);
            (_rolled, _returned) = (false, false);
            _at.Slot.Children.Remove(_at.Contents);
            _at.Contents.Margin = new Thickness(0, -Reach, 0, 0);
            _float!.Body.Children.Add(_at.Contents);
            _overPage = true;
            PutWindow();
            After(Copied ? 1 : 2, () =>
            {
                if (Pull.Apart && _float is { } window) window.Cloaked = false;
            });
            After(2, () =>
            {
                _overPage = false;
                if (Pull.Apart) PutWindow();
            });
            After(6, () =>
            {
                // つかんですぐに引き離すと、写している途中で中身が移るので、写しができていない。動き出しが落ち着いてから写す
                if (Pull.Apart && !Copied) _ = Copy();
            });
            _page.ShowMarks();
        }

        /// <summary>中身を頁へ戻す。窓は、頁の側が画面に出てから隠す（写しが無いときは、出るのと同時に）。</summary>
        void Arrive()
        {
            _float!.Body.Children.Remove(_at.Contents);
            _at.Slot.Children.Add(_at.Contents);
            _rolled = false;
            After(Copied ? 3 : 2, () =>
            {
                if (!Pull.Apart && _float is { } window) window.Cloaked = true;
            });
            _page.ShowMarks();
        }

        /// <summary>元の所に収まった。</summary>
        void Settled()
        {
            if (_at.Contents.Parent != _at.Slot) Arrive();
            Pull.StayHome(HomeNow.X, HomeNow.Y);
            _returned = false;
            _page.Arrange();
            After(3, () =>
            {
                if (!AtHome || _float is not { } window) return;
                window.AppWindow.Hide();
                if (_grab is not null) return;
                _copy++; // 写している途中なら、できても使わない
                window.Still.Source = null;
                Copied = false;
            });
        }

        /// <summary>
        /// frames コマ描いたあとに 1 度だけ行う。描き終えた知らせ（Rendered）が届いても、中身が画面に出るのはその次のコマ（2 つ目の知らせのころ）になる。
        /// 窓を見せる・隠すほうは、次の合成ですぐ効く。
        /// </summary>
        static void After(int frames, Action act)
        {
            var (began, drawn) = (false, false);
            CompositionTarget.Rendered += Drawn;
            CompositionTarget.Rendering += Next; // 何も動いていなくても、次のコマを続けさせる

            void Next(object? sender, object e)
            {
                // 見た目の変わらないコマには、描き終えた知らせが来ない
                if (began && !drawn) Count();
                (began, drawn) = (true, false);
            }

            void Drawn(object? sender, RenderedEventArgs e)
            {
                drawn = true;
                Count();
            }

            void Count()
            {
                if (--frames != 0) return;
                CompositionTarget.Rendered -= Drawn;
                CompositionTarget.Rendering -= Next;
                act();
            }
        }

        /// <summary>止まっている間にパネルが動いていれば、窓の今の場所から続ける。</summary>
        void Sync()
        {
            if (!Pull.Apart || Pull.Moving) return;
            var (origin, place) = (Origin(), _float!.Place);
            Pull.Begin((place.X - origin.X) / Scale1, (place.Y - origin.Y) / Scale1, home: false);
        }

        // ---- 1 歩進めて、置く ----

        /// <summary>縁に残った動きを進める。まだ動いていれば true。</summary>
        bool Fade(double dt)
        {
            for (var i = Echoes.Count - 1; i >= 0; i--)
            {
                if (Echoes[i].Step(dt) is { } next) Echoes.Add(next);
                if (Echoes[i].Over) Echoes.RemoveAt(i);
            }
            return Echoes.Count > 0;
        }

        /// <summary>切れた・触れた・収まったあとの動きを始める。</summary>
        void Stir(Did what)
        {
            if (Pull.Still || _bar is not { } bar) return;
            if (Echo.Of(Prefs.SampleMotion, what, bar, new(Pull.X, Pull.Y, _width), _grip) is { } echo) Echoes.Add(echo);
        }

        public bool Step(double dt)
        {
            if (!Pull.Apart && _float is { Seen: true } leaving) leaving.Place = Drawn;
            return Fade(dt) | Follow(dt) | Greet(dt);
        }

        /// <summary>帯に付いていられる、見本の左端の範囲: 半分以上が帯に重なり、頁からはみ出さない所。縦長の見本は、設定の帯には付かない。</summary>
        Rail? Reachable(double home)
        {
            if (_isTall || _bar is not { } bar) return null;
            return new(Math.Min(home, Math.Max(bar.X - _width / 2, 2)), Math.Max(home, Math.Min(bar.X + bar.Width - _width / 2, _page.ActualWidth - _width - 2)));
        }

        /// <summary>縦長の見本が別の窓になっていて、設定の切り替えが載る帯に重なっているか。</summary>
        bool OverTabs => _isTall && HasHome && Pull.Mode == Hold.Free && _page._left._bar is { } bar
            && Math.Abs(Pull.Y - bar.Y) < Pull.On && Pull.X > bar.X - _width / 2 && Pull.X < bar.X + bar.Width - _width / 2;

        /// <summary>もう 1 枚の見本が帯に重なっていれば、縁をそちらへ寄せる。まだ動いていれば true。</summary>
        bool Greet(double dt)
        {
            if (_isTall) return false;
            var tall = _page._tall;
            var to = tall._grab is { Moving: true } && tall.OverTabs ? 1.0 : 0;
            if (to > 0) _guest.X = tall.Pull.X + tall._reach;
            _guest.Lean = Pull.Still || Math.Abs(to - _guest.Lean) < 0.01 ? to : _guest.Lean + (to - _guest.Lean) * (1 - Math.Exp(-dt / 0.06));
            return _guest.Lean != to;
        }

        bool Follow(double dt)
        {
            Pull.Still = !Motion.AnimationsEnabled;
            if (AtHome) return false;
            (double, double)? hand = null;
            if (_grab is { Moving: true } grab)
            {
                if (grab.Mouse)
                {
                    GetCursorPos(out grab.At);
                    grab.Down = Primary();
                }
                if (!grab.Down) Drop();
                else
                {
                    var origin = Origin();
                    hand = ((grab.At.X - origin.X) / Scale1 - grab.X, (grab.At.Y - origin.Y) / Scale1 - grab.Y);
                }
            }
            var (was, home) = (Pull.Apart, HasHome ? HomeNow : new(-1e5, -1e5, 0, 0, 0));
            var did = Pull.Step(home.X, home.Y, hand, dt, Reachable(home.X));
            if (did is { } what && HasHome) Stir(what);
            if (Pull.Apart != was)
            {
                if (Pull.Apart)
                {
                    // 長い帯の、見本より外をつかんでいたら、離れた見本の上へ手が来るように寄せる
                    if (_grab is { } held && held.X > Goal.Width - 40)
                    {
                        Pull.Shift(Goal.Width - 40 - held.X);
                        held.X = Goal.Width - 40;
                    }
                    Depart();
                }
                else
                {
                    _returned = Pull.Mode == Hold.Held;
                    Arrive();
                }
                _page.Arrange();
            }
            if (AtHome)
            {
                Settled();
                return false;
            }
            var (away, goal) = (Pull.Mode == Hold.Free, Goal);
            var (high, width, full) = away ? (_overPage ? _high : _rolled ? 0 : _full + Note, _width, _full) : (goal.Height + goal.Note, goal.Width, goal.Full);
            var (quick, slow) = Pull.Still ? (1.0, 1.0) : (1 - Math.Exp(-16 * dt), 1 - Math.Exp(-14 * dt));
            var live = Near(ref _high, high, quick) | Near(ref _width, width, slow) | Near(ref _full, full, slow);
            return live || Pull.Moving || hand is not null;

            static bool Near(ref double at, double to, double by)
            {
                at += (to - at) * by;
                if (Math.Abs(to - at) >= 0.3) return true;
                at = to;
                return false;
            }
        }

        /// <summary>帯（無ければ、元の所が頁に無い）と、見本を置く。</summary>
        public void Put(Strip? bar, SampleLayout.Spot home)
        {
            var (x, y) = AtHome ? (home.X, home.Y) : (Pull.X, Pull.Y);
            if (AtHome) (_width, _full, _high) = (home.Width, home.Full, home.Height + home.Note);
            var (inPage, held) = (!Pull.Apart && bar is not null, !AtHome && !Pull.Apart && bar is not null);
            if (held)
            {
                // 頁の外へは引き出さない（離れたら窓になる）
                x = Math.Clamp(x, 2, Math.Max(2, _page.ActualWidth - _width - 2));
            }
            // 帯と絵の枠を、同じ画素にそろえる（動いている間も、ずれて見えないように）
            (x, y) = (Snap(x), Snap(y));
            Lower = null;
            foreach (var one in new UIElement[] { _at.Title, _at.Body, _at.Line }) one.Visibility = bar is null ? Visibility.Collapsed : Visibility.Visible;
            _bar = bar;
            if (bar is { } strip)
            {
                strip = new(Snap(strip.X), Snap(strip.Y), Snap(strip.Width));
                Place(_at.Title, strip.X, strip.Y, strip.Width, SampleLayout.Bar);
                Draw(strip, new(x, y, Snap(_width)), home, held);
            }
            // 絵の枠。付いている間は帯の後ろまで入れ、引いている間は帯の下から始める
            var shows = inPage && _high > 0.5;
            _at.Frame.Visibility = _at.Slot.Visibility = shows ? Visibility.Visible : Visibility.Collapsed;
            if (shows)
            {
                var (reach, top) = (held ? 0 : Reach, Snap(y + SampleLayout.Bar));
                Canvas.SetLeft(_at.Frame, x);
                Canvas.SetTop(_at.Frame, top - reach);
                _at.Frame.Width = Snap(_width);
                _at.Slot.Height = reach + Snap(y + SampleLayout.Bar + _high) - top;
                _at.Contents.Margin = new Thickness(0, reach - Reach, 0, 0);
            }
            Fit();
            _pulled.Row.Visibility = held ? Visibility.Visible : Visibility.Collapsed;
            if (held)
            {
                Place(_pulled.Row, x, y, _width, SampleLayout.Bar);
                _pulled.Named.Opacity = Math.Clamp((Math.Abs(y - home.Y) - 10) / 24, 0, 1);
            }
            Stack(held);
            PutShades(bar, x, y, held, shows);
            if (Pull.Apart) PutWindow();
            else _drawn = (x, y, _width, SampleLayout.Bar + _high);
        }

        /// <summary>画面の画素に合わせる（細い線が、にじまないように）。</summary>
        double Snap(double at) => Math.Round(at * Scale1) / Scale1;

        /// <summary>帯の形を描く。引いている間は、見本の側の帯と 1 つの膜にする。</summary>
        void Draw(Strip bar, Strip mine, SampleLayout.Spot home, bool held)
        {
            // つかんだ所。両方の帯にかかる所に収める
            var (from, to) = (Math.Max(bar.X, mine.X) + 26, Math.Min(bar.X + bar.Width, mine.X + mine.Width) - 26);
            if (_grab is { } hand) _reach = hand.X;
            if (!AtHome) _grip = from < to ? Math.Clamp(Pull.X + (_reach > 0 ? _reach : mine.Width / 2), from, to) : Math.Clamp(mine.X + mine.Width / 2, bar.X + 12, bar.X + bar.Width - 12);
            var (grip, lean, guest) = (_grip, Pull.Lean, _guest);
            Func<double, double>? edge = lean <= 0 && guest.Lean <= 0 && Echoes.Count == 0 ? null : x =>
            {
                var sum = (lean > 0 ? 8 * lean * Melt.Bell(x, grip, 40) : 0) + (guest.Lean > 0 ? 8 * guest.Lean * Melt.Bell(x, guest.X, 40) : 0);
                foreach (var echo in Echoes) sum += echo.At(x - bar.X);
                return sum;
            };
            var line = Math.Max(1, Math.Floor(Scale1)) / Scale1;
            _at.Line.StrokeThickness = _at.Body.StrokeThickness = line;
            _at.Body.Stroke = held ? _at.Line.Stroke : null;
            if (held)
            {
                var bond = Pull.Bond;
                _at.Body.Data = Melt.Draw(Melt.Film(bar, mine, bond, grip, edge));
                _at.Line.Data = null;
                Lower = x => Melt.Edge(bar, mine, bond, grip, x) + (edge?.Invoke(x) ?? 0);
                return;
            }
            var open = AtHome ? Math.Clamp(_high / 14, 0, 1) : 0;
            double? root = !_isTall && _page._at.Shape == SampleLayout.Kind.Stage && open > 0 ? Snap(home.X) : null;
            var shape = Melt.Bar(bar, edge, open, root, Snap(bar.Y + SampleLayout.Bar) - bar.Y, line);
            List<Outline> fill = [shape.Fill], lines = [.. shape.Line];
            foreach (var echo in Echoes)
            {
                // 切れたあとに残る、しずく
                if (echo.Drop(bar) is not { } drop) continue;
                fill.Add(drop);
                lines.Add(drop);
            }
            _at.Body.Data = Melt.Draw(fill);
            _at.Line.Data = Melt.Draw(lines);
            Lower = edge;
        }

        /// <summary>中身を、今の幅と絵の高さに合わせる。</summary>
        void Fit()
        {
            if (_isTall)
            {
                _page.TallName.Opacity = Pull.Apart ? 1 : AtHome ? 1 - Math.Clamp(_high / 40, 0, 1) : 0;
                _page.FitTall(_width, _full);
                return;
            }
            _page.FitWide(_width, _full);
            // 一言の段は、見えている間は残す（縮み終わってから外す）
            var note = Pull.Mode == Hold.Free || _high > _full + 0.5 ? Math.Max(SampleLayout.NoteHeight, Goal.Note) : Goal.Note;
            _page.NoteBox.Visibility = note > 0 ? Visibility.Visible : Visibility.Collapsed;
            _page.NoteBox.Height = note;
        }

        /// <summary>重なりの順。付いている間は帯が絵の上、引いている間は絵が膜の上。引いている見本は、もう 1 枚より手前。</summary>
        void Stack(bool held)
        {
            var from = (_isTall ? 10 : 0) + (held ? 20 : 0);
            foreach (var (one, at) in new (UIElement, int)[]
                     {
                         (_at.BarShade, 0), (_at.Shade, 1), (_at.Frame, held ? 5 : 2), (_at.Body, 3), (_at.Line, 4), (_at.Title, held ? 4 : 5), (_pulled.Row, 7),
                     })
                if (Canvas.GetZIndex(one) != from + at) Canvas.SetZIndex(one, from + at);
            if (!_isTall) Canvas.SetZIndex(_page.TabLine, from + 6);
        }

        /// <summary>影。帯と絵が同じ幅で続くときは 1 枚分、そうでなければ帯と絵に 1 枚ずつ。</summary>
        void PutShades(Strip? bar, double x, double y, bool held, bool shows)
        {
            var one = shows && !held && bar is { } s && s.Width <= _width + 2;
            _at.BarShade.Visibility = bar is null || one ? Visibility.Collapsed : Visibility.Visible;
            // 引いている間は縁が引っ込むので、影を落とす板も、そのぶん小さくする
            var thin = held && bar is { } from ? Melt.Thinned(from, new(x, y, _width), Pull.Bond) + 1 : 0;
            if (bar is { } strip) Place(_at.BarShade, strip.X + thin / 4, strip.Y, strip.Width - thin / 2, SampleLayout.Bar - thin);
            _at.Shade.Visibility = shows || held ? Visibility.Visible : Visibility.Collapsed;
            // 長い帯から下がる絵の影は、帯の下から
            var top = one ? 0 : held ? thin : SampleLayout.Bar - 10;
            Place(_at.Shade, x, y + top, _width, SampleLayout.Bar + _high - top);
        }

        void PutWindow()
        {
            if (_float is null) return;
            var origin = Origin();
            var place = _overPage ? Drawn : new RectInt32(origin.X + Pixels(Pull.X), origin.Y + Pixels(Pull.Y), Pixels(_width), Pixels(SampleLayout.Bar + _high));
            _float.Lay(_width, SampleLayout.Bar + _full + Note);
            if (_float.Place != place) _float.Place = place;
        }

        // ---- つかんで動かす ----

        /// <summary>
        /// つかんでいる手: つかんだ所と今の所（画面の画素）・見本の左上からの離れ（DIP）・動き出すまでの遊び。
        /// マウスは、毎コマ今の場所と押しているかを見る（中身を頁と窓の間で移すと、動いた知らせが途切れるので）。
        /// </summary>
        sealed class Grab
        {
            public PointInt32 From, At;
            public double X, Y, Slop;
            public bool Mouse, Moving, Down = true;
        }

        Grab? _grab;

        void Attach(FrameworkElement bar, bool docked)
        {
            Pointer? finger = null;
            bar.AddHandler(PointerPressedEvent, new PointerEventHandler((_, e) =>
            {
                if (!e.GetCurrentPoint(bar).Properties.IsLeftButtonPressed || docked != AtHome && docked) return;
                var tab = OnTab(e.OriginalSource);
                if (!tab && On<ButtonBase>(e.OriginalSource)) return;
                if (!Take(bar, e, tab ? TabSlop : Slop)) return;
                finger = e.Pointer;
                if (!tab) bar.CapturePointer(e.Pointer);
            }), true);
            bar.AddHandler(PointerMovedEvent, new PointerEventHandler((_, e) =>
            {
                if (_float is null && !OnTab(e.OriginalSource)) Make();
                if (_grab is not { } grab || finger is null) return;
                if (!Follow(bar, e)) return;
                // タブをつかんで引いたときは、タブを選ばずに動かす
                if (bar.PointerCaptures is not { Count: > 0 }) bar.CapturePointer(e.Pointer);
            }), true);
            bool OnTab(object source) => On<RadioButton>(source);
            bool On<T>(object source)
            {
                for (var at = source as DependencyObject; at is not null && at != bar; at = VisualTreeHelper.GetParent(at))
                {
                    if (at is T) return true;
                }
                return false;
            }
            void Release(PointerRoutedEventArgs e)
            {
                finger = null;
                if (_grab is null) return;
                _grab.Down = false;
                if (!_grab.Moving) _grab = null;
                _page.Wake();
            }
            bar.AddHandler(PointerReleasedEvent, new PointerEventHandler((_, e) =>
            {
                Release(e);
                bar.ReleasePointerCapture(e.Pointer);
            }), true);
            // マウスは、知らせが途切れても手の方を見る。指は、途切れたら離したことにする
            bar.PointerCanceled += (_, e) => Release(e);
            bar.PointerCaptureLost += (_, e) =>
            {
                if (_grab is { Mouse: false }) Release(e);
            };
            bar.DoubleTapped += (_, e) =>
            {
                if (ReferenceEquals(e.OriginalSource, bar) && (!_isTall || Pull.Apart || Folded)) ToggleByBar();
            };
        }

        void ToggleByBar()
        {
            if (_isTall && !Pull.Apart) Shut(); // しまってある縦長の帯は、⌄ と同じ
            else Fold();
        }

        /// <summary>切り離している間は、中身（絵と一言）をつかんでも動かせる。押しただけでは何も起きない（ポイント・右クリックの見せ方はそのまま）。</summary>
        void AttachPicture()
        {
            var contents = _at.Contents;
            var held = false;
            contents.PointerPressed += (_, e) =>
            {
                if (!Pull.Apart || _grab is not null || !e.GetCurrentPoint(contents).Properties.IsLeftButtonPressed) return;
                held = Take(contents, e, 6);
            };
            void Moved(PointerRoutedEventArgs e)
            {
                if (held && _grab is not null && Follow(contents, e)) contents.CapturePointer(e.Pointer);
            }
            contents.PointerMoved += (_, e) => Moved(e);
            contents.PointerExited += (_, e) => Moved(e); // 速く引いて、窓の外へ先に出たとき
            void Release()
            {
                if (!held) return;
                held = false;
                if (_grab is null) return;
                _grab.Down = false;
                if (!_grab.Moving) _grab = null;
                _page.Wake();
            }
            contents.PointerReleased += (_, e) =>
            {
                Release();
                contents.ReleasePointerCapture(e.Pointer);
            };
            contents.PointerCaptureLost += (_, _) =>
            {
                if (_grab is { Mouse: false }) Release();
            };
        }

        /// <summary>つかむ（まだ動かさない）。つかめない所なら false。</summary>
        bool Take(UIElement on, PointerRoutedEventArgs e, double slop)
        {
            var at = Where(on, e);
            Sync();
            if (!Begin(at, slop, e.Pointer.PointerDeviceType == PointerDeviceType.Mouse)) return false;
            Ready();
            _ = Copy();
            return true;
        }

        bool Begin(PointInt32 at, double slop, bool mouse)
        {
            var origin = Origin();
            var (x, y) = ((at.X - origin.X) / Scale1, (at.Y - origin.Y) / Scale1);
            var (left, top) = AtHome ? (HomeNow.X, HomeNow.Y) : (Pull.X, Pull.Y);
            // 広い頁の長い帯は、見本の下がっている所だけがつかめる
            if (AtHome && x < left) return false;
            _grab = new Grab { From = at, At = at, X = x - left, Y = y - top, Slop = slop, Mouse = mouse };
            return true;
        }

        /// <summary>手の動きに合わせる。遊びを越えて動いていれば true。</summary>
        bool Follow(UIElement on, PointerRoutedEventArgs e)
        {
            var grab = _grab!;
            grab.At = Where(on, e);
            if (!grab.Moving && Math.Abs(grab.At.X - grab.From.X) + Math.Abs(grab.At.Y - grab.From.Y) < Pixels(grab.Slop)) return false;
            StartMoving();
            return true;
        }

        void StartMoving()
        {
            var grab = _grab!;
            if (grab.Moving) return;
            grab.Moving = true;
            Ready();
            var (x, y) = AtHome ? (HomeNow.X, HomeNow.Y) : (Pull.X, Pull.Y);
            _returned = false;
            Pull.Begin(x, y, AtHome);
            _page.ShowMarks();
            _page.Wake();
        }

        /// <summary>手を離した: つながっているか、縦長が設定の帯に重なっていれば元の所へ戻り、離れていればそこに留まる。</summary>
        public void Drop()
        {
            if (_grab is not { } grab) return;
            _grab = null;
            if (!grab.Moving || AtHome) return;
            if (Pull.Mode == Hold.Held || OverTabs) GoHome(put: false);
            else if (Pull.Mode == Hold.Free)
            {
                Pull.Rest();
                _lastPlace = _float?.Place;
            }
        }

        /// <summary>画面のどこを指しているか（画素）。マウスは今の場所、指やペンは知らせの場所。</summary>
        static PointInt32 Where(UIElement on, PointerRoutedEventArgs e)
        {
            if (e.Pointer.PointerDeviceType == PointerDeviceType.Mouse)
            {
                GetCursorPos(out var mouse);
                return mouse;
            }
            var (at, scale, origin) = (e.GetCurrentPoint(null).Position, on.XamlRoot.RasterizationScale, new PointInt32(0, 0));
            ClientToScreen(Microsoft.UI.Win32Interop.GetWindowFromWindowId(on.XamlRoot.ContentIslandEnvironment.AppWindowId), ref origin);
            return new(origin.X + (int)Math.Round(at.X * scale), origin.Y + (int)Math.Round(at.Y * scale));
        }

        /// <summary>主のボタン（左右を入れ替えている人は右）を押しているか。</summary>
        static bool Primary() => (GetAsyncKeyState(GetSystemMetrics(23 /* SM_SWAPBUTTON */) != 0 ? 2 : 1) & 0x8000) != 0;

        // ---- 確かめる用 ----

        public void PreviewGrab()
        {
            Sync();
            var (origin, home) = (Origin(), AtHome ? HomeNow : new(Pull.X, Pull.Y, _width, 0, 0));
            Begin(new(origin.X + Pixels(home.X + home.Width * 0.6), origin.Y + Pixels(home.Y + 20)), Slop, mouse: false);
            Ready();
            _ = Copy();
        }

        public void PreviewMove(double dx, double dy)
        {
            if (_grab is not { } grab) return;
            grab.At = new(grab.From.X + Pixels(dx), grab.From.Y + Pixels(dy));
            StartMoving();
        }

        public void PreviewRelease()
        {
            if (_grab is null) return;
            _grab.Down = false;
            if (!_grab.Moving) _grab = null;
            _page.Wake();
        }

        public async void PreviewDrag(int dx, int dy)
        {
            PreviewGrab();
            PreviewMove(dx, dy);
            await Task.Delay(120);
            PreviewRelease();
        }

        // ---- 切り離す先 ----

        /// <summary>押した □ のすぐそば（<see cref="Services.AtHand"/>）。3 つの印は隠さず、設定・見出しの切り替え・ほかの窓も、なるべく避ける。</summary>
        RectInt32 AtHand(RectInt32 from)
        {
            RectInt32 Of(FrameworkElement one) => Services.AtHand.Of(one, Panel());
            var pressed = Of((FrameworkElement?)_pressed ?? _at.Marks);
            GetWindowRect(Panel(), out var panel);
            // 横長の見本を切り離すと、設定が帯のすぐ下まで上がってくる
            var (column, below) = (Of(_page.Body), _isTall ? Of(_page.PageScroller).Y : from.Y + Pixels(SampleLayout.Bar));
            var head = Of(_page.NameRow);
            List<(RectInt32, int)> spare =
            [
                (new(column.X, below, column.Width, panel.Bottom - below), 1),
                (new(panel.Left, panel.Top, panel.Right - panel.Left, head.Y + head.Height - panel.Top), 3),
                (Of(_page.TitleRow), 3), // 横長の見本の帯には、設定のタブがある
            ];
            if (SamplePreview.Area is { } english) spare.Add((english, 1));
            foreach (var other in new[] { _page._left, _page._tall })
                if (other != this && other.Pull.Apart) spare.Add((other._float!.Place, 1));
            return Services.AtHand.Beside(Services.AtHand.Point(pressed), Of(_at.Marks), new(from.Width, from.Height), Pixels(SampleLayout.Bar), Pixels(8), [.. spare]);
        }

        /// <summary>パネルの隣の空いた所。もう 1 枚の見本と、英文の窓がある所は避ける。</summary>
        RectInt32 Beside(RectInt32 from)
        {
            GetWindowRect(Panel(), out var panel);
            var work = Microsoft.UI.Windowing.DisplayArea.GetFromWindowId(_page.XamlRoot.ContentIslandEnvironment.AppWindowId, Microsoft.UI.Windowing.DisplayAreaFallback.Nearest).WorkArea;
            var gap = 12;
            var taken = new List<RectInt32>();
            if (SamplePreview.Area is { } english) taken.Add(english);
            foreach (var other in new[] { _page._left, _page._tall })
                if (other != this && other.Pull.Apart) taken.Add(other._float!.Place);
            var spots = new List<RectInt32> { @from with { X = panel.Right + gap }, @from with { X = panel.Left - gap - from.Width } };
            foreach (var one in taken)
            {
                spots.Add(@from with { X = one.X + one.Width + gap });
                spots.Add(@from with { X = one.X - gap - from.Width });
                spots.Add(@from with { X = one.X, Y = one.Y + one.Height + gap });
            }
            bool Fits(RectInt32 r) => r.X >= work.X && r.X + r.Width <= work.X + work.Width && r.Y >= work.Y && r.Y + r.Height <= work.Y + work.Height
                && (r.X >= panel.Right || r.X + r.Width <= panel.Left);
            foreach (var spot in spots)
                if (Fits(spot) && !taken.Any(t => Overlap(t, spot))) return spot;
            return @from with { X = Math.Min(from.X + Pixels(48), work.X + work.Width - from.Width), Y = Math.Max(work.Y, from.Y - Pixels(48)) };

            static bool Overlap(RectInt32 a, RectInt32 b) => a.X < b.X + b.Width && b.X < a.X + a.Width && a.Y < b.Y + b.Height && b.Y < a.Y + a.Height;
        }
    }

    [StructLayout(LayoutKind.Sequential)] struct Area { public int Left, Top, Right, Bottom; }
    [DllImport("user32.dll")] static extern bool ClientToScreen(IntPtr window, ref PointInt32 point);
    [DllImport("user32.dll")] static extern bool GetWindowRect(IntPtr window, out Area area);
    [DllImport("user32.dll")] static extern bool GetCursorPos(out PointInt32 point);
    [DllImport("user32.dll")] static extern short GetAsyncKeyState(int key);
    [DllImport("user32.dll")] static extern int GetSystemMetrics(int index);
}

/// <summary>見本の側の帯: 題の印と名前、右に 3 つの印。引いている間は頁の中に、離れたら窓に、同じ物を出す。</summary>
sealed class SampleTitle
{
    public Grid Row { get; }
    public Grid Named { get; }
    public StackPanel Marks { get; } = new() { Orientation = Orientation.Horizontal, HorizontalAlignment = HorizontalAlignment.Right, Margin = new Thickness(0, 0, 4, 0) };

    public SampleTitle(string name)
    {
        static Microsoft.UI.Xaml.Shapes.Rectangle Box(double at, bool filled) => new()
        {
            Width = 10, Height = 10, Margin = new Thickness(at, at, 0, 0), HorizontalAlignment = HorizontalAlignment.Left, VerticalAlignment = VerticalAlignment.Top,
            Stroke = filled ? null : Look.Brush("Text3Brush"), StrokeThickness = 1, Fill = filled ? Look.Brush("Text1Brush") : null,
        };
        Named = new Grid
        {
            IsHitTestVisible = false,
            Children =
            {
                new Grid { Width = 14, Height = 14, Margin = new Thickness(14, 0, 0, 0), HorizontalAlignment = HorizontalAlignment.Left, Children = { Box(0, false), Box(4, true) } },
                new TextBlock { Text = name, FontSize = 13, Margin = new Thickness(40, 0, 0, 0), VerticalAlignment = VerticalAlignment.Center, Foreground = Look.Brush("Text2Brush") },
            },
        };
        Row = new Grid { Height = SampleLayout.Bar, Background = new SolidColorBrush(Microsoft.UI.Colors.Transparent), Children = { Named, Marks } };
        // 縦長の見本の窓は、3 つの印でいっぱいになる
        Row.SizeChanged += (_, e) => Named.Visibility = e.NewSize.Width < 220 ? Visibility.Collapsed : Visibility.Visible;
    }
}

/// <summary>切り離した見本の窓。帯と、頁から移ってきた中身だけ。パネルの持ち物なので、パネルのすぐ手前に居続け、一緒に最小化される。</summary>
public sealed partial class SampleFloat : Window
{
    internal SampleTitle Title { get; }
    public Grid Root { get; }
    public Grid Body { get; } = new();
    /// <summary>中身の後ろに描いておく、中身の写し。</summary>
    public Image Still { get; } = new()
    {
        Stretch = Stretch.Fill, VerticalAlignment = VerticalAlignment.Top, Margin = new Thickness(0, -SampleLayout.Reach, 0, 0), IsHitTestVisible = false,
    };

    public SampleFloat(IntPtr owner, string name)
    {
        base.Title = $"kasane の{name}";
        Title = new SampleTitle(name);
        Grid.SetRow(Body, 1);
        Root = new Grid
        {
            Background = Look.Brush("MiniWindowBrush"),
            RowDefinitions = { new RowDefinition { Height = GridLength.Auto }, new RowDefinition() }, Children = { Title.Row, Body },
        };
        // 帯は中身より先に並べる。後ろに並べると、頁から中身を移したときに、帯のボタンが UI Automation から見えなくなる
        Canvas.SetZIndex(Title.Row, 1);
        Body.Children.Add(Still);
        AutomationProperties.SetAccessibilityView(Still, AccessibilityView.Raw);
        // 中身の上の端は、帯の後ろに入る分（頁の側で使う）なので切る
        ElementCompositionPreview.GetElementVisual(Body).Clip = Tilt.Compositor.CreateInsetClip();
        Content = new Canvas { Children = { Root } };
        _handle = WinRT.Interop.WindowNative.GetWindowHandle(this);
        SetWindowLongPtr(_handle, -8 /* 持ち主 */, owner);
        if (AppWindow.Presenter is Microsoft.UI.Windowing.OverlappedPresenter presenter)
        {
            presenter.IsResizable = presenter.IsMaximizable = presenter.IsMinimizable = false;
            presenter.SetBorderAndTitleBar(true, false);
        }
        AppWindow.IsShownInSwitchers = false;
        WindowGround.Paint(this, () => Look.Brush("MiniWindowBrush") is SolidColorBrush { Color: var color } ? color : Look.ContentColor());
    }

    bool _keeps;
    double _laid;

    /// <summary>
    /// 中身を、窓がどの大きさのときも、開いた大きさ（DIP）で描いておく。窓は、そこから見せる分だけを切り取る。
    /// 中身の入れ物は、窓の大きさを変えると 2〜3 コマ遅れて付いてくるので、窓に合わせると、開く間、下に何も描いていない帯が見える。
    /// </summary>
    public void Lay(double width, double height)
    {
        if (Root.Width != width) Root.Width = width;
        if (_keeps && _laid == height) return;
        Root.Height = _laid = height;
        if (Inner is not (not 0 and var inner)) return; // まだ作られていなければ、次に置くときに
        if (!_keeps) WindowGround.KeepTall(inner, () => (int)Math.Ceiling(_laid * GetDpiForWindow(_handle) / 96.0));
        _keeps = true;
        if (GetClientRect(_handle, out var area)) SetWindowPos(inner, 0, 0, 0, area.Width, area.Height, 0x0016 /* 場所・重なり・フォーカスは変えない */);
    }

    /// <summary>中身の入れ物（WinUI が窓の中に置く子の窓）。</summary>
    IntPtr Inner => FindWindowEx(_handle, 0, "Microsoft.UI.Content.DesktopChildSiteBridge", null);
    /// <summary>中身の入れ物の高さ（画素）。</summary>
    public int Depth => GetClientRect(Inner, out var area) ? area.Height : 0;

    bool _cloaked;

    /// <summary>出したまま、画面には見せない（中身は描かれ、マウスをつかんだままでいられる）。</summary>
    public bool Cloaked
    {
        get => _cloaked;
        set
        {
            _cloaked = value;
            var on = value ? 1 : 0;
            DwmSetWindowAttribute(_handle, 13 /* DWMWA_CLOAK */, ref on, sizeof(int));
        }
    }

    /// <summary>画面に見えているか。</summary>
    public bool Seen => AppWindow.IsVisible && !_cloaked;

    RectInt32 _place;
    (int Width, int Height, uint Dpi, double Unit) _sized;

    /// <summary><see cref="Place"/> の大きさを測った倍率（パネルのある画面の拡大率。1 が 100%）。</summary>
    public double Unit { get; set; } = 1;

    /// <summary>
    /// 中身の場所と大きさ（画面の画素。大きさはパネルのある画面の拡大率で測った値で、拡大率の違う画面に出たら、そこの大きさに直して置く）。
    /// 窓には見えない縁が付くので、その分だけ大きく置く。
    /// </summary>
    public RectInt32 Place
    {
        get => _place;
        set
        {
            _place = value;
            var dpi = GetDpiForWindow(_handle);
            Put();
            if (GetDpiForWindow(_handle) != dpi) Put(); // 拡大率の違う画面へ移った

            void Put()
            {
                var zoom = Unit > 0 ? GetDpiForWindow(_handle) / 96.0 / Unit : 1;
                var inside = new PointInt32(0, 0);
                ClientToScreen(_handle, ref inside);
                var (left, top) = (inside.X - AppWindow.Position.X, inside.Y - AppWindow.Position.Y);
                var size = (value.Width, value.Height, GetDpiForWindow(_handle), Unit);
                if (size == _sized)
                {
                    // 引いている間は毎コマ動く。大きさまで渡すと、同じ大きさでも倍の時間がかかる（17.7 → 9.6 ms）
                    AppWindow.Move(new(value.X - left, value.Y - top));
                    return;
                }
                _sized = size;
                var (wide, tall) = (AppWindow.Size.Width - AppWindow.ClientSize.Width, AppWindow.Size.Height - AppWindow.ClientSize.Height);
                AppWindow.MoveAndResize(new(value.X - left, value.Y - top, (int)Math.Round(value.Width * zoom) + wide, (int)Math.Round(value.Height * zoom) + tall));
            }
        }
    }

    readonly IntPtr _handle;
    [DllImport("user32.dll")] static extern uint GetDpiForWindow(IntPtr window);
    [DllImport("user32.dll")] static extern bool ClientToScreen(IntPtr window, ref PointInt32 point);
    [DllImport("user32.dll")] static extern nint SetWindowLongPtr(IntPtr window, int index, nint value);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern IntPtr FindWindowEx(IntPtr window, IntPtr after, string? kind, string? name);
    [DllImport("user32.dll")] static extern bool GetClientRect(IntPtr window, out RectInt32 area);
    [DllImport("user32.dll")] static extern bool SetWindowPos(IntPtr window, IntPtr after, int x, int y, int width, int height, uint how);
    [DllImport("dwmapi.dll")] static extern int DwmSetWindowAttribute(IntPtr window, int attribute, ref int value, int size);
}
