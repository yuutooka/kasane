using Kasane.Panel.Services;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation.Peers;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml.Media.Animation;
using Microsoft.UI.Xaml.Media.Imaging;

namespace Kasane.Panel.Pages;

public sealed partial class DisplayPage
{
    /// 絵の横と縦の比、左の見本との間、ここまでなら左右を切ってよい割合
    const double TallRatio = 0.5, TallGap = 16, TallCut = 0.86;

    static readonly string TallDir = Path.Combine(AppContext.BaseDirectory, "Assets");

    readonly Dictionary<string, WriteableBitmap?> _tallRanges = new();
    bool _tallHover;

    static string TallPath(string name) => Path.Combine(TallDir, $"tall{name}.png");

    void MakeTall()
    {
        Swap(TallBefore, TallPath("-before"));
        Swap(TallOriginal, TallPath("-before"));
        TallBox.Height = FullHeight;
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
        // 絵の上の端は、帯の下（帯にはぼかした絵を敷く）
        CutToSize(TallBox);
    }

    /// <summary>左の窓の右に入る大きさにする。入らなければ出さない。</summary>
    void ArrangeTall(double wide, double room)
    {
        var height = SampleFloat.Bar + FullHeight + 2;
        var full = Math.Round(height * TallRatio);
        var width = Math.Min(full, Math.Floor(room - wide - TallGap));
        var fits = width >= full * TallCut;
        var enters = fits && TallWindow.Visibility == Visibility.Collapsed;
        TallWindow.Visibility = fits ? Visibility.Visible : Visibility.Collapsed;
        _left.ShowMarks();
        if (!fits) return;
        if (enters && !_fresh) EnterTall();
        TallWindow.Margin = new Thickness(wide + TallGap, 0, 0, 0);
        TallWindow.Width = width;
        if (!_tall.Floating) // 切り離している間は、切り離したときの大きさのまま
        {
            TallBox.Height = FullHeight;
            TallPicture.Width = full;
            TallPicture.Height = height;
            Canvas.SetLeft(TallPicture, Math.Round((width - full) * 0.3)); // 字は左寄りなので、右を多めに切る
            Canvas.SetTop(TallPicture, -SampleFloat.Bar);
        }
        _tall.FitSlot();
        _tall.ShowMarks();
    }

    /// <summary>頁を出したばかりか（そのときは、縦長の見本も初めからある物として置く）。</summary>
    bool _fresh = true;

    /// <summary>頁が広くなって縦長の見本が出るとき、それだけが少し右から入ってくる（左の見本と下の設定は動かさない）。</summary>
    void EnterTall()
    {
        if (!new Windows.UI.ViewManagement.UISettings().AnimationsEnabled) return;
        var shift = new TranslateTransform();
        TallWindow.RenderTransform = shift;
        DoubleAnimation Move(DependencyObject what, string part, double from, double to, double ms)
        {
            var move = new DoubleAnimation { From = from, To = to, Duration = TimeSpan.FromMilliseconds(ms), EasingFunction = new CubicEase { EasingMode = EasingMode.EaseOut } };
            Storyboard.SetTarget(move, what);
            Storyboard.SetTargetProperty(move, part);
            return move;
        }
        new Storyboard { Children = { Move(shift, "X", 24, 0, 240), Move(TallWindow, "Opacity", 0, 1, 180) } }.Begin();
    }

    /// <summary>左の見本と同じ決まりで、訳した後・訳す前・範囲を出し分ける。ポイントで替わるのは、ポイントした見本だけ。</summary>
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

    // ---- 今の設定で描く字（左の見本と、縦長の見本） ----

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
