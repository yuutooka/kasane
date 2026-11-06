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
    }

    TextBlock? _description;

    protected override void OnApplyTemplate()
    {
        base.OnApplyTemplate();
        _description = GetTemplateChild("DescriptionText") as TextBlock;
        ShowDescription();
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
                    break;
            }
        }
        CornerRadius = new CornerRadius(r);
    }
}
