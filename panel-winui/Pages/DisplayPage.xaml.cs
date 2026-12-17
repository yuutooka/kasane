using System.Runtime.InteropServices;
using System.Text.Json.Nodes;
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
        Bind.Choice(PendingStyleChoice, "pending_style", ["bar", "veil", "slip"], "bar");
        Bind.Choice(PendingToneChoice, "pending_tone", PendingToneIds, "dark");
        Bind.Toggle(PendingToneAuto, "pending_tone_auto", false);
        // 選んでいる色の説明を、行の説明に出す
        PendingToneChoice.SelectionChanged += (_, _) => { ShowPendingTone(); ShowPendingRows(); };
        ShowPendingTone();
        // 印の形・矩形の色は、印を出して、矩形を選んでいるときだけ働く（設定は前もって変えられる）
        Pending.Toggled += (_, _) => ShowPendingRows();
        PendingStyleChoice.SelectionChanged += (_, _) => ShowPendingRows();
        Live.Changed += ShowPendingRows;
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
            ToolTipService.SetToolTip(radio, line);
            radio.Checked += (_, _) => ShapeLine.Text = line;
            if (radio.IsChecked == true) ShapeLine.Text = line;
        }
        // 札の色と濃さ（札を選んでいるときだけ働く。設定は前もって変えられる）
        Bind.Choice(SlipToneChoice, "slip_tone", ["auto", "dark", "light"], "auto");
        Bind.Slider(SlipOpacity, "slip_opacity", 0.6, 0.01, shown: v => SlipOpacityText.Text = $"{v:0.00}");
        Live.Changed += ShowSlipRows;
        ShowSlipRows();
        _samples = Samples.Find();
        if (_samples.Real)
            SampleNote.Text = "原文を隠す背景の形です。見本は kasane が実際に処理した画面で、点線は背景を重ねた広さです。ポイントすると、消している原文を薄く重ね、字を消して作り直した所も表示します。";
        _pixels = Prefs.SamplePixels;
        Live.Changed += ShowSample;
        Prefs.Changed += ShowSample;
        Compare.Checked += (_, _) =>
        {
            Fade.To(SampleBefore, 1, 300);
            ShowSample();
        };
        Compare.Unchecked += (_, _) =>
        {
            Fade.To(SampleBefore, 0, 300);
            ShowSample();
        };
        // 重ねた広さは、いつも点線で。ポイントしたとき: 標準は訳した後のまま、消している原文を薄く重ね、作り直した所を強調
        // （開発者向けの頁で、前の見せ方〈訳す前に縞〉も選べる）。
        // 右クリックで作り直した所の強調を入り切り、右ダブルクリックで訳文を描く前の背景。外れると戻る
        Sample.PointerEntered += (_, _) =>
        {
            _hovering = true;
            ShowHover();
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
        SampleWindowSwitch.IsOn = Prefs.SampleWindow;
        SampleWindowSwitch.Toggled += (_, _) =>
        {
            if (Prefs.SampleWindow != SampleWindowSwitch.IsOn) Prefs.SampleWindow = SampleWindowSwitch.IsOn;
        };

        // タブは前に見ていたものを開く。余白は頁の幅で決める
        ShowPart(Prefs.DisplayPart);
        SizeChanged += (_, e) => Arrange(e.NewSize.Width);
    }

    /// <summary>タブを開く（"how" 表示のしかた・"look" 訳文の見た目・"fit" 収まらないとき）。--layout-check からも使う。</summary>
    public void ShowPart(string part) =>
        Part.SelectedItem = part switch { "look" => LookItem, "fit" => FitItem, _ => HowItem };

    /// <summary>タブを切り替える（選んだタブは次に開いたときも同じ。スクロールは先頭へ戻す）。</summary>
    void OnPart(SelectorBar sender, SelectorBarSelectionChangedEventArgs args)
    {
        if (HowPart is null || LookPart is null || FitPart is null) return;
        var part = sender.SelectedItem == LookItem ? "look" : sender.SelectedItem == FitItem ? "fit" : "how";
        HowPart.Visibility = part == "how" ? Visibility.Visible : Visibility.Collapsed;
        LookPart.Visibility = part == "look" ? Visibility.Visible : Visibility.Collapsed;
        FitPart.Visibility = part == "fit" ? Visibility.Visible : Visibility.Collapsed;
        PageScroller?.ChangeView(null, 0, null, true);
        if (Prefs.DisplayPart != part) Prefs.DisplayPart = part;
    }

    /// <summary>背景の形ごとの一言（ユーザーと決めた言葉。2026-12-15。気にさせない程度に短く）。</summary>
    (RadioButton, string)[] ShapeLines() =>
    [
        (ShapeSoft, "字の形に沿って細く覆う。後ろの絵がよく見える。動きの多い場面では後ろが透けやすい。"),
        (ShapeRect, "行や文のまとまりを四角で覆う。メニューや字幕のように行がそろう所で読みやすい。"),
        (ShapeBrush, "字のまわりを広く覆う。後ろが透けにくいので、単色の背景でスクロールや動きの多い 2D の場面に向く。"),
        (ShapeSlip, "文ごとに札を敷く。色と濃さを下で変えられる。"),
    ];

    /// <summary>
    /// 頁の幅に合わせて余白を決める。狭いときは頁の説明を隠して縦の幅を空ける。
    /// </summary>
    void Arrange(double width)
    {
        if (width <= 0) return;
        var small = width < 600;
        var left = small ? 16 : 36;
        var right = small ? 16 : 40;
        Head.Padding = new Thickness(left, small ? 16 : 22, right, 0);
        Body.Padding = new Thickness(left, 4, right, small ? 32 : 40);
        Lead.Visibility = small ? Visibility.Collapsed : Visibility.Visible;
        SampleBox.Height = small ? 160 : 210;
    }

    /// 優先度の見せ方: 0 は「標準」、正は「先に」、負は「後に」（+1 でその手の費用が半分）
    static string PriorityLabel(double p) =>
        Math.Abs(p) < 0.05 ? "標準" : p > 0 ? $"先に +{p:0.0}" : $"後に {p:0.0}";

    static readonly string[] MotionIds = ["smooth", "predict", "predict_soft", "predict_old", "flow", "jump"];

    static readonly string[] MotionNotes =
    [
        "前の位置から次の位置へつなぎます。行き過ぎませんが、いちばん遅れます。",
        "速さを測って先回りします。最も遅れず、急に止まると少し行き過ぎます。",
        "表示の遅れの分だけ先回りし、行き過ぎやがくつきが少ない動きです。",
        "前の作りの先読みです。新しい先読みと比べるためのものです。",
        "速さもなめらかにつなぐ先読みです。がくつきが最も少ない動きです。",
        "原文が動いたら、すぐその位置へ移します。",
    ];

    void ShowMotion()
    {
        var i = MotionChoice.SelectedIndex;
        MotionRow.Description = i >= 0 && i < MotionNotes.Length ? MotionNotes[i] : "原文が動いたとき、訳文がどう追いかけるかを選びます。";
    }

    void ShowPeek()
    {
        var always = Live.Str(Live.Settings, "mode", "replace") == "always";
        PeekRow.Opacity = always ? 1 : 0.5;
        PeekWaitRow.Opacity = always ? 1 : 0.5;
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
        SlipRows.Opacity = slip ? 1 : 0.5;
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
        var visual = MatchSize.IsOn ? 0.72 : 1.0;
        SampleJa.FontSize = Math.Max(6, Math.Round(18 * percent / 100 * visual));
    }

    void OnScaleReset(object sender, RoutedEventArgs e) => Scale.Value = 100;

    readonly Samples _samples;
    string _shownSample = "";
    bool _hovering;
    bool _pixels = true;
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
    }

    /// <summary>
    /// ポイントしている間だけ、消している原文を薄く重ね（訳す前を出しているときはそのまま見えるので重ねない）、強調の絵を出す。
    /// 作り直した所は入っているときだけ、訳文を描く前の背景は右ダブルクリックの後だけ。重ねた広さの点線はいつも（ShowRange）。
    /// </summary>
    void ShowHover()
    {
        Fade.To(SampleHover, _hovering && _zebraHover ? 1 : 0, 450);
        Fade.To(SamplePixels, _hovering && _pixels ? 1 : 0, 450);
        Fade.To(SampleOriginal, _hovering && !_zebraHover && Compare.IsChecked != true ? OriginalOpacity : 0, 450);
        Fade.To(SampleErased, _hovering && _erased ? 1 : 0, 350);
    }

    /// <summary>
    /// 右クリック: 作り直した所の強調を入り切り（残る）。訳文を描く前の背景を出しているときは、それを戻す。
    /// 右ダブルクリック（Windows のダブルクリックの間隔で 2 回）: 1 回目の入り切りを戻し、訳文を描く前の背景を出す。
    /// </summary>
    void OnSampleRightTapped(object sender, RightTappedRoutedEventArgs e)
    {
        for (var d = e.OriginalSource as DependencyObject; d is not null; d = VisualTreeHelper.GetParent(d))
        {
            if (d == Compare) return;
        }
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
        Prefs.SamplePixels = on;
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
        var key = $"{shape}|{zebra}|{before}|{color}";
        if (key == _shownSample) return;
        _shownSample = key;
        SampleAfter.Source = _samples.Load(shape);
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

    /// <summary>重ねた広さの点線をいつも出す（形ごとに 1 度だけ作る。作れない見本では出さない）。</summary>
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
            Fade.To(SampleRange, range is null ? 0 : 1, 300);
        }
        catch (Exception)
        {
            // 点線は見本の飾り。作れなければ出さないだけ
        }
    }
}
