using Kasane.Panel.Services;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Controls.Primitives;
using Microsoft.UI.Xaml.Media;

namespace Kasane.Panel.Controls;

/// <summary>設定の 1 行: 見出しと説明（左）、操作（右）。見た目は Styles/Theme.xaml。</summary>
public sealed partial class SettingRow : ContentControl
{
    public static readonly DependencyProperty HeaderProperty =
        DependencyProperty.Register(nameof(Header), typeof(string), typeof(SettingRow),
            new PropertyMetadata("", (d, _) => ((SettingRow)d).NameControls()));

    public static readonly DependencyProperty DescriptionProperty =
        DependencyProperty.Register(nameof(Description), typeof(string), typeof(SettingRow),
            new PropertyMetadata("", (d, _) =>
            {
                var row = (SettingRow)d;
                row.ShowDescription();
                row.NameControls();
            }));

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

    /// <summary>
    /// 見出しの右の目印: "move"（ほかの頁へ移す予定の項目）。見た目は RowMark。新しい項目の新芽は、書かなくても付く（Services/Fresh.cs）。
    /// 前の書き方の "new" は、書いてあっても何も変わらない。
    /// </summary>
    public string Marks { get; set; } = "";

    /// <summary>"move" の行き先（「〜へ移す予定」の〜）。</summary>
    public string MoveTo { get; set; } = "";

    void ShowMarks()
    {
        if (GetTemplateChild("MarksPart") is not StackPanel part || GetTemplateChild("HeaderColumn") is not ColumnDefinition column) return;
        part.Children.Clear();
        if (Fresh.Age(this) is { } age) part.Children.Add(new RowMark { Age = age });
        if (Marks.Split(' ').Contains("move")) part.Children.Add(new RowMark { Kind = "move", Told = MoveTo + "へ移す予定" });
        if (part.Children.Count == 0) return;
        column.Width = GridLength.Auto; // 目印は、見出しのすぐ右に
        part.Margin = new Thickness(10, 0, 0, 0);
    }

    /// <summary>説明のために取っておく行数。状態で説明の行数が変わる行で、下の行が動かないように。</summary>
    public int Lines { get; set; }

    bool _brief;

    /// <summary>説明を行の中に出さない（出す場所を頁が別に持つとき。読み上げ用の説明は残る）。</summary>
    public bool Brief
    {
        get => _brief;
        set
        {
            if (_brief == value) return;
            _brief = value;
            ShowDescription();
            Fit(ActualWidth);
        }
    }

    public SettingRow()
    {
        DefaultStyleKey = typeof(SettingRow);
        SizeChanged += (_, e) => Fit(e.NewSize.Width);
    }

    protected override void OnContentChanged(object oldContent, object newContent)
    {
        base.OnContentChanged(oldContent, newContent);
        NameControls();
    }

    /// <summary>この行が操作に付けた名前（見出しが変わったら付け直す。ほかで付けた名前は上書きしない）。</summary>
    string _given = "";

    /// <summary>この行が操作に付けた説明（HelpText）。考え方は名前と同じ。</summary>
    string _givenHelp = "";

    /// <summary>
    /// 行の中の操作に、読み上げ用の名前として見出しを付ける。付けないと、読み上げソフトは「トグルスイッチ」のように
    /// 種類しか読まず、何の設定か分からない（2026-12-16）。字は Header の 1 か所だけに持つ（XAML に二重に書かない）。
    /// 字のボタン（「追加」「既定に戻す」など）は自分の字が名前になるので、そのまま。名前を別に付けた操作もそのまま。
    /// </summary>
    void NameControls()
    {
        var header = Header ?? "";
        var help = Description ?? "";
        foreach (var control in Inputs(Content))
        {
            // 説明は、操作に移ったときに読み上げソフトが名前のあとに読む（HelpText）。字のボタンにも付ける
            var currentHelp = AutomationProperties.GetHelpText(control);
            if (currentHelp.Length == 0 || currentHelp == _givenHelp) AutomationProperties.SetHelpText(control, help);
            if (control is ButtonBase { Content: string text } && text.Length > 0) continue;
            var current = AutomationProperties.GetName(control);
            if (current.Length > 0 && current != _given) continue;
            AutomationProperties.SetName(control, header);
        }
        _given = header;
        _givenHelp = help;
    }

    /// <summary>行の中身にある、名前の要る操作（パネル・枠の中もたどる）。</summary>
    internal static IEnumerable<Control> Inputs(object? node)
    {
        switch (node)
        {
            case ToggleSwitch or ComboBox or Slider or TextBox or PasswordBox or NumberBox or ButtonBase:
                yield return (Control)node;
                break;
            // Panel だけでは名前空間 Kasane.Panel を指してしまうので、種類は全部書く
            case global::Microsoft.UI.Xaml.Controls.Panel panel:
                foreach (var child in panel.Children)
                foreach (var c in Inputs(child))
                    yield return c;
                break;
            case Border border:
                foreach (var c in Inputs(border.Child)) yield return c;
                break;
            case ContentControl wrapper:
                foreach (var c in Inputs(wrapper.Content)) yield return c;
                break;
        }
    }

    TextBlock? _description;
    Grid? _grid;
    ContentPresenter? _content;
    bool _stacked;

    /// <summary>見出しと説明に残したい幅（DIP）。これより狭くなるなら、操作を説明の下に回す。</summary>
    const double MinTextWidth = 240;
    const double MinHeaderWidth = 120; // 説明を出していないとき
    const double Gap = 24;

    protected override void OnApplyTemplate()
    {
        base.OnApplyTemplate();
        _description = GetTemplateChild("DescriptionText") as TextBlock;
        if (_description is not null) _description.MinHeight = Lines * 16; // 12 px の字の 1 行
        _grid = GetTemplateChild("RowGrid") as Grid;
        _content = GetTemplateChild("ContentPart") as ContentPresenter;
        if (_grid is not null) RowLink.Attach(_grid);
        _stacked = false;
        ShowMarks();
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
        Clamp(width);
        var need = Padding.Left + Padding.Right + Gap + (_brief ? MinHeaderWidth : MinTextWidth) + _content.DesiredSize.Width;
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

    /// <summary>幅の決まった操作（選択欄の 300 など）が、いちばん狭い窓で右にはみ出して切れないように、行の中の幅までに縮める。</summary>
    void Clamp(double width)
    {
        if (Content is not FrameworkElement part || double.IsNaN(part.Width)) return;
        if (_wide == 0) _wide = part.Width;
        var room = Math.Floor(width - Padding.Left - Padding.Right - BorderThickness.Left - BorderThickness.Right);
        var fit = Math.Max(0, Math.Min(_wide, room));
        if (part.Width != fit) part.Width = fit;
    }

    double _wide;

    /// <summary>説明の無い行は、説明の行を詰める（見出しが上に寄らないように）。</summary>
    void ShowDescription()
    {
        if (_description is not null)
            _description.Visibility = _brief || string.IsNullOrEmpty(Description) ? Visibility.Collapsed : Visibility.Visible;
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
