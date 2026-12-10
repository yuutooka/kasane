using Kasane.Panel.Services;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Controls.Primitives;
using Microsoft.UI.Xaml.Media;

namespace Kasane.Panel.Controls;

/// <summary>設定の 1 行: 見出しと説明（左）、操作（右）。見た目は Styles/Theme.xaml。</summary>
public sealed partial class SettingRow : ContentControl
{
    public static readonly DependencyProperty HeaderProperty =
        DependencyProperty.Register(nameof(Header), typeof(string), typeof(SettingRow), new PropertyMetadata(""));

    public static readonly DependencyProperty DescriptionProperty =
        DependencyProperty.Register(nameof(Description), typeof(string), typeof(SettingRow),
            new PropertyMetadata("", (d, _) => ((SettingRow)d).ShowDescription()));

    public string Header
    {
        get => (string)GetValue(HeaderProperty);
        set => SetValue(HeaderProperty, value);
    }

    public string Description
    {
        get => (string)GetValue(DescriptionProperty);
        set => SetValue(DescriptionProperty, value);
    }

    public SettingRow()
    {
        DefaultStyleKey = typeof(SettingRow);
        SizeChanged += (_, e) => Fit(e.NewSize.Width);
    }

    TextBlock? _description;
    Grid? _grid;
    ContentPresenter? _content;
    bool _stacked;

    /// <summary>見出しと説明に残したい幅（DIP）。これより狭くなるなら、操作を説明の下に回す。</summary>
    const double MinTextWidth = 240;
    const double Gap = 24;

    protected override void OnApplyTemplate()
    {
        base.OnApplyTemplate();
        _description = GetTemplateChild("DescriptionText") as TextBlock;
        _grid = GetTemplateChild("RowGrid") as Grid;
        _content = GetTemplateChild("ContentPart") as ContentPresenter;
        if (_grid is not null) RowLink.Attach(_grid);
        _stacked = false;
        ShowDescription();
        Fit(ActualWidth);
    }

    /// <summary>
    /// 窓が狭くて、操作の横に見出しと説明の幅が残らないときは、操作を説明の下に置く（Windows の設定と同じ）。
    /// 横に並べたままだと、説明が 1 字ずつ折り返して行が縦に伸びる。戻すときは少し余裕を見る（境目で行き来しない）。
    /// </summary>
    void Fit(double width)
    {
        if (_grid is null || _content is null || width <= 0) return;
        var need = Padding.Left + Padding.Right + Gap + MinTextWidth + _content.DesiredSize.Width;
        var stack = _stacked ? width < need + 16 : width < need;
        if (stack == _stacked) return;
        _stacked = stack;
        Grid.SetRow(_content, stack ? 1 : 0);
        Grid.SetColumn(_content, stack ? 0 : 1);
        Grid.SetColumnSpan(_content, stack ? 2 : 1);
        _grid.ColumnSpacing = stack ? 0 : Gap;
        _content.HorizontalAlignment = stack ? HorizontalAlignment.Left : HorizontalContentAlignment;
        _content.Margin = stack ? new Thickness(0, 8, 0, 0) : new Thickness(0);
        RowLink.Refresh(_grid);
    }

    /// <summary>説明の無い行は、説明の行を詰める（見出しが上に寄らないように）。</summary>
    void ShowDescription()
    {
        if (_description is not null)
            _description.Visibility = string.IsNullOrEmpty(Description) ? Visibility.Collapsed : Visibility.Visible;
    }
}

/// <summary>
/// 設定の行をまとめる面。外観に合わせて、行の地・行どうしの間・角・縁を整える
/// （標準とアクリルは Windows の設定のように少し離した行、深い青は続いた面と黒い細い枠、ライトは地を塗らない）。
/// </summary>
public sealed partial class SettingGroup : StackPanel
{
    public SettingGroup()
    {
        Loaded += (_, _) =>
        {
            Style();
            Look.Applied += Style;
        };
        Unloaded += (_, _) => Look.Applied -= Style;
    }

    /// <summary>行を足したり作り直したりしたあとに呼ぶ。</summary>
    public void Restyle() => Style();

    void Style()
    {
        Spacing = Look.RowGap;
        BorderBrush = Look.Brush("FrameLineBrush");
        BorderThickness = new Thickness(Look.GroupFrame ? 1 : 0);
        // 行は Control（設定の行・ラジオ）か Grid（ラジオとチェックを重ねた行）
        var rows = Children.OfType<FrameworkElement>().ToList();
        var r = Look.Radius;
        for (var i = 0; i < rows.Count; i++)
        {
            var top = i == 0 ? r : 0;
            var bottom = i == rows.Count - 1 ? r : 0;
            var corner = rows.Count == 1 ? new CornerRadius(r) : new CornerRadius(top, top, bottom, bottom);
            var edge = new Thickness(Look.RowEdge ? 1 : 0);
            // 中身を包むだけの ContentControl は地を塗らないので、中の Grid に塗る
            var target = rows[i] is ContentControl { Content: Grid wrapped } and not SettingRow and not ButtonBase ? wrapped : rows[i];
            switch (target)
            {
                case Control c:
                    c.Background = Look.Brush("ListBrush");
                    c.BorderBrush = Look.Brush("RowBorderBrush");
                    c.BorderThickness = edge;
                    c.CornerRadius = corner;
                    break;
                case Grid p:
                    // 高さを決めた欄（一覧・ログ）は、紙でも地を付ける（ただの空白に見えないように）
                    p.Background = Look.Brush(p.Tag as string == "area" ? "DetailBrush" : "ListBrush");
                    p.BorderBrush = Look.Brush("RowBorderBrush");
                    p.BorderThickness = edge;
                    p.CornerRadius = corner;
                    foreach (var inner in p.Children.OfType<RadioButton>()) inner.CornerRadius = corner;
                    // ラジオの行は行全体が押せる操作なので要らない。一覧・ログの欄は行ではない
                    if (p.Tag as string != "area" && !p.Children.OfType<RadioButton>().Any()) RowLink.Attach(p);
                    break;
            }
        }
        CornerRadius = new CornerRadius(r);
    }
}
