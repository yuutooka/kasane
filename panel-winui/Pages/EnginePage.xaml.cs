using System.Numerics;
using Kasane.Panel.Controls;
using Kasane.Panel.Services;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;
using Microsoft.UI.Xaml.Media.Imaging;

namespace Kasane.Panel.Pages;

public sealed partial class EnginePage : UserControl
{
    readonly Dictionary<string, RadioButton> _rows = [];

    /// <summary>エンジンの行（確かめる用）。</summary>
    public IReadOnlyList<RadioButton> Rows => _rows.Values.ToList();
    /// <summary>パネルで選んだが、本体がまだ切り替えていないエンジン。</summary>
    string? _chosen;

    public EnginePage()
    {
        InitializeComponent();
        foreach (var engine in Engines.All)
        {
            var row = Row(engine);
            (engine.UsesInternet ? NetGroup : LocalGroup).Children.Add(row);
            _rows[engine.Id] = row;
        }
        Live.Changed += Show;
        Look.Applied += ShowWell;
        Loaded += (_, _) => ShowWell();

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
        content.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
        content.Children.Add(new TextBlock { Text = engine.Name, VerticalAlignment = VerticalAlignment.Center });
        var speed = new TextBlock
        {
            Text = engine.Speed,
            FontSize = 12.5,
            VerticalAlignment = VerticalAlignment.Center,
            Foreground = Look.Brush("Text2Brush"),
        };
        Grid.SetColumn(speed, 1);
        content.Children.Add(speed);
        var row = new RadioButton
        {
            Style = (Style)Application.Current.Resources["ListRadio"],
            GroupName = "engine",
            Content = content,
            Tag = engine.Id,
        };
        row.Checked += (_, _) =>
        {
            if (Live.Syncing) return;
            _chosen = engine.Id;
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
        // 選んだエンジンに本体が切り替え終わったら（または失敗したら）、本体に合わせる
        if (_chosen is not null && (_chosen == engine || (running && loading.Length == 0 && state == "error")))
            _chosen = null;
        if (!running) _chosen = null;
        var shown = _chosen ?? (running ? engine : Live.Str(Live.Settings, "engine", "deepl"));
        foreach (var (id, row) in _rows)
        {
            if (row.IsChecked != (id == shown)) row.IsChecked = id == shown;
        }

        var e = Engines.All.FirstOrDefault(x => x.Id == shown) ?? Engines.All[0];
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
        FactKey.Text = e.KeyVariables.All(Engines.HasVariable) ? "設定済み" : "未設定";
    }

    void ShowWell()
    {
        var deep = Look.Actual == LookKind.Deep;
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
        if (Look.Actual != LookKind.Deep || Detail.ActualWidth <= 0) return;
        var p = e.GetCurrentPoint(Detail).Position;
        var nx = (float)(p.X / Detail.ActualWidth - 0.5);
        var ny = (float)(p.Y / Detail.ActualHeight - 0.5);
        WellWater.Translation = new Vector3(-nx * 18, -ny * 10, 0);
        WellGrid.Translation = new Vector3(-nx * 6, -ny * 4, 0);
    }
}
