using Kasane.Panel.Controls;
using Kasane.Panel.Services;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;
using Microsoft.UI.Xaml.Media.Animation;
using Microsoft.UI.Xaml.Media.Imaging;

namespace Kasane.Panel.Pages;

public sealed partial class EnginePage : UserControl
{
    readonly Dictionary<string, RadioButton> _rows = [];

    /// <summary>エンジンの行（確かめる用）。</summary>
    public IReadOnlyList<RadioButton> Rows => _rows.Values.ToList();

    /// <summary>行を選ぶ（押したときと同じ。確かめる用）。</summary>
    public void Choose(string id) => _rows[id].IsChecked = true;

    /// <summary>いまの本体の状態と、パネルの見た目（選んでいる行・行の右の字・詳しい欄の状態）。確かめる用。</summary>
    public string Describe()
    {
        var status = Live.Status;
        var checkedId = _rows.FirstOrDefault(r => r.Value.IsChecked == true).Key ?? "なし";
        var notes = string.Join(" ", _busy.Where(b => b.Value.Text.Text.Length > 0).Select(b => $"{b.Key}「{b.Value.Text.Text}」"));
        return $"本体: {Live.Str(status, "engine", "-")}・{Live.Str(status, "state", "-")}"
            + $"{(Live.Str(status, "loading", "") is { Length: > 0 } l ? $"・{l} を読み込み中" : "")}"
            + $"{(Live.Str(status, "message", "") is { Length: > 0 } m ? $"・知らせ「{m}」" : "")}"
            + $" ／ パネル: 選択 {checkedId}・行 {(notes.Length > 0 ? notes : "なし")}・欄「{DetailState.Text}」";
    }
    /// <summary>パネルで選んだが、本体がまだ切り替えていないエンジン。</summary>
    string? _chosen;
    /// <summary>選んだエンジンを、本体が読み込み始めたのを見たか。</summary>
    bool _sawLoading;
    /// <summary>選んだときの本体の知らせ（それと違う失敗の知らせが来たら、選んだエンジンの失敗とみなす）。</summary>
    string _chosenMessage = "";
    /// <summary>行の右の「読み込み中」（回る輪と字）。</summary>
    readonly Dictionary<string, (FrameworkElement Box, ProgressRing Ring, TextBlock Text)> _busy = [];
    Engine? _shownEngine;

    public EnginePage()
    {
        InitializeComponent();
        Bind.Toggle(ContextSwitch, "context", true);
        foreach (var engine in Engines.All)
        {
            var row = Row(engine);
            (engine.UsesInternet ? NetGroup : LocalGroup).Children.Add(new Grid { Children = { row } });
            _rows[engine.Id] = row;
        }
        Live.Changed += Show;
        Look.Applied += ShowWell;
        Loaded += (_, _) => ShowWell();
        // API キーの有無は裏で確かめる（開くたびに確かめ直す。終わったら欄だけ書き直す）
        Loaded += (_, _) => Engines.RefreshVariables(DispatcherQueue, ShowKey);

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

    RadioButton Row(Engine engine)
    {
        var content = new Grid { ColumnSpacing = 12 };
        content.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
        // 「読み込み中」の場所は、出ていなくても取っておく（出たり消えたりしても、ほかが動かないように）
        content.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(130) });
        content.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
        content.Children.Add(new TextBlock { Text = engine.Name, VerticalAlignment = VerticalAlignment.Center });
        var ring = new ProgressRing { Width = 14, Height = 14, MinWidth = 0, MinHeight = 0, IsActive = false, Foreground = Look.Brush("AccentBrush") };
        var note = new TextBlock { FontSize = 12.5, VerticalAlignment = VerticalAlignment.Center, Foreground = Look.Brush("Text2Brush") };
        var busy = new StackPanel
        {
            Orientation = Orientation.Horizontal,
            Spacing = 6,
            HorizontalAlignment = HorizontalAlignment.Right,
            VerticalAlignment = VerticalAlignment.Center,
            Opacity = 0,
            Children = { ring, note },
        };
        Grid.SetColumn(busy, 1);
        content.Children.Add(busy);
        _busy[engine.Id] = (busy, ring, note);
        var speed = new TextBlock
        {
            Text = engine.Speed,
            FontSize = 12.5,
            VerticalAlignment = VerticalAlignment.Center,
            Foreground = Look.Brush("Text2Brush"),
        };
        Grid.SetColumn(speed, 2);
        content.Children.Add(speed);
        // 狭いときは速さの目安を出さない（名前を残す。速さは下の説明にも出る）
        // 狭いときは「読み込み中」の場所も取っておかない（名前を優先。出たときだけ幅を取る）
        content.SizeChanged += (_, e) =>
        {
            var narrow = e.NewSize.Width < 420;
            speed.Visibility = narrow ? Visibility.Collapsed : Visibility.Visible;
            content.ColumnDefinitions[1].Width = narrow ? GridLength.Auto : new GridLength(130);
        };
        var row = new RadioButton
        {
            Style = (Style)Application.Current.Resources["ListRadio"],
            GroupName = "engine",
            Content = content,
            Tag = engine.Id,
        };
        // 中身が字でなく並べた部品なので、そのままでは読み上げに名前が出ない（「ラジオボタン」とだけ読まれる）
        Microsoft.UI.Xaml.Automation.AutomationProperties.SetName(row, engine.Name);
        // 選んだらすぐ選んだ見た目にする。設定は裏で書き、本体は裏で切り替える（その間は前のエンジンで訳す）
        row.Checked += (_, _) =>
        {
            if (Live.Syncing) return;
            _chosen = engine.Id;
            _sawLoading = false;
            _chosenMessage = Live.Str(Live.Status, "message", "");
            Live.Set("engine", engine.Id);
        };
        return row;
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
        var shown = _chosen ?? (running ? engine : Live.Str(Live.Settings, "engine", "deepl"));
        foreach (var (id, row) in _rows)
        {
            if (row.IsChecked != (id == shown)) row.IsChecked = id == shown;
        }

        foreach (var (id, (box, ring, note)) in _busy)
        {
            var text = !running ? ""
                : loading == id ? "読み込み中…"
                : id == _chosen && id != engine ? "切り替え待ち"
                : "";
            if (note.Text != text) note.Text = text;
            ring.IsActive = text.Length > 0;
            Fade.To(box, text.Length > 0 ? 1 : 0, 150);
        }

        var e = Engines.All.FirstOrDefault(x => x.Id == shown) ?? Engines.All[0];
        _shownEngine = e;
        DetailName.Text = e.Name;
        DetailState.Text = !running ? "次回の起動時に使用"
            : loading == e.Id ? "読み込み中…"
            : e.Id == engine ? "使用中"
            : "切り替え待ち";
        DetailText.Text = e.Description;
        DetailNote.Text = running && state == "error" && message.Length > 0 && _chosen is null && e.Id != engine
            ? $"切り替えられませんでした：{message}"
            : e.Caution ?? "";
        FactSend.Text = e.UsesInternet ? "あり" : "なし";
        FactNeeds.Text = e.Needs;
        FactKeyLine.Visibility = e.KeyVariables.Length > 0 ? Visibility.Visible : Visibility.Collapsed;
        ShowKey();
    }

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
