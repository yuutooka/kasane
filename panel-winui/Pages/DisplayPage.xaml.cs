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
    public BitmapImage? Load(string name)
    {
        var path = Path.Combine(Dir, Prefix + name + ".png");
        return File.Exists(path) ? new BitmapImage(new Uri(path)) : null;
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
        Bind.Toggle(RightClickWithoutFocus, "right_click_without_focus", false);

        // 常に翻訳のときだけ働く。ほかの表示モードでは薄く見せる（設定は前もって変えられる）
        Bind.Toggle(Peek, "peek", false);
        Bind.Slider(PeekWait, "peek_after_ms", 600, 1, shown: v => PeekWaitText.Text = $"{v / 1000:0.0#} 秒");
        Peek.Toggled += (_, _) => PeekWaitRow.IsEnabled = Peek.IsOn;
        Live.Changed += ShowPeek;

        Bind.Radios([ShapeSoft, ShapeRect, ShapeBrush], "shape", ["soft", "rect", "brush"], "soft");
        _samples = Samples.Find();
        if (_samples.Real)
            SampleNote.Text = "原文を隠す背景の形です。見本は kasane が実際に処理した画面で、ポイントすると、字を消して作り直した所と、背景を重ねた広さ（薄く）を表示します。";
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
        // ポイントしたとき: 標準は訳した後のまま、作り直した所と重ねた広さを強調（開発者向けの頁で、前の見せ方〈訳す前に縞〉も選べる）。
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
    long _lastRight = -1_000_000;
    string _lastAction = "";

    [DllImport("user32.dll")]
    static extern uint GetDoubleClickTime();

    static readonly long DoubleClickMs = GetDoubleClickTime();

    void Leave()
    {
        _hovering = false;
        _erased = false;
        ShowHover();
    }

    /// <summary>ポイントしている間だけ、強調の絵を出す。作り直した所は入っているときだけ、訳文を描く前の背景は右ダブルクリックの後だけ。</summary>
    void ShowHover()
    {
        Fade.To(SampleHover, _hovering ? 1 : 0, 450);
        Fade.To(SamplePixels, _hovering && _pixels ? 1 : 0, 450);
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
        // ポイントしたとき: 標準は、いま見ている画面（訳した後か、訳す前か）のまま、重ねた広さ（-cover）をごく薄く、
        // その上に作り直した所（-highlight。水色か青）。作り直した所の絵が無い前の見本では、-highlight だけ。
        // 前の見せ方（訳す前に縞）も設定で選べる
        var view = before ? $"{shape}-before" : shape;
        var lit = _samples.Load(color == "blue" ? $"{view}-highlight-blue" : $"{view}-highlight")
            ?? _samples.Load($"{view}-highlight") ?? _samples.Load($"{shape}-highlight");
        var cover = zebra ? null : _samples.Load($"{view}-cover");
        SampleHover.Source = zebra ? _samples.Load($"{shape}-zebra") : cover ?? lit;
        SamplePixels.Source = cover is null ? null : lit;
    }
}
