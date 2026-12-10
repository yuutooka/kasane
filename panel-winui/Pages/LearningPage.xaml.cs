using Kasane.Panel.Services;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;

namespace Kasane.Panel.Pages;

public sealed partial class LearningPage : UserControl
{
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
        _ = new AppList("learn_exclude", NewApp, AddApp, Excluded, ExcludedEmpty);
        Live.Changed += Show;
        Loaded += (_, _) => _ = ShowUsage();
    }

    void Show()
    {
        var cap = Live.Num(Live.Settings["learn_cap_mb"]) ?? 2048;
        if (double.IsNaN(Cap.Value) || Math.Abs(Cap.Value - cap) > 0.5) Cap.Value = cap;
    }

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
