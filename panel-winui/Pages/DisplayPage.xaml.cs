using System.Runtime.InteropServices;
using System.Runtime.InteropServices.WindowsRuntime;
using System.Text.Json.Nodes;
using Kasane.Panel.Controls;
using Kasane.Panel.Services;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml.Media.Imaging;

namespace Kasane.Panel.Pages;

/// <summary>
/// 背景の形の見本の絵: パネルに入っている絵（Assets/shape-*.png）。開発者向けの頁で「見本に自分の画面を使う」を入れると、
/// %USERPROFILE%\.kasane\panel-samples に本物の処理で作った見本（design/tools/real_samples.ps1 と make_real_samples.py）を使う。
/// </summary>
public readonly record struct Samples(string Dir, string Prefix, bool Real)
{
    static string Own => KasaneFiles.PathOf("panel-samples");

    /// <summary>自分の画面から作った見本があるか。</summary>
    public static bool HasOwn => File.Exists(Path.Combine(Own, "before.png")) && File.Exists(Path.Combine(Own, "soft.png"));

    public static Samples Find()
    {
        if (Prefs.OwnSample && HasOwn) return new Samples(Own, "", true);
        return new Samples(Path.Combine(AppContext.BaseDirectory, "Assets"), "shape-", false);
    }

    /// <summary>名前（before / soft / soft-highlight / soft-zebra など）の絵。</summary>
    public BitmapImage? Load(string name) => PathOf(name) is { } path ? new BitmapImage(new Uri(path)) : null;

    /// <summary>見本の絵の横と縦の比（PNG の頭にある大きさから。読めなければ 2.4）。</summary>
    public double Ratio()
    {
        try
        {
            using var file = File.OpenRead(PathOf("before")!);
            var head = new byte[24];
            file.ReadExactly(head);
            var (w, h) = (System.Buffers.Binary.BinaryPrimitives.ReadInt32BigEndian(head.AsSpan(16)),
                System.Buffers.Binary.BinaryPrimitives.ReadInt32BigEndian(head.AsSpan(20)));
            return w > 0 && h > 0 ? (double)w / h : 2.4;
        }
        catch (Exception e) when (e is IOException or ArgumentException or UnauthorizedAccessException)
        {
            return 2.4;
        }
    }

    /// <summary>名前の絵の置き場所（無ければ null）。</summary>
    public string? PathOf(string name)
    {
        var path = Path.Combine(Dir, Prefix + name + ".png");
        return File.Exists(path) ? path : null;
    }
}

public sealed partial class DisplayPage : UserControl
{
    readonly RadioButton[] _modes;
    readonly CheckBox[] _cycle;

    public DisplayPage()
    {
        InitializeComponent();

        // 表示モード（mode）と、Ctrl+Alt+M で順に切り替えるもの（modes）
        _modes = new RadioButton[Engines.Modes.Length];
        _cycle = new CheckBox[Engines.Modes.Length];
        for (var i = 0; i < Engines.Modes.Length; i++)
        {
            var (id, label) = Engines.Modes[i];
            var row = new Grid();
            var radio = new RadioButton
            {
                Style = (Style)Application.Current.Resources["ListRadio"],
                GroupName = "mode",
                Content = label,
            };
            if (Fresh.Age("mode." + id) is not null)
            {
                var (title, spoken) = Fresh.Beside(new TextBlock { Text = label }, "mode." + id);
                radio.Content = title;
                Microsoft.UI.Xaml.Automation.AutomationProperties.SetName(radio, spoken);
            }
            var cycle = new CheckBox
            {
                HorizontalAlignment = HorizontalAlignment.Right,
                VerticalAlignment = VerticalAlignment.Center,
                Margin = new Thickness(0, 0, 16, 0),
                MinWidth = 0,
                Padding = new Thickness(0),
            };
            // 字は見出しに 1 回だけ。読み上げには、どのモードのチェックかを名前で伝える
            Microsoft.UI.Xaml.Automation.AutomationProperties.SetName(cycle, $"{label}を Ctrl+Alt+M の切り替えに含める");
            cycle.Click += (_, _) => SaveCycle();
            row.Children.Add(radio);
            row.Children.Add(cycle);
            ModeGroup.Children.Add(row);
            _modes[i] = radio;
            _cycle[i] = cycle;
        }
        Bind.Radios(_modes, "mode", Engines.Modes.Select(m => m.Id).ToArray(), "always");
        Live.Changed += ShowCycle;

        Bind.Choice(StyleChoice, "style", ["inplace", "note"], "inplace");
        Bind.Choice(MotionChoice, "motion", MotionIds, "leap", renamed: ("predict_old", "predict"));
        // 選んでいる付いていき方の説明を、行の説明に出す（どれも 1 行に収まる長さ）
        MotionChoice.SelectionChanged += (_, _) => ShowMotion();
        ShowMotion();
        Prefs.Changed += ShowMotion;
        Bind.Toggle(FineMotion, "fine_motion", true);
        Bind.Toggle(AutoDisplayTiming, "auto_display_timing", false);
        Bind.Toggle(TemporalGround, "temporal_ground", false);
        Bind.Toggle(FadeOut, "fade_out", true);
        Bind.Toggle(InlineColor, "inline_color", false);
        Bind.Toggle(Pending, "pending", true);
        Bind.Choice(PendingStyleChoice, "pending_style", ["bar", "veil", "slip"], "veil");
        Bind.Choice(PendingToneChoice, "pending_tone", PendingToneIds, "system");
        Bind.Toggle(PendingToneAuto, "pending_tone_auto", false);
        // 選んでいる色の説明を、行の説明に出す
        PendingToneChoice.SelectionChanged += (_, _) => { ShowPendingTone(); ShowPendingRows(); };
        ShowPendingTone();
        // 印の形・矩形の色は、印を出して、矩形を選んでいるときだけ働く（設定は前もって変えられる）
        Pending.Toggled += (_, _) => ShowPendingRows();
        PendingStyleChoice.SelectionChanged += (_, _) => ShowPendingRows();
        Live.Changed += ShowPendingRows;
        Bind.Toggle(Rub, "rub", false);
        Bind.Toggle(ChooseReading, "choose_reading", false);
        Bind.Toggle(RightClickWithoutFocus, "right_click_without_focus", false);

        // 常に翻訳のときだけ働く。ほかの表示モードでは薄く見せる（設定は前もって変えられる）
        Bind.Toggle(Peek, "peek", false);
        Bind.Slider(PeekWait, "peek_after_ms", 600, 1, shown: v => PeekWaitText.Text = $"{v / 1000:0.0#} 秒");
        Peek.Toggled += (_, _) => PeekWaitRow.IsEnabled = Peek.IsOn;
        Live.Changed += ShowPeek;

        Bind.Radios([ShapeSoft, ShapeRect, ShapeBrush, ShapeSlip], "shape", ["soft", "rect", "brush", "slip"], "rect");
        // 形ごとの一言: 選んでいる形のものを下に小さく、ほかはポイントで（気にさせない程度に）
        foreach (var (radio, line) in ShapeLines())
        {
            // 効き目と、向いている所（向かない所）を分けて短く
            Tip.Set(radio, line.TrimEnd('。').Replace("。", "\n"));
            radio.PointerEntered += (_, _) => Say(line);
            radio.PointerExited += (_, _) => Say(null);
            radio.Checked += (_, _) => Say(null);
        }
        foreach (var (radio, picture) in new (RadioButton, FrameworkElement)[]
                 { (ShapeSoft, ShapeSoftPicture), (ShapeRect, ShapeRectPicture), (ShapeBrush, ShapeBrushPicture), (ShapeSlip, ShapeSlipPicture) })
            Bounce.Attach(radio, picture, 1.03f, 0.96f);
        foreach (var scenery in new[] { ShapeSoftScenery, ShapeRectScenery, ShapeBrushScenery, ShapeSlipScenery })
            scenery.SizeChanged += (_, e) => DrawScenery(scenery, e.NewSize.Width, e.NewSize.Height);
        // 札の色と濃さ（札を選んでいるときだけ働く。設定は前もって変えられる）
        Bind.Choice(SlipToneChoice, "slip_tone", ["auto", "dark", "light"], "auto");
        Bind.Slider(SlipOpacity, "slip_opacity", 0.6, 0.01, shown: v => SlipOpacityText.Text = $"{v:0}%");
        Live.Changed += ShowSlipRows;
        ShowSlipRows();
        _samples = Samples.Find();
        _ratio = _samples.Ratio();
        MakeLiveText();
        MakeTall();
        CutToSize(SampleBox);
        _pixels = Prefs.SampleRange;
        RangeSwitch.IsChecked = _pixels;
        RangeSwitch.Checked += (_, _) => SetPixels(true);
        RangeSwitch.Unchecked += (_, _) => SetPixels(false);
        Live.Changed += ShowSample;
        Prefs.Changed += ShowSample;
        Compare.Checked += (_, _) => ShowSample();
        Compare.Unchecked += (_, _) => ShowSample();
        // ポイントしたとき: 標準は訳を消して原文だけにする。「範囲」を入れているときは、重ねた広さを点線で出し、原文を薄く重ね、作り直した所を強調
        // （開発者向けの頁で、前の見せ方〈訳す前に縞〉も選べる）。
        // 右クリックで「範囲」を入り切り、右ダブルクリックで訳文を描く前の背景。外れると戻る
        Sample.PointerEntered += (_, _) =>
        {
            _hovering = true;
            ShowHover();
            Say(_part != "look" ? null : _pixels ? "点線は、訳の下に敷いた背景の広さ。色の付いた所は、字を消して作り直した所です。" : "ポイントしている間は、訳す前。右ダブルクリックで、字を消した背景だけを見られます。");
        };
        Sample.PointerExited += (_, _) => Leave();
        Sample.PointerCanceled += (_, _) => Leave();
        Sample.RightTapped += OnSampleRightTapped;

        Bind.Slider(Scale, "scale", 1.0, 0.01, shown: _ => ShowScale());
        Bind.Toggle(MatchSize, "match_original_size", false);
        MatchSize.Toggled += (_, _) => ShowScale();

        // 和文の書体（本体の `font`）。この PC に入っている日本語の書体だけを、その書体で見せる
        var fonts = JapaneseFonts.Installed(Live.Str(Live.Settings, "font", "auto"));
        for (var i = 0; i < fonts.Count; i++)
        {
            var item = new ComboBoxItem { Content = fonts[i].Label };
            if (i > 0) item.FontFamily = new Microsoft.UI.Xaml.Media.FontFamily(fonts[i].Id); // 「自動」はパネルの書体のまま
            FontChoice.Items.Add(item);
        }
        Bind.Choice(FontChoice, "font", fonts.Select(f => f.Id).ToArray(), "auto");
        Bind.Choice(OutlineChoice, "outline", ["auto", "none", "always"], "auto");

        Bind.Toggle(Shrink, "shrink", true, fit: true);
        Shrink.Toggled += (_, _) => MinScaleRow.IsEnabled = Shrink.IsOn;
        Bind.Slider(MinScale, "min_scale", 0.7, 0.01, fit: true,
            shown: v => MinScaleText.Text = $"{v:0}%");
        Bind.Toggle(Extend, "extend", true, fit: true);
        Bind.Toggle(Wrap, "wrap", true, fit: true);
        Bind.Choice(Fallback, "fallback", ["normal", "note", "english", "here"], "normal", fit: true);

        // 収め方の優先度（本体の `priority_*`、−2〜+2。スライダーは −20〜20 の 0.1 刻み）
        foreach (var (slider, text, key) in new[]
                 {
                     (PriorityShrink, PriorityShrinkText, "priority_shrink"),
                     (PriorityWrap, PriorityWrapText, "priority_wrap"),
                     (PriorityWiden, PriorityWidenText, "priority_widen"),
                     (PriorityShift, PriorityShiftText, "priority_shift"),
                     (PriorityOverflow, PriorityOverflowText, "priority_overflow"),
                 })
        {
            var label = text;
            Bind.Slider(slider, key, 0.0, 0.1, shown: v => label.Text = PriorityLabel(v / 10.0));
        }
        // 読み上げソフトの設定は「読み上げ」のページ（ReaderPage）へ移した

        // 英文で試す（パネルの横の英文の窓を、本体が今の設定で訳す）。出し入れは Services/SampleWindow.cs。
        // 切り替えは、窓が出ているかをそのまま映す（× や Esc で閉じても、必ずオフになる）
        void ShowTrials() => SampleWindowSwitch.Visibility = Prefs.Trials ? Visibility.Visible : Visibility.Collapsed;
        ShowTrials();
        Prefs.Changed += ShowTrials;
        SamplePreview.Switch = SampleWindowSwitch;
        SampleWindowSwitch.Toggled += (_, _) => SamplePreview.Shown = SampleWindowSwitch.IsOn;
        SamplePreview.Changed += () => SampleWindowSwitch.IsOn = SamplePreview.Shown;

        // タブは前に見ていたものを開く。余白は頁の幅で決める
        foreach (var (tab, part) in new[] { (HowItem, "how"), (LookItem, "look"), (FitItem, "fit") })
            tab.Checked += (_, _) => OnPart(part);
        AttachNotes();
        Prefs.Changed += ShowStage;
        Look.Applied += ShowStage;
        PageScroller.ViewChanged += (_, _) => ScrollFade.Opacity = Math.Min(1, PageScroller.VerticalOffset / 16);
        // 表示モードなどが変わったら、一言も合わせる（行をポイントしている間は、その行の説明のまま）
        Live.Changed += () =>
        {
            if (_pointed is null && !_hovering) Say(null);
        };
        RegisterPropertyChangedCallback(VisibilityProperty, (_, _) => ShowStage());
        ShowStage();
        ShowPart(Prefs.DisplayPart);
        MakeFloat();
        SizeChanged += (_, _) => Arrange();
    }

    /// <summary>タブを開く（"how" 表示のしかた・"look" 訳文の見た目・"fit" 収まらないとき）。--layout-check からも使う。</summary>
    public void ShowPart(string part) =>
        (part switch { "look" => LookItem, "fit" => FitItem, _ => HowItem }).IsChecked = true;

    /// <summary>タブを切り替える（選んだタブは次に開いたときも同じ。スクロールは先頭へ戻す）。</summary>
    void OnPart(string part)
    {
        HowPart.Visibility = part == "how" ? Visibility.Visible : Visibility.Collapsed;
        LookPart.Visibility = part == "look" ? Visibility.Visible : Visibility.Collapsed;
        FitPart.Visibility = part == "fit" ? Visibility.Visible : Visibility.Collapsed;
        PageScroller?.ChangeView(null, 0, null, true);
        _part = part;
        SampleTools.Visibility = part == "look" ? Visibility.Visible : Visibility.Collapsed;
        ShowSample();
        Say(null);
        if (Prefs.DisplayPart != part) Prefs.DisplayPart = part;
    }

    /// <summary>背景の形ごとの一言（ユーザーと決めた言葉。2026-12-15。気にさせない程度に短く）。</summary>
    (RadioButton, string)[] ShapeLines() =>
    [
        (ShapeSoft, "字の形に沿って細く覆う。後ろの絵がよく見える。動きの多い場面では後ろが透けやすい。"),
        (ShapeRect, "行や文のまとまりを四角で覆う。メニューや字幕のように行がそろう所で読みやすい。"),
        (ShapeBrush, "字のまわりを広く覆う。後ろが透けにくいので、単色の背景でスクロールや動きの多い 2D の場面に向く。"),
        (ShapeSlip, "文ごとに札を敷く。後ろの絵に左右されず読みやすい。色と濃さを変えられる。"),
    ];

    /// <summary>背景の形の絵の、後ろの景色のつもりの斜めの線。幅が変わったときだけ、1 本のパスを引き直す。</summary>
    static void DrawScenery(Canvas canvas, double width, double height)
    {
        canvas.Clip = new RectangleGeometry { Rect = new Windows.Foundation.Rect(0, 0, width, height) };
        var lines = new GeometryGroup();
        var lean = height / 2;
        for (var x = -lean; x < width; x += 12)
            lines.Children.Add(new LineGeometry { StartPoint = new(x, height), EndPoint = new(x + lean, 0) });
        if (canvas.Children.FirstOrDefault() is Microsoft.UI.Xaml.Shapes.Path path)
        {
            path.Data = lines;
            return;
        }
        canvas.Children.Add(new Microsoft.UI.Xaml.Shapes.Path { Data = lines, StrokeThickness = 1, Stroke = Look.Brush("Text3Brush") });
    }

    /// <summary>
    /// 横長の絵を、幅いっぱいに置く。上下は 3 割まで切ってよい（舟と字は真ん中にあるので残る）。
    /// 帯の後ろに入る分まで届かないときだけ、少し大きくする。
    /// </summary>
    void FitWide(double width, double picture)
    {
        var wide = Math.Max(width, (picture + Reach) * _ratio);
        var high = wide / _ratio;
        SampleBox.Height = Reach + picture;
        Canvas.SetLeft(Sample, (width - wide) / 2);
        Canvas.SetTop(Sample, Math.Clamp(Reach + (picture - high) / 2, Reach + picture - high, 0));
        if (Sample.Width == wide && Sample.Height == high) return;
        (Sample.Width, Sample.Height) = (wide, high);
        ShowLive();
    }

    /// 優先度の見せ方: 0 は「標準」、正は「先に」、負は「後に」（+1 でその手の費用が半分）
    static string PriorityLabel(double p) =>
        Math.Abs(p) < 0.05 ? "標準" : p > 0 ? $"先に +{p:0.0}" : $"後に {p:0.0}";

    static readonly string[] MotionIds = ["smooth", "jump", "leap", "predict", "predict_soft", "flow"];

    /// ここから後ろは、比べるための物。「試作中のものを表示」を入れたときと、いま選んでいるときだけ出す
    const int MotionTrials = 3;

    static readonly string[] MotionNotes =
    [
        "動きをつないで追います。少し遅れます。",
        "途中の動きを付けず、すぐ移します。",
        "動きを予測して遅れを減らします。急に止まると、少し行き過ぎます。",
        "予測した位置まで、動きをつないで追います。",
        "予測を控えめにし、行き過ぎとがくつきを抑えます。",
        "予測した位置へ、速さの変化もつないで追います。",
    ];

    void ShowMotion()
    {
        var i = MotionChoice.SelectedIndex;
        for (var n = MotionTrials; n < MotionIds.Length; n++)
            ((ComboBoxItem)MotionChoice.Items[n]).Visibility = Prefs.Trials || n == i ? Visibility.Visible : Visibility.Collapsed;
        MotionRow.Description = i >= 0 && i < MotionNotes.Length ? MotionNotes[i] : "原文が動いたとき、訳文がどう追いかけるかを選びます。";
    }

    void ShowPeek()
    {
        var always = Live.Str(Live.Settings, "mode", "always") == "always";
        AlwaysPart.Visibility = always ? Visibility.Visible : Visibility.Collapsed;
        PeekWaitRow.IsEnabled = Peek.IsOn;
    }

    static readonly string[] PendingToneIds = ["dark", "light", "system", "system_inverse", "blend"];

    static readonly string[] PendingToneNotes =
    [
        "黒寄りには、外側に 1 ピクセルの白い縁が付きます。",
        "白に近い薄い色を重ねます。縁は付きません。",
        "Windows がダークモードなら黒寄り、ライトモードなら白寄りにします。",
        "Windows がダークモードなら白寄り、ライトモードなら黒寄りにします。",
        "暗い背景には黒寄り、明るい背景には白寄りを重ねて、目立たなくします。",
    ];

    void ShowPendingTone()
    {
        var i = PendingToneChoice.SelectedIndex;
        PendingToneRow.Description = i >= 0 && i < PendingToneNotes.Length ? PendingToneNotes[i] : PendingToneNotes[0];
    }

    void ShowPendingRows()
    {
        var on = Pending.IsOn;
        // 薄い矩形と札は、どちらも同じ色の設定を使う
        var veil = on && PendingStyleChoice.SelectedIndex >= 1;
        // 背景になじむはそれ自体が背景で色を選ぶので、「背景の明るさで選ぶ」は働かない
        var blend = PendingToneChoice.SelectedIndex == Array.IndexOf(PendingToneIds, "blend");
        PendingStyleRow.Opacity = on ? 1 : 0.5;
        PendingToneRow.Opacity = veil ? 1 : 0.5;
        PendingToneAutoRow.Opacity = veil && !blend ? 1 : 0.5;
    }

    void ShowSlipRows()
    {
        var slip = Live.Str(Live.Settings, "shape", "rect") == "slip";
        SlipRows.Visibility = slip ? Visibility.Visible : Visibility.Collapsed;
    }

    void ShowCycle()
    {
        var included = (Live.Settings["modes"] as JsonArray)?
            .Select(m => m is JsonValue v && v.TryGetValue<string>(out var s) ? s : "").ToList();
        if (included is null || included.Count == 0) included = ["always", "off"];
        for (var i = 0; i < _cycle.Length; i++)
        {
            var on = included.Contains(Engines.Modes[i].Id);
            if (_cycle[i].IsChecked != on) _cycle[i].IsChecked = on;
        }
    }

    /// <summary>Ctrl+Alt+M で使う表示モードを書く（1 つも無ければ、選んでいるものだけ）。</summary>
    void SaveCycle()
    {
        if (Live.Syncing) return;
        var names = new JsonArray();
        for (var i = 0; i < _cycle.Length; i++)
        {
            if (_cycle[i].IsChecked == true) names.Add(Engines.Modes[i].Id);
        }
        if (names.Count == 0)
        {
            var current = Array.FindIndex(_modes, r => r.IsChecked == true);
            names.Add(Engines.Modes[Math.Max(current, 0)].Id);
        }
        Live.Set("modes", names);
    }

    void ShowScale()
    {
        var percent = Scale.Value;
        ScaleText.Text = $"{percent:0}%";
        if (_words.Length > 0) ShowLive();
    }

    void OnScaleReset(object sender, RoutedEventArgs e) => Scale.Value = 100;

    readonly Samples _samples;
    readonly double _ratio;
    string _part = "how";
    string _shownSample = "";
    bool _hovering;
    bool _pixels; // 範囲（点線と、作り直した所）を見ているか
    bool _erased;
    bool _zebraHover;
    string _rangeShape = "";
    readonly Dictionary<string, WriteableBitmap?> _ranges = new();
    long _lastRight = -1_000_000;
    string _lastAction = "";

    /// ポイントしたときに重ねる原文の濃さ（和文は読めたまま、消している字が透けて見える）
    const double OriginalOpacity = 0.35;

    [DllImport("user32.dll")]
    static extern uint GetDoubleClickTime();

    static readonly long DoubleClickMs = GetDoubleClickTime();

    void Leave()
    {
        _hovering = false;
        _erased = false;
        ShowHover();
        Say(null);
    }

    /// <summary>見本の後ろの地（<see cref="Prefs.Stage"/>）。下へ消える。透かすのは、この頁を開いている間だけ。</summary>
    void ShowStage()
    {
        var kind = Prefs.Stage;
        var clear = kind == "clear";
        Look.ClearContent(clear && Visibility == Visibility.Visible);
        var page = Look.ContentColor();
        if (kind == "thin" && Look.Brush("BandBrush") is SolidColorBrush band)
        {
            Ground.Background = Fading(band.Color, _at.GroundFrom, 1);
            Ground.Opacity = _at.GroundStrength;
            // 送った行は、そこに見えている地の色へ消す
            var left = _at.Ground > 0 ? Math.Clamp((1 - _at.Cut / _at.Ground) / (1 - _at.GroundFrom), 0, 1) * _at.GroundStrength * band.Color.A / 255 : 0;
            byte Mix(byte a, byte b) => (byte)Math.Round(a + (b - a) * left);
            page = Windows.UI.Color.FromArgb(page.A, Mix(page.R, band.Color.R), Mix(page.G, band.Color.G), Mix(page.B, band.Color.B));
        }
        else Ground.Background = null;
        ScrollFade.Fill = clear ? null : Fading(page, 0, 0.84);
        NameRow.Background = clear ? Look.Brush("PageLayerBrush") : null;
        // 並びの地は null にしない（透明にする）。null だと、行のすき間と使えない行の上でマウスを受けず、ホイールが効かない（2026-12-26）
        PageScroller.Background = clear ? Look.Brush("PageLayerBrush") : new SolidColorBrush(Microsoft.UI.Colors.Transparent);
        NameRow.CornerRadius = new CornerRadius(clear ? 7 : 0, 0, 0, 0);
    }

    /// <summary>上から下へ消える色。from までは濃いまま。半分まで来たときに残る濃さは、half が 1 ならまっすぐ、小さいほど早く薄れる。</summary>
    static LinearGradientBrush Fading(Windows.UI.Color color, double from, double half)
    {
        GradientStop At(double offset, double strength) =>
            new() { Offset = offset, Color = Windows.UI.Color.FromArgb((byte)Math.Round(color.A * strength), color.R, color.G, color.B) };
        return new LinearGradientBrush
        {
            StartPoint = new(0, 0), EndPoint = new(0, 1),
            GradientStops = { At(0, 1), At(from, 1), At((from + 1) / 2, half / 2), At(1, 0) },
        };
    }

    // ---- 窓の中の一言 ----

    SettingRow? _pointed;

    /// <summary>
    /// 設定の説明は、行には出さず、ポイントした（キーで移った）ときに見本の一言に出す（文字が多くなりすぎるので、
    /// 絵と体験で伝えたい）。読み上げソフトには、これまでどおり操作の説明（HelpText）として伝わる。
    /// 開発者向けの頁の「説明をいつも出す」（<see cref="Prefs.NotesAlways"/>）で、行の中に戻せる。
    /// </summary>
    void AttachNotes()
    {
        var rows = Rows(Body).ToList();
        void Brief()
        {
            foreach (var row in rows) row.Brief = !Prefs.NotesAlways;
        }
        Brief();
        Prefs.Changed += Brief;
        foreach (var row in rows)
        {
            row.PointerEntered += (_, _) => Point(row);
            row.PointerExited += (_, _) => Point(null);
            row.GotFocus += (_, _) => Point(row);
            row.LostFocus += (_, _) => Point(null);
            // 選んだ物で説明が変わる行（スクロール時の追従など）は、出している間も合わせる
            row.RegisterPropertyChangedCallback(SettingRow.DescriptionProperty, (_, _) =>
            {
                if (_pointed == row) Say(row.Description);
            });
        }
    }

    static IEnumerable<SettingRow> Rows(StackPanel panel)
    {
        foreach (var child in panel.Children)
        {
            if (child is SettingRow row) yield return row;
            else if (child is StackPanel inner)
                foreach (var r in Rows(inner)) yield return r;
        }
    }

    /// <summary>確かめる用（--hover-text）: その部品を含む行の説明を、ポイントしたときと同じに出す。</summary>
    public void PreviewNote(DependencyObject inside)
    {
        for (var node = inside; node is not null; node = VisualTreeHelper.GetParent(node))
            if (node is SettingRow row) { Point(row); return; }
    }

    void Point(SettingRow? row)
    {
        _pointed = row;
        Say(row?.Description);
    }

    /// <summary>一言を出す（無ければ、いまの選び方の一言）。</summary>
    void Say(string? text)
    {
        if (string.IsNullOrEmpty(text))
            text = _part switch
            {
                "look" => ShapeLines().FirstOrDefault(s => s.Item1.IsChecked == true).Item2,
                "how" => Live.Str(Live.Settings, "mode", "always") switch
                {
                    "always" => "いつも訳を見せます。",
                    "hover" => "いつもは原文のまま。ポイントした所だけ、訳に替わります。",
                    "off" => "原文のまま。訳は出しません。",
                    _ => "いつもは訳。ポイントした所だけ、原文に戻ります。",
                },
                _ => "訳が長くて入りきらないときの、収め方です。",
            };
        text ??= "";
        // 一言の出る所は 2 つあり、見えているのは片方だけ（FitNote）
        foreach (var note in new[] { Note, SideText })
            if (note.Text != text) note.Text = text;
    }

    // ---- 今の設定で描く字 ----

    /// <summary>見本の絵の中の訳と、縦長の見本の中の訳。</summary>
    Words[] _words = [];
    bool _live;

    void MakeLiveText()
    {
        _words =
        [
            _samples.Real
                ? new(LiveSlip, LiveText, Sample, "私たちはこの新しい街で生活を始めるのです。", 0.011, 0.47, 0.0515, 0.989, 0, false)
                : new(LiveSlip, LiveText, Sample, "港湾地区、午前2時40分", 0.133, 0.51, 0.065, 0.867, 0, false),
            // 文節の中では折り返さない（字の間に、折り返しを止める字 U+2060 を挟む）
            new(TallSlip, TallText, TallPicture, string.Concat(new[] { "最後の", "船が", "出たあとも、", "桟橋の", "灯りは", "消えない。" }
                .Select(p => string.Join('\u2060', p.ToCharArray()))), 0.115, 0.7, 0.092, 0.72, 0.138, false),
        ];
        foreach (var words in _words) words.Make();
        Live.Changed += ShowLive;
    }

    /// <summary>字の設定（大きさ・書体・縁取り・札）が標準と違うときだけ、今の設定の字を描く。標準のままなら本物の処理の絵を見せる。</summary>
    void ShowLive()
    {
        var s = Live.Settings;
        var slip = Live.Str(s, "shape", "rect") == "slip";
        var font = Live.Str(s, "font", "auto");
        var always = Live.Str(s, "outline", "auto") == "always";
        _live = slip || always || font != "auto" || MatchSize.IsOn || Math.Abs(Scale.Value - 100) > 0.5;
        if (_live)
        {
            var black = slip && Live.Str(s, "slip_tone", "auto") == "light";
            var look = new LiveLook(
                Scale.Value / 100 * (MatchSize.IsOn ? 0.72 : 1), slip ? 6 : 0,
                !slip ? null : new SolidColorBrush(Windows.UI.Color.FromArgb(
                    (byte)Math.Round(255 * SlipOpacity.Value / 100), black ? (byte)0xF6 : (byte)0x10, black ? (byte)0xF6 : (byte)0x10, black ? (byte)0xF4 : (byte)0x12)),
                new FontFamily(font == "auto" ? "Yu Gothic UI" : font),
                new SolidColorBrush(black ? Windows.UI.Color.FromArgb(255, 0x12, 0x12, 0x14) : Windows.UI.Color.FromArgb(255, 0xEC, 0xEB, 0xEE)),
                new SolidColorBrush(black ? Microsoft.UI.Colors.White : Microsoft.UI.Colors.Black), always);
            foreach (var words in _words) words.Show(look);
        }
        ShowSample();
    }

    /// <summary>
    /// ポイントしている間だけ、消している原文を薄く重ね（訳す前を出しているときはそのまま見えるので重ねない）、強調の絵を出す。
    /// 作り直した所は入っているときだけ、訳文を描く前の背景は右ダブルクリックの後だけ。重ねた広さの点線は「範囲」を入れているときだけ（ShowRange）。
    /// </summary>
    void ShowHover()
    {
        var look = _part == "look";
        var mode = Live.Str(Live.Settings, "mode", "always");
        var before = Before(_hovering, _hovering && !_pixels && !_erased && !_zebraHover);
        ShowTall();
        Fade.To(SampleBefore, before ? 1 : 0, look ? 300 : 160);
        Fade.To(LiveLayer, _live && !before && !(look && _erased && _hovering) ? 1 : 0, look && !_live ? 300 : 160);
        if (!look)
        {
            var peek = _part == "how" && mode == "always" && _hovering && Live.Bool(Live.Settings, "peek", false);
            Fade.To(SampleHover, 0, 160);
            Fade.To(SamplePixels, 0, 160);
            Fade.To(SampleErased, 0, 160);
            Fade.To(SampleRange, 0, 160);
            Fade.To(SampleOriginal, peek ? OriginalOpacity : 0, 300);
            return;
        }
        Fade.To(SampleHover, _hovering && _zebraHover ? 1 : 0, 450);
        Fade.To(SamplePixels, _hovering && _pixels && !_live ? 1 : 0, 450); // この絵には標準の字が入っている
        Fade.To(SampleOriginal, _hovering && _pixels && !_zebraHover && Compare.IsChecked != true ? OriginalOpacity : 0, 450);
        Fade.To(SampleErased, _hovering && _erased ? 1 : 0, 350);
    }

    /// <summary>
    /// 訳す前を見せるか。表示のしかた: 選んでいる表示モードのとおりに、原文か訳を見せる（ポイントすると入れ替わるモードでは、入れ替える）。
    /// 訳文の見た目: ポイントしている間だけ訳を消して原文だけにする（本物の「ポイントで原文」と同じ）。範囲を見ているときは、薄く重ねて比べる（lift = false）。
    /// </summary>
    bool Before(bool hovering, bool lift) => _part switch
    {
        "look" => Compare.IsChecked == true || lift,
        "how" => Live.Str(Live.Settings, "mode", "always") switch { "off" => true, "hover" => !hovering, "always" => false, _ => hovering },
        _ => false,
    };

    /// <summary>重ねた広さの点線を出すとき（札には無い）。</summary>
    bool RangeShown => _pixels && _part == "look" && Live.Str(Live.Settings, "shape", "rect") != "slip";

    /// <summary>
    /// 右クリック: 「範囲」（重ねた広さの点線と、作り直した所）を入り切り（残る）。訳文を描く前の背景を出しているときは、それを戻す。
    /// 右ダブルクリック（Windows のダブルクリックの間隔で 2 回）: 1 回目の入り切りを戻し、訳文を描く前の背景を出す。
    /// </summary>
    void OnSampleRightTapped(object sender, RightTappedRoutedEventArgs e)
    {
        for (var d = e.OriginalSource as DependencyObject; d is not null; d = VisualTreeHelper.GetParent(d))
        {
            if (d == Compare) return;
        }
        if (_part != "look") return;
        e.Handled = true;
        var now = Environment.TickCount64;
        var twice = now - _lastRight <= DoubleClickMs;
        _lastRight = now;
        if (twice && _lastAction == "pixels" && SampleErased.Source is not null)
        {
            SetPixels(!_pixels);
            _erased = true;
            _lastAction = "erased";
        }
        else if (twice && _lastAction == "exit")
        {
            // 戻した直後の 2 回目は、何もしない（ダブルクリックで戻したとき、強調まで切り替わらないように）
            _lastAction = "";
        }
        else if (_erased)
        {
            _erased = false;
            _lastAction = "exit";
        }
        else
        {
            SetPixels(!_pixels);
            _lastAction = "pixels";
        }
        _hovering = true;
        ShowHover();
    }

    void SetPixels(bool on)
    {
        _pixels = on;
        if (RangeSwitch.IsChecked != on) RangeSwitch.IsChecked = on;
        if (Prefs.SampleRange != on) Prefs.SampleRange = on;
        ShowRange(_rangeShape);
        ShowHover();
    }

    /// <summary>選んでいる形の見本を出す（形か、ポイントしたときの見せ方が変わったときだけ絵を替える）。</summary>
    void ShowSample()
    {
        var shape = Live.Str(Live.Settings, "shape", "rect");
        // 札の見本の絵はまだ無いので、地の作り方が同じ四角形の絵で見せる
        if (shape == "slip") shape = "rect";
        if (shape is not ("soft" or "rect" or "brush")) shape = "soft";
        var zebra = Prefs.SampleHover == "zebra";
        var before = Compare.IsChecked == true;
        var color = Prefs.SampleColor;
        var key = $"{shape}|{zebra}|{before}|{color}|{_live}";
        if (key == _shownSample)
        {
            // 絵は同じ。タブか表示モードが変わったときのために、濃さだけ合わせる
            ShowRange(shape);
            ShowHover();
            return;
        }
        _shownSample = key;
        var erased = _samples.PathOf($"{shape}-erased");
        Swap(SampleAfter, (_live ? erased : null) ?? _samples.PathOf(shape));
        Swap(SampleBefore, _samples.PathOf("before"));
        Swap(SampleErased, erased);
        // ポイントしたとき: 標準は、いま見ている画面（訳した後か、訳す前か）のまま、作り直した所（-highlight。水色か青）。
        // 前の見せ方（訳す前に縞）も設定で選べる。重ねた広さはいつも点線で出すので、重ねた広さだけの絵（-cover）は使わない。作り直した所の絵が無い前の見本では、
        // -highlight（重ねた広さを薄く）を、作り直した所の代わりに右クリックで入り切りする
        var view = before ? $"{shape}-before" : shape;
        var lit = _samples.PathOf(color == "blue" ? $"{view}-highlight-blue" : $"{view}-highlight")
            ?? _samples.PathOf($"{view}-highlight") ?? _samples.PathOf($"{shape}-highlight");
        _zebraHover = zebra;
        Swap(SampleHover, zebra ? _samples.PathOf($"{shape}-zebra") : null);
        Swap(SamplePixels, zebra ? null : lit);
        Swap(SampleOriginal, _samples.PathOf("before"));
        ShowRange(shape);
        ShowHover();
    }

    readonly Dictionary<string, Task<WriteableBitmap>> _pictures = [];
    readonly Dictionary<Image, string?> _wanted = [];

    /// <summary>
    /// 見本の絵を替える。新しい絵が読み終わるまで、前の絵を残す（読む前の絵を Source に入れると、読み終わるまでの 3〜4 コマ、
    /// 何も描かれずに見本が消える）。読んだ絵は持っておき、次からはすぐ替わる。BitmapImage は、画面から外れると描く物を捨て、
    /// 出し直すたびに 1 コマ消えるので、画素を持ち続ける WriteableBitmap に入れる。
    /// </summary>
    async void Swap(Image image, string? path)
    {
        if (_wanted.TryGetValue(image, out var now) && now == path) return;
        _wanted[image] = path;
        if (path is null)
        {
            image.Source = null;
            return;
        }
        try
        {
            if (!_pictures.TryGetValue(path, out var reading)) _pictures[path] = reading = Read(path);
            var picture = await reading;
            if (_wanted[image] == path) image.Source = picture; // 読んでいる間に、別の絵になっていなければ
        }
        catch (Exception)
        {
            _pictures.Remove(path); // 読めない絵は出さないだけ。次に選んだときに読み直す
        }

        static async Task<WriteableBitmap> Read(string path)
        {
            using var file = File.OpenRead(path).AsRandomAccessStream();
            var decoder = await Windows.Graphics.Imaging.BitmapDecoder.CreateAsync(file);
            var data = await decoder.GetPixelDataAsync(Windows.Graphics.Imaging.BitmapPixelFormat.Bgra8, Windows.Graphics.Imaging.BitmapAlphaMode.Premultiplied,
                new Windows.Graphics.Imaging.BitmapTransform(), Windows.Graphics.Imaging.ExifOrientationMode.IgnoreExifOrientation,
                Windows.Graphics.Imaging.ColorManagementMode.DoNotColorManage);
            var picture = new WriteableBitmap((int)decoder.PixelWidth, (int)decoder.PixelHeight);
            using (var pixels = picture.PixelBuffer.AsStream()) pixels.Write(data.DetachPixelData());
            picture.Invalidate();
            return picture;
        }
    }

    /// <summary>重ねた広さの点線を、「範囲」を入れているときに出す（形ごとに 1 度だけ作る。作れない見本では出さない）。</summary>
    async void ShowRange(string shape)
    {
        _rangeShape = shape;
        ShowTallRange(shape);
        try
        {
            if (!_ranges.TryGetValue(shape, out var range))
            {
                var zebra = _samples.PathOf($"{shape}-zebra");
                var before = _samples.PathOf("before");
                range = zebra is null || before is null ? null : await RangeOutline.MakeAsync(zebra, before);
                _ranges[shape] = range;
            }
            if (shape != _rangeShape) return; // 作っている間に形が変わった
            SampleRange.Source = range;
            Fade.To(SampleRange, range is not null && RangeShown ? 1 : 0, 300);
        }
        catch (Exception)
        {
            // 点線は見本の飾り。作れなければ出さないだけ
        }
    }
}
