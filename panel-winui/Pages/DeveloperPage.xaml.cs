using System.Globalization;
using System.Text.Json;
using System.Text.Json.Nodes;
using Kasane.Panel.Services;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;

namespace Kasane.Panel.Pages;

public sealed partial class DeveloperPage : UserControl
{
    /// <summary>表の行（項目名 → 値を見せ直す処理）。項目の顔ぶれが変わったときだけ作り直す。</summary>
    readonly Dictionary<string, Action> _rows = [];
    // 行の部品は作り直さない（ポインターの下の部品が消えると WinUI が落ちる: 2026-12-10、
    // Microsoft.UI.Xaml.dll のポインター処理の中で 48 回）。項目が増えた・減った行だけ足し引きする。
    readonly Dictionary<string, FrameworkElement> _rowElements = [];
    string _keys = "";
    readonly DispatcherTimer _logTimer = new() { Interval = TimeSpan.FromSeconds(2) };
    readonly DispatcherTimer _lagTimer = new() { Interval = TimeSpan.FromSeconds(5) };

    public DeveloperPage()
    {
        InitializeComponent();
        Judge.Toggled += (_, _) =>
        {
            if (Live.Syncing) return;
            // 自己チェックは、訳文が写った画面を見るので「画面キャプチャに翻訳を含める」も要る
            if (Judge.IsOn) Live.SetMany(("judge", true), ("capture", true));
            else Live.Set("judge", false);
        };
        Live.Changed += () =>
        {
            var on = Live.Bool(Live.Settings, "judge", false);
            if (Judge.IsOn != on) Judge.IsOn = on;
        };
        Bind.Toggle(Tilted, "tilted_text", TiltedDefault);
        Bind.Toggle(StakeKeep, "stake_keep", false);
        Bind.Toggle(CleanReading, "clean_reading", false);
        Bind.Toggle(TightErase, "tight_erase", false);
        Bind.Toggle(SaveSnapshot, "snapshot", false);
        Bind.Toggle(StakeShadow, "stake_shadow", false);
        Bind.Toggle(SrFrontOnly, "screen_reader_front_only", true);
        string[] stages = ["thin", "none", "clear"];
        StageChoice.SelectedIndex = Math.Max(0, Array.IndexOf(stages, Prefs.Stage));
        StageChoice.SelectionChanged += (_, _) =>
        {
            if (StageChoice.SelectedIndex >= 0) Prefs.Stage = stages[StageChoice.SelectedIndex];
        };
        // 自分の画面から作った見本（panel-samples）がある PC でだけ出す
        OwnSampleRow.Visibility = Samples.HasOwn ? Visibility.Visible : Visibility.Collapsed;
        OwnSample.IsOn = Prefs.OwnSample;
        OwnSample.Toggled += (_, _) => Prefs.OwnSample = OwnSample.IsOn;
        SampleBand.Value = Prefs.SampleBand;
        SampleBandText.Text = $"{Prefs.SampleBand}%";
        SampleBand.ValueChanged += (_, e) =>
        {
            var percent = (int)Math.Round(e.NewValue);
            SampleBandText.Text = $"{percent}%";
            if (percent != Prefs.SampleBand) Prefs.SampleBand = percent;
        };
        SampleMotion.SelectedIndex = Prefs.SampleMotion == "water" ? 1 : 0;
        SampleMotion.SelectionChanged += (_, _) => Prefs.SampleMotion = SampleMotion.SelectedIndex == 1 ? "water" : "film";
        SamplePlace.SelectedIndex = Prefs.SamplePlace == "side" ? 1 : 0;
        SamplePlace.SelectionChanged += (_, _) => Prefs.SamplePlace = SamplePlace.SelectedIndex == 1 ? "side" : "mouse";
        string[] places = ["side", "center", "mouse"];
        EnglishPlace.SelectedIndex = Array.IndexOf(places, Prefs.EnglishPlace);
        EnglishPlace.SelectionChanged += (_, _) => { if (EnglishPlace.SelectedIndex >= 0) Prefs.EnglishPlace = places[EnglishPlace.SelectedIndex]; };
        NotesAlways.IsOn = Prefs.NotesAlways;
        NotesAlways.Toggled += (_, _) => Prefs.NotesAlways = NotesAlways.IsOn;
        Trials.IsOn = Prefs.Trials;
        Trials.Toggled += (_, _) => Prefs.Trials = Trials.IsOn;
        SampleHover.SelectedIndex = Prefs.SampleHover == "zebra" ? 1 : 0;
        SampleHover.SelectionChanged += (_, _) =>
        {
            if (SampleHover.SelectedIndex >= 0) Prefs.SampleHover = SampleHover.SelectedIndex == 1 ? "zebra" : "highlight";
        };
        SampleColor.SelectedIndex = Prefs.SampleColor == "blue" ? 1 : 0;
        SampleColor.SelectionChanged += (_, _) =>
        {
            if (SampleColor.SelectedIndex >= 0) Prefs.SampleColor = SampleColor.SelectedIndex == 1 ? "blue" : "light";
        };
        string[] overlays = ["solid", "clear", "frost"];
        PaneOverlay.SelectedIndex = Math.Max(0, Array.IndexOf(overlays, Prefs.PaneOverlay));
        PaneOverlay.SelectionChanged += (_, _) =>
        {
            if (PaneOverlay.SelectedIndex >= 0) Prefs.PaneOverlay = overlays[PaneOverlay.SelectedIndex];
        };
        PaneShape.SelectedIndex = Prefs.PaneShape == "full" ? 1 : 0;
        PaneShape.SelectionChanged += (_, _) =>
        {
            if (PaneShape.SelectedIndex >= 0) Prefs.PaneShape = PaneShape.SelectedIndex == 1 ? "full" : "rail";
        };
        PaneLabels.SelectedIndex = Prefs.PaneLabels == "center" ? 1 : 0;
        PaneLabels.SelectionChanged += (_, _) =>
        {
            if (PaneLabels.SelectedIndex >= 0) Prefs.PaneLabels = PaneLabels.SelectedIndex == 1 ? "center" : "inset";
        };
        int[] delays = [0, 150, 300, 500, 1000];
        RowLineDelay.SelectedIndex = Math.Max(0, Array.IndexOf(delays, Prefs.RowLineDelay));
        RowLineDelay.SelectionChanged += (_, _) =>
        {
            if (RowLineDelay.SelectedIndex >= 0) Prefs.RowLineDelay = delays[RowLineDelay.SelectedIndex];
        };
        StartNeo();
        ShowPart(Prefs.DevPart);
        string[] froms = ["both", "near", "text", "fade"];
        RowLineFrom.SelectedIndex = Math.Max(0, Array.IndexOf(froms, Prefs.RowLineFrom));
        RowLineFrom.SelectionChanged += (_, _) =>
        {
            if (RowLineFrom.SelectedIndex >= 0) Prefs.RowLineFrom = froms[RowLineFrom.SelectedIndex];
        };
        RowLineMarks.IsOn = Prefs.RowLineMarks;
        RowLineMarks.Toggled += (_, _) => Prefs.RowLineMarks = RowLineMarks.IsOn;
        string[] bars = ["bracket", "tick", "gap", "touch"];
        RowLineBar.SelectedIndex = Math.Max(0, Array.IndexOf(bars, Prefs.RowLineBar));
        RowLineBar.SelectionChanged += (_, _) =>
        {
            if (RowLineBar.SelectedIndex >= 0) Prefs.RowLineBar = bars[RowLineBar.SelectedIndex];
        };
        RowLineBarGap.Value = Prefs.RowLineBarGap;
        RowLineBarGapText.Text = $"{Prefs.RowLineBarGap} px";
        RowLineBarGap.ValueChanged += (_, e) =>
        {
            var gap = (int)Math.Round(e.NewValue);
            RowLineBarGapText.Text = $"{gap} px";
            if (gap != Prefs.RowLineBarGap) Prefs.RowLineBarGap = gap;
        };
        RowLineAll.IsOn = Prefs.RowLineAll;
        RowLineAll.Toggled += (_, _) => Prefs.RowLineAll = RowLineAll.IsOn;
        string[] hovers = ["line", "rest", "glow", "both", "off"];
        RowHover.SelectedIndex = Math.Max(0, Array.IndexOf(hovers, Prefs.RowHover));
        RowHover.SelectionChanged += (_, _) =>
        {
            if (RowHover.SelectedIndex >= 0) Prefs.RowHover = hovers[RowHover.SelectedIndex];
        };
        Live.Changed += ShowInfo;
        Live.Changed += ShowItems;
        // 幅が変わったとき・行が増えたとき（高さが変わる）に、表の並べ方を選び直す
        Items.SizeChanged += (_, _) => FitRows();

        _logTimer.Tick += (_, _) => ShowLog();
        _lagTimer.Tick += (_, _) => ShowLag();
        IsVisibleChanged();
        RegisterPropertyChangedCallback(VisibilityProperty, (_, _) => IsVisibleChanged());
    }

    static bool TiltedDefault() => Environment.GetEnvironmentVariable("KASANE_TILTED_TEXT") == "rotate";

    void IsVisibleChanged()
    {
        if (Visibility == Visibility.Visible)
        {
            ShowLog();
            _logTimer.Start();
            ShowLag();
            _lagTimer.Start();
        }
        else
        {
            _logTimer.Stop();
            _lagTimer.Stop();
        }
    }

    void ShowInfo()
    {
        var s = Live.Status;
        Pid.Text = s is null ? "—" : (Live.Long(s["pid"])?.ToString() ?? "—");
        var state = Live.Str(s, "state", "");
        var loading = Live.Str(s, "loading", "");
        var message = Live.Str(s, "message", "");
        var stateLabel = state switch
        {
            "ready" => "準備完了",
            "loading" => "読み込み中",
            "error" => "エラー",
            _ => state,
        };
        State.Text = s is null ? "停止中"
            : string.Join("　", new[]
            {
                stateLabel,
                loading.Length > 0 ? $"{Engines.Label(loading)} を読み込み中" : "",
                message,
            }.Where(x => x.Length > 0));
        Tip.Set(State, State.Text);
        var exe = Launcher.ExePath();
        Exe.Text = ShortPath(exe, 48);
        Tip.Set(Exe, exe);
    }

    /// <summary>長いパスは左側を省く（ファイル名と、その上のフォルダーを見せる）。</summary>
    static string ShortPath(string path, int max)
    {
        if (path.Length <= max) return path;
        var parts = path.Split('\\');
        var tail = parts[^1];
        for (var i = parts.Length - 2; i >= 0; i--)
        {
            var next = parts[i] + "\\" + tail;
            if (next.Length + 2 > max) break;
            tail = next;
        }
        return "…\\" + tail;
    }

    // ---- settings.json の表 ----

    void ShowItems()
    {
        var settings = Live.Settings;
        var keys = Schema.Known.Select(i => i.Key)
            .Concat(settings.Select(kv => kv.Key).Where(k => Schema.Find(k) is null).OrderBy(k => k, StringComparer.Ordinal))
            .ToList();
        // 並びは見せる項目の名前だけで決める（値が設定にあるか無いかは、各行の show が見せ直す）
        var signature = string.Join(",", keys);
        if (signature != _keys)
        {
            _keys = signature;
            foreach (var gone in _rowElements.Keys.Where(k => !keys.Contains(k)).ToList())
            {
                Items.Children.Remove(_rowElements[gone]);
                _rowElements.Remove(gone);
                _rows.Remove(gone);
                _shapes.Remove(gone);
            }
            for (var i = 0; i < keys.Count; i++)
            {
                if (!_rowElements.TryGetValue(keys[i], out var row))
                {
                    row = Row(keys[i]);
                    _rowElements[keys[i]] = row;
                    Items.Children.Insert(Math.Min(i, Items.Children.Count), row);
                }
                else if (Items.Children.IndexOf(row) != i)
                {
                    Items.Children.Remove(row);
                    Items.Children.Insert(Math.Min(i, Items.Children.Count), row);
                }
            }
            Items.Restyle();
        }
        foreach (var show in _rows.Values) show();
    }

    FrameworkElement Row(string key)
    {
        var item = Schema.Find(key);
        var present = Live.Settings.ContainsKey(key);
        var grid = new Grid { Height = 48, Padding = new Thickness(16, 0, 16, 0), ColumnSpacing = 16 };
        grid.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(210) });
        grid.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
        grid.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
        grid.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(64) });

        var name = new TextBlock
        {
            Text = key,
            FontFamily = (Microsoft.UI.Xaml.Media.FontFamily)Application.Current.Resources["CodeFont"],
            VerticalAlignment = VerticalAlignment.Center,
            Foreground = Look.Brush(present ? "Text1Brush" : "Text3Brush"),
        };
        var where = new TextBlock
        {
            Text = item is null ? "このパネルが知らない項目" : item.Where,
            FontSize = 12,
            VerticalAlignment = VerticalAlignment.Center,
            Foreground = Look.Brush("Text2Brush"),
            TextTrimming = TextTrimming.CharacterEllipsis,
        };
        ToolTipService.SetToolTip(where, where.Text);
        var (title, _) = Fresh.Beside(name, "settings." + key);
        if (title != name) (name.MaxWidth, name.TextTrimming) = (184, TextTrimming.CharacterEllipsis); // 欄（210）から新芽がはみ出さないように
        Grid.SetColumn(where, 1);
        var (editor, show) = Editor(key, item);
        // 編集の部品は、どの型でも行の上下中央に（ComboBox などは、標準では上に寄る）
        editor.VerticalAlignment = VerticalAlignment.Center;
        Grid.SetColumn(editor, 2);
        var reset = new Button
        {
            Content = "既定",
            IsEnabled = present,
            VerticalAlignment = VerticalAlignment.Center,
            HorizontalAlignment = HorizontalAlignment.Right,
        };
        reset.Click += (_, _) => Live.Set(key, null);
        // 読み上げには、どの項目の操作かを名前で伝える（編集の部品は名前が無く、「既定」はどの行も同じ字）
        Microsoft.UI.Xaml.Automation.AutomationProperties.SetName(editor, key);
        Microsoft.UI.Xaml.Automation.AutomationProperties.SetName(reset, $"{key} を既定に戻す");
        Grid.SetColumn(reset, 3);
        grid.Children.Add(title);
        grid.Children.Add(where);
        grid.Children.Add(editor);
        grid.Children.Add(reset);
        // 並べ方は表全体で 1 つ（FitRows）。部品は作り直さず、置く場所だけ変える
        var editorWidth = editor.Width;
        _shapes[key] = (editor, editorWidth, s => Shape(grid, title, where, editor, reset, s, editorWidth, EditorCap));
        Shape(grid, title, where, editor, reset, _shape < 0 ? 0 : _shape, editorWidth);
        _rows[key] = () =>
        {
            // 値が設定にあるか無いかで変わる所は、行を作り直さずにここで見せ直す
            var now = Live.Settings.ContainsKey(key);
            if (reset.IsEnabled != now) reset.IsEnabled = now;
            name.Foreground = Look.Brush(now ? "Text1Brush" : "Text3Brush");
            show();
        };
        return grid;
    }

    readonly Dictionary<string, (FrameworkElement Editor, double Width, Action<int> Apply)> _shapes = [];

    /// <summary>2 段の並べ方での、編集の部品の幅の上限（文字の欄・選ぶ欄。中は横に送って読める）。</summary>
    const double NarrowEditor = 170;

    /// <summary>3 段の形で、操作に使える幅（行の幅から、余白・間・「既定」の欄を引いた幅）。</summary>
    double EditorCap => Items.ActualWidth > 0 ? Items.ActualWidth - 32 - 16 - 64 : double.PositiveInfinity;
    int _shape = -1;

    /// <summary>
    /// 表の幅と、いちばん幅を取る編集の部品から、並べ方を 1 つ選んで全部の行にそろえる（行ごとに違うと読みにくい）。
    /// 境目で行き来しないよう、広い形へ戻すときは少し余裕を見る。
    /// </summary>
    void FitRows()
    {
        var width = Items.ActualWidth;
        if (width <= 0 || _shapes.Count == 0) return;
        static double Full((FrameworkElement Editor, double Width, Action<int> Apply) r) =>
            double.IsNaN(r.Width) ? r.Editor.DesiredSize.Width : r.Width;
        var wide = 32 + 210 + 16 + 120 + 16 + _shapes.Values.Max(Full) + 16 + 64;
        var medium = 32 + 130 + 16 + _shapes.Values.Max(r => Math.Min(Full(r), NarrowEditor)) + 16 + 64;
        // 狭い形から広い形へ戻すときだけ余裕を見る（最初に選ぶときは見ない）
        var next = width >= wide + (_shape is 1 or 2 ? 16 : 0) ? 0
            : width >= medium + (_shape == 2 ? 16 : 0) ? 1 : 2;
        if (next == _shape) return;
        _shape = next;
        foreach (var row in _shapes.Values) row.Apply(_shape);
    }

    /// <summary>
    /// 設定の行の並べ方。0: 1 行（名前・場所・編集・既定）。1: 左に名前と場所の 2 段、右に編集と既定。
    /// 2: 名前と既定、場所、編集の 3 段（とても狭いとき）。広い窓では 0 のまま（前と同じ見た目）。
    /// </summary>
    static void Shape(Grid grid, FrameworkElement name, TextBlock where, FrameworkElement editor, Button reset, int shape,
        double editorWidth, double cap = double.PositiveInfinity)
    {
        editor.Width = shape == 1 && !double.IsNaN(editorWidth) ? Math.Min(editorWidth, NarrowEditor) : editorWidth;
        // 形が変わると、大きさが同じでも中の配置が変わる（普段の線を引き直す）
        RowLink.Refresh(grid);
        grid.ColumnDefinitions.Clear();
        grid.RowDefinitions.Clear();
        static void At(FrameworkElement e, int row, int col, int rowSpan = 1, int colSpan = 1)
        {
            Grid.SetRow(e, row);
            Grid.SetColumn(e, col);
            Grid.SetRowSpan(e, rowSpan);
            Grid.SetColumnSpan(e, colSpan);
        }
        if (shape == 0)
        {
            grid.Height = 48;
            grid.Padding = new Thickness(16, 0, 16, 0);
            grid.RowSpacing = 0;
            grid.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(210) });
            grid.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
            grid.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
            grid.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(64) });
            At(name, 0, 0);
            At(where, 0, 1);
            At(editor, 0, 2);
            At(reset, 0, 3);
            name.VerticalAlignment = where.VerticalAlignment = VerticalAlignment.Center;
            editor.HorizontalAlignment = HorizontalAlignment.Stretch;
            return;
        }
        grid.Padding = new Thickness(16, 8, 16, 8);
        grid.RowSpacing = 2;
        grid.Height = double.NaN;
        grid.MinHeight = 48;
        name.VerticalAlignment = VerticalAlignment.Bottom;
        where.VerticalAlignment = VerticalAlignment.Top;
        if (shape == 1)
        {
            grid.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
            grid.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
            grid.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(64) });
            grid.RowDefinitions.Add(new RowDefinition { Height = GridLength.Auto });
            grid.RowDefinitions.Add(new RowDefinition { Height = GridLength.Auto });
            At(name, 0, 0);
            At(where, 1, 0);
            At(editor, 0, 1, rowSpan: 2);
            At(reset, 0, 2, rowSpan: 2);
            editor.HorizontalAlignment = HorizontalAlignment.Stretch;
            return;
        }
        grid.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
        grid.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(64) });
        grid.RowDefinitions.Add(new RowDefinition { Height = GridLength.Auto });
        grid.RowDefinitions.Add(new RowDefinition { Height = GridLength.Auto });
        grid.RowDefinitions.Add(new RowDefinition { Height = GridLength.Auto });
        // 3 段のときは、「既定」を項目全体の高さの真ん中に置く（見出しの行に付けると、下の操作と離れて見える）。
        // 説明と操作は左の欄だけを使い、ボタンの下に潜らない（広すぎる操作は欄の幅に縮める）
        At(name, 0, 0);
        At(where, 1, 0);
        At(editor, 2, 0);
        At(reset, 0, 1, rowSpan: 3);
        editor.Width = double.IsNaN(editorWidth) ? editorWidth : Math.Min(editorWidth, Math.Max(cap, 120));
        editor.HorizontalAlignment = HorizontalAlignment.Left;
    }

    /// <summary>型に合わせた編集の部品と、値を見せ直す処理。</summary>
    (FrameworkElement Editor, Action Show) Editor(string key, Item? item)
    {
        var value = Live.Settings[key];
        var kind = item?.Kind ?? value?.GetValueKind() switch
        {
            JsonValueKind.True or JsonValueKind.False => Kind.Bool,
            JsonValueKind.Number => Kind.Number,
            JsonValueKind.String => Kind.Text,
            JsonValueKind.Array when value is JsonArray a && a.All(x => x?.GetValueKind() == JsonValueKind.String) => Kind.List,
            _ => (Kind)(-1),
        };
        switch (kind)
        {
            case Kind.Bool:
            {
                var toggle = new ToggleSwitch { VerticalAlignment = VerticalAlignment.Center };
                toggle.Toggled += (_, _) =>
                {
                    if (!Live.Syncing && !_showing) Live.Set(key, toggle.IsOn);
                };
                return (toggle, () => Showing(() =>
                {
                    var fallback = item?.Default as bool? ?? (key == "tilted_text" && TiltedDefault());
                    toggle.IsOn = Live.Bool(Live.Settings, key, fallback);
                }));
            }
            case Kind.Number or Kind.Integer:
            {
                var box = new NumberBox
                {
                    Width = 140,
                    VerticalAlignment = VerticalAlignment.Center,
                    SpinButtonPlacementMode = NumberBoxSpinButtonPlacementMode.Compact,
                };
                if (kind == Kind.Number) box.SmallChange = 0.05;
                box.ValueChanged += (_, e) =>
                {
                    if (Live.Syncing || _showing || double.IsNaN(e.NewValue)) return;
                    Live.Set(key, kind == Kind.Integer ? JsonValue.Create((long)Math.Round(e.NewValue)) : JsonValue.Create(e.NewValue));
                };
                return (box, () => Showing(() =>
                {
                    var v = Live.Num(Live.Settings[key]) ?? Convert.ToDouble(item?.Default ?? 0.0, CultureInfo.InvariantCulture);
                    if (box.Value != v) box.Value = v;
                }));
            }
            case Kind.Choice:
            {
                var values = item!.Values!;
                var combo = new ComboBox { Width = 180 };
                foreach (var v in values) combo.Items.Add(v);
                combo.SelectionChanged += (_, _) =>
                {
                    if (!Live.Syncing && !_showing && combo.SelectedItem is string s) Live.Set(key, s);
                };
                return (combo, () => Showing(() =>
                {
                    var current = Live.Str(Live.Settings, key, item.Default as string ?? "");
                    if (!combo.Items.Contains(current)) combo.Items.Add(current);
                    combo.SelectedItem = current;
                }));
            }
            case Kind.List:
            {
                var box = new TextBox { Width = 260, VerticalAlignment = VerticalAlignment.Center, PlaceholderText = "カンマで区切る" };
                void Commit()
                {
                    if (Live.Syncing || _showing) return;
                    var parts = box.Text.Split(',', StringSplitOptions.RemoveEmptyEntries | StringSplitOptions.TrimEntries);
                    Live.Set(key, new JsonArray(parts.Select(p => (JsonNode)p).ToArray()));
                }
                box.LostFocus += (_, _) => Commit();
                box.KeyDown += (_, e) => { if (e.Key == Windows.System.VirtualKey.Enter) Commit(); };
                return (box, () => Showing(() =>
                {
                    if (box.FocusState != FocusState.Unfocused) return;
                    box.Text = Live.Settings[key] is JsonArray a
                        ? string.Join(", ", a.Select(x => x?.ToString() ?? ""))
                        : item?.Default as string ?? "";
                }));
            }
            case Kind.Text:
            {
                var box = new TextBox { Width = 260, VerticalAlignment = VerticalAlignment.Center };
                void Commit()
                {
                    if (!Live.Syncing && !_showing) Live.Set(key, box.Text);
                }
                box.LostFocus += (_, _) => Commit();
                box.KeyDown += (_, e) => { if (e.Key == Windows.System.VirtualKey.Enter) Commit(); };
                return (box, () => Showing(() =>
                {
                    if (box.FocusState == FocusState.Unfocused) box.Text = Live.Str(Live.Settings, key, "");
                }));
            }
            default:
            {
                // 形の分からない値は JSON のまま編集する（読めない JSON なら書かない）
                var box = new TextBox
                {
                    Width = 260,
                    VerticalAlignment = VerticalAlignment.Center,
                    FontFamily = (Microsoft.UI.Xaml.Media.FontFamily)Application.Current.Resources["CodeFont"],
                };
                void Commit()
                {
                    if (Live.Syncing || _showing) return;
                    try
                    {
                        Live.Set(key, JsonNode.Parse(box.Text));
                    }
                    catch (JsonException)
                    {
                        box.Text = Live.Settings[key]?.ToJsonString() ?? "";
                    }
                }
                box.LostFocus += (_, _) => Commit();
                box.KeyDown += (_, e) => { if (e.Key == Windows.System.VirtualKey.Enter) Commit(); };
                return (box, () => Showing(() =>
                {
                    if (box.FocusState == FocusState.Unfocused) box.Text = Live.Settings[key]?.ToJsonString() ?? "";
                }));
            }
        }
    }

    bool _showing;

    void Showing(Action show)
    {
        _showing = true;
        try
        {
            show();
        }
        finally
        {
            _showing = false;
        }
    }

    // ---- 動きの様子（遅れの記録） ----

    string? _lagShown;
    bool _lagReading;

    /// <summary>窓ごとの最近 15 秒の速さ（trace.jsonl の終わりを裏で読む）。変わったときだけ並べ直す。</summary>
    async void ShowLag()
    {
        if (_lagReading) return;
        _lagReading = true;
        List<LagLog.Entry> entries;
        try
        {
            entries = Live.Running && !Live.Bool(Live.Settings, "private", false)
                ? await Task.Run(LagLog.Recent) : [];
        }
        finally
        {
            _lagReading = false;
        }
        // 読んでいる間に停止・プライベートへ切り替わっても、前の記録を表示しない。
        if (!Live.Running || Live.Bool(Live.Settings, "private", false)) entries.Clear();
        var key = string.Join("\n", entries.Select(e => $"{e.App}|{e.Mode}|{e.Text}"));
        if (key != _lagShown)
        {
            _lagShown = key;
            // 行は作り直さず、前からある行の文字を書き換える（ポインターの下の部品を消さない）
            for (var i = 0; i < entries.Count; i++)
            {
                if (i < _lagRows.Count) _lagRows[i].Set(entries[i]);
                else
                {
                    var (row, set) = LagRow();
                    set(entries[i]);
                    _lagRows.Add((row, set));
                    LagList.Children.Add(row);
                }
            }
            while (_lagRows.Count > entries.Count)
            {
                LagList.Children.Remove(_lagRows[^1].Row);
                _lagRows.RemoveAt(_lagRows.Count - 1);
            }
        }
        LagEmpty.Text = !Live.Running ? "kasane が動いていません。"
            : Live.Bool(Live.Settings, "private", false) ? "プライベートの間は記録しないため、表示できません。"
            : "最近の記録はありません。翻訳中のウィンドウがあると、15 秒ごとに記録します。";
        LagEmpty.Visibility = entries.Count == 0 ? Visibility.Visible : Visibility.Collapsed;
    }

    readonly List<(FrameworkElement Row, Action<LagLog.Entry> Set)> _lagRows = [];

    static (FrameworkElement Row, Action<LagLog.Entry> Set) LagRow()
    {
        var row = new Grid { Padding = new Thickness(16, 8, 16, 8), RowSpacing = 2, ColumnSpacing = 16 };
        row.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
        row.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
        row.RowDefinitions.Add(new RowDefinition { Height = GridLength.Auto });
        row.RowDefinitions.Add(new RowDefinition { Height = GridLength.Auto });
        var app = new TextBlock
        {
            Foreground = Look.Brush("Text1Brush"),
            TextTrimming = TextTrimming.CharacterEllipsis,
        };
        row.Children.Add(app);
        var mode = new TextBlock
        {
            FontSize = 12.5,
            Foreground = Look.Brush("Text2Brush"),
            VerticalAlignment = VerticalAlignment.Center,
        };
        Grid.SetColumn(mode, 1);
        row.Children.Add(mode);
        var numbers = new TextBlock
        {
            FontSize = 12.5,
            Foreground = Look.Brush("Text2Brush"),
            TextWrapping = TextWrapping.Wrap,
        };
        Grid.SetRow(numbers, 1);
        Grid.SetColumnSpan(numbers, 2);
        row.Children.Add(numbers);
        return (row, e =>
        {
            app.Text = e.App;
            mode.Text = e.Mode switch { "low_latency" => "低遅延", "all_out" => "パフォーマンス優先", _ => "通常" };
            numbers.Text = e.Text;
        });
    }

    // ---- ログ ----

    void ShowLog()
    {
        try
        {
            using var stream = new FileStream(KasaneFiles.PathOf("kasane.log"), FileMode.Open, FileAccess.Read,
                FileShare.ReadWrite | FileShare.Delete);
            var start = Math.Max(0, stream.Length - 32 * 1024);
            stream.Seek(start, SeekOrigin.Begin);
            using var reader = new StreamReader(stream);
            var lines = reader.ReadToEnd().Split('\n').TakeLast(80);
            var text = string.Join("\n", lines).TrimEnd();
            OpenLog.IsEnabled = true;
            if (text != Log.Text)
            {
                Log.Text = text;
                LogScroll.UpdateLayout();
                LogScroll.ChangeView(null, LogScroll.ScrollableHeight, null, true);
            }
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            Log.Text = "kasane.log がまだありません。";
            OpenLog.IsEnabled = false;
        }
    }

    void OnOpenFolder(object sender, RoutedEventArgs e) => Launcher.Open(KasaneFiles.Dir);

    /// <summary>タブを開く（"kasane" kasane の動き・"panel" このパネルの見た目・配置）。--full-shots から使う。</summary>
    public void ShowPart(string part) => Part.SelectedItem = part switch { "panel" => PanelPartItem, "neo" when Prefs.Trials => NeoPartItem, _ => KasanePartItem };

    /// <summary>「kasane の動き」と「このパネルの見た目・配置」を切り替える（選んだ方は次に開いたときも同じ）。</summary>
    void OnPart(SelectorBar sender, SelectorBarSelectionChangedEventArgs args)
    {
        var part = sender.SelectedItem == NeoPartItem ? "neo" : sender.SelectedItem == PanelPartItem ? "panel" : "kasane";
        foreach (var (name, body) in new[] { ("kasane", KasanePart), ("panel", PanelPart), ("neo", NeoPart) })
            body.Visibility = part == name ? Visibility.Visible : Visibility.Collapsed;
        if (Prefs.DevPart != part) Prefs.DevPart = part;
    }

    void OnOpenLog(object sender, RoutedEventArgs e) => Launcher.Open(KasaneFiles.PathOf("kasane.log"));

    void OnClips(object sender, RoutedEventArgs e) => Launcher.Start("clips", "clips.log");
}
