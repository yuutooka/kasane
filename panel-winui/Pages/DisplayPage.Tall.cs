using Kasane.Panel.Services;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation.Peers;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml.Media.Animation;
using Microsoft.UI.Xaml.Media.Imaging;

namespace Kasane.Panel.Pages;

/// <summary>
/// 縦長の見本（改行の入った文が、どう組まれるか）。設定の右に立てる（2027-01-01）。
/// 絵は Assets/tall*.png（design/tools/make_tall.py。折り返しは本物の kasane の組み方）。頁が狭くて場所が無いときは出さない。
/// 帯は絵の上に重なる。置き場所と、しまう・切り離すは DisplayPage.Float.cs。タブ・背景の形・字の設定・「範囲」「訳す前」は、横長の見本と同じに効く。
/// </summary>
public sealed partial class DisplayPage
{
    static readonly string TallDir = Path.Combine(AppContext.BaseDirectory, "Assets");

    readonly Dictionary<string, WriteableBitmap?> _tallRanges = new();
    bool _tallHover;

    static string TallPath(string name) => Path.Combine(TallDir, $"tall{name}.png");

    void MakeTall()
    {
        Swap(TallBefore, TallPath("-before"));
        Swap(TallOriginal, TallPath("-before"));
        CutToSize(TallBox); // 訳文の入れ物は絵より広い。切らないと、窓の下地に描く写しに、はみ出した分まで入る
        void Settle() => DispatcherQueue.TryEnqueue(Microsoft.UI.Dispatching.DispatcherQueuePriority.Low, () => _fresh = false);
        Loaded += (_, _) => Settle();
        RegisterPropertyChangedCallback(VisibilityProperty, (_, _) =>
        {
            _fresh = true;
            if (Visibility == Visibility.Visible) Settle();
        });
        TallBox.PointerEntered += (_, _) =>
        {
            _tallHover = true;
            ShowTall();
            Say(_part == "how" ? null : "行が分かれた文です。訳文も、元の行に合わせて折り返します。");
        };
        void Leave()
        {
            _tallHover = false;
            ShowTall();
            Say(null);
        }
        TallBox.PointerExited += (_, _) => Leave();
        TallBox.PointerCanceled += (_, _) => Leave();
        TallBox.RightTapped += (_, e) =>
        {
            if (_part != "look") return;
            e.Handled = true;
            SetPixels(!_pixels);
        };
    }

    /// <summary>絵を幅に合わせる。縦は幅の 2 倍で、上は帯の後ろに隠れる。</summary>
    void FitTall(double width, double picture)
    {
        TallBox.Height = Reach + picture;
        if (TallPicture.Width == width) return;
        (TallPicture.Width, TallPicture.Height) = (width, width * 2);
        Canvas.SetTop(TallPicture, Reach - SampleLayout.Bar);
        ShowLive();
    }

    /// <summary>頁を出したばかりか（そのときは、縦長の見本も初めからある物として置く）。</summary>
    bool _fresh = true;

    /// <summary>横長の見本と同じ決まりで、訳した後・訳す前・範囲を出し分ける。ポイントで替わるのは、ポイントした見本だけ。</summary>
    void ShowTall()
    {
        var look = _part == "look";
        var ms = look ? 300 : 160;
        Swap(TallAfter, TallPath(_live ? "-erased" : ""));
        var before = Before(_tallHover, _tallHover && !_pixels);
        var through = _tallHover && !before && (look ? _pixels
            : _part == "how" && Live.Str(Live.Settings, "mode", "always") == "always" && Live.Bool(Live.Settings, "peek", false));
        Fade.To(TallBefore, before ? 1 : 0, ms);
        Fade.To(TallLive, _live && !before ? 1 : 0, ms);
        Fade.To(TallOriginal, through ? OriginalOpacity : 0, 300);
    }

    async void ShowTallRange(string shape)
    {
        try
        {
            if (!_tallRanges.TryGetValue(shape, out var range))
                _tallRanges[shape] = range = await RangeOutline.MakeAsync(TallPath($"-{shape}-zebra"), TallPath("-before"));
            if (shape != _rangeShape) return; // 作っている間に形が変わった
            TallRange.Source = range;
            Fade.To(TallRange, range is not null && RangeShown ? 1 : 0, 300);
        }
        catch (Exception)
        {
            // 点線は見本の飾り。作れなければ出さないだけ
        }
    }

    // ---- 今の設定で描く字（横長の見本と、縦長の見本） ----

    /// <summary>
    /// 絵の中の訳: 字・左端と中心の高さ・大きさ・使える幅・行の間（どれも絵の横幅に対する比。中心の高さだけ縦幅に対する比。行の間が 0 なら書体のまま）。
    /// </summary>
    sealed record Words(Border Slip, Grid Holder, FrameworkElement Picture, string Text, double Left, double Middle, double Em, double Room, double Pitch, bool Bold)
    {
        public List<TextBlock> Edges { get; } = [];
        public TextBlock Ink { get; } = new();

        public void Make()
        {
            // 縁取り: 同じ字を 8 方向に 1 ピクセルずらして後ろに置く
            foreach (var (x, y) in new[] { (-1, -1), (0, -1), (1, -1), (-1, 0), (1, 0), (-1, 1), (0, 1), (1, 1) })
                Edges.Add(new TextBlock { RenderTransform = new TranslateTransform { X = x * 1.4, Y = y * 1.4 } });
            foreach (var t in Edges.Append(Ink))
            {
                t.Text = Text;
                t.TextWrapping = TextWrapping.Wrap;
                t.FontWeight = Bold ? Microsoft.UI.Text.FontWeights.SemiBold : Microsoft.UI.Text.FontWeights.Normal;
                Microsoft.UI.Xaml.Automation.AutomationProperties.SetAccessibilityView(t, AccessibilityView.Raw);
                Holder.Children.Add(t);
            }
            // 字の高さが変わっても、中心の高さは同じ
            Slip.SizeChanged += (_, _) => Center();
        }

        public void Center() => Canvas.SetTop(Slip, Math.Round(Picture.Height * Middle - Slip.ActualHeight / 2));

        public void Show(LiveLook look)
        {
            var width = Picture.Width;
            if (!(width > 0)) return; // まだ大きさが決まっていない（NaN）
            Slip.Padding = new Thickness(look.Pad, 0, look.Pad, 2);
            Slip.Background = look.Ground;
            foreach (var t in Edges.Append(Ink))
            {
                t.FontSize = Math.Max(6, width * Em * look.Size);
                t.FontFamily = look.Family;
                t.MaxWidth = Math.Max(40, width * Room - look.Pad * 2 - 6);
                if (Pitch > 0)
                {
                    t.LineStackingStrategy = LineStackingStrategy.BlockLineHeight;
                    t.LineHeight = Math.Max(8, width * Pitch * look.Size);
                }
                t.Foreground = t == Ink ? look.Ink : look.Edge;
                if (t != Ink) t.Visibility = look.Outline ? Visibility.Visible : Visibility.Collapsed;
            }
            Canvas.SetLeft(Slip, Math.Max(0, width * Left - look.Pad));
            Center();
        }
    }

    sealed record LiveLook(double Size, double Pad, Brush? Ground, FontFamily Family, Brush Ink, Brush Edge, bool Outline);
}
