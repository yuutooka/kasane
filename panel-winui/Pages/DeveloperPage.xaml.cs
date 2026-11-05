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
    string _keys = "";
    readonly DispatcherTimer _logTimer = new() { Interval = TimeSpan.FromSeconds(2) };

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
        Live.Changed += ShowInfo;
        Live.Changed += ShowItems;

        _logTimer.Tick += (_, _) => ShowLog();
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
        }
        else
        {
            _logTimer.Stop();
        }
    }

    void ShowInfo()
    {
        var s = Live.Status;
        Pid.Text = s is null ? "—" : (Live.Long(s["pid"])?.ToString() ?? "—");
        var state = Live.Str(s, "state", "");
        var loading = Live.Str(s, "loading", "");
        var message = Live.Str(s, "message", "");
        State.Text = s is null ? "stopped"
            : string.Join("  ", new[] { state, loading.Length > 0 ? $"loading {loading}" : "", message }.Where(x => x.Length > 0));
        Exe.Text = Launcher.ExePath();
    }

    // ---- settings.json の表 ----

    void ShowItems()
    {
        var settings = Live.Settings;
        var keys = Schema.Known.Select(i => i.Key)
            .Concat(settings.Select(kv => kv.Key).Where(k => Schema.Find(k) is null).OrderBy(k => k, StringComparer.Ordinal))
            .ToList();
        var signature = string.Join(",", keys) + "|" + string.Join(",", settings.Select(kv => kv.Key));
        if (signature != _keys)
        {
            _keys = signature;
            _rows.Clear();
            Items.Children.Clear();
            foreach (var key in keys) Items.Children.Add(Row(key));
            Items.Restyle();
        }
        foreach (var show in _rows.Values) show();
    }

    FrameworkElement Row(string key)
    {
        var item = Schema.Find(key);
        var present = Live.Settings.ContainsKey(key);
        var grid = new Grid { Height = 48, Padding = new Thickness(16, 0, 12, 0), ColumnSpacing = 16 };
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
            Text = item is null ? "このパネルが知らない項目" : item.Where + (present ? "" : "　・既定"),
            FontSize = 12,
            VerticalAlignment = VerticalAlignment.Center,
            Foreground = Look.Brush("Text2Brush"),
            TextTrimming = TextTrimming.CharacterEllipsis,
        };
        Grid.SetColumn(where, 1);
        var (editor, show) = Editor(key, item);
        Grid.SetColumn(editor, 2);
        var reset = new Button { Content = "既定", IsEnabled = present, VerticalAlignment = VerticalAlignment.Center };
        reset.Click += (_, _) => Live.Set(key, null);
        Grid.SetColumn(reset, 3);
        grid.Children.Add(name);
        grid.Children.Add(where);
        grid.Children.Add(editor);
        grid.Children.Add(reset);
        _rows[key] = show;
        return grid;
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
                var box = new NumberBox { Width = 140, SpinButtonPlacementMode = NumberBoxSpinButtonPlacementMode.Compact };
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
                var box = new TextBox { Width = 260, PlaceholderText = "カンマで区切る" };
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
                var box = new TextBox { Width = 260 };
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
                var box = new TextBox { Width = 260, FontFamily = (Microsoft.UI.Xaml.Media.FontFamily)Application.Current.Resources["CodeFont"] };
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
        }
    }

    void OnOpenFolder(object sender, RoutedEventArgs e) => Launcher.Open(KasaneFiles.Dir);

    void OnOpenLog(object sender, RoutedEventArgs e) => Launcher.Open(KasaneFiles.PathOf("kasane.log"));

    void OnClips(object sender, RoutedEventArgs e) => Launcher.Start("clips", "clips.log");
}
