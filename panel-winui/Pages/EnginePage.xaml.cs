using Kasane.Panel.Controls;
using Kasane.Panel.Services;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;
using Microsoft.UI.Xaml.Automation;
using Ellipse = Microsoft.UI.Xaml.Shapes.Ellipse;
using Microsoft.UI.Xaml.Media.Imaging;

namespace Kasane.Panel.Pages;

public sealed partial class EnginePage : UserControl
{
    readonly Dictionary<string, (Button Pick, Grid Dot, TextBlock Status)> _online = [];

    readonly Dictionary<string, ModelRow> _models = [];

    public void Choose(string id)
    {
        var local = _models.ContainsKey(id);
        (local ? LocalTab : NetTab).IsChecked = true;
        if (Live.Syncing || _removing != null) return;
        _seenSet = Live.Str(Live.Settings, "engine", "deepl");
        var job = LocalEngines.Job is { Running: true } running ? running : null;
        if (job?.Engine == id) job.SwitchOnFinish = true;
        // 使えない行は見せるだけ。落とし終わったときの切り替えも、そのまま残す
        if (local && (LocalEngines.Of(id) != ModelState.Ready || LocalEngines.DriverBlocked(id) || LocalEngines.Job?.Engine == id))
        {
            _peek = id;
            Show();
            return;
        }
        // 落としている間に使う物を選んだら（今のエンジンを選び直したときも）、終わっても切り替えない
        if (job != null) job.SwitchOnFinish = false;
        _peek = null;
        _chosen = id;
        _sawLoading = false;
        _chosenMessage = Live.Str(Live.Status, "message", "");
        Live.Set("engine", id);
        Show();
    }

    /// <summary>いまの本体の状態と、パネルの見た目（選んでいる行・行の右の字・詳しい欄の状態）。確かめる用。</summary>
    public string Describe()
    {
        var status = Live.Status;
        var checkedId = _peek ?? _chosen ?? Live.Str(status, "engine", "なし");
        var notes = string.Join(" ", _online.Where(b => b.Value.Status.Text.Length > 0).Select(b => $"{b.Key}「{b.Value.Status.Text}」")
            .Concat(_models.Select(b => $"{b.Key}「{b.Value.StateText}」")));
        return $"本体: {Live.Str(status, "engine", "-")}・{Live.Str(status, "state", "-")}"
            + $"{(Live.Str(status, "loading", "") is { Length: > 0 } l ? $"・{l} を読み込み中" : "")}"
            + $"{(Live.Str(status, "message", "") is { Length: > 0 } m ? $"・知らせ「{m}」" : "")}"
            + $" ／ パネル: 選択 {checkedId}・行 {(notes.Length > 0 ? notes : "なし")}・欄「{DetailName.Text}」";
    }
    /// <summary>
    /// 選んだが、要る物が入っていないので、説明だけ見せているエンジン。設定は変えない（それまでのエンジンで訳し続ける）。
    /// </summary>
    string? _peek;
    /// <summary>パネルで選んだが、本体がまだ切り替えていないエンジン。</summary>
    string? _chosen;
    /// <summary>選んだエンジンを、本体が読み込み始めたのを見たか。</summary>
    bool _sawLoading;
    /// <summary>選んだときの本体の知らせ（それと違う失敗の知らせが来たら、選んだエンジンの失敗とみなす）。</summary>
    string _chosenMessage = "";
    Engine? _shownEngine;

    public EnginePage()
    {
        InitializeComponent();
        Bind.Toggle(ContextSwitch, "context", true);
        foreach (var engine in Engines.All.Where(e => e.UsesInternet))
        {
            var row = Row(engine);
            NetGroup.Children.Add(new Grid { Children = { row } });
        }
        foreach (var engine in Engines.All.Where(e => !e.UsesInternet).OrderByDescending(e => e.Id == LocalEngines.Fallback))
        {
            var row = new ModelRow(engine, () => Choose(engine.Id), (action, details) => Act(engine, action, details));
            LocalGroup.Children.Add(row);
            _models.Add(engine.Id, row);
        }
        LocalGroup.SizeChanged += (_, e) => Headings.Visibility = e.NewSize.Width < ModelRow.WideWidth
            ? Visibility.Collapsed : Visibility.Visible;
        Lead.Text = LocalLead;
        LocalTab.Checked += (_, _) => SetTab(true);
        NetTab.Checked += (_, _) => SetTab(false);
        LocalPane.PreviewKeyDown += ModelDialogs.BlockEnter;
        Live.Changed += Show;
        Look.Applied += ShowWell;
        Loaded += (_, _) => ShowWell();
        // API キーの有無は裏で確かめる（開くたびに確かめ直す。終わったら欄だけ書き直す）
        Loaded += (_, _) => Engines.RefreshVariables(DispatcherQueue, ShowKey);
        // ローカルのモデルの有無も同じ
        LocalEngines.Changed += OnModels;
        Loaded += (_, _) => LocalEngines.Refresh(DispatcherQueue);

        // 深い青: 覗き窓の奥が、ポインターに合わせて少しずれる（奥の水ほど大きく。いつも動く物ではない）
        // （TranslationTransition は使わない: 暗黙のアニメーションはスクロールと重なると WinUI が落ちる。Fade.cs）
        WellWater.RenderTransform = _waterShift;
        WellGrid.RenderTransform = _gridShift;
        Detail.PointerMoved += OnDetailPointer;
        // 奥の水と格子は欄より少し大きい（ずらしても端が見えない）ので、欄の形で切り取る
        Detail.SizeChanged += (_, e) => Detail.Clip = new Microsoft.UI.Xaml.Media.RectangleGeometry
        {
            Rect = new Windows.Foundation.Rect(0, 0, e.NewSize.Width, e.NewSize.Height),
        };
        Detail.PointerExited += (_, _) =>
        {
            _waterShift.X = _waterShift.Y = 0;
            _gridShift.X = _gridShift.Y = 0;
        };
    }

    // ネット側も、選ぼうとしている行と本体が実際に使っている行を分ける。
    Button Row(Engine engine)
    {
        var content = new Grid { ColumnSpacing = 12 };
        content.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(20) });
        content.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
        content.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(100) });
        content.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
        var dot = new Grid
        {
            Width = 20, Height = 20, Visibility = Visibility.Collapsed,
            Children =
            {
                new Ellipse { Fill = Look.Brush("AccentBrush") },
                new Ellipse { Fill = Look.Brush("AccentInkBrush"), Width = 8, Height = 8 },
            },
        };
        content.Children.Add(dot);
        var (name, spoken) = Fresh.Beside(
            new TextBlock { Text = engine.Name, VerticalAlignment = VerticalAlignment.Center }, "engine." + engine.Id);
        Grid.SetColumn(name, 1);
        content.Children.Add(name);
        var note = new TextBlock { FontSize = 12, VerticalAlignment = VerticalAlignment.Center,
            Foreground = Look.Brush("Text2Brush"), HorizontalAlignment = HorizontalAlignment.Right };
        Grid.SetColumn(note, 2);
        content.Children.Add(note);
        var speed = new TextBlock { Text = engine.Speed, FontSize = 12, VerticalAlignment = VerticalAlignment.Center,
            Foreground = Look.Brush("Text2Brush") };
        Grid.SetColumn(speed, 3);
        content.Children.Add(speed);
        content.SizeChanged += (_, e) => speed.Visibility = e.NewSize.Width < 420 ? Visibility.Collapsed : Visibility.Visible;
        var row = new Button
        {
            Height = 40, Padding = new Thickness(16, 0, 16, 0), HorizontalAlignment = HorizontalAlignment.Stretch,
            HorizontalContentAlignment = HorizontalAlignment.Stretch, Content = content,
        };
        AutomationProperties.SetName(row, spoken);
        row.Click += (_, _) => Choose(engine.Id);
        _online.Add(engine.Id, (row, dot, note));
        return row;
    }

    void SetTab(bool local)
    {
        LocalPane.Visibility = local ? Visibility.Visible : Visibility.Collapsed;
        NetPane.Visibility = local ? Visibility.Collapsed : Visibility.Visible;
        Lead.Text = local ? LocalLead : NetLead;
        Show();
    }

    const string LocalLead = "ローカル翻訳では、文章を外部に送信しません。";
    const string NetLead = "翻訳する文章をインターネット経由で送信します。";
    double _leadWidth;

    /// <summary>
    /// タブの説明の場所: タブの右に 1 行で入る幅なら右、入らなければタブの下（折り返す）。長い方の説明で決めるので、
    /// タブを替えても場所は変わらない。
    /// </summary>
    void OnTabRow(object sender, SizeChangedEventArgs e)
    {
        if (_leadWidth == 0)
        {
            foreach (var text in new[] { LocalLead, NetLead })
            {
                var one = new TextBlock { Text = text, FontSize = Lead.FontSize };
                one.Measure(new Windows.Foundation.Size(double.PositiveInfinity, double.PositiveInfinity));
                _leadWidth = Math.Max(_leadWidth, one.DesiredSize.Width);
            }
        }
        // タブの字から線まで 32（タブの余白 12 を含む）、線から説明まで 12。タブどうしの間（24）より広く取り、線は説明の側に寄せる
        var beside = e.NewSize.Width >= Tabs.ActualWidth + 33 + _leadWidth;
        Grid.SetRow(LeadLine, beside ? 0 : 1);
        Grid.SetColumn(LeadLine, beside ? 1 : 0);
        Grid.SetColumnSpan(LeadLine, beside ? 1 : 2);
        LeadLine.Margin = beside ? new Thickness(20, 0, 0, 0) : new Thickness(12, 8, 0, 0);
        LeadLine.BorderThickness = new Thickness(beside ? 1 : 0, 0, 0, 0);
        LeadLine.Padding = new Thickness(beside ? 12 : 0, 0, 0, 0);
    }

    void OnModels()
    {
        if (_peek is { } id && LocalEngines.Of(id) == ModelState.Ready && !LocalEngines.DriverBlocked(id) && LocalEngines.Job?.Engine != id)
            _peek = null;
        Show();
    }

    void Show()
    {
        var status = Live.Status;
        var running = status is not null;
        var engine = Live.Str(status, "engine", Live.Str(Live.Settings, "engine", "deepl"));
        var loading = Live.Str(status, "loading", "");
        var state = Live.Str(status, "state", "");
        var message = Live.Str(status, "message", "");
        // 選んだエンジンに本体が切り替え終わったら（または、それを読み込んで失敗したら）、本体に合わせる。
        // 前からの失敗の知らせ（選ぶ前と同じ物）では戻さない
        if (_chosen is not null)
        {
            if (loading == _chosen) _sawLoading = true;
            var failed = running && loading.Length == 0 && state == "error" && (_sawLoading || message != _chosenMessage);
            if (!running || _chosen == engine || failed) _chosen = null;
        }
        // 設定のエンジンが、この頁の外で替わった: 落とし終わって替わったのなら、行で選んだときと同じに見せる。ほかで（neo などで）
        // 選んだのなら、説明だけの物を引っ込める
        var set = Live.Str(Live.Settings, "engine", "deepl");
        if (_peek is not null && set != _seenSet)
        {
            if (_peek == set && running) (_chosen, _sawLoading, _chosenMessage) = (set, false, message);
            _peek = null;
        }
        _seenSet = set;
        var shown = _peek ?? _chosen ?? (running ? engine : Live.Str(Live.Settings, "engine", "deepl"));
        var now = running && state != "error" ? Live.Str(status, "engine", "") : null;
        foreach (var (id, row) in _models)
        {
            var viewed = id == shown;
            var current = id == now;
            var statusText = current ? "使用中" : loading == id ? "読み込み中…"
                : id == _chosen ? "切り替え待ち" : !running && id == set ? "次回の起動時に使用" : "";
            var line = Line(id, viewed, statusText);
            // エンジン一式がまだ揃わない段階でも、先に置いたモデルや中断した分を片付けられる。
            if (viewed && _removing == null && LocalEngines.Job is not { Running: true }
                && line.Action != ModelAction.Remove && LocalEngines.Of(id) != ModelState.Unknown)
            {
                line = line with
                {
                    CanRemove = LocalEngines.Removable(id).Length > 0,
                    CanForget = line.CanForget || LocalEngines.Pending(id).Any(part => LocalEngines.Begun(part) > 0),
                };
            }
            row.Show(line, current && line.Status == statusText, viewed);
        }
        if (LocalTab.IsChecked == true) return;

        foreach (var (id, (pick, dot, note)) in _online)
        {
            var current = id == now;
            var text = current ? "使用中" : loading == id ? "読み込み中…"
                : id == _chosen ? "切り替え待ち" : !running && id == set ? "次回の起動時に使用" : "";
            dot.Visibility = current ? Visibility.Visible : Visibility.Collapsed;
            pick.Background = Look.Brush(id == shown ? "RowSelectedBrush" : "ListBrush");
            pick.BorderBrush = Look.Brush(id == shown ? "AccentBrush" : "RowBorderBrush");
            note.Text = text;
            AutomationProperties.SetItemStatus(pick, text);
        }

        var e = Engines.All.FirstOrDefault(x => x.UsesInternet && x.Id == shown) ?? Engines.All[0];
        _shownEngine = e;
        DetailName.Text = e.Name;
        DetailText.Text = e.Description;
        DetailNote.Text = running && state == "error" && message.Length > 0 && _chosen is null && e.Id != engine
            ? $"切り替えられませんでした：{message}"
            : e.Caution ?? "";
        FactSend.Text = e.UsesInternet ? "あり" : "なし";
        FactNeeds.Text = e.Needs;
        FactKeyLine.Visibility = e.KeyVariables.Length > 0 ? Visibility.Visible : Visibility.Collapsed;
        ShowKey();
    }

    string? _seenSet;
    string? _removing;
    bool _dialogOpen;
    internal bool DialogOpen => _dialogOpen;
    internal event Action? DialogClosed;

    ModelLine Line(string id, bool viewed, string use)
    {
        var job = LocalEngines.Job;
        var mine = job?.Engine == id ? job : null;
        var state = LocalEngines.Of(id);
        if (_removing == id) return new("削除中…");
        if (mine is { Running: true })
        {
            var p = mine.Progress;
            if (mine.Stop.IsCancellationRequested) return new("停止中", Action: ModelAction.Pause, Disabled: true);
            if (p.Total == 0) return new("接続中", Action: ModelAction.Pause);
            var fraction = (double)p.Done / p.Total;
            if (p.Checking) return new("ファイルを確認中", Action: ModelAction.Pause, Fraction: fraction);
            return new($"ダウンロード中  {Math.Floor(100 * fraction)}%", mine.Estimate ?? $"{LocalModels.Bytes(p.Done)} / {LocalModels.Bytes(p.Total)}",
                ModelAction.Pause, Fraction: fraction);
        }
        if (state == ModelState.Unknown) return new("確認中…");
        if (state == ModelState.Unsupported)
            return new("この PC では使えません", "AMD XDNA2 が必要", viewed ? ModelAction.Details : ModelAction.None,
                viewed ? "AMD Ryzen AI 300 シリーズなどの XDNA2 対応 NPU が必要です。" : null);
        if (LocalEngines.DriverBlocked(id))
            return new("ドライバーの更新が必要", "NPU 32.0.203.311 以降", viewed ? ModelAction.Details : ModelAction.None,
                viewed ? $"NPU ドライバーを 32.0.203.311 以降に更新してください。現在のバージョンは {LocalEngines.OldDriver} です。" : null,
                Warning: viewed);
        if (state == ModelState.Ready && mine == null)
        {
            if (id == LocalEngines.Fallback) return new(use.Length > 0 ? use : "同梱");
            var remove = viewed && LocalEngines.Removable(id).Length > 0 && job is not { Running: true };
            return new(use.Length > 0 ? use : "使えます", id == "local-npu" && LocalEngines.Of("local") == ModelState.Ready
                ? "高速と共用" : "", remove ? ModelAction.Remove : ModelAction.None);
        }

        var parts = LocalEngines.Pending(id);
        var size = parts.Sum(p => p.Size);
        var begun = parts.Sum(LocalEngines.Begun);
        var left = size > begun ? LocalModels.Bytes(size - begun) : "0 MB";
        if (job is { Running: true })
        {
            if (parts.All(p => job.Parts.Contains(p))) return new("完了後に使えます", $"{ModelRow.Short(job.Engine)}と共用");
            return new($"{left} が必要", "ほかをダウンロード中", viewed ? ModelAction.Download : ModelAction.None, Disabled: true);
        }
        if (mine?.Why is { } why)
            return new(ShortReason(why), "", viewed ? begun > 0 ? ModelAction.Resume : ModelAction.Retry : ModelAction.None,
                viewed ? why : null, Warning: true);
        if (begun > 0 || mine != null)
            return new($"中断  残り {left}", "", viewed ? ModelAction.Resume : ModelAction.None, CanForget: viewed);
        var extras = LocalEngines.Extras(id);
        var note = extras.Length > 0 && LocalEngines.OldDriver == null
            ? $"下訳込みで {LocalModels.Bytes(size + extras.Sum(p => p.Size - LocalEngines.Begun(p)))}"
            : id == "local-npu" ? "高速と共用" : "";
        return new($"{left} が必要", note, viewed ? ModelAction.Download : ModelAction.None);
    }

    static string ShortReason(string reason) =>
        reason.Contains("空き容量") ? "空き容量が不足しています" :
        reason.Contains("つながり") || reason.Contains("切れました") ? "配布元に接続できません" :
        reason.Contains("見つかりません") ? "ファイルが見つかりません" :
        reason.Contains("一致しません") ? "ファイルが一致しません" :
        reason.Contains("混み合") ? "配布元が混み合っています" :
        reason.Contains("別のパネル") ? "別のパネルで進行中" : "ダウンロードに失敗";

    async void Act(Engine e, ModelAction action, string? details)
    {
        if (_dialogOpen || _removing != null) return;
        if (action == ModelAction.Pause)
        {
            if (LocalEngines.Job?.Engine == e.Id) LocalEngines.Pause();
            Show();
            return;
        }
        _dialogOpen = true;
        try
        {
            if (action == ModelAction.Details)
            {
                await ModelDialogs.Info(XamlRoot, e.Name, details!);
                LocalEngines.Refresh(DispatcherQueue);
                return;
            }
            if (LocalEngines.Job is { Running: true }) return;
            if (action == ModelAction.Manage)
            {
                action = await ModelDialogs.Manage(XamlRoot, e, details, LocalEngines.Removable(e.Id).Length > 0,
                    LocalEngines.Pending(e.Id).Any(p => LocalEngines.Begun(p) > 0)
                        || LocalEngines.Job is { Running: false, Why: null } paused && paused.Engine == e.Id);
                if (action == ModelAction.None) return;
            }
            if (action is ModelAction.Remove or ModelAction.Forget)
            {
                var partial = action == ModelAction.Forget;
                var items = partial ? LocalEngines.Pending(e.Id) : LocalEngines.Removable(e.Id);
                if (await ModelDialogs.Remove(XamlRoot, e, items, partial) is not { } parts) return;
                _removing = e.Id;
                Show();
                if (await LocalEngines.Remove(parts, partial) is { } why)
                    await ModelDialogs.Info(XamlRoot, "削除できませんでした", why);
                return;
            }
            if (action is not (ModelAction.Download or ModelAction.Resume or ModelAction.Retry)) return;
            var needs = LocalEngines.Pending(e.Id);
            var extras = LocalEngines.OldDriver == null ? LocalEngines.Extras(e.Id).Except(needs).ToArray() : [];
            if (await ModelDialogs.Download(XamlRoot, e, needs, extras, action == ModelAction.Resume) is { } chosen)
                LocalEngines.Start(DispatcherQueue, e.Id, chosen);
        }
        finally
        {
            _dialogOpen = false;
            _removing = null;
            DialogClosed?.Invoke();
            Show();
        }
    }

    void OnNeedsRoom(object sender, SizeChangedEventArgs e) => FactNeedsText.Opacity = e.NewSize.Width < 110 ? 0 : 1;

    /// <summary>
    /// API キーを入れる。値は Windows の資格情報マネージャー（kasane:&lt;名前&gt;）に書き、画面にもファイルにも残さない。
    /// 環境変数には書かない（DEEPL_API_KEY のような名前はほかの道具と共用のことがある）。本体は資格情報マネージャーを
    /// 環境変数より先に、エンジンを作るたびに読むので、起動し直さずに使える。入れたら、そのエンジンを選んで本体に読み直させる。
    /// 空の欄は変えない（入っている値を消すことはしない）。
    /// </summary>
    async void OnEnterKeys(object sender, RoutedEventArgs args)
    {
        if (_shownEngine is not { KeyVariables.Length: > 0 } e) return;
        var fields = new List<(string Name, Func<string> Value)>();
        var stack = new StackPanel { Spacing = 12, MinWidth = 380 };
        stack.Children.Add(new TextBlock
        {
            Text = "Windows の資格情報マネージャーに保存します（この PC のこのユーザーだけが読めます）。同じ名前の環境変数より、こちらが優先されます。"
                + "設定済みの項目は、変えるときだけ入力してください。",
            TextWrapping = TextWrapping.Wrap,
            Foreground = Look.Brush("Text2Brush"),
        });
        foreach (var name in e.KeyVariables)
        {
            var present = Engines.Present(name) == true;
            var hint = present ? "設定済み（変えるときだけ入力）" : "";
            // リージョン（japaneast など）は秘密ではないので、見える欄にする
            if (name.EndsWith("_REGION", StringComparison.Ordinal))
            {
                var box = new TextBox { Header = name, PlaceholderText = present ? hint : "例: japaneast" };
                fields.Add((name, () => box.Text.Trim()));
                stack.Children.Add(box);
            }
            else
            {
                var box = new PasswordBox { Header = name, PlaceholderText = hint };
                fields.Add((name, () => box.Password.Trim()));
                stack.Children.Add(box);
            }
        }
        var dialog = new ContentDialog
        {
            XamlRoot = XamlRoot,
            RequestedTheme = Look.Theme,
            Title = $"{e.Name} の API キー",
            Content = stack,
            PrimaryButtonText = "保存",
            CloseButtonText = "キャンセル",
            // Enter では保存しない: 開いた窓が前に出て、ほかの窓へ打っていた字と Enter が欄に入り、鍵が書き換わった
            // （2026-11-27、試しのとき）。保存は「保存」を押したときだけ
            DefaultButton = ContentDialogButton.None,
        };
        if (await dialog.ShowAsync() != ContentDialogResult.Primary) return;
        var values = fields.Select(f => (f.Name, Value: f.Value())).Where(f => f.Value.Length > 0).ToArray();
        if (values.Length == 0) return;
        FactKey.Text = "保存中…";
        FactKeyWhere.Text = "";
        try
        {
            await Task.Run(() =>
            {
                foreach (var (name, value) in values) Credentials.Write(name, value);
            });
        }
        catch (Exception ex)
        {
            // 書けなかったら、エンジンは切り替えない（値は出さない。理由だけ）
            FactKey.Text = "保存できませんでした";
            FactKeyWhere.Text = "";
            ToolTipService.SetToolTip(FactKeyText, ex.Message);
            return;
        }
        Engines.RefreshVariables(DispatcherQueue, ShowKey);
        // 入れたエンジンを使う。同じエンジンのままでも、本体に作り直させる（前の鍵・鍵の無い状態のままにしない）
        Live.Set("engine", e.Id);
        Live.Send("reload_engine");
    }

    /// <summary>
    /// API キーの有無と、本体が読む所（裏で確かめた物。まだなら「確認中」）。読む所は小さく添え、詳しくはツールチップに出す。
    /// </summary>
    void ShowKey()
    {
        if (_shownEngine is not { } e) return;
        var found = e.KeyVariables.Select(Engines.Where).ToArray();
        if (found.Any(k => k is null))
        {
            FactKey.Text = "確認中…";
            FactKeyWhere.Text = "";
            return;
        }
        var ok = found.All(k => k != KeySource.None);
        FactKey.Text = ok ? "設定済み" : "未設定";
        var places = found.Where(k => k != KeySource.None).Select(k => k!.Value).Distinct().Select(Place).ToArray();
        FactKeyWhere.Text = ok ? $"（{string.Join("・", places)}）" : "";
        ToolTipService.SetToolTip(FactKeyText, string.Join("\n", e.KeyVariables.Zip(found, (name, k) => k switch
        {
            KeySource.Credential => $"{name}: 資格情報マネージャーの {Credentials.Target(name)}",
            KeySource.Environment => $"{name}: 環境変数",
            _ => $"{name}: なし",
        }).Append("両方にあるときは、資格情報マネージャーの物を使います。")));
    }

    static string Place(KeySource source) => source == KeySource.Credential ? "資格情報マネージャー" : "環境変数";

    void ShowWell()
    {
        var deep = Look.Style == LookStyle.Deep;
        Well.Visibility = deep ? Visibility.Visible : Visibility.Collapsed;
        Detail.CornerRadius = new CornerRadius(Look.Radius);
        if (deep && WellWater.Source is null)
        {
            WellWater.Source = Asset("deep.png");
            WellGrid.Source = Asset("grid.png");
        }
    }

    static BitmapImage? Asset(string name)
    {
        var path = Path.Combine(AppContext.BaseDirectory, "Assets", name);
        return File.Exists(path) ? new BitmapImage(new Uri(path)) : null;
    }

    readonly Microsoft.UI.Xaml.Media.TranslateTransform _waterShift = new(), _gridShift = new();

    void OnDetailPointer(object sender, PointerRoutedEventArgs e)
    {
        if (Look.Style != LookStyle.Deep || Detail.ActualWidth <= 0) return;
        var p = e.GetCurrentPoint(Detail).Position;
        var nx = (float)(p.X / Detail.ActualWidth - 0.5);
        var ny = (float)(p.Y / Detail.ActualHeight - 0.5);
        _waterShift.X = -nx * 18;
        _waterShift.Y = -ny * 10;
        _gridShift.X = -nx * 6;
        _gridShift.Y = -ny * 4;
    }
}
