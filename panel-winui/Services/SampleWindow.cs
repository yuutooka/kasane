using System.Runtime.InteropServices;
using System.Text.Json.Nodes;
using Microsoft.UI.Text;
using Microsoft.UI.Windowing;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media;
using Windows.Graphics;
using Windows.UI;

namespace Kasane.Panel.Services;

/// <summary>
/// 見本の窓: パネルの横に英文の頁（『不思議の国のアリス』1 章の始め。著作権の切れた文）を出し、本体に今の設定で本当に訳させる。
/// 右の見本の列（絵）の代わり（2026-12-15。列は窮屈だった）。表示の頁の見出しの「見本の窓」で入り切り（Prefs.SampleWindow）。
/// - パネルが前にある間だけ出す。パネルの窓が持ち主なので、いっしょに最小化され、いつもパネルより手前にいる。
/// - 押しても前に出ない（WS_EX_NOACTIVATE）。パネルが前のまま、ホイールやつまみでスクロールできる。
/// - 本体へは preview.json で知らせる（src/panel.rs の preview。出すたびに shown を変える）。本体はそれを見て重ね、隠れたら外す。
/// - ホットキー（Ctrl+Alt+T）ではこの窓を選べない: 本体はパネルのプロセスの窓を飛ばすので、入り口は preview.json だけ。
///   パネルそのものを訳したい人のホットキーの動きは変わらない。
/// </summary>
public static class SamplePreview
{
    static Window? _owner;
    static SampleWindow? _window;
    static bool _ownerActive = true;

    /// <summary>パネルの窓に付ける（起動のときに 1 回）。</summary>
    public static void Attach(Window owner)
    {
        _owner = owner;
        owner.Activated += (_, e) =>
        {
            _ownerActive = e.WindowActivationState != WindowActivationState.Deactivated;
            Update();
        };
        owner.AppWindow.Changed += (_, e) =>
        {
            if ((e.DidPositionChange || e.DidSizeChange) && _window?.AppWindow.IsVisible == true) _window.Place(owner);
            if (e.DidPresenterChange || e.DidVisibilityChange) Update();
        };
        owner.Closed += (_, _) => Close();
        Prefs.Changed += Update;
        // 前に落ちたときの残りを消す
        Write(IntPtr.Zero);
    }

    static bool Wanted =>
        _owner is not null && Prefs.Trials && Prefs.SampleWindow && _ownerActive && _owner.AppWindow.IsVisible
        && _owner.AppWindow.Presenter is not OverlappedPresenter { State: OverlappedPresenterState.Minimized };

    static void Update()
    {
        if (_owner is null) return;
        if (Wanted)
        {
            _window ??= new SampleWindow(_owner);
            if (_window.AppWindow.IsVisible) return;
            _window.Place(_owner);
            _window.AppWindow.Show(false);
            Write(_window.Hwnd);
        }
        else if (_window?.AppWindow.IsVisible == true)
        {
            _window.AppWindow.Hide();
            Write(IntPtr.Zero);
        }
    }

    static void Close()
    {
        Write(IntPtr.Zero);
        _window?.Close();
        _window = null;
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
            // 書けなくても、パネルは続ける（本体が見本の窓を訳さないだけ）
        }
    }
}

/// <summary>見本の窓そのもの（題名の帯の無い、動かせない窓。置き場所は SamplePreview が決める）。</summary>
sealed class SampleWindow : Window
{
    /// <summary>幅（DIP）。高さはパネルに合わせる。</summary>
    const int WidthDip = 520;

    public IntPtr Hwnd { get; }

    public SampleWindow(Window owner)
    {
        Hwnd = WinRT.Interop.WindowNative.GetWindowHandle(this);
        AppWindow.Title = "kasane の見本";
        AppWindow.IsShownInSwitchers = false;
        if (AppWindow.Presenter is OverlappedPresenter p)
        {
            p.IsResizable = false;
            p.IsMaximizable = false;
            p.IsMinimizable = false;
            p.SetBorderAndTitleBar(true, false);
        }
        // 持ち主をパネルに（いっしょに最小化され、パネルより手前にいる）。押しても前に出ない
        SetWindowLongPtr(Hwnd, GwlpHwndParent, WinRT.Interop.WindowNative.GetWindowHandle(owner));
        SetWindowLongPtr(Hwnd, GwlExStyle, (IntPtr)(GetWindowLongPtr(Hwnd, GwlExStyle).ToInt64() | WsExNoActivate));
        Content = Build();
    }

    /// <summary>パネルの右に並べる。入らなければ左、どちらにも入らなければ画面の右端（パネルに重なる）。</summary>
    public void Place(Window owner)
    {
        var a = owner.AppWindow;
        var area = DisplayArea.GetFromWindowId(a.Id, DisplayAreaFallback.Primary).WorkArea;
        var dpi = GetDpiForWindow(WinRT.Interop.WindowNative.GetWindowHandle(owner));
        var s = dpi > 0 ? dpi / 96.0 : 1.0;
        var w = (int)(WidthDip * s);
        var gap = (int)(8 * s);
        var h = Math.Min(Math.Max((int)(400 * s), a.Size.Height), area.Height);
        var x = a.Position.X + a.Size.Width + gap;
        if (x + w > area.X + area.Width) x = a.Position.X - gap - w;
        if (x < area.X) x = area.X + area.Width - w;
        var y = Math.Clamp(a.Position.Y, area.Y, area.Y + area.Height - h);
        AppWindow.MoveAndResize(new RectInt32(x, y, w, h));
    }

    /// <summary>
    /// 中身: 上に読み物のアプリのような帯、真ん中に章の本文（スクロールする）、下にダイアログのような問いとボタン。
    /// 長い文・見出し・UI の短い文を 1 枚で見られるように。パネルの色とは関係なく、いつも明るい紙の色。
    /// </summary>
    static UIElement Build()
    {
        var ink = new SolidColorBrush(Color.FromArgb(255, 0x24, 0x22, 0x1f));
        var faint = new SolidColorBrush(Color.FromArgb(255, 0x6e, 0x69, 0x60));
        var paper = new SolidColorBrush(Color.FromArgb(255, 0xfb, 0xf8, 0xf1));
        var band = new SolidColorBrush(Color.FromArgb(255, 0xee, 0xe8, 0xda));
        var serif = new FontFamily("Georgia");

        var root = new Grid { Background = paper, RequestedTheme = ElementTheme.Light };
        root.RowDefinitions.Add(new RowDefinition { Height = GridLength.Auto });
        root.RowDefinitions.Add(new RowDefinition { Height = new GridLength(1, GridUnitType.Star) });
        root.RowDefinitions.Add(new RowDefinition { Height = GridLength.Auto });

        var top = new Border { Background = band, Padding = new Thickness(18, 10, 18, 10) };
        top.Child = new TextBlock
        {
            Text = "Reader — Alice's Adventures in Wonderland",
            FontSize = 13,
            Foreground = faint,
            TextTrimming = TextTrimming.CharacterEllipsis,
        };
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
        Grid.SetRow(scroller, 1);
        root.Children.Add(scroller);

        var foot = new Grid { Background = band, Padding = new Thickness(18, 10, 14, 10), ColumnSpacing = 8 };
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
        var buttons = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 6 };
        foreach (var label in new[] { "Save", "Don't Save", "Cancel" })
            buttons.Children.Add(new Button { Content = label, Padding = new Thickness(12, 4, 12, 5) });
        Grid.SetColumn(buttons, 1);
        foot.Children.Add(buttons);
        Grid.SetRow(foot, 2);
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
}

/// <summary>見本の窓の本文: Lewis Carroll『Alice's Adventures in Wonderland』（1865 年。著作権は切れている）第 1 章の始め。</summary>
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
