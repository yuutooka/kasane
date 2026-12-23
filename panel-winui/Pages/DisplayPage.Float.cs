using System.Runtime.InteropServices;
using Kasane.Panel.Services;
using Microsoft.UI.Input;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml.Media.Animation;
using Windows.Graphics;

namespace Kasane.Panel.Pages;

/// <summary>
/// 見本の小さな窓を、しまう・切り離す・戻す。
/// − はその場でしまう（題の帯だけ残し、下の縁が上がる）。□ は別の窓へ切り離し、もう一度で戻す。× は元の所へ戻してからしまう。
/// 題の帯の空いた所をつかんで引いても切り離せ、元の所の近くで放すと吸い付いて戻る。頁の側には、いつもタブの付いた題の帯が残る。
/// 中身（<c>Contents</c>）は作り直さず、頁と別の窓の間で移すだけ。
/// </summary>
public sealed partial class DisplayPage
{
    /// <summary>しまう・動く長さ（ms）、つかんでから切り離すまでの距離と、吸い付く近さ（どちらも DIP）。</summary>
    const double MoveMs = 220, Tear = 6, Near = 44;

    static readonly Windows.UI.ViewManagement.UISettings Motion = new();

    readonly List<(Button Fold, Button Float, Button Shut)> _marks = [];
    SampleFloat? _float;
    bool _floating, _floatFolded, _slotOpen = true;
    RectInt32? _lastPlace;
    Storyboard? _slotMove;

    double FullHeight => SampleBox.Height + NoteBox.Height;
    bool Folded => _floating ? _floatFolded : Prefs.SampleFolded;

    void MakeFloat()
    {
        AddMarks(WindowMarks);
        Attach(TitleRow);
        Slot.SizeChanged += (_, e) => Slot.Clip = new RectangleGeometry { Rect = new(0, 0, e.NewSize.Width, e.NewSize.Height) };
        _slotOpen = !Prefs.SampleFolded;
        FitSlot();
        ShowMarks(AppWindow.Width);
        // ほかの頁を見ている間は、切り離した窓も隠す
        RegisterPropertyChangedCallback(VisibilityProperty, (_, _) =>
        {
            if (!_floating) return;
            if (Visibility == Visibility.Visible) _float!.AppWindow.Show(false);
            else _float!.AppWindow.Hide();
        });
    }

    /// <summary>パネルを閉じるときに、切り離した窓も閉じる（残すとパネルが終わらない）。</summary>
    public void CloseFloat()
    {
        _float?.Close();
        _float = null;
    }

    // ---- 3 つの印 ----

    void AddMarks(StackPanel row)
    {
        Button Mark(string glyph, Action act)
        {
            var button = new Button
            {
                Width = 32, Height = 28, Padding = new Thickness(0), Background = new SolidColorBrush(Microsoft.UI.Colors.Transparent), BorderThickness = new Thickness(0),
                VerticalAlignment = VerticalAlignment.Center, Content = new FontIcon { Glyph = glyph, FontSize = 9, Foreground = Look.Brush("Text2Brush") },
            };
            button.Click += (_, _) => act();
            row.Children.Add(button);
            return button;
        }
        _marks.Add((Mark("\uE921", ToggleFold), Mark("\uE922", ToggleFloat), Mark("\uE8BB", PutAway)));
    }

    void ShowMarks(double wide)
    {
        for (var i = 0; i < _marks.Count; i++)
        {
            var (fold, apart, shut) = _marks[i];
            Set(fold, Folded ? "\uE70D" : "\uE921", Folded ? "見本を出す" : "見本をしまう");
            Set(apart, _floating ? "\uE923" : "\uE922", _floating ? "見本を元の所へ戻す" : "見本を別の窓に切り離す");
            Set(shut, "\uE8BB", _floating ? "元の所へ戻して、しまう" : "見本をしまう");
            // しまってあるときの × は働く先が無い。狭い頁では、タブの幅を優先する
            var docked = i == 0;
            shut.Visibility = docked && (Folded && !_floating || wide < 430) ? Visibility.Collapsed : Visibility.Visible;
            apart.Visibility = docked && wide < 430 ? Visibility.Collapsed : Visibility.Visible;
        }
        static void Set(Button button, string glyph, string name)
        {
            var icon = (FontIcon)button.Content;
            if (icon.Glyph != glyph) icon.Glyph = glyph;
            AutomationProperties.SetName(button, name);
            Tip.Set(button, name);
        }
    }

    void ToggleFold()
    {
        if (_floating)
        {
            _floatFolded = !_floatFolded;
            var now = _float!.Place;
            Glide(now, now with { Height = Pixels(SampleFloat.Bar + (_floatFolded ? 0 : FullHeight)) }, null);
        }
        else
        {
            Prefs.SampleFolded = !Prefs.SampleFolded;
            OpenSlot(!Prefs.SampleFolded);
        }
        ShowMarks(AppWindow.Width);
    }

    void ToggleFloat()
    {
        if (_floating)
        {
            ComeHome(fold: false);
            return;
        }
        var from = Dock();
        TearOff(from);
        // 前に置いた所か、パネルの右どなり。入りきらなければ少しずらすだけ
        var to = _lastPlace is { } last ? @from with { X = last.X, Y = last.Y } : Beside(from);
        Glide(from, to, () => _lastPlace = to);
    }

    void PutAway()
    {
        if (_floating) ComeHome(fold: true);
        else if (!Prefs.SampleFolded) ToggleFold();
    }

    // ---- 頁の側の置き場所 ----

    /// <summary>大きさが変わったとき、置き場所の高さを合わせる（動かさずに）。</summary>
    void FitSlot()
    {
        if (_slotMove is not null) return; // 動いている間は、着いたときに合わせる
        Slot.Height = _slotOpen ? FullHeight : 0;
    }

    void OpenSlot(bool open)
    {
        if (_slotOpen == open) return;
        _slotOpen = open;
        _slotMove?.Pause();
        var from = Slot.ActualHeight;
        if (!Motion.AnimationsEnabled)
        {
            _slotMove = null;
            FitSlot();
            return;
        }
        var move = new DoubleAnimation
        {
            From = from, To = open ? FullHeight : 0, Duration = TimeSpan.FromMilliseconds(MoveMs), EnableDependentAnimation = true,
            EasingFunction = new CubicEase { EasingMode = EasingMode.EaseOut },
        };
        Storyboard.SetTarget(move, Slot);
        Storyboard.SetTargetProperty(move, "Height");
        var board = _slotMove = new Storyboard { Children = { move } };
        board.Completed += (_, _) => Settle(board);
        board.Begin();
    }

    void Settle(Storyboard board)
    {
        if (_slotMove != board) return; // もう次の動きが始まっている
        board.Stop();
        _slotMove = null;
        FitSlot();
    }

    // ---- 切り離す・戻す ----

    double Scale1 => XamlRoot?.RasterizationScale ?? 1;
    int Pixels(double dip) => (int)Math.Round(dip * Scale1);

    IntPtr Panel() => Microsoft.UI.Win32Interop.GetWindowFromWindowId(XamlRoot.ContentIslandEnvironment.AppWindowId);

    /// <summary>元の所（画面の画素。中身を出したときの大きさ）。</summary>
    RectInt32 Dock()
    {
        var at = AppWindow.TransformToVisual(null).TransformPoint(new(0, 0));
        var origin = new PointInt32(0, 0);
        ClientToScreen(Panel(), ref origin);
        return new(origin.X + Pixels(at.X), origin.Y + Pixels(at.Y), Pixels(AppWindow.ActualWidth), Pixels(SampleFloat.Bar + FullHeight));
    }

    RectInt32 Beside(RectInt32 from)
    {
        GetWindowRect(Panel(), out var panel);
        var work = Microsoft.UI.Windowing.DisplayArea.GetFromWindowId(XamlRoot.ContentIslandEnvironment.AppWindowId, Microsoft.UI.Windowing.DisplayAreaFallback.Nearest).WorkArea;
        if (panel.Right + 12 + from.Width <= work.X + work.Width) return @from with { X = panel.Right + 12 };
        if (panel.Left - 12 - from.Width >= work.X) return @from with { X = panel.Left - 12 - from.Width };
        return @from with { X = Math.Min(from.X + Pixels(48), work.X + work.Width - from.Width), Y = Math.Max(work.Y, from.Y - Pixels(48)) };
    }

    /// <summary>中身を別の窓へ移す（見た目の位置は同じ）。</summary>
    void TearOff(RectInt32 at)
    {
        if (_float is null)
        {
            _float = new SampleFloat(Panel());
            AddMarks(_float.Marks);
            Attach(_float.TitleRow);
        }
        _floating = true;
        _floatFolded = false;
        _float.Root.RequestedTheme = ActualTheme;
        Slot.Children.Remove(Contents);
        _float.Body.Children.Add(Contents);
        _float.Place = at;
        _float.AppWindow.Show(false);
        OpenSlot(false);
        ShowMarks(AppWindow.Width);
    }

    void ComeHome(bool fold)
    {
        _lastPlace = _float!.Place;
        if (!fold) OpenSlot(true);
        var home = Dock();
        Glide(_float.Place, fold ? home with { Height = Pixels(SampleFloat.Bar) } : home, () => Settle(fold));
    }

    void Settle(bool fold)
    {
        if (!_floating) return;
        _floating = _floatFolded = false;
        _float!.Body.Children.Remove(Contents);
        Slot.Children.Add(Contents);
        if (Prefs.SampleFolded != fold) Prefs.SampleFolded = fold;
        _slotMove?.Stop();
        _slotMove = null;
        _slotOpen = !fold;
        Arrange(ActualWidth, ActualHeight);
        // 頁の側が描かれてから隠す（先に隠すと、一瞬だけ空く）
        DispatcherQueue.TryEnqueue(Microsoft.UI.Dispatching.DispatcherQueuePriority.Low, () =>
        {
            if (!_floating) _float?.AppWindow.Hide();
        });
    }

    // ---- つかんで動かす ----

    bool _dragging, _torn, _stuck;
    PointInt32 _grabbed;
    RectInt32 _start;

    void Attach(Grid bar)
    {
        bar.PointerPressed += (_, e) =>
        {
            // タブや印の上ではなく、空いた所をつかんだときだけ
            if (!ReferenceEquals(e.OriginalSource, bar) || !e.GetCurrentPoint(bar).Properties.IsLeftButtonPressed || !bar.CapturePointer(e.Pointer)) return;
            StopGlide();
            GetCursorPos(out _grabbed);
            (_dragging, _torn, _stuck) = (true, _floating, false);
            _start = _floating ? _float!.Place : Dock();
        };
        bar.PointerMoved += (_, _) => { if (_dragging) Drag(); };
        bar.PointerReleased += (_, e) => { bar.ReleasePointerCapture(e.Pointer); LetGo(); };
        bar.PointerCaptureLost += (_, _) => LetGo();
        bar.DoubleTapped += (_, e) => { if (ReferenceEquals(e.OriginalSource, bar)) ToggleFold(); };
    }

    void Drag()
    {
        GetCursorPos(out var now);
        var (dx, dy) = (now.X - _grabbed.X, now.Y - _grabbed.Y);
        if (!_torn)
        {
            if (Math.Abs(dx) + Math.Abs(dy) < Pixels(Tear)) return;
            _torn = true;
            TearOff(_start);
        }
        var to = _start with { X = _start.X + dx, Y = _start.Y + dy, Height = _float!.Place.Height };
        var home = Dock();
        // 元の所の近くでは吸い付き、頁の側も場所を空けて待つ
        var near = Math.Abs(to.X - home.X) < Pixels(Near) && Math.Abs(to.Y - home.Y) < Pixels(Near);
        if (near != _stuck)
        {
            _stuck = near;
            OpenSlot(near);
        }
        _float.Place = near ? to with { X = home.X, Y = home.Y } : to;
    }

    void LetGo()
    {
        if (!_dragging) return;
        _dragging = false;
        if (!_torn || !_floating) return;
        if (_stuck) DispatcherQueue.TryEnqueue(() => Settle(fold: false));
        else _lastPlace = _float!.Place;
    }

    /// <summary>確かめる用: 題の帯をつかんで (dx, dy) だけ引いて放したときと同じ道を通る（本物のカーソルは動かさない）。</summary>
    public void PreviewDrag(int dx, int dy)
    {
        (_torn, _stuck) = (_floating, false);
        _start = _floating ? _float!.Place : Dock();
        GetCursorPos(out var now);
        _grabbed = new(now.X - dx, now.Y - dy);
        _dragging = true;
        Drag();
        LetGo();
    }

    // ---- 窓をなめらかに動かす ----

    EventHandler<object>? _glide;

    void StopGlide()
    {
        if (_glide is null) return;
        CompositionTarget.Rendering -= _glide;
        _glide = null;
    }

    void Glide(RectInt32 from, RectInt32 to, Action? then)
    {
        StopGlide();
        if (!Motion.AnimationsEnabled)
        {
            _float!.Place = to;
            then?.Invoke();
            return;
        }
        var clock = System.Diagnostics.Stopwatch.StartNew();
        _glide = (_, _) =>
        {
            var t = Math.Min(1, clock.Elapsed.TotalMilliseconds / MoveMs);
            var e = 1 - Math.Pow(1 - t, 3);
            int Mix(int a, int b) => (int)Math.Round(a + (b - a) * e);
            _float!.Place = new(Mix(from.X, to.X), Mix(from.Y, to.Y), Mix(from.Width, to.Width), Mix(from.Height, to.Height));
            if (t < 1) return;
            StopGlide();
            then?.Invoke();
        };
        CompositionTarget.Rendering += _glide;
    }

    [StructLayout(LayoutKind.Sequential)] struct Area { public int Left, Top, Right, Bottom; }
    [DllImport("user32.dll")] static extern bool ClientToScreen(IntPtr window, ref PointInt32 point);
    [DllImport("user32.dll")] static extern bool GetWindowRect(IntPtr window, out Area area);
    [DllImport("user32.dll")] static extern bool GetCursorPos(out PointInt32 point);
}

/// <summary>切り離した見本の窓。題の帯と、頁から移ってきた中身だけ。パネルの持ち物なので、パネルのすぐ手前に居続け、一緒に最小化される。</summary>
public sealed partial class SampleFloat : Window
{
    public const double Bar = 38;

    public Grid Root { get; }
    public Grid TitleRow { get; }
    public StackPanel Marks { get; } = new() { Orientation = Orientation.Horizontal, HorizontalAlignment = HorizontalAlignment.Right, Margin = new Thickness(0, 0, 4, 0) };
    public Grid Body { get; } = new();

    public SampleFloat(IntPtr owner)
    {
        Title = "kasane の見本";
        Microsoft.UI.Xaml.Shapes.Rectangle Box(double at, bool filled) => new()
        {
            Width = 10, Height = 10, Margin = new Thickness(at, at, 0, 0), HorizontalAlignment = HorizontalAlignment.Left, VerticalAlignment = VerticalAlignment.Top,
            Stroke = filled ? null : Look.Brush("Text3Brush"), StrokeThickness = 1, Fill = filled ? Look.Brush("Text1Brush") : null,
        };
        TitleRow = new Grid
        {
            Height = Bar, Background = new SolidColorBrush(Microsoft.UI.Colors.Transparent),
            Children =
            {
                new Grid { Width = 14, Height = 14, Margin = new Thickness(14, 0, 0, 0), HorizontalAlignment = HorizontalAlignment.Left, IsHitTestVisible = false, Children = { Box(0, false), Box(4, true) } },
                new TextBlock { Text = "見本", FontSize = 13, Margin = new Thickness(40, 0, 0, 0), VerticalAlignment = VerticalAlignment.Center, IsHitTestVisible = false, Foreground = Look.Brush("Text2Brush") },
                Marks,
            },
        };
        Grid.SetRow(Body, 1);
        Root = new Grid
        {
            Background = Look.Brush("MiniWindowBrush"),
            RowDefinitions = { new RowDefinition { Height = GridLength.Auto }, new RowDefinition() }, Children = { TitleRow, Body },
        };
        Content = Root;
        _handle = WinRT.Interop.WindowNative.GetWindowHandle(this);
        SetWindowLongPtr(_handle, -8 /* 持ち主 */, owner);
        if (AppWindow.Presenter is Microsoft.UI.Windowing.OverlappedPresenter presenter)
        {
            presenter.IsResizable = presenter.IsMaximizable = presenter.IsMinimizable = false;
            presenter.SetBorderAndTitleBar(true, false);
        }
        AppWindow.IsShownInSwitchers = false;
    }

    RectInt32 _place;

    /// <summary>中身の場所と大きさ（画面の画素）。窓には見えない縁が付くので、その分だけ大きく置く。</summary>
    public RectInt32 Place
    {
        get => _place;
        set
        {
            _place = value;
            var inside = new PointInt32(0, 0);
            ClientToScreen(_handle, ref inside);
            var (left, top) = (inside.X - AppWindow.Position.X, inside.Y - AppWindow.Position.Y);
            var (wide, tall) = (AppWindow.Size.Width - AppWindow.ClientSize.Width, AppWindow.Size.Height - AppWindow.ClientSize.Height);
            AppWindow.MoveAndResize(new(value.X - left, value.Y - top, value.Width + wide, value.Height + tall));
        }
    }

    readonly IntPtr _handle;
    [DllImport("user32.dll")] static extern bool ClientToScreen(IntPtr window, ref PointInt32 point);

    [DllImport("user32.dll")] static extern nint SetWindowLongPtr(IntPtr window, int index, nint value);
}
