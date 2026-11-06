using System.Numerics;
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
        WellWater.TranslationTransition = new Vector3Transition { Duration = TimeSpan.FromMilliseconds(160) };
        WellGrid.TranslationTransition = new Vector3Transition { Duration = TimeSpan.FromMilliseconds(160) };
        Detail.PointerMoved += OnDetailPointer;
        // 奥の水と格子は欄より少し大きい（ずらしても端が見えない）ので、欄の形で切り取る
        Detail.SizeChanged += (_, e) => Detail.Clip = new Microsoft.UI.Xaml.Media.RectangleGeometry
        {
            Rect = new Windows.Foundation.Rect(0, 0, e.NewSize.Width, e.NewSize.Height),
        };
        Detail.PointerExited += (_, _) =>
        {
            WellWater.Translation = Vector3.Zero;
            WellGrid.Translation = Vector3.Zero;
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
            OpacityTransition = new ScalarTransition { Duration = TimeSpan.FromMilliseconds(150) },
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
        var row = new RadioButton
        {
            Style = (Style)Application.Current.Resources["ListRadio"],
            GroupName = "engine",
            Content = content,
            Tag = engine.Id,
        };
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
            box.Opacity = text.Length > 0 ? 1 : 0;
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

    /// <summary>API キーの有無（裏で確かめた物。まだなら「確認中」）。</summary>
    void ShowKey()
    {
        if (_shownEngine is not { } e) return;
        var known = e.KeyVariables.Select(Engines.Present).ToArray();
        FactKey.Text = known.Any(k => k is null) ? "確認中…" : known.All(k => k == true) ? "設定済み" : "未設定";
    }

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

    void OnDetailPointer(object sender, PointerRoutedEventArgs e)
    {
        if (Look.Style != LookStyle.Deep || Detail.ActualWidth <= 0) return;
        var p = e.GetCurrentPoint(Detail).Position;
        var nx = (float)(p.X / Detail.ActualWidth - 0.5);
        var ny = (float)(p.Y / Detail.ActualHeight - 0.5);
        WellWater.Translation = new Vector3(-nx * 18, -ny * 10, 0);
        WellGrid.Translation = new Vector3(-nx * 6, -ny * 4, 0);
    }
}
