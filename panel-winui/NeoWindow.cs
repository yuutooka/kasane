using Kasane.Panel.Controls;
using Kasane.Panel.Pages;
using Kasane.Panel.Services;
using Microsoft.UI.Input;
using Microsoft.UI.Windowing;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Hosting;
using Microsoft.UI.Xaml.Markup;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml.Shapes;
using Windows.Graphics;
using Windows.System.Power;
using Color = Windows.UI.Color;

namespace Kasane.Panel;

/// <summary>
/// 試作の窓: いまのパネルとは別に、枠・題名の帯・中身を 1 つの画面にした窓。左の並びは無く、画面を押すと中が開き、もう一度押すと閉じる。
/// ふだんは小さい窓で、中を開くと、左上はそのままに窓ごと右と下へ広がる（同じ絵のカメラが回り込むのと同じ速さで）。閉じると、また小さくたたまれる。
/// 開発者向けの「試作中のものを表示」を入れたときだけ、開発者向けの頁の「neo の設定」から開ける。
/// 確かめる用: --neo で、この窓だけを開く（--size は始まる場面の窓の大きさ、--open は中を開いたときの大きさ。どちらも 幅x高さ。KASANE_TEST_AT の画面に従う）。
/// </summary>
public sealed partial class NeoWindow : Window
{
    public const double BarHeight = 40;
    /// <summary>題名の帯の右の、最小化・最大化・閉じるの並びに空けておく幅。</summary>
    const double Buttons = 150;
    const double Left = 24;

    readonly TextBlock _name = new() { Foreground = Neo.Ink, FontFamily = Neo.Word, VerticalAlignment = VerticalAlignment.Center, IsHitTestVisible = false, Margin = new Thickness(Left + 27, 0, 0, 1) };
    readonly Rectangle _back = Box(2), _middle = Box(4), _front = Box(6);
    readonly Button _mark;
    readonly Grid _bar;
    readonly StagePage _page = new();
    /// <summary>窓の中身。窓の大きさが変わっている間は、広いほうの大きさのまま動かさない。</summary>
    readonly Grid _root;
    bool _near;
    /// <summary>いる所の深さ（0 = はじめの画面、1 = 中を見る、2 = 選ぶ場面）。</summary>
    int _deep;

    public NeoWindow(SizeInt32? size = null, PointInt32? at = null)
    {
        Title = "kasane";
        Grid.SetRowSpan(_page, 2);
        // 左上の印と、いまいる所の名前。押すと 1 つ手前へ戻る。止まっている間は四角が 1 枚で、動くと、もう 1 枚が重なる。2 枚は、中を開くと離れ、奥の場面へ入ると、もう 1 枚重なる
        _mark = new Button
        {
            Height = BarHeight, MinWidth = 44, HorizontalAlignment = HorizontalAlignment.Left, UseSystemFocusVisuals = true, FocusVisualMargin = new Thickness(3),
            Template = (ControlTemplate)XamlReader.Load("<ControlTemplate xmlns='http://schemas.microsoft.com/winfx/2006/xaml/presentation' TargetType='Button'><Grid Background='#01000000' /></ControlTemplate>"),
        };
        _mark.Click += (_, _) => _page.Back();
        _mark.PointerEntered += (_, _) => Near(true);
        _mark.PointerExited += (_, _) => Near(false);
        var keyed = false;
        _mark.GotFocus += (_, _) => { if (keyed = _mark.FocusState == FocusState.Keyboard) Near(true); };
        _mark.LostFocus += (_, _) => { if (keyed) Near(false); };
        foreach (var box in new[] { _back, _middle, _front }) ElementCompositionPreview.SetIsTranslationEnabled(box, true);
        _middle.Opacity = 0;
        var bar = _bar = new Grid
        {
            Height = BarHeight, Background = new SolidColorBrush(Neo.White(0)),
            Children =
            {
                new Grid { Width = 19, Height = 19, Margin = new Thickness(Left - 2, 0, 0, 0), HorizontalAlignment = HorizontalAlignment.Left, VerticalAlignment = VerticalAlignment.Center, IsHitTestVisible = false, Children = { _back, _middle, _front } },
                _name, _mark, _page.Marks,
            },
        };
        _page.Titled += (name, opened) =>
        {
            (_deep, _near) = (!opened ? 0 : name == "kasane" ? 1 : 2, false);
            _name.FontSize = name == "kasane" ? 14 : 18;
            Cipher.To(_name, name);
            // 押せる幅は、決まったあとの字で測る（記号から決まる途中の字は、幅が違う）
            var word = new TextBlock { Text = name, FontFamily = _name.FontFamily, FontSize = _name.FontSize };
            word.Measure(new Windows.Foundation.Size(double.PositiveInfinity, double.PositiveInfinity));
            _mark.Width = Math.Ceiling(Left + 27 + word.DesiredSize.Width + 16);
            (_page.Marks.Margin, _page.Marks.Visibility) = (new Thickness(_mark.Width - 6, 0, 0, 0), opened ? Visibility.Visible : Visibility.Collapsed);
            _page.Extras(_deep == 1); // 選ぶ場面では、名前が長くなるので出さない
            AutomationProperties.SetName(_mark, !opened ? "kasane の中を見る" : name == "kasane" ? "はじめの画面へ戻る" : $"{name}を閉じる");
            Spread();
            Reach();
        };
        _page.Headed += Near;
        _page.Woken += on =>
        {
            _on = on;
            Spread();
        };
        _page.Marks.SizeChanged += (_, _) => Reach();
        Knobs? placed = null;
        void Knob()
        {
            if (placed is not null) bar.Children.Remove(placed);
            if ((placed = _page.Knobs) is null) return;
            placed.RenderTransform = new TranslateTransform();
            bar.Children.Add(placed);
        }
        Knob();
        _page.Folded += Fold;
        _root = new Grid
        {
            RequestedTheme = ElementTheme.Dark, Background = new SolidColorBrush(Neo.GroundColor),
            RowDefinitions = { new RowDefinition { Height = GridLength.Auto }, new RowDefinition() },
            Children = { _page, bar },
        };
        Content = new Canvas { Background = new SolidColorBrush(Neo.GroundColor), Children = { _root } };
        Services.WindowGround.Paint(this, () => Neo.GroundColor);
        ExtendsContentIntoTitleBar = true;
        SetTitleBar(bar);
        bar.SizeChanged += (_, _) => Reach();
        // 拡大率の違う画面へ移った: 画素で決めている物（最小の大きさ・題名の帯の押せる所）を決め直す
        var scale = 0.0;
        bar.Loaded += (_, _) =>
        {
            scale = bar.XamlRoot.RasterizationScale;
            bar.XamlRoot.Changed += (root, _) =>
            {
                if (scale == root.RasterizationScale) return;
                scale = root.RasterizationScale;
                if (!_moving) Limit(_wide);
                Reach();
            };
        };
        var title = AppWindow.TitleBar;
        title.PreferredHeightOption = TitleBarHeightOption.Standard;
        title.ButtonBackgroundColor = title.ButtonInactiveBackgroundColor = Neo.White(0);
        title.ButtonForegroundColor = Neo.SubColor;
        title.ButtonInactiveForegroundColor = Color.FromArgb(255, 0x78, 0x78, 0x7E);
        title.ButtonHoverBackgroundColor = Neo.White(0x22);
        title.ButtonPressedBackgroundColor = Neo.White(0x33);
        title.ButtonHoverForegroundColor = title.ButtonPressedForegroundColor = Neo.InkColor;

        // 先に置く画面を決めてから、その画面の拡大率で大きさを決める
        var (given, saved) = (Environment.GetCommandLineArgs(), at is null ? Prefs.Neo : []);
        var inside = Array.IndexOf(given, "--stage") is >= 0 and var i && i + 1 < given.Length && given[i + 1] != "home";
        if (saved.Length > 0) (_small, _large) = (new(saved[2], saved[3]), new(saved[4], saved[5]));
        if (size is { } start) (_small, _large) = inside ? (_small, start) : (start, _large);
        if (Array.IndexOf(given, "--open") is >= 0 and var k && k + 1 < given.Length && given[k + 1].Split('x') is [var wide, var tall]) _large = new(int.Parse(wide), int.Parse(tall));
        if (at is { } point) AppWindow.Move(point);
        else if (saved.Length > 0 && DisplayArea.GetFromRect(new RectInt32(saved[0], saved[1], 100, 100), DisplayAreaFallback.None) is not null) AppWindow.Move(new PointInt32(saved[0], saved[1]));
        var area = DisplayArea.GetFromWindowId(AppWindow.Id, DisplayAreaFallback.Primary).WorkArea;
        var (home, full) = (Pixels(_small, area), Pixels(_large, area));
        // はじめは画面の中ほど。ただし、広がったときも画面に収まる所まで上と左に寄せる
        if (at is null && saved.Length == 0) AppWindow.Move(new PointInt32(area.X + Math.Min((area.Width - home.Width) / 2, area.Width - full.Width), area.Y + Math.Min((area.Height - home.Height) / 2, area.Height - full.Height)));
        Limit(false);
        AppWindow.Resize(home);
        _spot = AppWindow.Position;
        Fill();
        SizeChanged += (_, _) => { if (!_moving) Fill(); };
        AppWindow.Changed += (_, e) =>
        {
            if (_moving || !Restored) return;
            if (_owed && (e.DidSizeChange || e.DidPresenterChange))
            {
                // 画面いっぱいの間に場面が変わっていた: 戻ったところで、いまの場面の大きさにする
                _owed = false;
                DispatcherQueue.TryEnqueue(() => { if (Restored && !_moving) Refit(); });
                return;
            }
            if (e.DidSizeChange) Keep();
            _spot = AppWindow.Position;
        };
        // 場面をゆっくり動かすのは、この窓が手前にある間だけ（試験の窓は手前に来ないので、いつも動かす。--stage-front なら、ふだんと同じ決まりで）
        var (testing, still) = (Environment.GetEnvironmentVariable("KASANE_TEST_AT") is not null && !given.Contains("--stage-front"), given.Contains("--stage-still"));
        Activated += (_, e) => Pulse.Run(!still && (testing || e.WindowActivationState != WindowActivationState.Deactivated));
        void Save() => Pulse.Save(PowerManager.EnergySaverStatus == EnergySaverStatus.On || given.Contains("--stage-save"));
        void Saver(object? sender, object e) => DispatcherQueue.TryEnqueue(Save);
        PowerManager.EnergySaverStatusChanged += Saver;
        Save();
        Closed += (_, _) =>
        {
            PowerManager.EnergySaverStatusChanged -= Saver;
            PrepareToClose();
        };
        if (testing) Pulse.Run(!still);
        void Top()
        {
            if (AppWindow.Presenter is OverlappedPresenter presenter && presenter.IsAlwaysOnTop != Prefs.NeoTop) presenter.IsAlwaysOnTop = Prefs.NeoTop;
        }
        Prefs.Changed += Top;
        // 「開発用のアイコンを表示」を切り替えたら、開いたまま出し入れする
        void Tools()
        {
            if (!_page.Tools()) return;
            Knob();
            Reach();
        }
        Prefs.Changed += Tools;
        Closed += (_, _) =>
        {
            Prefs.Changed -= Top;
            Prefs.Changed -= Tools;
        };
        Top();
        Live.Sync();
    }

    /// <summary>前のパネルを開く印が押された。</summary>
    public event Action? Paneled
    {
        add => _page.Paneled += value;
        remove => _page.Paneled -= value;
    }

    /// <summary>モデルの入っていないエンジンが選ばれた（前のパネルの「翻訳エンジン」で入れる）。</summary>
    public event Action<string>? Lacked
    {
        add => _page.Lacked += value;
        remove => _page.Lacked -= value;
    }

    /// <summary>中を開いているか。</summary>
    public bool Opened => _wide;

    internal void PrepareToClose()
    {
        _page.Halt();
        Pulse.Halt();
        Halt();
    }

    internal void ResetForReuse()
    {
        _page.Rest();
        if (_moving) Finish();
    }

    // 終了時は窓を動かさず、広げたときに寄せた分を引いて、たたんだ位置を保存する。
    internal void SaveBounds()
    {
        if (_spot is not { } spot) return;
        if (_moving)
        {
            var home = _wide ? _from : _to;
            spot = new PointInt32(home.X, home.Y);
        }
        else if (_wide && !_owed) spot = new PointInt32(spot.X - _shift.X, spot.Y - _shift.Y);
        Prefs.Neo = [spot.X, spot.Y, _small.Width, _small.Height, _large.Width, _large.Height];
    }

    /// <summary>広げる（中を開く）・縮める（どの場面からでも、はじめの小さい窓へ戻る）。</summary>
    public void Turn() => _page.Widen();

    // ---- 大きさ: たたんだときと、開いたとき ----

    /// <summary>たたんだとき・開いたときの大きさ（DIP）。それぞれ、最後に自分で変えた大きさを覚える。</summary>
    SizeInt32 _small = new(580, 260), _large = new(1000, 720);
    /// <summary>広がるときに、画面からはみ出さないように動いた分（たたむときに戻す）。</summary>
    PointInt32 _shift;
    RectInt32 _from, _to;
    readonly System.Diagnostics.Stopwatch _clock = new();
    bool _wide, _moving;
    /// <summary>画面いっぱい・しまわれている間に場面が変わって、窓の大きさをまだ合わせていないか。</summary>
    bool _owed;
    /// <summary>最後に、ふつうの大きさでいた場所。</summary>
    PointInt32? _spot;
    double _across, _tall;

    bool Restored => AppWindow.Presenter is OverlappedPresenter { State: OverlappedPresenterState.Restored };

    double Scale => GetDpiForWindow(WinRT.Interop.WindowNative.GetWindowHandle(this)) / 96.0;

    SizeInt32 Pixels(SizeInt32 size, RectInt32 area) => new(Math.Min((int)Math.Round(size.Width * Scale), area.Width), Math.Min((int)Math.Round(size.Height * Scale), area.Height));

    void Limit(bool wide)
    {
        if (AppWindow.Presenter is not OverlappedPresenter presenter) return;
        presenter.PreferredMinimumWidth = (int)((wide ? 420 : 400) * Scale);
        presenter.PreferredMinimumHeight = (int)((wide ? 560 : 220) * Scale);
    }

    /// <summary>中身を、窓の大きさに合わせる。</summary>
    void Fill() => (_root.Width, _root.Height) = (AppWindow.ClientSize.Width / Scale, AppWindow.ClientSize.Height / Scale);

    void Keep()
    {
        if (!Restored) return;
        var now = new SizeInt32((int)Math.Round(AppWindow.Size.Width / Scale), (int)Math.Round(AppWindow.Size.Height / Scale));
        if (_wide) _large = now;
        else _small = now;
    }

    /// <summary>
    /// 窓を広げる・たたむ。中身は、先に広いほうの大きさで 1 度だけ並べておき、窓の縁だけを少しずつ動かす。左上は動かさない（広がると画面からはみ出すときだけ、窓ごと寄せる）。
    /// </summary>
    void Fold(bool wide, bool animate)
    {
        if (_wide == wide) return;
        _wide = wide;
        if (!Restored)
        {
            _owed = !_owed; // 画面いっぱいのときは、そのまま。戻ったときに合わせる
            return;
        }
        var now = new RectInt32(AppWindow.Position.X, AppWindow.Position.Y, AppWindow.Size.Width, AppWindow.Size.Height);
        var area = DisplayArea.GetFromRect(now, DisplayAreaFallback.Nearest).WorkArea;
        var size = Pixels(wide ? _large : _small, area);
        int Within(int v, int least, int most) => Math.Max(least, Math.Min(v, most));
        if (_moving) (_from, _to) = (now, new RectInt32(_from.X, _from.Y, size.Width, size.Height)); // 途中で押し直したら、いまの所から戻る
        else
        {
            var (x, y) = wide ? (now.X, now.Y) : (now.X - _shift.X, now.Y - _shift.Y);
            _to = new RectInt32(Within(x, area.X, area.X + area.Width - size.Width), Within(y, area.Y, area.Y + area.Height - size.Height), size.Width, size.Height);
            _shift = wide ? new PointInt32(_to.X - now.X, _to.Y - now.Y) : default;
            _from = now;
        }
        Limit(false);
        if (!animate || !Motion.On)
        {
            Finish();
            return;
        }
        var (edge, small) = (new SizeInt32(AppWindow.Size.Width - AppWindow.ClientSize.Width, AppWindow.Size.Height - AppWindow.ClientSize.Height), wide ? _from : _to);
        if (!_moving)
        {
            var large = wide ? _to : _from;
            (_across, _tall) = (large.Width, large.Height);
            (_root.Width, _root.Height) = ((large.Width - edge.Width) / Scale, (large.Height - edge.Height) / Scale);
            _root.UpdateLayout();
            _page.Fold(new System.Numerics.Vector2((float)((small.Width - edge.Width) / Scale), (float)((small.Height - edge.Height) / Scale)));
            _page.Rim((now.Width - _across) / Scale, (now.Height - _tall) / Scale);
            Hold(large.Width - edge.Width, large.Height - edge.Height);
            _moving = true;
            if (_page.Knobs is not null) Reach();
            CompositionTarget.Rendering += Step;
        }
        _clock.Restart();
    }

    void Step(object? sender, object e)
    {
        var time = Math.Min(1, _clock.Elapsed.TotalMilliseconds / Camera.Ms);
        var part = Motion.At(time);
        int Mix(int a, int b) => (int)Math.Round(a + (b - a) * part);
        var at = new RectInt32(Mix(_from.X, _to.X), Mix(_from.Y, _to.Y), Mix(_from.Width, _to.Width), Mix(_from.Height, _to.Height));
        if (AppWindow.Presenter is not OverlappedPresenter { State: OverlappedPresenterState.Restored })
        {
            // 途中で、しまわれた・画面いっぱいにされた: 動かすのをやめて、いまの大きさに合わせる（着くはずだった大きさには、戻ったときに）
            Halt();
            _owed = true;
            Settled();
            // 動かしている間は大きさの知らせを止めていたので、画面いっぱいになったことを、ここで WinUI と、最小化・最大化・閉じるの並びにも知らせる
            if (AppWindow.Presenter is OverlappedPresenter { State: OverlappedPresenterState.Maximized } && AppWindow.ClientSize is var full)
            {
                SendMessage(Handle, 0x0005, 2, full.Height << 16 | full.Width & 0xFFFF);
                SetWindowPos(Handle, IntPtr.Zero, 0, 0, 0, 0, 0x0037); // 枠を測り直させるだけ（場所・大きさ・順番はそのまま、前にも出さない）
            }
            return;
        }
        if (time < 1)
        {
            AppWindow.MoveAndResize(at);
            // 中身の動きは、窓の縁より 2 コマほど遅れて画面に出る。縮むときは、その分だけ先の高さに合わせて、下の物が縁で切れないようにする
            var soon = _wide ? part : Motion.At(Math.Min(1, time + 36.0 / Camera.Ms));
            _page.Rim((_from.Width + (_to.Width - _from.Width) * soon - _across) / Scale, (_from.Height + (_to.Height - _from.Height) * soon - _tall) / Scale);
            Caption(at.Width);
            if (_page.Knobs is not null) Reach();
            return;
        }
        CompositionTarget.Rendering -= Step;
        // 最後の 1 回だけは、WinUI にも大きさが変わったと知らせる（同じ大きさだと知らせが出ないので、1 画素だけずらしてから）
        AppWindow.MoveAndResize(new RectInt32(_to.X, _to.Y, _to.Width, _to.Height - 1));
        _held = false;
        AppWindow.MoveAndResize(_to);
        Settled();
    }

    /// <summary>動かすのをやめる（窓の大きさは、いまのまま）。閉じた窓を動かそうとすると、パネルごと落ちる。</summary>
    void Halt()
    {
        CompositionTarget.Rendering -= Step;
        _held = false;
    }

    /// <summary>動きを飛ばして、すぐ着く先の大きさにする。</summary>
    void Finish()
    {
        Halt();
        AppWindow.MoveAndResize(_to);
        Settled();
    }

    /// <summary>いまの場面の大きさに、動かさずに合わせる。</summary>
    void Refit()
    {
        var now = new RectInt32(AppWindow.Position.X, AppWindow.Position.Y, AppWindow.Size.Width, AppWindow.Size.Height);
        var area = DisplayArea.GetFromRect(now, DisplayAreaFallback.Nearest).WorkArea;
        var size = Pixels(_wide ? _large : _small, area);
        _shift = default;
        _to = new RectInt32(Math.Clamp(now.X, area.X, area.X + area.Width - size.Width), Math.Clamp(now.Y, area.Y, area.Y + area.Height - size.Height), size.Width, size.Height);
        Limit(false);
        Finish();
    }

    // ---- 窓の縁だけを動かす: WinUI の中身は、窓の大きさに 2 コマほど遅れてついて来て、広がる縁に黒い帯が見える。
    //      そこで、中身の土台（子の窓）を先に広いほうの大きさにしておき、動かしている間は WinUI に大きさの知らせを渡さない ----

    delegate IntPtr Subclass(IntPtr window, uint message, IntPtr w, IntPtr l, nuint id, nuint data);
    Subclass? _filter;
    bool _held;
    IntPtr _buttons;
    /// <summary>最小化・最大化・閉じるの並びの、窓の右の縁からの位置と、上の縁からの位置。</summary>
    (int Right, int Top) _place;

    IntPtr Handle => WinRT.Interop.WindowNative.GetWindowHandle(this);

    void Hold(int width, int height)
    {
        const uint changed = 0x0047, sized = 0x0005;
        if (_filter is null) SetWindowSubclass(Handle, _filter = (window, message, w, l, _, _) => _held && message is changed or sized ? IntPtr.Zero : DefSubclassProc(window, message, w, l), 1, 0);
        _held = true;
        var body = FindWindowEx(Handle, IntPtr.Zero, "Microsoft.UI.Content.DesktopChildSiteBridge", null);
        if (body != IntPtr.Zero) SetWindowPos(body, IntPtr.Zero, 0, 0, width, height, 0x0016); // 位置と順番はそのまま、前にも出さない
        _buttons = FindWindowEx(Handle, IntPtr.Zero, "ReunionWindowingCaptionControls", null);
        if (_buttons != IntPtr.Zero && GetWindowRect(_buttons, out var at) && GetWindowRect(Handle, out var whole)) _place = (whole.Right - at.Left, at.Top - whole.Top);
    }

    /// <summary>窓の右の縁に付いている物（最小化・最大化・閉じる）を、縁に合わせて動かす。</summary>
    void Caption(int width)
    {
        if (_buttons == IntPtr.Zero || !GetWindowRect(Handle, out var whole)) return;
        var corner = new Point32 { X = whole.Left + width - _place.Right, Y = whole.Top + _place.Top };
        ScreenToClient(Handle, ref corner);
        SetWindowPos(_buttons, IntPtr.Zero, corner.X, corner.Y, 0, 0, 0x0015); // 大きさと順番はそのまま
    }

    struct Rect32 { public int Left, Top, Right, Bottom; }
    struct Point32 { public int X, Y; }

    [System.Runtime.InteropServices.DllImport("comctl32.dll")]
    static extern bool SetWindowSubclass(IntPtr window, Subclass proc, nuint id, nuint data);
    [System.Runtime.InteropServices.DllImport("comctl32.dll")]
    static extern IntPtr DefSubclassProc(IntPtr window, uint message, IntPtr w, IntPtr l);
    [System.Runtime.InteropServices.DllImport("user32.dll", CharSet = System.Runtime.InteropServices.CharSet.Unicode)]
    static extern IntPtr FindWindowEx(IntPtr parent, IntPtr after, string name, string? title);
    [System.Runtime.InteropServices.DllImport("user32.dll")]
    static extern bool SetWindowPos(IntPtr window, IntPtr after, int x, int y, int width, int height, uint flags);
    [System.Runtime.InteropServices.DllImport("user32.dll")]
    static extern bool GetWindowRect(IntPtr window, out Rect32 rect);
    [System.Runtime.InteropServices.DllImport("user32.dll")]
    static extern bool ScreenToClient(IntPtr window, ref Point32 point);

    [System.Runtime.InteropServices.DllImport("user32.dll", EntryPoint = "SendMessageW")]
    static extern IntPtr SendMessage(IntPtr window, uint message, IntPtr w, IntPtr l);

    void Settled()
    {
        _moving = false;
        _page.Fold(null);
        Fill();
        _root.UpdateLayout();
        if (_page.Knobs is not null) Reach();
        Limit(_wide);
    }

    /// <summary>題名の帯で、左上の印と名前、中央の開発用ボタンを押せるようにする。</summary>
    void Reach()
    {
        if (_bar.XamlRoot is not { } root) return;
        var (left, scale) = (_page.Marks.Visibility == Visibility.Visible ? _page.Marks.Margin.Left + _page.Marks.ActualWidth : _mark.Width, root.RasterizationScale);
        List<RectInt32> press = [new(0, 0, (int)(left * scale), (int)(BarHeight * scale))];
        if (_page.Knobs is { } knobs)
        {
            // 開閉中の帯は広い窓の幅のまま。見えている幅の中央まで、印と押せる場所を一緒に動かす。
            var width = _bar.ActualWidth + (_moving ? (AppWindow.Size.Width - _across) / scale : 0);
            knobs.Fit(width - 2 * Math.Max(left, Buttons));
            if (knobs.Visibility == Visibility.Visible)
            {
                ((TranslateTransform)knobs.RenderTransform).X = (width - _bar.ActualWidth) / 2;
                var x = (int)Math.Round((width - knobs.ActualWidth) * scale / 2);
                press.Add(new(x, 0, (int)Math.Round(knobs.ActualWidth * scale), (int)(BarHeight * scale)));
            }
        }
        InputNonClientPointerSource.GetForWindowId(AppWindow.Id).SetRegionRects(NonClientRegionKind.Passthrough, [.. press]);
    }

    void Near(bool near)
    {
        if (_near == near) return;
        _near = near;
        _page.Corner(near, _mark.Width);
        Spread();
    }

    /// <summary>動いているか。</summary>
    bool _on;

    /// <summary>四角の離れ具合。指している間は、押したあとの形へ少しだけ動く（奥の場面では、いちばん手前の 1 枚が戻りかける）。いちばん手前の画面で止まっている間は、2 枚が同じ所にあって、1 枚に見える。</summary>
    void Spread()
    {
        var (back, front, last) = (_deep, _near) switch { (0, var near) when !_on && StagePage.One => near ? (1.2f, -1.2f, 1) : (2, -2, 1), (0, false) => (0, 0, 1), (0, true) => (-1.1f, 1.1f, 1), (1, false) => (-1.9f, 1.9f, 1), (1, true) => (-0.4f, 0.4f, 1), (_, false) => (-3.4f, 3.4f, 1), _ => (-3.4f, 1.2f, 0.5f) };
        foreach (var (box, to) in new[] { (_back, back), (_front, front) })
            foreach (var axis in new[] { "Translation.X", "Translation.Y" }) Motion.Slide(ElementCompositionPreview.GetElementVisual(box), axis, to, _deep == 0 && !_near ? 420 : 260);
        Fade.To(_middle, _deep > 1 ? 1 : 0, 200);
        Fade.To(_front, last, 200);
    }

    /// <summary>印の四角（重なる 2 枚で kasane）。</summary>
    static Rectangle Box(double at) => new()
    {
        Width = 11, Height = 11, Stroke = Neo.Ink, StrokeThickness = 1, HorizontalAlignment = HorizontalAlignment.Left, VerticalAlignment = VerticalAlignment.Top, Margin = new Thickness(at, at, 0, 0),
    };

    [System.Runtime.InteropServices.DllImport("user32.dll")]
    static extern uint GetDpiForWindow(IntPtr hwnd);
}
