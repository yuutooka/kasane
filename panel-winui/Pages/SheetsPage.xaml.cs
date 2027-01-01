using Kasane.Panel.Controls;
using Kasane.Panel.Services;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media;
using Windows.Foundation;
using Color = Windows.UI.Color;

namespace Kasane.Panel.Pages;

/// <summary>
/// 試作の窓の中身: 5 つの段（画面・文字認識・翻訳・背景・訳文）を紙で見せるホーム。名札は紙の面に刷ってあり、各頁の入口で、値は今の設定から出す。
/// 名札に触れると、その紙の縁が明るくなり、何を表しているかがヒントで出る。
/// </summary>
public sealed partial class SheetsPage : UserControl
{
    sealed record Tag(string Page, string[] Names, SheetStack.Sheet? Sheet, Button Button, Button Cell, Stub Low);

    static readonly Brush Sub = new SolidColorBrush(Color.FromArgb(255, 0xB9, 0xC0, 0xC4));

    readonly List<Tag> _tags = [];
    readonly SampleParts? _sample = SampleParts.Load();
    /// <summary>下の帯で替えた見え方（null は、本当の状態のまま）。</summary>
    bool? _preview;

    public SheetsPage()
    {
        InitializeComponent();
        // 上から、訳文 → 背景 → 翻訳 → 文字認識 → 画面（本体が進む順の逆。紙の重なる順と同じ）
        Add("text", SheetStack.Sheet.Text, ["訳文", "描く", "重ねる"], "訳した字だけの紙。元の字の大きさと色に合わせて描きます");
        Add("ground", SheetStack.Sheet.Ground, ["背景", "消す", "消す"], "元の字を消して、後ろの絵の色で塗り直した所です。アプリの画面は書き換えず、上に重ねます");
        Add("engine", null, ["翻訳", "訳す", "訳す"], "1 文ずつ訳します。前に訳した文は、翻訳メモリからすぐ出します。紙の語に触れると、訳文のどこに当たるかを示します（この見本だけの印です）");
        Add("recognition", SheetStack.Sheet.Read, ["文字認識", "読む", "読む"], "画面から読み取った字です。灰色の箱は、読み取った語の 1 つずつです");
        Add("home", SheetStack.Sheet.Screen, ["画面", "画面", "画面"], "いちばん下の紙は、アプリの画面そのもの。kasane は書き換えません");
        Stack.Placed += Place;
        Stack.Pointed += sheet => Stack.Mark(sheet);
        Stack.LinkPointed += Stack.MarkLinks;
        Stack.Chosen += sheet => Open(_tags.First(t => t.Sheet == sheet).Page);
        Band.Click += (_, _) =>
        {
            _preview = !Running;
            Show();
        };
        LinkChoice.SelectionChanged += (_, _) => Stack.Links = LinkChoice.SelectedIndex == 1 ? SheetStack.LinkStyle.Line : SheetStack.LinkStyle.Ribbon;
        NameChoice.SelectionChanged += (_, _) => Show();
        // 書体: 既定の Yu Gothic UI は、かなの幅が詰めてあり、漢字の横でかなが細く見える
        FontChoice.SelectionChanged += (_, _) => UseFont((string)FontChoice.SelectedItem);
        foreach (var (page, name) in new[] { ("overlay", "小さく"), ("reader", "読み上げ"), ("learning", "学習データ"), ("developer", "開発者向け") })
        {
            var word = new Button { Content = name, FontSize = 12.5, Foreground = Sub, Background = null, BorderThickness = new Thickness(0), Padding = new Thickness(12, 5, 12, 6) };
            word.Click += (_, _) => Chosen?.Invoke(page);
            Words.Children.Add(word);
            var item = new MenuFlyoutItem { Text = name };
            item.Click += (_, _) => Chosen?.Invoke(page);
            MoreList.Items.Add(item);
        }
        UseFont((string)FontChoice.SelectedItem);
        // 確かめる用: --sheet-lines（直線）、--sheet-names 0〜2（名札の言葉）、--sheet-word 番号（その語に触れた見た目）、--sheet-links（翻訳の名札に触れた見た目）、
        // --sheet-mark 0〜3（その紙に触れた見た目）、--sheet-closed（動いているときの見た目）
        var given = Environment.GetCommandLineArgs();
        if (given.Contains("--sheet-closed")) _preview = true;
        if (given.Contains("--sheet-lines")) LinkChoice.SelectedIndex = 1;
        if (Number("--sheet-names") is { } names) NameChoice.SelectedIndex = names;
        if (Number("--sheet-font") is { } font) FontChoice.SelectedIndex = font;
        if (Number("--sheet-word") is { } touched) Stack.PreviewWord(touched);
        if (given.Contains("--sheet-links")) Loaded += (_, _) => Stack.MarkLinks(true);
        if (Number("--sheet-mark") is { } marked) Loaded += (_, _) => DispatcherQueue.TryEnqueue(() => Stack.Mark((SheetStack.Sheet)marked));
        int? Number(string name) => Array.IndexOf(given, name) is >= 0 and var i && i + 1 < given.Length && int.TryParse(given[i + 1], out var n) ? n : null;
        Touch.Closed += () => Show((UIElement?)null);
        Touch.ListAsked += () => Chosen?.Invoke("display");
        // 確かめる用: --touch mode|ground|text（表示の頁を開く）、--touch-at 横,縦（見本の上で指した所、0〜1）、--touch-shape 形（選ぶ前に触れた形）
        if (Text("--touch") is { } part)
        {
            Show(Touch);
            Point? at = Text("--touch-at")?.Split(',') is [var tx, var ty] && double.TryParse(tx, out var ax) && double.TryParse(ty, out var ay) ? new Point(ax, ay) : null;
            Loaded += (_, _) => Touch.Preview(part, at, Text("--touch-shape"));
        }
        // 確かめる用: --inside screen|letters|fill|shape|plate（部品に分けた頁を、その部品を選んで開く）、--inside-move 0〜56（画面の動き）、--inside-shape 形（選ぶ前に触れた形）
        if (Text("--inside") is { } inner && Inside is { } inside)
        {
            Loaded += (_, _) =>
            {
                Show(InsideHost);
                inside.Preview(inner, double.TryParse(Text("--inside-move"), out var moving) ? moving : 0, Text("--inside-shape"));
            };
        }
        string? Text(string name) => Array.IndexOf(given, name) is >= 0 and var i && i + 1 < given.Length ? given[i + 1] : null;
        // 開いたときの焦点は、いちばんよく使う帯に置く。止まっていたら、1 枚の紙が分かれるところから見せる（その間も押せる）
        Loaded += (_, _) =>
        {
            Band.Focus(FocusState.Pointer);
            if (Scene.Visibility == Visibility.Visible && !Running) DispatcherQueue.TryEnqueue(Come);
        };
        Live.Changed += Show;
        Stack.SetOpen(false, animate: false);
        if (Running || Scene.Visibility != Visibility.Visible) Show();
        else Say();
    }

    /// <summary>窓の地（点の格子）。紙が離れている間は、奥へ倒れて床になる。</summary>
    public DotField? Field { get; set; }

    /// <summary>名札か紙を押した（開く頁の名前）。</summary>
    public event Action<string>? Chosen;

    /// <summary>「背景」は中の処理に分けた頁、「訳文」は見本を触る頁。ほかの頁はまだ無いのでいまのパネルで開く。</summary>
    void Open(string page)
    {
        if (page == "ground" && Inside is not null)
        {
            _from = page;
            Show(InsideHost);
        }
        else if (page is "ground" or "text")
        {
            _from = page;
            Touch.Preview(page == "text" ? "mode" : page, null, null); // 名札に刷ってある値を、開いてすぐ変えられる所へ
            Show(Touch);
        }
        else Chosen?.Invoke(page);
    }

    InsidePage? _inside;

    /// <summary>「背景」を部品に分けた頁。見本の部品の絵が無い PC では null（そのときは見本を触る頁を開く）。</summary>
    InsidePage? Inside
    {
        get
        {
            if (_inside is not null || _sample is null) return _inside;
            _inside = new InsidePage(_sample);
            _inside.UseFont(Family((string)FontChoice.SelectedItem));
            _inside.Closed += () => Show((UIElement?)null);
            _inside.ListAsked += () => Chosen?.Invoke("display");
            InsideHost.Children.Add(_inside);
            return _inside;
        }
    }

    /// <summary>頁を開いた名札（戻ったときの焦点）。</summary>
    string _from = "ground";

    /// <summary>紙の束（null）か、その上の頁を出す。</summary>
    void Show(UIElement? page)
    {
        // 部品に分けた頁へは、押した紙がそのまま中へ開いて見えるように、紙のあった所を渡す
        (Point Center, double)? sheet = page == InsideHost && Scene.Visibility == Visibility.Visible && Stack.Open ? Stack.PlaceOf(SheetStack.Sheet.Ground) : null;
        Scene.Visibility = page is null ? Visibility.Visible : Visibility.Collapsed;
        foreach (var one in new UIElement[] { Touch, InsideHost })
        {
            one.Visibility = one == page ? Visibility.Visible : Visibility.Collapsed;
            Fade.To(one, one == page ? 1 : 0, one == page ? 200 : 1);
        }
        if (page == Touch) DispatcherQueue.TryEnqueue(Touch.Enter);
        else if (page is not null) DispatcherQueue.TryEnqueue(() => _inside?.Enter(sheet));
        else _tags.First(t => t.Page == _from).Button.Focus(FocusState.Pointer);
        Deepen(sheet?.Center);
        if (page == InsideHost && sheet is not null) Field?.Wave(OnField(sheet.Value.Center), 34);
    }

    /// <summary>地を、いまの場面に合わせる（紙が離れている場面だけ、床にする）。</summary>
    void Deepen(Point? from = null, bool animate = true)
    {
        var deep = Touch.Visibility != Visibility.Visible && (InsideHost.Visibility == Visibility.Visible || Stack.Open);
        Field?.SetDeep(deep, animate, from is { } at ? OnField(at) : new Point(Field.ActualWidth / 2, Field.ActualHeight - 32));
    }

    Point OnField(Point at) => Field is { } field ? TransformToVisual(field).TransformPoint(at) : at;

    bool Running => _preview ?? Live.Running;

    void Add(string page, SheetStack.Sheet? sheet, string[] names, string meaning)
    {
        var button = Stack.ButtonOf(sheet);
        var low = new Stub(lying: false, turned: false);
        var cell = Stub.Host<Button>(low);
        cell.HorizontalAlignment = HorizontalAlignment.Stretch;
        cell.VerticalAlignment = VerticalAlignment.Top;
        Tip.Set(button, meaning);
        Tip.Set(cell, meaning);
        // 紙のある段は紙の縁を、翻訳はつながりを明るくする
        void Light(bool on)
        {
            Stack.Mark(on ? sheet : null);
            Stack.MarkLinks(on && sheet is null);
        }
        button.GotFocus += (_, _) => { if (button.FocusState == FocusState.Keyboard) Light(true); };
        button.LostFocus += (_, _) => { if (Stack.Marked == sheet) Light(false); };
        cell.PointerEntered += (_, _) => low.Light(true);
        cell.PointerExited += (_, _) => low.Light(false);
        cell.GotFocus += (_, _) => { if (cell.FocusState == FocusState.Keyboard) low.Light(true); };
        cell.LostFocus += (_, _) => low.Light(false);
        cell.Click += (_, _) => Open(page);
        Strip.Children.Add(cell);
        _tags.Add(new(page, names, sheet, button, cell, low));
    }

    void UseFont(string name)
    {
        var family = Family(name);
        Stack.UseFont(family);
        foreach (var tag in _tags) tag.Low.UseFont(family);
        StateText.FontFamily = family;
        Band.FontFamily = family;
        Touch.UseFont(family);
        _inside?.UseFont(family);
    }

    /// <summary>入っていない PC では、かなの幅を詰めていないほかの書体へ。</summary>
    static FontFamily Family(string name) => new(name + ", BIZ UDPGothic, Yu Gothic UI");

    /// <summary>窓を開いたとき: 1 枚の紙が分かれ、地が奥へ広がり、読んだ字の点が訳文に集まる。</summary>
    void Come()
    {
        if (Scene.ActualWidth <= 0 || Running) return;
        Show();
        Stack.PlayNames();
    }

    void Say()
    {
        var running = Running;
        var windows = (Live.Status?["windows"] as System.Text.Json.Nodes.JsonArray)?.Count ?? 0;
        Cipher.To(StateText, !running ? "停止中" : windows > 0 ? "翻訳中" : "実行中");
        StateNote.Text = _preview is null ? "" : "見え方だけの試しです。kasane は起動も停止もしていません";
        Band.Show(running);

        var engine = Live.Str(Live.Status, "engine", Live.Str(Live.Settings, "engine", "deepl"));
        var outside = Engines.All.FirstOrDefault(e => e.Id == engine)?.UsesInternet ?? true;
        var mode = Live.Str(Live.Settings, "mode", "always");
        var shape = Live.Str(Live.Settings, "shape", "rect");
        foreach (var tag in _tags)
        {
            var value = tag.Page switch
            {
                "ground" => shape switch { "rect" => "矩形", "brush" => "広く覆う", "slip" => "札", _ => "字形" },
                "text" => mode switch { "always" => "いつも訳文", "hover" => "指した所だけ訳文", "off" => "原文のまま", _ => "指すと原文が見える" },
                "engine" => outside ? $"外へ送る・{Engines.Label(engine)}" : "この PC の中だけで",
                "recognition" => OcrPacks.Plain(ReadLanguages.Now.Main) ?? ReadLanguages.Now.Main switch { "ko" => "韓国語", "zh-Hans" => "中国語（簡体字）", "zh-Hant" => "中国語（繁体字）", "auto" => "言語は自動", _ => "英語" },
                _ => windows > 0 ? $"{windows} つの窓" : "Ctrl+Alt+T で訳す",
            };
            var name = tag.Names[Math.Max(0, NameChoice.SelectedIndex)];
            Stack.Say(tag.Sheet, name, value);
            tag.Low.Say(name, value);
            AutomationProperties.SetName(tag.Cell, $"{name}、{value}");
        }
    }

    void Show()
    {
        Say();
        var open = !Running;
        Strip.IsHitTestVisible = !open;
        foreach (var tag in _tags) tag.Cell.IsTabStop = !open;
        Fade.To(Strip, open ? 0 : 1, open ? 80 : 260);
        if (Stack.Open == open) return;
        var at = Band.ActualWidth > 0 ? new Point(Band.ActualWidth * 0.3, ActualHeight - 32) : (Point?)null;
        Stack.SetOpen(open);
        Deepen(at);
        if (open && _sample is { } sample) Stack.Translate(sample.Dots("letters"), sample.Dots("text"), delay: 260);
    }

    void Place()
    {
        var (w, h) = (Scene.ActualWidth, Scene.ActualHeight);
        if (w <= 0 || h <= 0) return;
        var narrow = w < 640;
        Words.Visibility = narrow ? Visibility.Collapsed : Visibility.Visible;
        More.Visibility = narrow ? Visibility.Visible : Visibility.Collapsed;
        StateNote.MaxWidth = Math.Max(160, w - 32 - (narrow ? 32 : 420)); // 右の言葉に重ねない
        var margin = narrow ? new Thickness(8, 78, 8, 10) : new Thickness(16, 56, 16, 10);
        if (Stack.Margin != margin)
        {
            Stack.Margin = margin;
            return; // 大きさが決まったら、もう一度呼ばれる
        }
        // 重なっている間の帯: 絵の下の縁に、同じ幅で付ける。左から、画面 → 文字認識 → 翻訳 → 背景 → 訳文（本体が進む順）
        var single = Stack.Single;
        var columns = single.Width >= 620 ? 5 : 2;
        Strip.Width = Math.Round(single.Width);
        Strip.Margin = new Thickness(Math.Round(single.X + margin.Left), Math.Round(single.Bottom + margin.Top + 1), 0, 0);
        if (Strip.ColumnDefinitions.Count != columns)
        {
            Strip.ColumnDefinitions.Clear();
            Strip.RowDefinitions.Clear();
            for (var i = 0; i < columns; i++) Strip.ColumnDefinitions.Add(new ColumnDefinition());
            for (var i = 0; i < (_tags.Count + columns - 1) / columns; i++) Strip.RowDefinitions.Add(new RowDefinition { Height = GridLength.Auto });
            for (var i = 0; i < _tags.Count; i++)
            {
                var at = _tags.Count - 1 - i;
                Grid.SetColumn(_tags[i].Cell, at % columns);
                Grid.SetRow(_tags[i].Cell, at / columns);
            }
        }
        foreach (var tag in _tags) tag.Low.Lay(Strip.Width / columns, 17, 12.5, row: false);
    }
}
