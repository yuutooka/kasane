using Kasane.Panel.Services;
using Microsoft.UI.Windowing;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml.Media.Animation;
using Microsoft.UI.Xaml.Media.Imaging;
using Windows.Graphics;

namespace Kasane.Panel;

public sealed partial class MainWindow : Window
{
    readonly string[] _args;

    public MainWindow(string[] args)
    {
        _args = args;
        InitializeComponent();
        ExtendsContentIntoTitleBar = true;
        SetTitleBar(TitleBar);
        AppWindow.TitleBar.PreferredHeightOption = TitleBarHeightOption.Tall;
        AppWindow.Title = "kasane";
        var icon = Path.Combine(AppContext.BaseDirectory, "Assets", "kasane.ico");
        if (File.Exists(icon)) AppWindow.SetIcon(icon);
        ShowTitleIcon(File.Exists(icon) ? icon : Environment.ProcessPath);

        PlaceWindow();
        Look.Flat = _args.Contains("--flat");
        Look.Init(this, Root);
        Look.Applied += ShowDeepWater;
        ShowDeepWater();
        Live.Changed += ShowStatus;
        Nav.ItemInvoked += (_, e) =>
        {
            if (e.InvokedItemContainer == StatusItem) OnStatusInvoked();
        };
        HomePage.StartChanged += failed =>
        {
            ShowStatus();
            if (failed) Go("home"); // 理由はホームの帯に出る
        };
        Prefs.Changed += ShapeDrawer;

        // 確かめる用: --style standard|paper|acrylic、--mode system|light|dark（指定すると、選んだものとして残る）
        if (Arg("--style") is { } style && Enum.TryParse<LookStyle>(style, true, out var st)) Look.Set(st);
        if (Arg("--mode") is { } mode && Enum.TryParse<LookMode>(mode, true, out var md)) Look.Set(md);
        var page = Arg("--page") ?? "home";
        Go(page);
        // 左の列は、前に閉じたときのまま（開いているか、アイコンだけか）。NavigationView は最初の配置で列を開くので、
        // 読み込みが済んでから戻し、それまでの開け閉めは残さない
        Nav.Loaded += (_, _) => DispatcherQueue.TryEnqueue(() =>
        {
            if (_closed || !Nav.IsLoaded || _paneReady) return;
            _narrow = Narrow;
            StillPane();
            if (_narrow) Nav.PaneDisplayMode = NavigationViewPaneDisplayMode.LeftCompact;
            Nav.IsPaneOpen = Prefs.PaneOpen && !_narrow;
            _paneReady = true;
        });
        Root.SizeChanged += (_, _) => SchedulePaneUpdate();
        EnginePage.DialogClosed += SchedulePaneUpdate;
        // 確かめる用: --hover-text 字。その字の行を見える所へ出し、マウスを乗せたときと同じ見せ方をする（画像を撮るため。
        // 本物のカーソルは動かさない）
        if (Arg("--hover-text") is { } hover) HoverLater(hover);
        if (Arg("--sample-drag") is { } drags) DragLater(drags);
        FitPagePadding();

        Live.Start(DispatcherQueue);
        // 表示の頁の「英文で試す」で横に出す、英文の窓
        SamplePreview.Attach(this, Root, Pages);
        // 配った形のスタートメニュー・インストールの終わりから: 本体が動いていなければ、いっしょに起動する
        if (_args.Contains("--starting")) HomePage.PreviewStarting(); // 起動を待つ見た目だけ（本体は起動しない）
        if (Arg("--sweep") is { } every) HomePage.PreviewSweep(int.Parse(every)); // 起動のボタンの切り替わりだけ（同じく）
        if (_args.Contains("--start")) Starter.StartIfStopped();
        Root.Loaded += (_, _) =>
        {
            if (TestScreenAt() is null && Nav.SelectedItem is NavigationViewItem item) item.Focus(FocusState.Programmatic);
        };
        Closed += (_, _) =>
        {
            _closed = true;
            _paneReady = false;
            _paneTimer?.Stop();
            _iconTimer?.Stop();
            EnginePage.DialogClosed -= SchedulePaneUpdate;
            SaveBounds();
            DisplayPage.CloseFloat();
            // 黒い窓が残ると、パネルは動き続ける。見えなくなった頁の、記録を読むなどの繰り返しを止める
            foreach (var page in PageElements) page.Visibility = Visibility.Collapsed;
        };

        if (Arg("--layout-check") is { } output) LayoutCheck.Run(this, output);
        if (Arg("--full-shots") is { } shots) LayoutCheck.FullShots(this, shots);
        if (Arg("--engine-check") is { } engineOut) EngineCheck.Run(this, engineOut);
        if (Arg("--a11y-check") is { } a11yOut) A11yCheck.Run(this, a11yOut);
        if (_args.Contains("--toggle-pane"))
        {
            var timer = DispatcherQueue.CreateTimer();
            timer.Interval = TimeSpan.FromMilliseconds(1500);
            timer.IsRepeating = false;
            timer.Tick += (_, _) => Nav.IsPaneOpen = !Nav.IsPaneOpen;
            timer.Start();
        }
    }

    string? Arg(string name)
    {
        var i = Array.IndexOf(_args, name);
        return i >= 0 && i + 1 < _args.Length ? _args[i + 1] : null;
    }

    /// <summary>前に閉じたときの位置と大きさ（無ければ 1040×720 を画面の中ほどに）。</summary>
    void PlaceWindow()
    {
        // 確かめる用: 試しの画面（tools/with-test-screen.ps1 が KASANE_TEST_AT に左上を入れる）があれば、最初からそこに開く。
        // 主画面に開いてから動かすと、その間ユーザーの画面に見えてしまう（2026-12-10）。
        // 最小の大きさより先に動かす（主画面の拡大率のままだと、試しの画面で 420 まで狭くできない）
        var test = TestScreenAt();
        if (test is { } screen) AppWindow.Move(screen);
        if (AppWindow.Presenter is OverlappedPresenter presenter)
        {
            var scale = DisplayScale();
            presenter.PreferredMinimumWidth = (int)(MinWidthDip * scale);
            presenter.PreferredMinimumHeight = (int)(MinHeightDip * scale);
        }
        // 確かめる用: --size 幅x高さ（DIP）。前の位置と大きさは使わない
        if (Arg("--size") is { } size && size.Split('x') is [var sw, var sh]
            && int.TryParse(sw, out var tw) && int.TryParse(sh, out var th))
        {
            var sc = DisplayScale();
            var a = DisplayArea.GetFromWindowId(AppWindow.Id, DisplayAreaFallback.Primary).WorkArea;
            var at = test ?? new PointInt32(a.X + 40, a.Y + 40);
            AppWindow.MoveAndResize(new RectInt32(at.X, at.Y, (int)(tw * sc), (int)(th * sc)));
            return;
        }
        if (test is { } point)
        {
            var ts = DisplayScale();
            AppWindow.MoveAndResize(new RectInt32(point.X, point.Y, (int)(1040 * ts), (int)(720 * ts)));
            return;
        }
        if (Prefs.Bounds is { } saved && OnSomeScreen(saved))
        {
            AppWindow.MoveAndResize(saved);
            return;
        }
        var s = DisplayScale();
        var area = DisplayArea.GetFromWindowId(AppWindow.Id, DisplayAreaFallback.Primary).WorkArea;
        var w = (int)(1040 * s);
        var h = (int)(720 * s);
        AppWindow.MoveAndResize(new RectInt32(area.X + (area.Width - w) / 2, area.Y + (area.Height - h) / 2, w, h));
    }

    /// <summary>試しの画面の左上（環境変数 KASANE_TEST_AT の "x,y"、画面の画素）。試しのときだけ入っている。</summary>
    internal static PointInt32? TestScreenAt() =>
        Environment.GetEnvironmentVariable("KASANE_TEST_AT")?.Split(',') is [var x, var y]
        && int.TryParse(x, out var px) && int.TryParse(y, out var py) ? new PointInt32(px, py) : null;

    /// <summary>
    /// 窓の最小の大きさ（DIP）。kasane はゲームの横に小さく置いて使うことが多いので、狭くできるようにする
    /// （狭いときは左の列をアイコンだけにし、設定の行は操作を説明の下に回す: SettingRow）。
    /// </summary>
    public const int MinWidthDip = 420, MinHeightDip = 400;

    double DisplayScale()
    {
        var hwnd = WinRT.Interop.WindowNative.GetWindowHandle(this);
        var dpi = GetDpiForWindow(hwnd);
        return dpi > 0 ? dpi / 96.0 : 1.0;
    }

    static bool OnSomeScreen(RectInt32 r)
    {
        var area = DisplayArea.GetFromRect(r, DisplayAreaFallback.None);
        return area is not null;
    }

    void SaveBounds()
    {
        if (AppWindow.Presenter is OverlappedPresenter { State: OverlappedPresenterState.Restored })
            Prefs.Bounds = new RectInt32(AppWindow.Position.X, AppWindow.Position.Y, AppWindow.Size.Width, AppWindow.Size.Height);
    }

    void ShowDeepWater()
    {
        var deep = Look.Style == LookStyle.Deep;
        if (deep && DeepWater.Source is null)
        {
            var path = Path.Combine(AppContext.BaseDirectory, "Assets", "deep.png");
            if (File.Exists(path)) DeepWater.Source = new BitmapImage(new Uri(path));
        }
        DeepWater.Visibility = deep ? Visibility.Visible : Visibility.Collapsed;
    }

    string? _shownState;

    /// <summary>
    /// 左下の状態。どの頁からも、押すと起動できる（印は ▶）。動いているときの印は点で、起動中は薄い。状態が変わったときだけ
    /// 動かす（動き続けると、窓が休まず描き直すため）。動かすのは Storyboard だけ（暗黙のアニメーションは使わない。Fade の注を参照）。
    /// </summary>
    void ShowStatus()
    {
        var running = Live.Running;
        var state = HomePage.Starting ? "起動中…" : running ? "実行中" : "停止中";
        if (_shownState == state) return;
        var first = _shownState is null;
        _shownState = state;
        var stopped = state == "停止中";
        StatusText.Text = state;
        StatusAction.Visibility = stopped ? Visibility.Visible : Visibility.Collapsed;
        var what = stopped ? "停止中（押すと起動）" : state == "実行中" ? "実行中（押すと停止を選べる）" : state;
        Tip.Set(StatusItem, what);
        Microsoft.UI.Xaml.Automation.AutomationProperties.SetName(StatusItem, what);
        StatusDot.Data = stopped ? PlayShape() : new EllipseGeometry { Center = new(8, 8), RadiusX = 4, RadiusY = 4 };
        Fade.To(StatusDot, state == "起動中…" ? 0.4 : 1, first ? 0 : 300);
        if (first) return;
        // 動き出したら一度ふくらみ、止まったら一度すぼむ
        var peak = running ? 1.6 : 0.6;
        var board = new Storyboard();
        foreach (var axis in new[] { "ScaleX", "ScaleY" })
        {
            var pulse = new DoubleAnimationUsingKeyFrames();
            pulse.KeyFrames.Add(new EasingDoubleKeyFrame { KeyTime = TimeSpan.FromMilliseconds(160), Value = peak, EasingFunction = new CubicEase { EasingMode = EasingMode.EaseOut } });
            pulse.KeyFrames.Add(new EasingDoubleKeyFrame { KeyTime = TimeSpan.FromMilliseconds(520), Value = 1, EasingFunction = new CubicEase { EasingMode = EasingMode.EaseInOut } });
            Storyboard.SetTarget(pulse, StatusDotScale);
            Storyboard.SetTargetProperty(pulse, axis);
            board.Children.Add(pulse);
        }
        board.Begin();
    }

    static PathGeometry PlayShape() => new()
    {
        Figures =
        {
            new PathFigure
            {
                StartPoint = new(5, 3), IsClosed = true,
                Segments = { new LineSegment { Point = new(13, 8) }, new LineSegment { Point = new(5, 13) } },
            },
        },
    };

    /// <summary>左下の状態を押した: 止まっていれば起動。動いていれば、誤って止めないように「停止」をメニューから選ぶ。</summary>
    void OnStatusInvoked()
    {
        if (HomePage.Starting) return;
        if (!Live.Running)
        {
            Starter.Start();
            return;
        }
        var stop = new MenuFlyoutItem { Text = "kasane を停止" };
        stop.Click += (_, _) => Starter.Stop();
        new MenuFlyout { Items = { stop } }.ShowAt(StatusItem);
    }

    bool _paneReady;
    bool _closed;
    Microsoft.UI.Dispatching.DispatcherQueueTimer? _paneTimer;
    bool _narrow;
    bool _autoPane;

    /// <summary>窓の幅がこれより狭いと、左の列を本文の上に重ねる形にする（DIP。開いた列 236 と、読める頁の幅）。</summary>
    const double NarrowWidth = 720;

    bool Narrow => Root.ActualWidth > 0 && Root.ActualWidth < NarrowWidth;

    /// <summary>
    /// 頁の余白は、頁が狭いときだけ詰める（36・40 のままだと、狭い窓では中身の幅の 2 割が余白になる）。
    /// </summary>
    void FitPagePadding()
    {
        var wide = new Thickness(36, 22, 40, 40);
        var narrow = new Thickness(16, 16, 16, 32);
        foreach (var page in PageElements.OfType<UserControl>())
        {
            if (page.Content is not ScrollViewer { Content: Grid grid }) continue;
            if (grid.Children.OfType<StackPanel>().FirstOrDefault() is not { } stack) continue;
            page.SizeChanged += (_, e) => stack.Padding = e.NewSize.Width < 600 ? narrow : wide;
        }
    }

    /// <summary>確かめる用（full-shots の sizes.txt）。</summary>
    public string PaneState => $"{Nav.PaneDisplayMode} open={Nav.IsPaneOpen} root={Root.ActualWidth:0}";

    // 最大化中の SizeChanged で PaneDisplayMode を直接変えると WinUI 側で落ちることがある。
    // 確認画面を閉じ、サイズ変更が一段落してから、最後の幅だけを使う。
    void SchedulePaneUpdate()
    {
        if (_closed) return;
        _paneTimer?.Stop();
        _iconTimer?.Stop();
        if (EnginePage.DialogOpen) return;
        RedrawIconsLater();
        if (!_paneReady || Narrow == _narrow) return;
        if (_paneTimer is null)
        {
            _paneTimer = DispatcherQueue.CreateTimer();
            _paneTimer.Interval = TimeSpan.FromMilliseconds(100);
            _paneTimer.IsRepeating = false;
            _paneTimer.Tick += (_, _) => FitPane();
        }
        _paneTimer.Start();
    }

    /// <summary>
    /// 狭いときは、左の列をアイコンだけにして、本文を左端まで使う。列は自分で開け閉めでき、開くと本文の上に重なる
    /// （本文は押されない。頁を選ぶと閉じる）。広くなったら、前に選んでいた形（並べて開く・アイコンだけ）に戻す。
    /// 狭いときの開け閉めは、選んだ形として残さない。
    /// </summary>
    void FitPane()
    {
        if (!_paneReady || !Nav.IsLoaded || EnginePage.DialogOpen || Root.ActualWidth <= 0 || Root.ActualHeight <= 0) return;
        var narrow = Narrow;
        if (narrow == _narrow) return;
        _narrow = narrow;
        _autoPane = true;
        try
        {
            Nav.PaneDisplayMode = narrow ? NavigationViewPaneDisplayMode.LeftCompact : NavigationViewPaneDisplayMode.Left;
            Nav.IsPaneOpen = !narrow && Prefs.PaneOpen;
            ShowDrawer(false);
        }
        finally
        {
            _autoPane = false;
        }
    }

    /// <summary>
    /// 左の列を開け閉めしたとき、本文をすぐ新しい位置に置く。既定では、列の幅の分だけ頁が丸ごと横に滑り、列を閉じて広くなった頁に
    /// 縦長の見本が出るとき、左の見本も下の設定も、一緒に右から入ってくるように見えた（2026-12-26、ユーザー）。
    /// 滑らせているのは、NavigationView の中の SplitView の、並べて開く状態とアイコンだけの状態の間の動き（ContentTransform）なので、
    /// その時間だけを 0 にする。動き始めた後で Transitions から外すと、窓を閉じるときに WinUI が
    /// 既に解放された Storyboard を最後まで進めようとして落ちる。狭い窓で本文の上に開く動きは残す。
    /// </summary>
    void StillPane()
    {
        static SplitView? Find(DependencyObject from)
        {
            for (var i = 0; i < VisualTreeHelper.GetChildrenCount(from); i++)
                if (VisualTreeHelper.GetChild(from, i) is { } child && (child as SplitView ?? Find(child)) is { } found) return found;
            return null;
        }
        if (Find(Nav) is not { } split || VisualTreeHelper.GetChildrenCount(split) == 0 || VisualTreeHelper.GetChild(split, 0) is not FrameworkElement frame) return;
        foreach (var group in VisualStateManager.GetVisualStateGroups(frame))
            foreach (var move in group.Transitions)
                if (move.From is "OpenInlineLeft" or "ClosedCompactLeft" && move.To is "OpenInlineLeft" or "ClosedCompactLeft" && move.Storyboard is { } story)
                    story.Duration = TimeSpan.Zero;
    }

    void OnPaneOpening(NavigationView sender, object args)
    {
        ShowDrawer(_narrow);
        if (_paneReady && !_autoPane && !_narrow) Prefs.PaneOpen = true;
    }

    void OnPaneClosing(NavigationView sender, NavigationViewPaneClosingEventArgs args)
    {
        if (_paneReady && !_autoPane && !_narrow) Prefs.PaneOpen = false;
    }

    void OnPaneClosed(NavigationView sender, object args) => ShowDrawer(false);

    Border? _drawer;

    /// <summary>
    /// 狭い窓で本文の上に開いた左の列の地。列の地ではなく、列の一番奥に置いた板で塗る（閉じ終わるまで残す）。
    /// "rail" では、アイコンの列は窓の地のまま残し、本文に重なる所だけを、本文の面と同じ角（左上）と縁の板にする。
    /// 板の色と透け方は NavDrawerBrush（Look が外観と、開発者向けの頁の選択に合わせる）。
    /// </summary>
    void ShowDrawer(bool show)
    {
        if (!show)
        {
            if (_drawer is not null) _drawer.Visibility = Visibility.Collapsed;
            PlaceLabels(false);
            return;
        }
        if (_drawer?.Parent is null)
        {
            if (Find(Nav, "PaneRoot") is not Grid paneRoot) return;
            _drawer = new Border { IsHitTestVisible = false };
            paneRoot.Children.Insert(0, _drawer);
        }
        _drawer.Visibility = Visibility.Visible;
        ShapeDrawer();
    }

    void ShapeDrawer()
    {
        if (_drawer is null) return;
        var rail = Prefs.PaneShape == "rail";
        PlaceLabels(rail && _drawer.Visibility == Visibility.Visible);
        _drawer.Background = Look.Brush("NavDrawerBrush");
        _drawer.BorderBrush = Look.Brush("NavigationViewContentGridBorderBrush");
        _drawer.Margin = new Thickness(rail ? Nav.CompactPaneLength : 0, 0, 0, 0);
        _drawer.CornerRadius = rail ? new CornerRadius(8, 8, 8, 0) : new CornerRadius(0, 8, 8, 0);
        _drawer.BorderThickness = rail ? new Thickness(1, 1, 0, 0) : new Thickness(0);
    }

    /// <summary>
    /// 板の形（"rail"）のとき、項目の字が板の左の縁にくっつかないように、字を板の中へ寄せる:
    /// "inset" は縁から少し離し（標準）、"center" は板の真ん中にそろえる。閉じたら元に戻す。
    /// 字の置き場は WinUI の型の中の ContentPresenter（余白は NavigationViewItemContentPresenterMargin の 4,-1,8,-1）。
    /// </summary>
    void PlaceLabels(bool inDrawer)
    {
        var center = inDrawer && Prefs.PaneLabels == "center";
        var inset = inDrawer && !center;
        foreach (var item in Nav.MenuItems.Concat(Nav.FooterMenuItems).OfType<NavigationViewItem>())
        {
            if (Find(item, "ContentPresenter") is not ContentPresenter label) continue;
            label.Margin = new Thickness(inset ? LabelInset : 4, -1, 8, -1);
            label.HorizontalAlignment = center ? HorizontalAlignment.Center : HorizontalAlignment.Stretch;
        }
    }

    /// <summary>板の縁から字までの間（DIP）。</summary>
    const double LabelInset = 16;

    Microsoft.UI.Dispatching.DispatcherQueueTimer? _iconTimer;

    /// <summary>
    /// 窓の大きさが変わったら（とくに、タイトルバーを画面の上の縁へ持っていくスナップの最大化）、左の列のアイコンを
    /// 描き直させる。そのままだと、アイコンが前の大きさの切り抜きのまま描かれ、右端が欠けて黒く見えることがあった
    /// （マウスを乗せると、その項目だけ描き直されて直る。2026-12-15）。大きさが変わり続ける間は待ち、落ち着いてから一度だけ。
    /// </summary>
    void RedrawIconsLater()
    {
        if (_iconTimer is null)
        {
            _iconTimer = DispatcherQueue.CreateTimer();
            _iconTimer.Interval = TimeSpan.FromMilliseconds(250);
            _iconTimer.IsRepeating = false;
            _iconTimer.Tick += (_, _) => RedrawIcons();
        }
        _iconTimer.Stop();
        _iconTimer.Start();
    }

    /// <summary>
    /// マウスを乗せたときと同じく、字の色を置き換えて字形を描き直させる。今と同じ色の別の筆を一度置き、次の番で
    /// 外す（色は変わらず、選択や乗せたときの色は WinUI の型に戻る）。色を自分で決めているアイコンは触らない。
    /// </summary>
    void RedrawIcons()
    {
        if (_closed || !Nav.IsLoaded || EnginePage.DialogOpen) return;
        var icons = new List<FontIcon>();
        foreach (var item in Nav.MenuItems.Concat(Nav.FooterMenuItems).OfType<NavigationViewItem>())
        {
            if (item.Icon is not FontIcon icon) continue;
            if (icon.ReadLocalValue(IconElement.ForegroundProperty) != DependencyProperty.UnsetValue) continue;
            if (icon.Foreground is not SolidColorBrush { Color: var color }) continue;
            icon.Foreground = new SolidColorBrush(color);
            icon.InvalidateMeasure();
            icons.Add(icon);
        }
        if (icons.Count == 0) return;
        DispatcherQueue.TryEnqueue(Microsoft.UI.Dispatching.DispatcherQueuePriority.Low, () =>
        {
            if (_closed) return;
            foreach (var icon in icons) icon.ClearValue(IconElement.ForegroundProperty);
        });
    }

    void HoverLater(string text)
    {
        var timer = DispatcherQueue.CreateTimer();
        timer.Interval = TimeSpan.FromSeconds(3);
        var step = 0;
        TextBlock? found = null;
        timer.Tick += (_, _) =>
        {
            if (step++ == 0)
            {
                found = FindText(Root, text);
                found?.StartBringIntoView(new BringIntoViewOptions { VerticalAlignmentRatio = 0.5, AnimationDesired = false });
                timer.Interval = TimeSpan.FromMilliseconds(600);
                return;
            }
            timer.Stop();
            if (found is null) return;
            RowLink.Preview(found);
            DisplayPage.PreviewNote(found);
        };
        timer.Start();
    }

    /// <summary>確かめる用: 見本の題の帯を「横,縦」だけ引いて放す（「横,縦,tall」なら縦長の見本）。「;」で区切ると 2.5 秒おきに続ける。</summary>
    void DragLater(string drags)
    {
        var steps = new Queue<string>(drags.Split(';'));
        var timer = new DispatcherTimer { Interval = TimeSpan.FromMilliseconds(2500) };
        timer.Tick += (_, _) =>
        {
            if (!steps.TryDequeue(out var step)) { timer.Stop(); return; }
            if (step.Split(',') is [var dx, var dy, .. var rest]) DisplayPage.PreviewDrag(int.Parse(dx), int.Parse(dy), rest is ["tall"]);
        };
        timer.Start();
    }

    static TextBlock? FindText(DependencyObject root, string text)
    {
        for (var i = 0; i < VisualTreeHelper.GetChildrenCount(root); i++)
        {
            var child = VisualTreeHelper.GetChild(root, i);
            if (child is TextBlock { Text: var t } tb && t == text && tb.ActualWidth > 0) return tb;
            if (FindText(child, text) is { } found) return found;
        }
        return null;
    }

    /// <summary>部品の中から、名前で探す（WinUI の型の中の部品）。</summary>
    static FrameworkElement? Find(DependencyObject root, string name)
    {
        for (var i = 0; i < VisualTreeHelper.GetChildrenCount(root); i++)
        {
            var child = VisualTreeHelper.GetChild(root, i);
            if (child is FrameworkElement { Name: var n } fe && n == name) return fe;
            if (Find(child, name) is { } found) return found;
        }
        return null;
    }

    void OnNavigate(NavigationView sender, NavigationViewSelectionChangedEventArgs args)
    {
        if (args.SelectedItem is NavigationViewItem { Tag: string tag }) Show(tag);
    }

    /// <summary>頁を開く（名前は Tag: home / engine / display / recognition / learning / developer / lab）。</summary>
    public void Go(string tag)
    {
        foreach (var item in Nav.MenuItems.OfType<NavigationViewItem>())
        {
            if ((string)item.Tag != tag) continue;
            Nav.SelectedItem = item;
            // 開いた頁の項目に焦点を置く（起動直後に、別の項目へ焦点の枠が出ないように）
            item.Focus(FocusState.Programmatic);
        }
        Show(tag);
    }

    void Show(string tag)
    {
        foreach (var page in Pages.Children.OfType<FrameworkElement>())
            page.Visibility = (string)page.Tag == tag ? Visibility.Visible : Visibility.Collapsed;
        // 落ちたら Windows に開き直してもらう（同じページで）。WinUI 自身がポインターの処理の中で落ちることがあり
        // （2026-12-10 までの 30 日で 51 回、Microsoft.UI.Xaml.dll）、パネルの側では止められないため。
        // 起動から 60 秒たつまでは Windows は開き直さない（すぐ落ち続けるのを防ぐ）。試験の起動では登録しない。
        if (TestScreenAt() is null && !_args.Any(a => a is "--layout-check" or "--full-shots" or "--engine-check" or "--a11y-check"))
            RegisterApplicationRestart($"--page {tag}", RestartNoPatch | RestartNoReboot);
    }

    const int RestartNoPatch = 4, RestartNoReboot = 8;

    [System.Runtime.InteropServices.DllImport("kernel32.dll", CharSet = System.Runtime.InteropServices.CharSet.Unicode)]
    static extern int RegisterApplicationRestart(string commandLine, int flags);

    public IEnumerable<FrameworkElement> PageElements => Pages.Children.OfType<FrameworkElement>();

    [System.Runtime.InteropServices.DllImport("user32.dll")]
    static extern uint GetDpiForWindow(IntPtr hwnd);
}
