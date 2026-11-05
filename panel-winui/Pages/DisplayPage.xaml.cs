using System.Text.Json.Nodes;
using Kasane.Panel.Services;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media.Imaging;

namespace Kasane.Panel.Pages;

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
                Content = "Ctrl+Alt+M の切り替えに含める",
                HorizontalAlignment = HorizontalAlignment.Right,
                VerticalAlignment = VerticalAlignment.Center,
                Margin = new Thickness(0, 0, 16, 0),
                MinWidth = 0,
            };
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
        Bind.Choice(MotionChoice, "motion", ["smooth", "predict", "jump"], "smooth");
        Bind.Toggle(FadeOut, "fade_out", true);
        Bind.Toggle(Pending, "pending", true);

        ShapeSoft.Content = Picture("shape-soft");
        ShapeRect.Content = Picture("shape-rect");
        ShapeBrush.Content = Picture("shape-brush");
        Bind.Radios([ShapeSoft, ShapeRect, ShapeBrush], "shape", ["soft", "rect", "brush"], "soft");

        Bind.Slider(Scale, "scale", 1.0, 0.01, shown: _ => ShowScale());
        Bind.Toggle(MatchSize, "match_original_size", false);
        MatchSize.Toggled += (_, _) => ShowScale();

        Bind.Toggle(Shrink, "shrink", true, fit: true);
        Shrink.Toggled += (_, _) => MinScaleRow.IsEnabled = Shrink.IsOn;
        Bind.Slider(MinScale, "min_scale", 0.7, 0.01, fit: true,
            shown: v => MinScaleText.Text = $"{v / 100:0.00} 倍");
        Bind.Toggle(Extend, "extend", true, fit: true);
        Bind.Toggle(Wrap, "wrap", true, fit: true);
        Bind.Choice(Fallback, "fallback", ["normal", "note", "english", "here"], "normal", fit: true);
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

    /// <summary>背景の形の見本。ポイントすると、隠す範囲を縞模様で見せる絵に替える。</summary>
    static FrameworkElement Picture(string name)
    {
        var plain = Asset(name + ".png");
        var zebra = Asset(name + "-zebra.png");
        var image = new Image { Source = plain, Stretch = Microsoft.UI.Xaml.Media.Stretch.UniformToFill, Height = 120 };
        var frame = new Border { Child = image, CornerRadius = new CornerRadius(4), Height = 120 };
        frame.PointerEntered += (_, _) => image.Source = zebra ?? plain;
        frame.PointerExited += (_, _) => image.Source = plain;
        return frame;
    }

    static BitmapImage? Asset(string name)
    {
        var path = Path.Combine(AppContext.BaseDirectory, "Assets", name);
        return File.Exists(path) ? new BitmapImage(new Uri(path)) : null;
    }
}
