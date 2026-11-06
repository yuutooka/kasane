using System.Text.Json.Nodes;
using Kasane.Panel.Services;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;

namespace Kasane.Panel.Pages;

public sealed partial class LearningPage : UserControl
{
    string _shownList = "";

    public LearningPage()
    {
        InitializeComponent();
        Bind.Toggle(Learn, "learn", false);
        Bind.Toggle(Chat, "learn_chat", false);
        Bind.Toggle(W1Collect, "w1_collect", false);
        // 保存しないときは、上限とチャットの行は効かないので、隠さずに無効にする
        void Enable() => CapRow.IsEnabled = ChatRow.IsEnabled = Learn.IsOn;
        Learn.Toggled += (_, _) => Enable();
        Loaded += (_, _) => Enable();
        Cap.ValueChanged += (_, e) =>
        {
            if (Live.Syncing || double.IsNaN(e.NewValue)) return;
            Live.Set("learn_cap_mb", (long)Math.Max(64, Math.Round(e.NewValue)));
        };
        NewApp.KeyDown += (_, e) =>
        {
            if (e.Key == Windows.System.VirtualKey.Enter) OnAddApp(this, new RoutedEventArgs());
        };
        Live.Changed += Show;
        Loaded += (_, _) => _ = ShowUsage();
    }

    List<string> Names() =>
        (Live.Settings["learn_exclude"] as JsonArray)?
            .Select(x => x is JsonValue v && v.TryGetValue<string>(out var s) ? s.ToLowerInvariant() : "")
            .Where(s => s.Length > 0).Distinct().ToList() ?? [];

    void Show()
    {
        var cap = Live.Num(Live.Settings["learn_cap_mb"]) ?? 2048;
        if (double.IsNaN(Cap.Value) || Math.Abs(Cap.Value - cap) > 0.5) Cap.Value = cap;

        var names = Names();
        var key = string.Join("\n", names);
        if (key == _shownList) return;
        _shownList = key;
        Excluded.Children.Clear();
        foreach (var name in names)
        {
            var row = new Grid { Height = 40, Padding = new Thickness(16, 0, 8, 0) };
            row.Children.Add(new TextBlock { Text = name, VerticalAlignment = VerticalAlignment.Center });
            var remove = new Button
            {
                Content = new FontIcon { Glyph = "", FontSize = 12 },
                HorizontalAlignment = HorizontalAlignment.Right,
                VerticalAlignment = VerticalAlignment.Center,
                Padding = new Thickness(8, 6, 8, 6),
                Background = new Microsoft.UI.Xaml.Media.SolidColorBrush(Microsoft.UI.Colors.Transparent),
                BorderThickness = new Thickness(0),
            };
            ToolTipService.SetToolTip(remove, "削除");
            remove.Click += (_, _) => Save(Names().Where(n => n != name));
            row.Children.Add(remove);
            Excluded.Children.Add(row);
        }
        ExcludedEmpty.Visibility = names.Count == 0 ? Visibility.Visible : Visibility.Collapsed;
    }

    void OnAddApp(object sender, RoutedEventArgs e)
    {
        var name = NewApp.Text.Trim().ToLowerInvariant();
        if (name.Length == 0) return;
        Save(Names().Append(name));
        NewApp.Text = "";
    }

    static void Save(IEnumerable<string> names) =>
        Live.Set("learn_exclude", new JsonArray(names.Distinct().Select(n => (JsonNode)n).ToArray()));

    /// <summary>学習データの量（大きさだけ数える。中身は読まない）。</summary>
    async Task ShowUsage()
    {
        var dir = KasaneFiles.PathOf("learn");
        var bytes = await Task.Run(() =>
        {
            try
            {
                return Directory.Exists(dir)
                    ? new DirectoryInfo(dir).EnumerateFiles("*", SearchOption.AllDirectories).Sum(f => f.Length)
                    : 0L;
            }
            catch (Exception e) when (e is IOException or UnauthorizedAccessException)
            {
                return 0L;
            }
        });
        Usage.Text = $"使用中 {bytes / 1024.0 / 1024.0:N0} MB";
    }

    void OnOpenFolder(object sender, RoutedEventArgs e)
    {
        var dir = KasaneFiles.PathOf("learn");
        Launcher.Open(Directory.Exists(dir) ? dir : KasaneFiles.Dir);
    }

    void OnOpenW1Folder(object sender, RoutedEventArgs e)
    {
        var dir = KasaneFiles.PathOf("w1data");
        Launcher.Open(Directory.Exists(dir) ? dir : KasaneFiles.Dir);
    }
}
