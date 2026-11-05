using Kasane.Panel.Services;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;

namespace Kasane.Panel.Pages;

public sealed partial class HomePage : UserControl
{
    /// <summary>起動を頼んでから、本体が動き出すまでの知らせ（失敗したときの理由）。</summary>
    string? _launchNote;

    public HomePage()
    {
        InitializeComponent();
        Bind.Choice(Mode, "mode", Engines.Modes.Select(m => m.Id).ToArray(), "replace");
        foreach (var (_, label) in Look.Choices) LookChoice.Items.Add(label);
        LookChoice.SelectedIndex = Array.FindIndex(Look.Choices, c => c.Kind == Look.Chosen);
        LookChoice.SelectionChanged += (_, _) =>
        {
            if (LookChoice.SelectedIndex >= 0) Look.Set(Look.Choices[LookChoice.SelectedIndex].Kind);
        };
        Live.Changed += Show;
    }

    void Show()
    {
        var status = Live.Status;
        var running = status is not null;
        var engine = Live.Str(status, "engine", Live.Str(Live.Settings, "engine", "deepl"));
        var loading = Live.Str(status, "loading", "");
        if (running) _launchNote = null;

        StateTitle.Text = running ? "実行中" : "停止中";
        StateDetail.Text = _launchNote ?? (running
            ? (loading.Length > 0
                ? $"{Engines.Label(loading)} を読み込んでいます。その間は {Engines.Label(engine)} で翻訳します。"
                : $"翻訳エンジン：{Engines.Label(engine)}")
            : "kasane は動いていません。");
        StartStop.Content = running ? "停止" : "起動";

        var windows = (status?["windows"] as System.Text.Json.Nodes.JsonArray)?
            .Select(w => w?.GetValue<string>() ?? "").Where(w => w.Length > 0).ToList() ?? [];
        WindowList.ItemsSource = windows;
        WindowEmpty.Visibility = windows.Count == 0 ? Visibility.Visible : Visibility.Collapsed;
        WindowEmpty.Text = running
            ? "翻訳したいウィンドウにカーソルを置いて、Ctrl+Alt+T を押してください。"
            : "kasane を起動すると、翻訳中のウィンドウがここに表示されます。";
        WindowCount.Text = windows.Count.ToString();
        var memory = Live.Long(status?["tm"]) ?? 0;
        MemoryCount.Text = memory.ToString("N0");
        ClearQuestion.Text = $"翻訳メモリの {memory:N0} 件を消去して、表示中の訳文を作り直します。元に戻すことはできません。";
        // 止まると押せなくなるボタンに入力の焦点があると、焦点が下の部品へ飛んで頁が動くので、先に起動のボタンへ移す
        if (!running && (Refresh.FocusState != FocusState.Unfocused || ClearMemory.FocusState != FocusState.Unfocused))
            StartStop.Focus(FocusState.Programmatic);
        Refresh.IsEnabled = running;
        ClearMemory.IsEnabled = running;
    }

    void OnStartStop(object sender, RoutedEventArgs e)
    {
        if (Live.Running)
        {
            KasaneFiles.Send("quit");
            return;
        }
        _launchNote = Launcher.Start() ?? "起動しています…";
        Show();
    }

    void OnRefresh(object sender, RoutedEventArgs e) => KasaneFiles.Send("refresh");

    void OnClearMemory(object sender, RoutedEventArgs e)
    {
        KasaneFiles.Send("clear_tm");
        ClearFlyout.Hide();
    }

    void OnClearCancel(object sender, RoutedEventArgs e) => ClearFlyout.Hide();
}
