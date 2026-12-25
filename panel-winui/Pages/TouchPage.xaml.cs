using Kasane.Panel.Services;
using Microsoft.UI.Input;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml.Media.Imaging;
using Microsoft.UI.Xaml.Shapes;
using Windows.Foundation;
using Color = Windows.UI.Color;

namespace Kasane.Panel.Pages;

/// <summary>
/// 試作の窓の「表示」: 見本の訳を直接触って設定する。画面に触れると表示モード、訳の背景に触れると背景の形、字に触れると大きさ・書体・縁取り。
/// 触っている所だけを明るくし（枠と角の点、名札、線）、押すとその下に選ぶ物が出る。選ぶと settings.json に書かれ、見本もその場で変わる。
/// 触れる所が見つけにくくならないよう、名札はいつも出し、見本とは細い線で結ぶ。名札だけで（キーボードだけでも）全部の操作ができる。
/// </summary>
public sealed partial class TouchPage : UserControl
{
    enum Part { Mode, Ground, Text }

    sealed record Tag(Part Part, Button Button, TextBlock Name, TextBlock Value, Line Line, Ellipse Dot, FrameworkElement Options);

    static readonly Color White = Color.FromArgb(255, 0xF5, 0xF5, 0xF3);
    static readonly Brush InkBrush = new SolidColorBrush(White);
    static readonly Brush Sub = new SolidColorBrush(Color.FromArgb(255, 0xA9, 0xA9, 0xB0));

    static readonly (string Id, string Name, string Note)[] Shapes =
    [
        ("soft", "字形", "字の形に沿って細く覆う。後ろの絵がよく見える。"),
        ("rect", "矩形", "行を四角で覆う。メニューや字幕で読みやすい。"),
        ("brush", "広く覆う", "字のまわりまで覆う。動きの多い場面でも透けにくい。"),
        ("slip", "札", "札を敷く。後ろの絵に左右されずに読める。"),
    ];

    static readonly (string Id, string Name, string Note)[] Modes =
    [
        ("replace", "指すと原文", "いつもは訳。指した所だけ、原文に戻る。"),
        ("always", "いつも訳", "指しても訳のまま。"),
        ("hover", "指すと訳", "いつもは原文。指した所だけ、訳に替わる。"),
        ("off", "原文のまま", "訳は出さない。"),
    ];

    static readonly (string Id, string Name)[] Outlines3 = [("auto", "自動"), ("none", "縁なし"), ("always", "縁あり")];

    readonly Samples _samples = Samples.Find();
    readonly double _ratio;
    readonly List<Tag> _tags = [];
    readonly Rectangle _frame = new() { Stroke = InkBrush, StrokeThickness = 1 };
    readonly Rectangle[] _corners = new Rectangle[4];
    readonly List<TextBlock> _edges = [];
    readonly TextBlock _ink = new();
    readonly Dictionary<string, WriteableBitmap?> _ranges = [];
    /// <summary>選ぶ物を出している組（小さな重ね窓では、押すまで何も出さない）。</summary>
    Part? _open;
    readonly bool _small;
    Part? _pointed;
    /// <summary>選ぶ前に、触れている形を見せる（null は、いまの設定）。</summary>
    string? _tryShape;
    bool _overText, _live;
    string _shown = "", _rangeShape = "";
    double _w, _h;

    /// <summary>小さな重ね窓の大きさ（選ぶ物を出したときの、いちばん下まで）。</summary>
    public const double SmallWidth = 460, SmallHeight = 330;

    public TouchPage() : this(false) { }

    /// <param name="small">小さな重ね窓の中身にする: 題名や一言を出さず、面のある所のほかは透明。</param>
    public TouchPage(bool small)
    {
        InitializeComponent();
        _small = small;
        if (small)
        {
            Scene.Background = null;
            Head.Visibility = List.Visibility = Note.Visibility = Visibility.Collapsed;
            Plate.Visibility = Visibility.Visible;
            Options.Background = new SolidColorBrush(Color.FromArgb(0xF8, 6, 6, 7));
            Larger.Click += (_, _) => ListAsked?.Invoke();
            Shut.Click += (_, _) => Closed?.Invoke();
        }
        _ratio = _samples.Ratio();
        AddTag(Part.Mode, "見せ方", ModePart);
        AddTag(Part.Ground, "背景", GroundPart);
        AddTag(Part.Text, "字", TextPart);
        Marks.Children.Add(_frame);
        for (var i = 0; i < 4; i++) Marks.Children.Add(_corners[i] = new Rectangle { Width = 5, Height = 5, Fill = InkBrush });

        Bind.Radios(Radios(ModePart, "touch-mode", Modes, _ => { }), "mode", Modes.Select(m => m.Id).ToArray(), "replace");
        Bind.Radios(Radios(GroundPart, "touch-shape", Shapes, id => { _tryShape = id; Show(); }), "shape", Shapes.Select(s => s.Id).ToArray(), "soft");
        Bind.Slider(Scale, "scale", 1.0, 0.01, shown: v => { ScaleText.Text = $"{v:0}%"; Show(); });
        var fonts = JapaneseFonts.Installed(Live.Str(Live.Settings, "font", "auto"));
        foreach (var (id, label) in fonts)
        {
            var item = new ComboBoxItem { Content = label };
            if (id != "auto") item.FontFamily = new FontFamily(id);
            FontChoice.Items.Add(item);
        }
        Bind.Choice(FontChoice, "font", fonts.Select(f => f.Id).ToArray(), "auto");
        var outlines = new RadioButton[Outlines3.Length];
        for (var i = 0; i < outlines.Length; i++)
        {
            Outlines.ColumnDefinitions.Add(new ColumnDefinition());
            outlines[i] = new RadioButton { Style = (Style)Resources["Choice"], GroupName = "touch-outline", Content = Outlines3[i].Name };
            Grid.SetColumn(outlines[i], i);
            Outlines.Children.Add(outlines[i]);
        }
        Bind.Radios(outlines, "outline", Outlines3.Select(o => o.Id).ToArray(), "auto");

        MakeInk();
        Picture.PointerMoved += (_, e) => PointAt(e.GetCurrentPoint(Picture).Position);
        Picture.PointerExited += (_, _) => Leave();
        Picture.PointerCanceled += (_, _) => Leave();
        Picture.Tapped += (_, e) => Choose(Hit(e.GetPosition(Picture)));

        Back.Click += (_, _) => Closed?.Invoke();
        List.Click += (_, _) => ListAsked?.Invoke();
        var escape = new Microsoft.UI.Xaml.Input.KeyboardAccelerator { Key = Windows.System.VirtualKey.Escape };
        escape.Invoked += (_, e) => { e.Handled = true; Closed?.Invoke(); };
        KeyboardAcceleratorPlacementMode = Microsoft.UI.Xaml.Input.KeyboardAcceleratorPlacementMode.Hidden;
        KeyboardAccelerators.Add(escape);

        Scene.SizeChanged += (_, _) => Place();
        Live.Changed += Show;
        if (!small) Choose(Part.Ground);
    }

    /// <summary>戻る・一覧の頁を開く。</summary>
    public event Action? Closed;
    public event Action? ListAsked;
    /// <summary>小さな重ね窓で、面のある所と、つかんで動かせる所が変わった。</summary>
    public event Action<IReadOnlyList<Rect>, Rect>? Shaped;

    public void UseFont(FontFamily family)
    {
        Title.FontFamily = Note.FontFamily = family;
        foreach (var tag in _tags) tag.Name.FontFamily = tag.Value.FontFamily = family;
    }

    /// <summary>開いたときの焦点（枠は、キーボードで動かすまで出さない）。</summary>
    public void Enter() => _tags.First(t => t.Part == (_open ?? Part.Ground)).Button.Focus(FocusState.Pointer);

    /// <summary>確かめる用: 開く組と、見本の上で指した所（0〜1）か、触れた形。マウスで触れたときと同じ道を通る。</summary>
    public void Preview(string part, Point? at, string? shape)
    {
        if (Enum.TryParse<Part>(part, true, out var p)) Choose(p);
        _tryShape = shape;
        if (at is { } a) DispatcherQueue.TryEnqueue(() => PointAt(new Point(a.X * _w, a.Y * _h)));
        Show();
    }

    // ---- 名札と選ぶ物 ----

    void AddTag(Part part, string name, FrameworkElement options)
    {
        var title = new TextBlock { Text = name, FontSize = _small ? 13.5 : 17, LineHeight = _small ? 19 : 24, LineStackingStrategy = LineStackingStrategy.BlockLineHeight, FontWeight = Microsoft.UI.Text.FontWeights.SemiBold, Foreground = InkBrush };
        var value = new TextBlock { FontSize = _small ? 12 : 12.5, LineHeight = _small ? 16 : 18, LineStackingStrategy = LineStackingStrategy.BlockLineHeight, Foreground = Sub, TextTrimming = TextTrimming.CharacterEllipsis };
        var button = new Button
        {
            Background = new SolidColorBrush(Color.FromArgb(1, 0, 0, 0)), BorderThickness = new Thickness(0), Padding = new Thickness(8, 4, 8, 5),
            HorizontalContentAlignment = HorizontalAlignment.Left, Content = new StackPanel { Children = { title, value } },
        };
        button.PointerEntered += (_, _) => Point(part);
        button.PointerExited += (_, _) => Point(null);
        button.GotFocus += (_, _) => { if (button.FocusState == FocusState.Keyboard) Point(part); };
        button.LostFocus += (_, _) => Point(null);
        button.Click += (_, _) => Choose(part);
        var line = new Line { Stroke = InkBrush, StrokeThickness = 1 };
        var dot = new Ellipse { Width = 5, Height = 5, Fill = InkBrush };
        Marks.Children.Add(line);
        Marks.Children.Add(dot);
        Tags.Children.Add(button);
        _tags.Add(new(part, button, title, value, line, dot, options));
    }

    RadioButton[] Radios(StackPanel panel, string group, (string Id, string Name, string Note)[] items, Action<string?> touched)
    {
        var radios = new RadioButton[items.Length];
        for (var i = 0; i < items.Length; i++)
        {
            var (id, name, note) = items[i];
            var radio = radios[i] = new RadioButton { Style = (Style)Resources["Choice"], GroupName = group, Content = name };
            AutomationProperties.SetHelpText(radio, note);
            if (_small) Tip.Set(radio, note); // 一言を出す所が無いので、ヒントで
            radio.PointerEntered += (_, _) => { touched(id); Say(note); };
            radio.PointerExited += (_, _) => { touched(null); Say(null); };
            panel.Children.Add(radio);
        }
        return radios;
    }

    /// <summary>触った所の、選ぶ物を下に出す。</summary>
    void Choose(Part part)
    {
        // 小さな重ね窓では、もう一度押すとしまう
        _open = _small && _open == part ? null : part;
        _tryShape = null;
        foreach (var tag in _tags)
        {
            var open = tag.Part == _open;
            tag.Options.Visibility = open ? Visibility.Visible : Visibility.Collapsed;
            AutomationProperties.SetItemStatus(tag.Button, open ? "開いています" : "");
        }
        Options.ChangeView(null, 0, null, true);
        Place();
        Show();
    }

    // ---- 触る ----

    void Leave()
    {
        _overText = false;
        Point(null);
    }

    void PointAt(Point at)
    {
        var over = TextBox().Contains(at);
        var changed = over != _overText;
        _overText = over;
        Point(Hit(at));
        if (changed) ShowPicture();
    }

    /// <summary>字の行の中なら字、そのまわりの塗り直した所なら背景、ほかは画面。</summary>
    Part Hit(Point at) => TextBox().Contains(at) ? Part.Text : GroundBox(8).Contains(at) ? Part.Ground : Part.Mode;

    void Point(Part? part)
    {
        if (_pointed == part) return;
        _pointed = part;
        ProtectedCursor = part is null ? null : InputSystemCursor.Create(InputSystemCursorShape.Hand);
        ShowPicture();
        Light();
    }

    // ---- 見本 ----

    /// <summary>見本の絵の中の訳: 字・左端と中心の高さ・大きさ・右端（絵の横幅・縦幅に対する比）・太さ（DisplayPage の Line と同じ値）。</summary>
    (string Text, double Left, double Middle, double Em, double Right, bool Bold) Line1 => _samples.Real
        ? ("私たちはこの新しい街で生活を始めるのです。", 0.011, 0.47, 0.0515, 0.95, false)
        : ("港湾地区、午前2時40分", 0.133, 0.51, 0.065, 0.81, false);

    void MakeInk()
    {
        foreach (var (x, y) in new[] { (-1, -1), (0, -1), (1, -1), (-1, 0), (1, 0), (-1, 1), (0, 1), (1, 1) })
            _edges.Add(new TextBlock { RenderTransform = new TranslateTransform { X = x * 1.4, Y = y * 1.4 }, Foreground = new SolidColorBrush(Microsoft.UI.Colors.Black) });
        foreach (var t in _edges.Append(_ink))
        {
            t.Text = Line1.Text;
            t.TextWrapping = TextWrapping.Wrap;
            t.FontWeight = Line1.Bold ? Microsoft.UI.Text.FontWeights.SemiBold : Microsoft.UI.Text.FontWeights.Normal;
            AutomationProperties.SetAccessibilityView(t, Microsoft.UI.Xaml.Automation.Peers.AccessibilityView.Raw);
            Ink.Children.Add(t);
        }
        Slip.SizeChanged += (_, e) =>
        {
            Canvas.SetTop(Slip, Math.Round(_h * Line1.Middle - e.NewSize.Height / 2));
            Light();
        };
    }

    string Shape => _tryShape ?? Live.Str(Live.Settings, "shape", "soft");

    /// <summary>字のある四角（見本の中の位置）。</summary>
    Rect TextBox()
    {
        var em = _w * Line1.Em;
        if (_live && Slip.ActualWidth > 0)
        {
            var box = new Rect(Canvas.GetLeft(Slip) + Slip.Padding.Left, Canvas.GetTop(Slip), Math.Max(1, Slip.ActualWidth - Slip.Padding.Left * 2), Slip.ActualHeight);
            return Inside(box);
        }
        return Inside(new Rect(_w * Line1.Left, _h * Line1.Middle - em * 0.62, _w * (Line1.Right - Line1.Left), em * 1.24));
    }

    Rect GroundBox(double more)
    {
        var box = TextBox();
        var (x, y) = Shape == "slip" ? (6, 1) : (_w * Line1.Em * 0.25, _w * Line1.Em * (Shape == "brush" ? 0.5 : 0.25));
        return Inside(new Rect(box.X - x - more, box.Y - y - more, box.Width + (x + more) * 2, box.Height + (y + more) * 2));
    }

    Rect Inside(Rect box)
    {
        var (x, y) = (Math.Max(0, box.X), Math.Max(0, box.Y));
        return new Rect(x, y, Math.Max(1, Math.Min(_w, box.Right) - x), Math.Max(1, Math.Min(_h, box.Bottom) - y));
    }

    void Show()
    {
        if (_w <= 0) return;
        var s = Live.Settings;
        var shape = Shape;
        var slip = shape == "slip";
        var font = Live.Str(s, "font", "auto");
        var outline = Live.Str(s, "outline", "auto");
        // 標準の字なら本物の処理の絵を、変えてあれば字を消した絵の上に今の設定の字を描く（大きさ・書体は目安）
        _live = slip || outline == "always" || font != "auto" || Math.Abs(Scale.Value - 100) > 0.5;
        if (_live)
        {
            var black = slip && Live.Str(s, "slip_tone", "auto") == "light";
            var pad = slip ? 6 : 0;
            var alpha = (byte)Math.Round(255 * Math.Clamp(Live.Num(s["slip_opacity"]) ?? 0.6, 0, 1));
            Slip.Padding = new Thickness(pad, 0, pad, 2);
            Slip.Background = !slip ? null : new SolidColorBrush(black ? Color.FromArgb(alpha, 0xF6, 0xF6, 0xF4) : Color.FromArgb(alpha, 0x10, 0x10, 0x12));
            var ink = new SolidColorBrush(black ? Color.FromArgb(255, 0x12, 0x12, 0x14) : Color.FromArgb(255, 0xEC, 0xEB, 0xEE));
            var family = new FontFamily(font == "auto" ? "Yu Gothic UI" : font);
            foreach (var t in _edges.Append(_ink))
            {
                t.FontSize = Math.Max(6, _w * Line1.Em * Scale.Value / 100);
                t.FontFamily = family;
                t.MaxWidth = Math.Max(40, _w * (1 - Line1.Left) - pad * 2 - 6);
                if (t == _ink) t.Foreground = ink;
                else t.Visibility = outline == "always" ? Visibility.Visible : Visibility.Collapsed;
            }
            Canvas.SetLeft(Slip, Math.Max(0, _w * Line1.Left - pad));
        }
        var picture = slip ? "rect" : shape is "rect" or "brush" ? shape : "soft";
        if (_shown != $"{picture}|{_live}")
        {
            _shown = $"{picture}|{_live}";
            After.Source = (_live ? _samples.Load($"{picture}-erased") : null) ?? _samples.Load(picture);
            Before.Source ??= _samples.Load("before");
        }
        ShowRange(picture);

        var mode = Live.Str(s, "mode", "replace");
        foreach (var tag in _tags)
        {
            tag.Value.Text = tag.Part switch
            {
                Part.Mode => Modes.FirstOrDefault(m => m.Id == mode, Modes[0]).Name,
                Part.Ground => Shapes.FirstOrDefault(x => x.Id == Live.Str(s, "shape", "soft"), Shapes[0]).Name,
                _ => $"{Scale.Value:0}%",
            };
            AutomationProperties.SetName(tag.Button, $"{tag.Name.Text}、{tag.Value.Text}");
        }
        ShowPicture();
        Light();
        Say(null);
    }

    /// <summary>原文と訳のどちらを見せるか。「見せ方」を開いている間だけ、選んだ見せ方のとおりに、字を指すと入れ替わる。</summary>
    void ShowPicture()
    {
        var before = _open == Part.Mode && Live.Str(Live.Settings, "mode", "replace") switch { "off" => true, "hover" => !_overText, "always" => false, _ => _overText };
        Fade.To(Before, before ? 1 : 0, 160);
        Fade.To(Words, _live && !before ? 1 : 0, 160);
    }

    /// <summary>敷いた広さの点線を用意する（本物の処理の絵から。形ごとに 1 度だけ）。</summary>
    async void ShowRange(string shape)
    {
        if (_rangeShape == shape) return;
        _rangeShape = shape;
        try
        {
            if (!_ranges.TryGetValue(shape, out var range))
            {
                range = _samples.PathOf($"{shape}-zebra") is { } zebra && _samples.PathOf("before") is { } before ? await RangeOutline.MakeAsync(zebra, before) : null;
                _ranges[shape] = range;
            }
            if (shape != _rangeShape) return; // 作っている間に、ほかの形へ替わった
            Range.Source = range;
            Light();
        }
        catch (Exception)
        {
            // 点線は、触れている所を示す飾り。作れなければ四角の枠で示す
        }
    }

    // ---- 明るさと置き場所 ----

    /// <summary>触っている所（無ければ、開いている組）だけを明るくする。</summary>
    void Light()
    {
        if (_w <= 0) return;
        var lit = _pointed ?? _open;
        foreach (UIElement mark in _corners.Append(_frame)) Fade.To(mark, lit is null ? 0 : 1, 140);
        foreach (var tag in _tags)
        {
            var on = tag.Part == lit;
            Fade.To(tag.Button, on || lit is null ? 1 : tag.Part == _open ? 0.8 : 0.5, 140);
            Fade.To(tag.Line, on ? 0.9 : 0.22, 140);
            Fade.To(tag.Dot, on ? 1 : 0.4, 140);
        }
        // 背景は、本物の処理が敷いた広さの点線で示す（字の大きさを変えたときと札は、その四角で）
        var dotted = lit == Part.Ground && !_live && Range.Source is not null;
        Fade.To(Range, dotted ? 1 : 0, 140);
        var box = lit switch { Part.Text => TextBox(), Part.Ground => GroundBox(0), _ => new Rect(0, 0, _w, _h) };
        var (x, y) = (Picture.Margin.Left, Picture.Margin.Top);
        _frame.Width = box.Width;
        _frame.Height = box.Height;
        _frame.Visibility = dotted ? Visibility.Collapsed : Visibility.Visible;
        Canvas.SetLeft(_frame, x + box.X);
        Canvas.SetTop(_frame, y + box.Y);
        for (var i = 0; i < 4; i++)
        {
            Canvas.SetLeft(_corners[i], x + (i % 2 == 0 ? box.X : box.Right) - 2.5);
            Canvas.SetTop(_corners[i], y + (i < 2 ? box.Y : box.Bottom) - 2.5);
            _corners[i].Visibility = _frame.Visibility;
        }
        // 線は、名札からまっすぐ上へ。着いた所の高さが、どの重なりかを表す
        foreach (var tag in _tags)
        {
            var top = y + (tag.Part switch { Part.Text => TextBox().Bottom, Part.Ground => GroundBox(0).Bottom, _ => _h });
            var at = Canvas.GetLeft(tag.Button) + 8 + 2.5;
            (tag.Line.X1, tag.Line.X2, tag.Line.Y1, tag.Line.Y2) = (at, at, Canvas.GetTop(tag.Button) - 2, top);
            Canvas.SetLeft(tag.Dot, at - 2.5);
            Canvas.SetTop(tag.Dot, top - 2.5);
        }
    }

    void Place()
    {
        var (w, h) = (Scene.ActualWidth, Scene.ActualHeight);
        if (w <= 0 || h <= 0) return;
        if (_small)
        {
            PlaceSmall();
            return;
        }
        var narrow = w < 640;
        double left = narrow ? 20 : 32, top = 88;
        _w = Math.Round(Math.Min(w - left * 2, h * 0.42 * _ratio));
        _h = Math.Round(_w / _ratio);
        Picture.Width = _w;
        Picture.Height = _h;
        Picture.Margin = new Thickness(left, top, 0, 0);
        var row = top + _h + 30;
        var step = Math.Round(_w / 3);
        for (var i = 0; i < _tags.Count; i++)
        {
            Canvas.SetLeft(_tags[i].Button, left - 8 + i * step + (i == 0 ? 8 : 0));
            Canvas.SetTop(_tags[i].Button, row);
            _tags[i].Button.MaxWidth = Math.Max(60, step - 8);
        }
        // 選ぶ物は、押した名札のすぐ下。右に入りきらなければ左へ寄せる。一言はその横（狭いときは出さない）
        var wide = narrow ? w - left * 2 : _open == Part.Text ? 300.0 : 190;
        var at = Math.Min(left + _tags.FindIndex(t => t.Part == _open) * step, w - left - wide);
        Options.Width = wide;
        Options.Margin = new Thickness(narrow ? left : at, row + 60, 0, 0);
        Options.MaxHeight = Math.Max(60, h - row - 60 - 8);
        Note.Visibility = narrow || _open == Part.Text ? Visibility.Collapsed : Visibility.Visible;
        Note.Margin = new Thickness(at + wide + 24, row + 67, 0, 0);
        Note.MaxWidth = Math.Max(80, w - left - at - wide - 24);
        Show();
    }

    /// <summary>小さな重ね窓: 見本・名札の段・選ぶ物を、すき間なく上から積む。</summary>
    void PlaceSmall()
    {
        const double bar = 50, grip = 42, buttons = 66;
        _w = SmallWidth;
        _h = Math.Round(Math.Min(_w / _ratio, 118));
        Picture.Width = _w;
        Picture.Height = _h;
        Picture.Margin = new Thickness(0);
        Plate.Width = _w;
        Plate.Height = bar;
        Plate.Margin = new Thickness(0, _h, 0, 0);
        var step = Math.Floor((_w - grip - buttons) / 3);
        for (var i = 0; i < _tags.Count; i++)
        {
            Canvas.SetLeft(_tags[i].Button, grip + i * step);
            Canvas.SetTop(_tags[i].Button, _h + 3);
            _tags[i].Button.MaxWidth = step;
        }
        var plates = new List<Rect> { new(0, 0, _w, _h + bar) };
        Options.Visibility = _open is null ? Visibility.Collapsed : Visibility.Visible;
        if (_open is { } open)
        {
            var wide = open == Part.Text ? 236.0 : 150;
            var at = Math.Min(grip + _tags.FindIndex(t => t.Part == open) * step, _w - wide);
            Options.Width = wide;
            Options.Margin = new Thickness(at, _h + bar, 0, 0);
            var part = _tags.First(t => t.Part == open).Options;
            part.Measure(new Size(wide, double.PositiveInfinity));
            var tall = Math.Min(Math.Ceiling(part.DesiredSize.Height), SmallHeight - _h - bar);
            Options.Height = tall;
            plates.Add(new(at, _h + bar, wide, tall));
        }
        Show();
        Shaped?.Invoke(plates, new Rect(0, _h, grip, bar));
    }

    void Say(string? text)
    {
        text ??= _open == Part.Mode
            ? Modes.FirstOrDefault(m => m.Id == Live.Str(Live.Settings, "mode", "replace"), Modes[0]).Note
            : Shapes.FirstOrDefault(s => s.Id == Shape, Shapes[0]).Note;
        if (Note.Text != text) Note.Text = text;
    }
}
