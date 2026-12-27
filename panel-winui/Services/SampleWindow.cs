using System.Runtime.InteropServices;
using System.Text.Json.Nodes;
using Kasane.Panel.Controls;
using Microsoft.UI.Text;
using Microsoft.UI.Windowing;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;
using Microsoft.UI.Xaml.Media;
using Windows.Graphics;
using Windows.UI;

namespace Kasane.Panel.Services;

public static class SamplePreview
{
    static Window? _owner;
    static FrameworkElement? _pages;
    static SampleWindow? _window;

    /// <summary>窓を出す切り替え（押した所のそばに出すときの、隠さない所）。</summary>
    public static FrameworkElement? Switch { get; set; }

    static bool _shown, _told;

    /// <summary>窓が出た・閉じた。</summary>
    public static event Action? Changed;

    /// <summary>窓が出ているか。入れると出し、切ると閉じる。</summary>
    public static bool Shown
    {
        get => _shown;
        set
        {
            var show = value && _owner is not null && Prefs.Trials;
            if (show == _shown && show == value) return;
            _shown = show;
            if (show)
            {
                if (_window is null)
                {
                    _window = new SampleWindow(_owner!, _pages!);
                    _window.Closed += (_, _) =>
                    {
                        _window = null;
                        Shown = false;
                    };
                }
                _window.Open(Switch);
                _window.AppWindow.Show(false);
            }
            else _window?.AppWindow.Hide();
            Tell();
            Changed?.Invoke();
        }
    }

    /// <summary>窓のある所（画面の画素。出ていなければ null）。</summary>
    public static RectInt32? Area => _shown && _window?.AppWindow is { } a ? new(a.Position.X, a.Position.Y, a.Size.Width, a.Size.Height) : null;

    /// <summary>パネルの窓に付ける（起動のときに 1 回）。root は窓の中身の全部、pages は頁の置き場所。</summary>
    public static void Attach(Window owner, FrameworkElement root, FrameworkElement pages)
    {
        (_owner, _pages) = (owner, pages);
        owner.AppWindow.Changed += (_, e) =>
        {
            if (!_shown) return;
            if (!owner.AppWindow.IsVisible)
            {
                Shown = false;
                return;
            }
            if ((e.DidPositionChange || e.DidSizeChange) && !Minimized) _window!.Follow();
            if (e.DidPresenterChange || e.DidVisibilityChange || e.DidSizeChange) Tell();
        };
        // 左の列を開け閉めすると、頁の左の端が動く
        pages.SizeChanged += (_, _) => { if (_shown && !Minimized) _window!.Follow(); };
        root.Tapped += (_, e) => { if (_shown && Empty(root, e.GetPosition(null))) Shown = false; };
        var escape = new KeyboardAccelerator { Key = Windows.System.VirtualKey.Escape };
        escape.Invoked += (_, e) =>
        {
            if (!_shown) return;
            e.Handled = true;
            Shown = false;
        };
        root.KeyboardAccelerators.Add(escape);
        root.KeyboardAcceleratorPlacementMode = KeyboardAcceleratorPlacementMode.Hidden; // 「Esc」の吹き出しを出さない
        owner.Closed += (_, _) =>
        {
            Shown = false;
            _window?.Close();
        };
        Prefs.Changed += () => { if (!Prefs.Trials) Shown = false; };
        // 前に落ちたときの残りを消す
        Write(IntPtr.Zero);
    }

    static bool Minimized => _owner?.AppWindow.Presenter is OverlappedPresenter { State: OverlappedPresenterState.Minimized };

    /// <summary>
    /// パネルの何も無い所か（押すと窓を閉じる）。設定の行・ボタンなどの操作・見本の上は違う。使えない行はマウスを受けず、
    /// 後ろの頁が押されたことになるので、その場所にある物を全部見る。
    /// </summary>
    static bool Empty(UIElement root, Windows.Foundation.Point at) =>
        !VisualTreeHelper.FindElementsInHostCoordinates(at, root, true).Any(e => e is SettingRow or SettingGroup or FrameworkElement { Tag: Keep }
            || e is Control { IsTabStop: true } and not (ScrollViewer or UserControl or NavigationView or SplitView));

    /// <summary>押しても窓を閉じない所の印（Tag）。</summary>
    const string Keep = "keep";

    /// <summary>本体に知らせる（出ている間だけ。最小化している間は外す）。</summary>
    static void Tell()
    {
        var on = _shown && _window is not null && !Minimized;
        if (on == _told) return;
        _told = on;
        Write(on ? _window!.Hwnd : IntPtr.Zero);
    }

    static void Write(IntPtr hwnd)
    {
        try
        {
            KasaneFiles.Write("preview.json", new JsonObject
            {
                ["hwnd"] = hwnd.ToInt64(),
                ["shown"] = DateTimeOffset.UtcNow.ToUnixTimeMilliseconds(),
                // 本体は、窓がこのプロセスの物かを確かめてから重ねる（HWND は使い回されるので、番号だけでは別の窓のことがある）
                ["pid"] = Environment.ProcessId,
            });
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            // 書けなくても、パネルは続ける（本体が英文の窓を訳さないだけ）
        }
    }
}

/// <summary>
/// 英文の窓そのもの。出る所は 3 つから選べ（<see cref="Prefs.EnglishPlace"/>、開発者向けの頁）、標準はパネルの横（<see cref="Place"/>）。
/// 上の帯をつかんで動かせ、端をつかんで大きさを変えられる（大きさは、次に出すときも同じ）。
/// </summary>
sealed class SampleWindow : Window
{
    /// <summary>
    /// 幅と高さ（DIP。パネルの横に出すときの高さは、パネルに合わせる）と、いちばん小さい大きさ（題の帯と × が消えず、
    /// 閉じ方の案内も読める幅。場所が足りないときに狭めるのも、ここまで）。
    /// </summary>
    const int WidthDip = 520, HeightDip = 680, LeastDip = 320, LeastHeightDip = 280;

    readonly Window _owner;
    readonly FrameworkElement _pages;
    readonly Grid _bar;

    public IntPtr Hwnd { get; }

    public SampleWindow(Window owner, FrameworkElement pages)
    {
        (_owner, _pages) = (owner, pages);
        Hwnd = WinRT.Interop.WindowNative.GetWindowHandle(this);
        AppWindow.Title = "kasane の英文で試す窓";
        AppWindow.IsShownInSwitchers = false;
        if (AppWindow.Presenter is OverlappedPresenter p)
        {
            p.IsResizable = true;
            p.IsMaximizable = false;
            p.IsMinimizable = false;
            p.SetBorderAndTitleBar(true, false);
        }
        // 持ち主をパネルに（いっしょに最小化され、パネルより手前にいる）。押しても前に出ない
        SetWindowLongPtr(Hwnd, GwlpHwndParent, WinRT.Interop.WindowNative.GetWindowHandle(owner));
        SetWindowLongPtr(Hwnd, GwlExStyle, (IntPtr)(GetWindowLongPtr(Hwnd, GwlExStyle).ToInt64() | WsExNoActivate));
        _bar = Bar();
        Content = Build();
        void Theme() => _bar.RequestedTheme = Look.Dark ? ElementTheme.Dark : ElementTheme.Light;
        Theme();
        Look.Applied += Theme;
        Closed += (_, _) => Look.Applied -= Theme;
        // つかんで大きさを変え終わったら、覚える
        var settled = DispatcherQueue.CreateTimer();
        (settled.Interval, settled.IsRepeating) = (TimeSpan.FromMilliseconds(400), false);
        settled.Tick += (_, _) =>
        {
            var s = GetDpiForWindow(Hwnd) / 96.0;
            var now = new SizeInt32((int)Math.Round(AppWindow.Size.Width / s), (int)Math.Round(AppWindow.Size.Height / s));
            if (Math.Abs(now.Width - _set.Width) < 3 && Math.Abs(now.Height - _set.Height) < 3) return; // 拡大率の違う画面へ動かしただけ
            Prefs.EnglishSize = _set = now;
        };
        AppWindow.Changed += (_, e) => { if (e.DidSizeChange && !_placing && AppWindow.IsVisible) settled.Start(); };
    }

    /// <summary>自分で置いている最中か、自分で決めた大きさ（DIP）、パネルの横に付いているか。</summary>
    bool _placing, _side = true;
    SizeInt32 _set;

    /// <summary>出すとき: 選んである所に置く。押した時点のマウスで決め、あとからは追いかけない。</summary>
    public void Open(FrameworkElement? pressed)
    {
        var where = Prefs.EnglishPlace;
        _side = where == "side";
        if (_side)
        {
            Place();
            return;
        }
        var panel = WinRT.Interop.WindowNative.GetWindowHandle(_owner);
        var button = pressed is null ? new RectInt32(_owner.AppWindow.Position.X, _owner.AppWindow.Position.Y, 1, 1) : AtHand.Of(pressed, panel);
        var at = AtHand.Point(button);
        var work = DisplayArea.GetFromPoint(at, DisplayAreaFallback.Nearest).WorkArea;
        AppWindow.Move(new PointInt32(work.X, work.Y)); // その画面の拡大率にしてから、大きさを決める
        var s = GetDpiForWindow(Hwnd) / 96.0;
        var want = Prefs.EnglishSize ?? new(WidthDip, HeightDip);
        var size = new SizeInt32(Math.Min((int)(want.Width * s), work.Width), Math.Min((int)(want.Height * s), work.Height));
        if (where == "center")
        {
            Put(new(work.X + (work.Width - size.Width) / 2, work.Y + (work.Height - size.Height) / 2, size.Width, size.Height));
            return;
        }
        // 設定の並びと、パネルの題名の帯は、なるべく隠さない
        var (first, last) = Column(panel);
        var (a, z) = (_owner.AppWindow.Position, _owner.AppWindow.Size);
        var under = button.Y + button.Height;
        Put(AtHand.Beside(at, button, size, (int)(38 * s), (int)(8 * s),
            (new(first, under, last - first, a.Y + z.Height - under), 1), (new(a.X, a.Y, z.Width, button.Y - a.Y), 3)));
    }

    /// <summary>パネルが動いた・大きさが変わったとき: 横に出しているなら、付いていく。</summary>
    public void Follow()
    {
        if (_side) Place();
    }

    void Put(RectInt32 to)
    {
        _placing = true;
        AppWindow.Move(new PointInt32(to.X, to.Y)); // 倍率の違う画面へ移ると、Windows が大きさを変えるので、着いてから決める
        var s = GetDpiForWindow(Hwnd) / 96.0;
        if (AppWindow.Presenter is OverlappedPresenter p) (p.PreferredMinimumWidth, p.PreferredMinimumHeight) = ((int)(LeastDip * s), (int)(LeastHeightDip * s));
        AppWindow.MoveAndResize(to);
        _set = new((int)Math.Round(to.Width / s), (int)Math.Round(to.Height / s));
        _placing = false;
    }

    /// <summary>設定の並びの左右の端（画面の画素。頁の余白は 36 と 40、並びの幅は 1000 まで）。</summary>
    (int First, int Last) Column(IntPtr panel)
    {
        var s = GetDpiForWindow(panel) / 96.0;
        var origin = new PointInt32(0, 0);
        ClientToScreen(panel, ref origin);
        var left = _pages.TransformToVisual(null).TransformPoint(new(0, 0)).X;
        return (origin.X + (int)Math.Round((left + 36) * s), origin.X + (int)Math.Round((left + Math.Min(_pages.ActualWidth, 1000) - 40) * s));
    }

    /// <summary>動かした先（パネルの左上から。パネルを閉じるまで覚え、パネルを動かせば付いてくる）。</summary>
    PointInt32? _moved;

    /// <summary>
    /// パネルの右、無ければ左に並べる。どちらにも入らなければ、パネルに重ねるが、切り替えと設定には重ねない:
    /// 広いパネルでは設定の並びの右の空いた所、ふつうは左の頁の一覧の上。そこも足りなければ、設定の名前の始めに少しだけ掛かる
    /// （操作は行の右の端にあるので、隠れない）。
    /// </summary>
    void Place()
    {
        var a = _owner.AppWindow;
        var area = DisplayArea.GetFromWindowId(a.Id, DisplayAreaFallback.Primary).WorkArea;
        var panel = WinRT.Interop.WindowNative.GetWindowHandle(_owner);
        var dpi = GetDpiForWindow(panel);
        var s = dpi > 0 ? dpi / 96.0 : 1.0;
        int Px(double dip) => (int)Math.Round(dip * s);
        if (_moved is { } moved)
        {
            var (mw, mh) = (AppWindow.Size.Width, AppWindow.Size.Height);
            AppWindow.Move(new PointInt32(Math.Clamp(a.Position.X + moved.X, area.X, Math.Max(area.X, area.X + area.Width - mw)),
                Math.Clamp(a.Position.Y + moved.Y, area.Y, Math.Max(area.Y, area.Y + area.Height - mh))));
            return;
        }
        var gap = Px(8);
        var (left, right, end) = (a.Position.X, a.Position.X + a.Size.Width, area.X + area.Width);
        var (first, last) = Column(panel);
        var (sized, wide) = (Prefs.EnglishSize, Px(Prefs.EnglishSize?.Width ?? WidthDip));
        (int From, int To, bool FromLeft, bool Over)[] rooms =
        [
            (right + gap, end, true, false),
            (area.X, left - gap, false, false),
            (last + gap, end, true, true),
            (area.X, first - gap, false, true),
        ];
        var (start, stop, fromLeft, over) = rooms.Where(r => !r.Over && r.To - r.From >= wide).Concat(rooms.Where(r => r.To - r.From >= Px(LeastDip)))
            .DefaultIfEmpty((area.X, area.X + Px(LeastDip), true, true)).First();
        var w = Math.Min(wide, stop - start);
        var x = fromLeft ? start : stop - w;
        // 重ねるときは、パネルの題名の帯（つかむ所と、閉じるボタン）を空ける
        var origin = new PointInt32(0, 0);
        ClientToScreen(panel, ref origin);
        var y = over ? origin.Y + Px(_pages.TransformToVisual(null).TransformPoint(new(0, 0)).Y) + gap : a.Position.Y;
        var h = Math.Min(sized is { } keep ? Px(keep.Height) : Math.Max(Px(over ? 300 : 400), a.Position.Y + a.Size.Height - y - (over ? gap : 0)), area.Height);
        y = Math.Clamp(y, area.Y, area.Y + area.Height - h);
        Put(new RectInt32(x, y, w, h));
    }

    /// <summary>いちばん上の帯: 名前、閉じ方の案内、×。空いた所をつかんで動かせる。</summary>
    Grid Bar()
    {
        var name = new TextBlock { Text = "英文で試す", FontSize = 13, VerticalAlignment = VerticalAlignment.Center, IsHitTestVisible = false, Foreground = Look.Brush("Text1Brush") };
        // 案内に英字を入れない: この帯も本体が見ているので、「Esc」と書くと訳されて、題に字が重なる（2026-12-26、実際に起きた）。
        // Esc でも閉じることは、× と切り替えの吹き出しに書く
        var guide = new TextBlock
        {
            Text = "パネルの空いた所を押すと閉じます", FontSize = 12, VerticalAlignment = VerticalAlignment.Center, IsHitTestVisible = false,
            Foreground = Look.Brush("Text2Brush"), TextTrimming = TextTrimming.CharacterEllipsis,
        };
        var shut = new Button
        {
            Width = 32, Height = 28, Padding = new Thickness(0), Background = new SolidColorBrush(Microsoft.UI.Colors.Transparent), BorderThickness = new Thickness(0),
            VerticalAlignment = VerticalAlignment.Center, Content = new FontIcon { Glyph = "\uE8BB", FontSize = 9, Foreground = Look.Brush("Text2Brush") },
        };
        AutomationProperties.SetName(shut, "英文の窓を閉じる");
        Tip.Set(shut, "閉じる（Esc）");
        shut.Click += (_, _) => SamplePreview.Shown = false;
        var bar = new Grid
        {
            Height = 38, Padding = new Thickness(14, 0, 4, 0), ColumnSpacing = 12, Background = Look.Brush("MiniWindowBrush"),
            ColumnDefinitions = { new ColumnDefinition { Width = GridLength.Auto }, new ColumnDefinition(), new ColumnDefinition { Width = GridLength.Auto } },
            Children = { name, guide, shut },
        };
        Grid.SetColumn(guide, 1);
        Grid.SetColumn(shut, 2);
        // 狭いときは、名前より閉じ方を残す
        bar.SizeChanged += (_, e) => name.Visibility = e.NewSize.Width < 400 ? Visibility.Collapsed : Visibility.Visible;

        var (grabbed, from, held) = (new PointInt32(), new PointInt32(), false);
        bar.PointerPressed += (_, e) =>
        {
            if (!ReferenceEquals(e.OriginalSource, bar) || !e.GetCurrentPoint(bar).Properties.IsLeftButtonPressed || !bar.CapturePointer(e.Pointer)) return;
            GetCursorPos(out grabbed);
            (from, held) = (AppWindow.Position, true);
        };
        bar.PointerMoved += (_, _) =>
        {
            if (!held) return;
            GetCursorPos(out var now);
            if (now.X == grabbed.X && now.Y == grabbed.Y) return;
            var to = new PointInt32(from.X + now.X - grabbed.X, from.Y + now.Y - grabbed.Y);
            AppWindow.Move(to);
            if (_side) _moved = new(to.X - _owner.AppWindow.Position.X, to.Y - _owner.AppWindow.Position.Y);
        };
        bar.PointerReleased += (_, e) => bar.ReleasePointerCapture(e.Pointer);
        bar.PointerCaptureLost += (_, _) => held = false;
        return bar;
    }

    /// <summary>
    /// 中身: いちばん上に kasane の帯（閉じ方の案内と ×。つかんで動かせる）。その下が英文のアプリのつもりで、読み物のアプリのような帯、
    /// 章の本文（スクロールする）、ダイアログのような問いとボタン。長い文・見出し・UI の短い文を 1 枚で見られるように。
    /// 英文の所は、パネルの色とは関係なく、いつも明るい紙の色。
    /// </summary>
    Grid Build()
    {
        var ink = new SolidColorBrush(Color.FromArgb(255, 0x24, 0x22, 0x1f));
        var faint = new SolidColorBrush(Color.FromArgb(255, 0x6e, 0x69, 0x60));
        var paper = new SolidColorBrush(Color.FromArgb(255, 0xfb, 0xf8, 0xf1));
        var band = new SolidColorBrush(Color.FromArgb(255, 0xee, 0xe8, 0xda));
        var serif = new FontFamily("Georgia");

        var root = new Grid { Background = paper, RequestedTheme = ElementTheme.Light };
        foreach (var height in new[] { GridLength.Auto, GridLength.Auto, new GridLength(1, GridUnitType.Star), GridLength.Auto })
            root.RowDefinitions.Add(new RowDefinition { Height = height });
        root.Children.Add(_bar);

        var top = new Border { Background = band, Padding = new Thickness(18, 10, 18, 10) };
        top.Child = new TextBlock
        {
            Text = "Reader — Alice's Adventures in Wonderland",
            FontSize = 13,
            Foreground = faint,
            TextTrimming = TextTrimming.CharacterEllipsis,
        };
        Grid.SetRow(top, 1);
        root.Children.Add(top);

        var body = new StackPanel { Padding = new Thickness(28, 22, 28, 32), Spacing = 14 };
        body.Children.Add(new TextBlock { Text = "CHAPTER I.", FontSize = 13, Foreground = faint, FontWeight = FontWeights.SemiBold });
        body.Children.Add(new TextBlock
        {
            Text = "Down the Rabbit-Hole",
            FontSize = 26,
            FontFamily = serif,
            Foreground = ink,
            Margin = new Thickness(0, 0, 0, 6),
            TextWrapping = TextWrapping.Wrap,
        });
        foreach (var paragraph in SampleText.Paragraphs)
        {
            body.Children.Add(new TextBlock
            {
                Text = paragraph,
                FontSize = 16,
                LineHeight = 25,
                FontFamily = serif,
                Foreground = ink,
                TextWrapping = TextWrapping.Wrap,
            });
        }
        var scroller = new ScrollViewer { Content = body };
        Grid.SetRow(scroller, 2);
        root.Children.Add(scroller);

        var foot = new Grid { Background = band, Padding = new Thickness(18, 10, 14, 10), ColumnSpacing = 8, RowSpacing = 8 };
        foot.RowDefinitions.Add(new RowDefinition { Height = GridLength.Auto });
        foot.RowDefinitions.Add(new RowDefinition { Height = GridLength.Auto });
        foot.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
        foot.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
        foot.Children.Add(new TextBlock
        {
            Text = "Save your place before closing?",
            FontSize = 14,
            Foreground = ink,
            VerticalAlignment = VerticalAlignment.Center,
            TextWrapping = TextWrapping.Wrap,
        });
        var buttons = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 6, HorizontalAlignment = HorizontalAlignment.Right };
        foreach (var label in new[] { "Save", "Don't Save", "Cancel" })
            buttons.Children.Add(new Button { Content = label, Padding = new Thickness(12, 4, 12, 5) });
        // 狭いときは、ボタンを問いの下に回す
        root.SizeChanged += (_, e) =>
        {
            var narrow = e.NewSize.Width < 440;
            Grid.SetRow(buttons, narrow ? 1 : 0);
            Grid.SetColumn(buttons, narrow ? 0 : 1);
            Grid.SetColumnSpan(buttons, narrow ? 2 : 1);
        };
        foot.Children.Add(buttons);
        Grid.SetRow(foot, 3);
        root.Children.Add(foot);
        return root;
    }

    const int GwlExStyle = -20;
    const int GwlpHwndParent = -8;
    const long WsExNoActivate = 0x08000000;

    [DllImport("user32.dll", EntryPoint = "GetWindowLongPtrW")]
    static extern IntPtr GetWindowLongPtr(IntPtr hwnd, int index);

    [DllImport("user32.dll", EntryPoint = "SetWindowLongPtrW")]
    static extern IntPtr SetWindowLongPtr(IntPtr hwnd, int index, IntPtr value);

    [DllImport("user32.dll")]
    static extern uint GetDpiForWindow(IntPtr hwnd);

    [DllImport("user32.dll")]
    static extern bool ClientToScreen(IntPtr hwnd, ref PointInt32 point);

    [DllImport("user32.dll")]
    static extern bool GetCursorPos(out PointInt32 point);
}

/// <summary>英文の窓の本文: Lewis Carroll『Alice's Adventures in Wonderland』（1865 年。著作権は切れている）第 1 章の始め。</summary>
static class SampleText
{
    public static readonly string[] Paragraphs =
    [
        "Alice was beginning to get very tired of sitting by her sister on the bank, and of having nothing to do: once or twice she had peeped into the book her sister was reading, but it had no pictures or conversations in it, “and what is the use of a book,” thought Alice “without pictures or conversations?”",
        "So she was considering in her own mind (as well as she could, for the hot day made her feel very sleepy and stupid), whether the pleasure of making a daisy-chain would be worth the trouble of getting up and picking the daisies, when suddenly a White Rabbit with pink eyes ran close by her.",
        "There was nothing so very remarkable in that; nor did Alice think it so very much out of the way to hear the Rabbit say to itself, “Oh dear! Oh dear! I shall be late!” (when she thought it over afterwards, it occurred to her that she ought to have wondered at this, but at the time it all seemed quite natural); but when the Rabbit actually took a watch out of its waistcoat-pocket, and looked at it, and then hurried on, Alice started to her feet, for it flashed across her mind that she had never before seen a rabbit with either a waistcoat-pocket, or a watch to take out of it, and burning with curiosity, she ran across the field after it, and fortunately was just in time to see it pop down a large rabbit-hole under the hedge.",
        "In another moment down went Alice after it, never once considering how in the world she was to get out again.",
        "The rabbit-hole went straight on like a tunnel for some way, and then dipped suddenly down, so suddenly that Alice had not a moment to think about stopping herself before she found herself falling down a very deep well.",
        "Either the well was very deep, or she fell very slowly, for she had plenty of time as she went down to look about her and to wonder what was going to happen next. First, she tried to look down and make out what she was coming to, but it was too dark to see anything; then she looked at the sides of the well, and noticed that they were filled with cupboards and book-shelves; here and there she saw maps and pictures hung upon pegs. She took down a jar from one of the shelves as she passed; it was labelled “ORANGE MARMALADE”, but to her great disappointment it was empty: she did not like to drop the jar for fear of killing somebody underneath, so managed to put it into one of the cupboards as she fell past it.",
        "“Well!” thought Alice to herself, “after such a fall as this, I shall think nothing of tumbling down stairs! How brave they'll all think me at home! Why, I wouldn't say anything about it, even if I fell off the top of the house!” (Which was very likely true.)",
        "Down, down, down. Would the fall never come to an end? “I wonder how many miles I've fallen by this time?” she said aloud. “I must be getting somewhere near the centre of the earth. Let me see: that would be four thousand miles down, I think—” (for, you see, Alice had learnt several things of this sort in her lessons in the schoolroom, and though this was not a very good opportunity for showing off her knowledge, as there was no one to listen to her, still it was good practice to say it over) “—yes, that's about the right distance—but then I wonder what Latitude or Longitude I've got to?”",
    ];
}
