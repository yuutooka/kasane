using Kasane.Panel.Services;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;

namespace Kasane.Panel.Pages;

public sealed partial class HomePage : UserControl
{
    public HomePage()
    {
        InitializeComponent();
        Bind.Choice(Mode, "mode", Engines.Modes.Select(m => m.Id).ToArray(), "always");
        Bind.Toggle(Private, "private", false);
        Bind.Toggle(Follow, "follow", false);
        // このウィンドウのスタイルとモード（選んだものは panel-winui.json に残る）
        foreach (var (_, label) in Look.Styles) StyleChoice.Items.Add(label);
        foreach (var (_, label) in Look.Modes) ModeChoice.Items.Add(label);
        void ShowLook()
        {
            StyleChoice.SelectedIndex = Array.FindIndex(Look.Styles, c => c.Style == Look.Style);
            ModeChoice.SelectedIndex = Array.FindIndex(Look.Modes, c => c.Mode == Look.Mode);
        }
        ShowLook();
        Look.Applied += ShowLook;
        StyleChoice.SelectionChanged += (_, _) =>
        {
            var i = StyleChoice.SelectedIndex;
            if (i >= 0 && Look.Styles[i].Style != Look.Style) Look.Set(Look.Styles[i].Style);
        };
        ModeChoice.SelectionChanged += (_, _) =>
        {
            var i = ModeChoice.SelectedIndex;
            if (i >= 0 && Look.Modes[i].Mode != Look.Mode) Look.Set(Look.Modes[i].Mode);
        };
        BounceSwitch.IsOn = Prefs.Bounce;
        BounceSwitch.Toggled += (_, _) => Prefs.Bounce = BounceSwitch.IsOn;
        foreach (var button in new[] { Refresh, Retranslate, ClearMemory }) Bounce.Attach(button, button);
        SizeChanged += (_, e) => Arrange(e.NewSize.Width);
        // 起動の様子（Starter）は、Live.Changed を先に受ける（この順に足す）
        Starter.Changed += failed =>
        {
            Show();
            StartChanged?.Invoke(failed);
        };
        Live.Changed += Show;
    }

    /// <summary>頁の余白は、頁が狭いときだけ詰める（ほかの頁は MainWindow.FitPagePadding）。</summary>
    void Arrange(double width)
    {
        if (width <= 0) return;
        var small = width < 600;
        double left = small ? 16 : 36, right = small ? 16 : 40;
        Head.Padding = new Thickness(left, small ? 10 : 14, right, small ? 10 : 12);
        StateArea.Padding = new Thickness(left, 0, right, 0);
        Rows.Padding = new Thickness(left, 4, right, small ? 32 : 40);
    }

    string? _windowsKey;

    void Show()
    {
        var status = Live.Status;
        var running = status is not null;
        var engine = Live.Str(status, "engine", Live.Str(Live.Settings, "engine", "deepl"));
        var loading = Live.Str(status, "loading", "");
        var windows = (status?["windows"] as System.Text.Json.Nodes.JsonArray)?
            .Select(w => w?.GetValue<string>() ?? "").Where(w => w.Length > 0).ToList() ?? [];
        // 2 行目は今の様子（失敗や読み込みの知らせがあれば、そちらを先に）。次にすることは、空の一覧に出す（読み込み中も消えない）
        StateTitle.Text = Starting ? "起動中" : !running ? "停止中" : windows.Count > 0 ? "翻訳中" : "実行中";
        StateDetail.Text = Starter.Failed ?? (Starting ? "起動しています…" : !running ? "起動すると、画面の英語に訳を重ねられます。"
            : loading.Length > 0 ? $"{Engines.Label(loading)} を読み込んでいます。それまでは {Engines.Label(engine)} で訳します。"
            : windows.Count > 0 ? $"{windows.Count} 個のウィンドウに訳を重ねています。"
            : "動いています。まだ何も訳していません。");
        EngineName.Text = Engines.Label(engine);
        // 窓の取り込みか OCR が使えないウィンドウの知らせ（本体の read_notes。代わりに UI オートメーションで読む・読めない）
        var notes = (status?["read_notes"] as System.Text.Json.Nodes.JsonArray)?
            .Select(n => n?.GetValue<string>() ?? "").Where(n => n.Length > 0).ToList() ?? [];
        if (running && notes.Count > 0) StateDetail.Text += "　" + notes[0];
        // 狭い窓では 1 行に収まらず切れるので、起動の失敗などの理由も全文を出せるようにする
        ToolTipService.SetToolTip(StateDetail, notes.Count > 0 ? string.Join("\n", notes) : Starter.Failed);
        ShowStart(Starting ? "起動中…" : running ? "停止" : "起動", running || Starting);

        // 一覧は変わったときだけ入れ替える（毎回入れ替えると、設定を変えるたびに一覧を作り直す）
        var windowsKey = string.Join("\n", windows);
        if (windowsKey != _windowsKey)
        {
            _windowsKey = windowsKey;
            WindowList.ItemsSource = windows;
        }
        WindowEmpty.Visibility = windows.Count == 0 ? Visibility.Visible : Visibility.Collapsed;
        WindowEmpty.Text = running
            ? "訳したいウィンドウにカーソルを置いて、Ctrl+Alt+T。"
            : "起動したら、訳したいウィンドウにカーソルを置いて、Ctrl+Alt+T。";
        var memory = Live.Long(status?["tm"]) ?? 0;
        MemoryCount.Text = memory.ToString("N0");
        ClearQuestion.Text = $"翻訳メモリの {memory:N0} 件を消去して、表示中の訳文を作り直します。元に戻すことはできません。";
        // 止まると押せなくなるボタンに入力の焦点があると、焦点が下の部品へ飛んで頁が動くので、先に起動のボタンへ移す
        var requests = new[] { Refresh, Retranslate, ClearMemory };
        if (!running && requests.Any(button => button.FocusState != FocusState.Unfocused))
            StartStop.Focus(FocusState.Programmatic);
        foreach (var button in requests) button.IsEnabled = running;
    }

    void OnStartStop(object sender, RoutedEventArgs e)
    {
        if (Starting) return;
        if (Live.Running) Starter.Stop();
        else Starter.Start();
    }

    /// <summary>起動を頼んで、動き出すのを待っているか（動き出した直後も含む）。</summary>
    public bool Starting => Starter.Starting || _previewStarting;

    /// <summary>起動を待っている見た目だけを出す（確かめる用の --starting。本体は起動しない）。</summary>
    public void PreviewStarting()
    {
        _previewStarting = true;
        Show();
        StartChanged?.Invoke(false);
    }

    bool _previewStarting;

    /// <summary>起動の様子が変わった（頼んだ・失敗した）。failed は、理由を見せるべき失敗。左下の状態が使う。</summary>
    public event Action<bool>? StartChanged;

    void OnRefresh(object sender, RoutedEventArgs e) => Live.Send("refresh");

    void OnRetranslate(object sender, RoutedEventArgs e) => Live.Send("retranslate");

    void OnClearMemory(object sender, RoutedEventArgs e)
    {
        Live.Send("clear_tm");
        ClearFlyout.Hide();
    }

    void OnClearCancel(object sender, RoutedEventArgs e) => ClearFlyout.Hide();
}
