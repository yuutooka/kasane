using System.Runtime.InteropServices;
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
/// 背景の形の見本の絵。%USERPROFILE%\.kasane\panel-samples に、本物の処理で作った見本（design/tools/real_samples.ps1 と
/// make_real_samples.py）があればそれを、無ければパネルに入っている絵（Assets/shape-*.png）を使う。
/// </summary>
public readonly record struct Samples(string Dir, string Prefix, bool Real)
{
    public static Samples Find()
    {
        var real = KasaneFiles.PathOf("panel-samples");
        if (File.Exists(Path.Combine(real, "before.png")) && File.Exists(Path.Combine(real, "soft.png")))
            return new Samples(real, "", true);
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
        Bind.Radios(_modes, "mode", Engines.Modes.Select(m => m.Id).ToArray(), "replace");
        Live.Changed += ShowCycle;

        Bind.Choice(StyleChoice, "style", ["inplace", "note"], "inplace");
        Bind.Choice(MotionChoice, "motion", MotionIds, "smooth");
        // 選んでいる付いていき方の説明を、行の説明に出す（どれも 1 行に収まる長さ）
        MotionChoice.SelectionChanged += (_, _) => ShowMotion();
        ShowMotion();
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

        Bind.Radios([ShapeSoft, ShapeRect, ShapeBrush, ShapeSlip], "shape", ["soft", "rect", "brush", "slip"], "soft");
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

        // 見本の窓（パネルの横の英文の窓を、本体が今の設定で訳す）。出し入れは Services/SampleWindow.cs
        void ShowTrials() => SampleWindowSwitch.Visibility = Prefs.Trials ? Visibility.Visible : Visibility.Collapsed;
        ShowTrials();
        Prefs.Changed += ShowTrials;
        SampleWindowSwitch.IsOn = Prefs.SampleWindow;
        SampleWindowSwitch.Toggled += (_, _) =>
        {
            if (Prefs.SampleWindow != SampleWindowSwitch.IsOn) Prefs.SampleWindow = SampleWindowSwitch.IsOn;
        };

        // タブは前に見ていたものを開く。余白は頁の幅で決める
        foreach (var (tab, part) in new[] { (HowItem, "how"), (LookItem, "look"), (FitItem, "fit") })
            tab.Checked += (_, _) => OnPart(part);
        AttachNotes();
        Prefs.Changed += ShowStage;
        // 表示モードなどが変わったら、一言も合わせる（行をポイントしている間は、その行の説明のまま）
        Live.Changed += () =>
        {
            if (_pointed is null && !_hovering) Say(null);
        };
        RegisterPropertyChangedCallback(VisibilityProperty, (_, _) => ShowStage());
        ShowStage();
        ShowPart(Prefs.DisplayPart);
        MakeFloat();
        SizeChanged += (_, e) => Arrange(e.NewSize.Width, e.NewSize.Height);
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
    /// 頁の幅に合わせて余白を決める。狭いときは詰める。小さな窓は見本の比のまま、頁の高さの 1/4 ほどまでに収める。
    /// </summary>
    void Arrange(double width, double height)
    {
        if (width <= 0) return;
        var small = width < 600;
        var left = small ? 16 : 36;
        var right = small ? 16 : 40;
        NameRow.Padding = new Thickness(left, small ? 10 : 14, right, small ? 10 : 12);
        Stage.Padding = new Thickness(left, small ? 12 : 16, right, small ? 16 : 22);
        var room = Math.Min(width, 1000) - left - right; // 1000 は下の設定の幅の上限（Body の列の MaxWidth）。右端をそろえる
        var tall = Math.Clamp(height * 0.24, 90, 230);
        var wide = Math.Min(room, Math.Max(480, Math.Round(tall * _ratio)));
        AppWindow.Width = wide;
        if (!_floating) // 切り離している間は、切り離したときの大きさのまま
        {
            SampleBox.Height = Math.Round(Math.Min(tall, (wide - 2) / _ratio));
            NoteBox.Height = small ? 62 : 46;
        }
        FitSlot();
        Scale.Width = small ? 150 : 240; // 狭いときも「既定に戻す」まで入るように
        ShowLive();
        // 狭いときは、題の印を外し、右端は「しまう」だけにして 3 つのタブを入れる
        WindowMark.Visibility = wide < 460 ? Visibility.Collapsed : Visibility.Visible;
        ShowMarks(wide);
        Body.Padding = new Thickness(left, 4, right, small ? 32 : 40);
    }

    /// 優先度の見せ方: 0 は「標準」、正は「先に」、負は「後に」（+1 でその手の費用が半分）
    static string PriorityLabel(double p) =>
        Math.Abs(p) < 0.05 ? "標準" : p > 0 ? $"先に +{p:0.0}" : $"後に {p:0.0}";

    static readonly string[] MotionIds = ["smooth", "predict", "predict_soft", "predict_old", "flow", "jump", "leap"];

    static readonly string[] MotionNotes =
    [
        "前の位置から次の位置へつなぎます。行き過ぎませんが、いちばん遅れます。",
        "速さを測って先回りします。最も遅れず、急に止まると少し行き過ぎます。",
        "表示の遅れの分だけ先回りし、行き過ぎやがくつきが少ない動きです。",
        "前の作りの先読みです。新しい先読みと比べるためのものです。",
        "速さもなめらかにつなぐ先読みです。がくつきが最も少ない動きです。",
        "原文が動いたら、すぐその位置へ移します。",
        "先回りした位置へすぐ移し、行き過ぎた分だけをなめらかに戻します。試作です。",
    ];

    void ShowMotion()
    {
        var i = MotionChoice.SelectedIndex;
        MotionRow.Description = i >= 0 && i < MotionNotes.Length ? MotionNotes[i] : "原文が動いたとき、訳文がどう追いかけるかを選びます。";
    }

    void ShowPeek()
    {
        var always = Live.Str(Live.Settings, "mode", "replace") == "always";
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
        var slip = Live.Str(Live.Settings, "shape", "soft") == "slip";
        SlipRows.Visibility = slip ? Visibility.Visible : Visibility.Collapsed;
    }

    void ShowCycle()
    {
        var included = (Live.Settings["modes"] as JsonArray)?
            .Select(m => m is JsonValue v && v.TryGetValue<string>(out var s) ? s : "").ToList();
        if (included is null || included.Count == 0) included = ["replace", "off"];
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
        if (_ink is not null) ShowLive();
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

    /// <summary>小さな窓の後ろ（<see cref="Prefs.Stage"/>）。透かすのは、この頁を開いている間だけ。</summary>
    void ShowStage()
    {
        var kind = Prefs.Stage;
        var clear = kind == "clear";
        Look.ClearContent(clear && Visibility == Visibility.Visible);
        Stage.Background = kind == "thin" ? Look.Brush("BandBrush") : null;
        NameRow.Background = PageScroller.Background = clear ? Look.Brush("PageLayerBrush") : null;
        NameRow.CornerRadius = new CornerRadius(clear ? 7 : 0, 0, 0, 0);
    }

    // ---- 窓の中の一言 ----

    SettingRow? _pointed;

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
                "how" => Live.Str(Live.Settings, "mode", "replace") switch
                {
                    "always" => "いつも訳を見せます。",
                    "hover" => "いつもは原文のまま。ポイントした所だけ、訳に替わります。",
                    "off" => "原文のまま。訳は出しません。",
                    _ => "いつもは訳。ポイントした所だけ、原文に戻ります。",
                },
                _ => "訳が長くて入りきらないときの、収め方です。",
            };
        text ??= "";
        if (Note.Text != text) Note.Text = text;
    }

    // ---- 今の設定で描く字 ----

    /// <summary>見本の絵の中の訳: 字・左端と中心の高さ・大きさ（絵の横幅・縦幅に対する比）・太さ。</summary>
    (string Text, double Left, double Middle, double Em, bool Bold) Line => _samples.Real
        ? ("私たちはこの新しい街で生活を始めるのです。", 0.011, 0.47, 0.0515, false)
        : ("港湾地区、午前2時40分", 0.133, 0.51, 0.065, false);

    readonly List<TextBlock> _edges = [];
    TextBlock _ink = null!;
    bool _live;

    void MakeLiveText()
    {
        // 縁取り: 同じ字を 8 方向に 1 ピクセルずらして後ろに置く
        foreach (var (x, y) in new[] { (-1, -1), (0, -1), (1, -1), (-1, 0), (1, 0), (-1, 1), (0, 1), (1, 1) })
            _edges.Add(new TextBlock { RenderTransform = new TranslateTransform { X = x * 1.4, Y = y * 1.4 } });
        _ink = new TextBlock();
        foreach (var t in _edges.Append(_ink))
        {
            t.Text = Line.Text;
            t.TextWrapping = TextWrapping.Wrap;
            t.FontWeight = Line.Bold ? Microsoft.UI.Text.FontWeights.SemiBold : Microsoft.UI.Text.FontWeights.Normal;
            Microsoft.UI.Xaml.Automation.AutomationProperties.SetAccessibilityView(t, Microsoft.UI.Xaml.Automation.Peers.AccessibilityView.Raw);
            LiveText.Children.Add(t);
        }
        // 字の高さが変わっても、中心の高さは同じ
        LiveSlip.SizeChanged += (_, e) => Canvas.SetTop(LiveSlip, Math.Round(SampleBox.Height * Line.Middle - e.NewSize.Height / 2));
        Live.Changed += ShowLive;
    }

    /// <summary>字の設定（大きさ・書体・縁取り・札）が標準と違うときだけ、今の設定の字を描く。標準のままなら本物の処理の絵を見せる。</summary>
    void ShowLive()
    {
        var s = Live.Settings;
        var slip = Live.Str(s, "shape", "soft") == "slip";
        var font = Live.Str(s, "font", "auto");
        var always = Live.Str(s, "outline", "auto") == "always";
        var width = SampleBox.Height * _ratio;
        _live = slip || always || font != "auto" || MatchSize.IsOn || Math.Abs(Scale.Value - 100) > 0.5;
        if (_live && width > 0)
        {
            var tone = Live.Str(s, "slip_tone", "auto");
            var black = slip && tone == "light";
            var pad = slip ? 6 : 0;
            LiveSlip.Padding = new Thickness(pad, 0, pad, 2);
            LiveSlip.Background = !slip ? null : new SolidColorBrush(Windows.UI.Color.FromArgb(
                (byte)Math.Round(255 * SlipOpacity.Value / 100), black ? (byte)0xF6 : (byte)0x10, black ? (byte)0xF6 : (byte)0x10, black ? (byte)0xF4 : (byte)0x12));
            var ink = new SolidColorBrush(black ? Windows.UI.Color.FromArgb(255, 0x12, 0x12, 0x14) : Windows.UI.Color.FromArgb(255, 0xEC, 0xEB, 0xEE));
            var edge = new SolidColorBrush(black ? Microsoft.UI.Colors.White : Microsoft.UI.Colors.Black);
            var family = new FontFamily(font == "auto" ? "Yu Gothic UI" : font);
            foreach (var t in _edges.Append(_ink))
            {
                t.FontSize = Math.Max(6, width * Line.Em * Scale.Value / 100 * (MatchSize.IsOn ? 0.72 : 1));
                t.FontFamily = family;
                t.MaxWidth = Math.Max(40, width * (1 - Line.Left) - pad * 2 - 6);
                t.Foreground = t == _ink ? ink : edge;
                if (t != _ink) t.Visibility = always ? Visibility.Visible : Visibility.Collapsed;
            }
            Canvas.SetLeft(LiveSlip, Math.Max(0, width * Line.Left - pad));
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
        var mode = Live.Str(Live.Settings, "mode", "replace");
        // 表示のしかた: 選んでいる表示モードのとおりに、原文か訳を見せる（ポイントすると入れ替わるモードでは、入れ替える）
        var before = _part switch
        {
            // 標準は、ポイントしている間だけ訳を消して原文だけにする（本物の「ポイントで原文」と同じ）。範囲を見ているときは、薄く重ねて比べる
            "look" => Compare.IsChecked == true || (_hovering && !_pixels && !_erased && !_zebraHover),
            "how" => mode switch { "off" => true, "hover" => !_hovering, "always" => false, _ => _hovering },
            _ => false,
        };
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
        var shape = Live.Str(Live.Settings, "shape", "soft");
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
        SampleAfter.Source = (_live ? _samples.Load($"{shape}-erased") : null) ?? _samples.Load(shape);
        SampleBefore.Source = _samples.Load("before");
        SampleErased.Source = _samples.Load($"{shape}-erased");
        // ポイントしたとき: 標準は、いま見ている画面（訳した後か、訳す前か）のまま、作り直した所（-highlight。水色か青）。
        // 前の見せ方（訳す前に縞）も設定で選べる。重ねた広さはいつも点線で出すので、重ねた広さだけの絵（-cover）は使わない。作り直した所の絵が無い前の見本では、
        // -highlight（重ねた広さを薄く）を、作り直した所の代わりに右クリックで入り切りする
        var view = before ? $"{shape}-before" : shape;
        var lit = _samples.Load(color == "blue" ? $"{view}-highlight-blue" : $"{view}-highlight")
            ?? _samples.Load($"{view}-highlight") ?? _samples.Load($"{shape}-highlight");
        _zebraHover = zebra;
        SampleHover.Source = zebra ? _samples.Load($"{shape}-zebra") : null;
        SamplePixels.Source = zebra ? null : lit;
        SampleOriginal.Source = SampleBefore.Source;
        ShowRange(shape);
        ShowHover();
    }

    /// <summary>重ねた広さの点線を、「範囲」を入れているときに出す（形ごとに 1 度だけ作る。作れない見本では出さない）。</summary>
    async void ShowRange(string shape)
    {
        _rangeShape = shape;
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
            Fade.To(SampleRange, range is null || !_pixels || _part != "look" || Live.Str(Live.Settings, "shape", "soft") == "slip" ? 0 : 1, 300);
        }
        catch (Exception)
        {
            // 点線は見本の飾り。作れなければ出さないだけ
        }
    }
}
