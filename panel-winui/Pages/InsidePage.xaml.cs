using Kasane.Panel.Controls;
using Kasane.Panel.Services;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml.Media.Animation;
using Microsoft.UI.Xaml.Shapes;
using Windows.Foundation;
using Color = Windows.UI.Color;
using Path = Microsoft.UI.Xaml.Shapes.Path;

namespace Kasane.Panel.Pages;

/// <summary>
/// 試作の窓の「背景」: 紙 1 枚を、中の処理（本体が進む順の部品）に分けて見せ、設定はその部品の所で選ぶ。
/// 部品を選ぶと、下の画面からその部品までを重ねた絵が正面に出て、右下にその部品の中身（選べる物か、拡大）が開く。
/// 後ろの画面だけを上へ送ると、画面が動いてから訳が追いつくまでの一瞬に、どの形なら元の字が隠れるかが、候補とできあがりで同時に見える。
/// 部品は表（MakeParts）で持つ。中の作りが変わったら、行を足し引きする。
/// </summary>
public sealed partial class InsidePage : UserControl
{
    /// <summary>部品 1 つ。Value は今の値（自動なら null）、Note は何をしているか。</summary>
    sealed record Part(string Id, string Name, Stage Stage, string Caption, Func<string?> Value, Func<FrameworkElement> Make)
    {
        public required RadioButton Tag { get; init; }
        public FrameworkElement? Detail { get; set; }
    }

    static readonly Color White = Color.FromArgb(255, 0xF5, 0xF5, 0xF3);
    static readonly Brush Ink = new SolidColorBrush(White);
    static readonly Brush Sub = new SolidColorBrush(Color.FromArgb(255, 0xB9, 0xC0, 0xC4));
    static readonly Brush Thin = new SolidColorBrush(Color.FromArgb(0x57, 255, 255, 255));
    static readonly Windows.UI.ViewManagement.UISettings System = new();

    static readonly (string Id, string Name, string Note)[] Shapes =
    [
        ("soft", "字形", "字に沿って覆い、縁を後ろの絵になじませる。後ろの絵がいちばん残る。"),
        ("rect", "矩形", "行を四角くぴったり覆う。画面が動くと、元の字が先にのぞく。"),
        ("brush", "広く覆う", "字のまわりまで覆う。画面が動いても、元の字がいちばん見えにくい。"),
        ("slip", "札", "覆った上に札を敷く。後ろの絵が何色でも読める。"),
    ];

    static readonly (string Id, string Name)[] Tones = [("auto", "自動"), ("dark", "黒い札"), ("light", "白い札")];

    readonly SampleParts _sample;
    readonly SampleView _front;
    /// <summary>後ろの画面のずれに付いて動く絵（正面の絵と、候補の絵）。</summary>
    readonly List<SampleView> _moving = [];
    readonly List<Part> _parts = [];
    readonly Dictionary<string, SampleView> _choices = [];
    readonly Dictionary<string, UIElement[]> _sheets = [];
    readonly Path _plate;
    /// <summary>束の紙に載せる絵（MakeParts が名札と一緒に足す）。</summary>
    readonly Dictionary<string, (UIElement[] Content, ScaleTransform[] Scales)> _papers = [];
    readonly Quad _beam = new();
    /// <summary>点が着くまで、正面の絵を替えるのを待つ。</summary>
    readonly DispatcherTimer _arrive = new();
    SampleLook _next;
    readonly Line _link = new() { Stroke = Ink, StrokeThickness = 1 }, _spine = new() { Stroke = Thin, StrokeThickness = 1 };
    readonly Ellipse _linkDot = new() { Width = 5, Height = 5, Fill = Ink };
    readonly TextBlock _shapeNote = Words("");
    readonly SampleView[] _toneViews = new SampleView[3];
    string _chosen = "shape";
    string? _pointed;
    /// <summary>選ぶ前に触れている形・札の色（null は、いまの設定）。</summary>
    string? _tryShape, _tryTone;

    public InsidePage(SampleParts sample)
    {
        _sample = sample;
        InitializeComponent();
        _front = new SampleView(sample);
        _moving.Add(_front);
        Front.Child = _front;
        Beam.Children.Add(_beam.Face);
        Beam.Children.Add(_beam.Sides);
        Leads.Children.Add(_spine);
        Leads.Children.Add(_link);
        Leads.Children.Add(_linkDot);

        // 束の紙: 下から、本体が進む順
        var plate = sample.Outline("plate", out var plateScale);
        _plate = plate;
        plate.Stroke = Ink;
        plate.StrokeThickness = 1;
        _papers["screen"] = ([Picture("before")], []);
        _papers["letters"] = ([Picture("mask"), Outline("mask", 0.55, out var mask)], [mask]);
        _papers["fill"] = ([Picture("fill"), Outline("mask", 0.45, out var fill)], [fill]);
        var shapes = new List<UIElement>();
        var scales = new List<ScaleTransform>();
        foreach (var (id, _, _) in Shapes)
        {
            _sheets[id] = [Picture(id), Outline(id, 0.8, out var scale)];
            foreach (var part in _sheets[id]) part.Opacity = 0;
            shapes.AddRange(_sheets[id]);
            scales.Add(scale);
        }
        _papers["shape"] = ([.. shapes], [.. scales]);
        _papers["plate"] = ([plate], [plateScale]);
        MakeParts();
        _come.Tick += (_, _) =>
        {
            _come.Stop();
            Fade.To(_front, 1, 180);
            Fade.To(CaptionPlate, 1, 180);
        };
        _arrive.Tick += (_, _) =>
        {
            _arrive.Stop();
            _front.Show(_next, 200);
        };

        Stack.Pointed += Point;
        Stack.Chosen += Choose;
        Stack.Placed += ms => Lines(ms);
        Stack.PointerWheelChanged += (_, e) =>
        {
            Step(e.GetCurrentPoint(Stack).Properties.MouseWheelDelta > 0 ? 1 : -1);
            e.Handled = true;
        };
        Moving.ValueChanged += (_, e) =>
        {
            foreach (var view in _moving) view.Shift = e.NewValue;
        };
        const string moving = "画面が動いてから訳が追いつくまでの一瞬を、後ろの画面だけを送ってまねます。元の字がのぞくかどうかは、背景の形で変わります";
        Tip.Set(Moving, moving);
        Tip.Set(MovingName, moving);
        // 正面の絵を上下に引いても、同じだけ送る
        _front.ShowDraggable();
        (double Y, double Value)? held = null;
        _front.PointerPressed += (_, e) =>
        {
            held = (e.GetCurrentPoint(this).Position.Y, Moving.Value);
            _front.CapturePointer(e.Pointer);
        };
        _front.PointerMoved += (_, e) =>
        {
            if (held is { } h && _front.PixelSize > 0) Moving.Value = Math.Clamp(h.Value + (h.Y - e.GetCurrentPoint(this).Position.Y) / _front.PixelSize, 0, Moving.Maximum);
        };
        _front.PointerReleased += (_, e) => _front.ReleasePointerCapture(e.Pointer);
        _front.PointerCaptureLost += (_, _) => held = null;
        Back.Click += (_, _) => Closed?.Invoke();
        List.Click += (_, _) => ListAsked?.Invoke();
        var escape = new Microsoft.UI.Xaml.Input.KeyboardAccelerator { Key = Windows.System.VirtualKey.Escape };
        escape.Invoked += (_, e) => { e.Handled = true; Closed?.Invoke(); };
        KeyboardAcceleratorPlacementMode = Microsoft.UI.Xaml.Input.KeyboardAcceleratorPlacementMode.Hidden;
        KeyboardAccelerators.Add(escape);
        Scene.SizeChanged += (_, _) => Place();
        Live.Changed += Show;
        Choose("shape");
    }

    /// <summary>戻る・一覧の頁を開く。</summary>
    public event Action? Closed;
    public event Action? ListAsked;

    /// <summary>
    /// 頁を開いたとき: ホームで押した紙（from は、この頁の中での真ん中と絵の幅）が束の場所へ移りながら、部品に分かれる。
    /// 正面の絵は、同じ紙から飛んだ点が集まってできる。焦点は、いま見ている部品に置く。
    /// </summary>
    public void Enter((Point Center, double Width)? from = null)
    {
        UpdateLayout();
        Stack.Spread(from is { } f ? (new Point(f.Center.X - Stack.Margin.Left, f.Center.Y - Stack.Margin.Top), f.Width) : null, Leads, Beam);
        Stack.PlayNames(delay: 120);
        Cipher.To(Title, "背景", again: true);
        if (from is { } start && System.AnimationsEnabled)
        {
            var home = new Tilt { Center = new((float)start.Center.X, (float)start.Center.Y), Width = (float)start.Width, Height = (float)(start.Width * SampleParts.Height / SampleParts.Width) };
            var k = start.Width / SampleParts.Width;
            Fly((x, y) => home.Project((float)((x - SampleParts.Width / 2) * k), (float)((y - SampleParts.Height / 2) * k), 0) is var p ? new((float)p.X, (float)p.Y) : default);
            Fade.To(_front, 0, 1);
            Fade.To(CaptionPlate, 0, 1);
            _come.Stop();
            _come.Start();
        }
        Current.Tag.Focus(FocusState.Pointer);
    }

    /// <summary>開いたときの点が着いたら、正面の絵を出す。</summary>
    readonly DispatcherTimer _come = new() { Interval = TimeSpan.FromMilliseconds(300) };

    /// <summary>点が渡る長さ（ms）。</summary>
    const double FlyMs = 380;

    /// <summary>選んだ部品の絵の点を、from の所から正面の絵の同じ所へ飛ばす。</summary>
    void Fly(Func<double, double, global::System.Numerics.Vector2> from)
    {
        var name = Current.Stage switch { Stage.Screen => "screen", Stage.Letters => "letters", Stage.Fill => "fill", Stage.Plate => "slip", _ => Shape };
        var dots = _sample.Dots(name).AsEnumerable();
        if (Current.Stage >= Stage.Shape) dots = dots.Concat(_sample.Dots("text").Where((_, i) => i % 2 == 0)); // できあがりには訳文も載る
        var (left, top, k) = (Front.Margin.Left, Front.Margin.Top, Front.Width / SampleParts.Width);
        var random = new Random(5);
        Sparks.Fly([.. dots.Select(d => new Mote(from(d.X, d.Y), new((float)(left + d.X * k), (float)(top + d.Y * k)), d.Light, random.NextSingle() * 130))], FlyMs);
    }

    public void UseFont(FontFamily family)
    {
        Title.FontFamily = Caption.FontFamily = MovingName.FontFamily = family;
        FontFamily = family;
        Stack.UseFont(family);
    }

    /// <summary>確かめる用: 選ぶ部品と、画面の動き（0〜56）、選ぶ前に触れた形。</summary>
    public void Preview(string part, double moving, string? shape)
    {
        Choose(part);
        Moving.Value = moving;
        _tryShape = shape;
        Show();
    }

    Part Current => _parts.First(p => p.Id == _chosen);

    // ---- 部品の表 ----

    void MakeParts()
    {
        Add("screen", "画面", Stage.Screen, "アプリの画面の写し", () => "そのまま", Overlay);
        Add("letters", "字の所", Stage.Letters, "消す所", () => null, Letters);
        Add("fill", "埋めた色", Stage.Fill, "字を消したあと", () => null, Fill);
        Add("shape", "形", Stage.Shape, "できあがり", () => Name(Shapes.Select(s => (s.Id, s.Name)), "shape", "soft"), ShapeChoices);
        Add("plate", "札", Stage.Plate, "できあがり", () => Name(Tones, "slip_tone", "auto"), Plate);

        static string Name(IEnumerable<(string Id, string Name)> items, string key, string fallback)
        {
            var now = Live.Str(Live.Settings, key, fallback);
            return items.FirstOrDefault(i => i.Id == now, items.First()).Name;
        }
    }

    void Add(string id, string name, Stage stage, string caption, Func<string?> value, Func<FrameworkElement> make)
    {
        var (content, scales) = _papers[id];
        var tag = Stack.Add(id, "inside-part", content, scales);
        tag.Checked += (_, _) => Choose(id);
        tag.KeyDown += (_, e) =>
        {
            if (e.Key is not (Windows.System.VirtualKey.Up or Windows.System.VirtualKey.Down)) return;
            Step(e.Key == Windows.System.VirtualKey.Up ? 1 : -1);
            Current.Tag.Focus(FocusState.Keyboard);
            e.Handled = true;
        };
        _parts.Add(new(id, name, stage, caption, value, make) { Tag = tag });
    }

    static TextBlock Words(string text) => new() { Text = text, FontSize = 12.5, LineHeight = 20, TextWrapping = TextWrapping.Wrap, Foreground = Sub };

    /// <summary>画面: 上に重ねる物だけを見せる（画面そのものは変えない）。</summary>
    FrameworkElement Overlay()
    {
        _overlay = View(new Rect(0, 0, SampleParts.Width, SampleParts.Height), Stage.Shape, moving: false);
        return new StackPanel { Spacing = 12, Children = { Framed(_overlay), Words("画面は書き換えない。上に重ねるのは、これだけ。") } };
    }

    SampleView? _overlay;

    /// <summary>字の所: 見つけた字と、一緒に消すまわりを大きく。</summary>
    FrameworkElement Letters() => new StackPanel
    {
        Spacing = 12,
        Children =
        {
            Framed(View(new Rect(126, 84, 236, 124), Stage.Letters, moving: false)),
            Words("白が字、灰色が一緒に消す所。字のにじみと、色が急に変わる所は、まわりまで広めに取る。"),
        },
    };

    /// <summary>埋めた色: 元の画面 → 字を見つける → まわりの色で埋める、を同じ所の 3 枚で。</summary>
    FrameworkElement Fill()
    {
        var row = new Grid { ColumnSpacing = 10 };
        foreach (var (stage, name) in new[] { (Stage.Screen, "元の画面"), (Stage.Letters, "消す所"), (Stage.Fill, "埋めたあと") })
        {
            var at = row.ColumnDefinitions.Count;
            row.ColumnDefinitions.Add(new ColumnDefinition());
            var one = new StackPanel { Spacing = 5, Children = { Framed(View(new Rect(136, 92, 220, 124), stage, moving: false)), new TextBlock { Text = name, FontSize = 12.5, Foreground = Sub } } };
            Grid.SetColumn(one, at);
            row.Children.Add(one);
        }
        var past = new ToggleSwitch { OnContent = "", OffContent = "", MinWidth = 0, VerticalAlignment = VerticalAlignment.Center };
        AutomationProperties.SetName(past, "前に見えていた画素を使う（試験中）");
        Bind.Toggle(past, "temporal_ground", false);
        return new StackPanel
        {
            Spacing = 12,
            Children =
            {
                row,
                Words("字を消した所を、まわりの色から作って埋める。"),
                Beside(past, Words("動く場面では、前に見えていた画素を使う（試験中）")),
            },
        };
    }

    static Grid Beside(FrameworkElement first, FrameworkElement second)
    {
        var row = new Grid { ColumnSpacing = 6, ColumnDefinitions = { new ColumnDefinition { Width = GridLength.Auto }, new ColumnDefinition() }, Children = { first, second } };
        second.VerticalAlignment = VerticalAlignment.Center;
        Grid.SetColumn(second, 1);
        return row;
    }

    /// <summary>形: 4 つの候補を、本物の絵で。</summary>
    FrameworkElement ShapeChoices()
    {
        var grid = _shapeGrid;
        var radios = new RadioButton[Shapes.Length];
        for (var i = 0; i < Shapes.Length; i++)
        {
            var (id, name, note) = Shapes[i];
            var view = _choices[id] = View(new Rect(0, 62, 560, 176), Stage.Shape, moving: true);
            var radio = radios[i] = Choice(name, note, view, grid, i, "inside-shape");
            radio.PointerEntered += (_, _) => Try(id);
            radio.PointerExited += (_, _) => Try(null);
            radio.GotFocus += (_, _) => { if (radio.FocusState == FocusState.Keyboard) Cipher.To(_shapeNote, note); };
        }
        Arrange();
        Bind.Radios(radios, "shape", [.. Shapes.Select(s => s.Id)], "soft");
        return new StackPanel { Spacing = 12, Children = { grid, _shapeNote } };

        void Try(string? id)
        {
            _tryShape = id;
            Show();
        }
    }

    /// <summary>札: 色と濃さ。</summary>
    FrameworkElement Plate()
    {
        var grid = new Grid { ColumnSpacing = 8 };
        var radios = new RadioButton[Tones.Length];
        for (var i = 0; i < Tones.Length; i++)
        {
            var (id, name) = Tones[i];
            var view = _toneViews[i] = View(new Rect(0, 78, 330, 132), Stage.Plate, moving: true);
            grid.ColumnDefinitions.Add(new ColumnDefinition());
            var radio = radios[i] = Choice(name, id == "auto" ? "字の明るさと逆の色にする" : name, view, grid, i, "inside-tone", rows: false);
            radio.PointerEntered += (_, _) => Try(id);
            radio.PointerExited += (_, _) => Try(null);
        }
        Bind.Radios(radios, "slip_tone", [.. Tones.Select(t => t.Id)], "auto");
        var strength = new Slider { Minimum = 20, Maximum = 95, StepFrequency = 1, VerticalAlignment = VerticalAlignment.Center, IsThumbToolTipEnabled = false };
        AutomationProperties.SetName(strength, "札の濃さ");
        var shown = new TextBlock { FontSize = 12.5, Foreground = Ink, VerticalAlignment = VerticalAlignment.Center, Width = 38, TextAlignment = TextAlignment.Right };
        Bind.Slider(strength, "slip_opacity", 0.6, 0.01, shown: v => { shown.Text = $"{v:0}%"; _strength = v / 100; Show(); });
        var name1 = new TextBlock { Text = "濃さ", FontSize = 13, Foreground = Sub, VerticalAlignment = VerticalAlignment.Center };
        var row = new Grid { ColumnSpacing = 12, ColumnDefinitions = { new ColumnDefinition { Width = GridLength.Auto }, new ColumnDefinition(), new ColumnDefinition { Width = GridLength.Auto } }, Children = { name1, strength, shown } };
        Grid.SetColumn(strength, 1);
        Grid.SetColumn(shown, 2);
        return new StackPanel { Spacing = 12, Children = { grid, row, Words("覆った上に札を敷き、その上に訳を描く。") } };

        void Try(string? id)
        {
            _tryTone = id;
            Show();
        }
    }

    double? _strength;
    readonly Grid _shapeGrid = new() { ColumnSpacing = 10, RowSpacing = 10 };

    /// <summary>
    /// 形の候補の並べ方: 右の列に高さがあれば、1 行をまるごと見せて縦に 4 つ。狭い窓で横に余裕があれば横に 4 つ。どちらでもなければ 2 列。
    /// </summary>
    void Arrange()
    {
        var line = new Rect(0, 62, SampleParts.Width, 176);
        var tall = !_narrow && Details.MaxHeight >= 4 * (Detail.Width * line.Height / line.Width + 27) + 3 * 10 + 60;
        var columns = tall ? 1 : _narrow && Detail.Width >= 560 ? 4 : 2;
        foreach (var view in _choices.Values)
        {
            view.Crop = tall ? line : new Rect(0, 62, 560, 176);
            Fit(view);
        }
        if (_shapeGrid.ColumnDefinitions.Count == columns) return;
        _shapeGrid.ColumnDefinitions.Clear();
        _shapeGrid.RowDefinitions.Clear();
        for (var i = 0; i < columns; i++) _shapeGrid.ColumnDefinitions.Add(new ColumnDefinition());
        for (var i = 0; i < 4 / columns; i++) _shapeGrid.RowDefinitions.Add(new RowDefinition { Height = GridLength.Auto });
        foreach (var child in _shapeGrid.Children.OfType<RadioButton>())
        {
            var i = _shapeGrid.Children.IndexOf(child);
            Grid.SetColumn(child, i % columns);
            Grid.SetRow(child, i / columns);
        }
    }

    RadioButton Choice(string name, string note, SampleView view, Grid grid, int at, string group, bool rows = true)
    {
        var radio = new RadioButton { Style = (Style)Resources["NeoChoice"], GroupName = group, Content = name, Tag = view };
        AutomationProperties.SetHelpText(radio, note);
        AutomationProperties.SetName(radio, name);
        if (!rows) Grid.SetColumn(radio, at);
        grid.Children.Add(radio);
        return radio;
    }

    SampleView View(Rect crop, Stage stage, bool moving)
    {
        var view = new SampleView(_sample, crop);
        view.Height = 60;
        view.SizeChanged += (_, _) => Fit(view);
        view.Show(new(stage, "soft", false, 0.6, false, stage != Stage.Screen));
        if (moving) _moving.Add(view);
        view.Shift = moving ? Moving.Value : 0;
        return view;
    }

    /// <summary>絵の高さを、出ている幅と見せる所の比に合わせる。</summary>
    static void Fit(SampleView view)
    {
        var height = Math.Round(view.ActualWidth * view.Ratio);
        if (height > 0 && Math.Abs(height - view.Height) > 0.5) view.Height = height;
    }

    static Border Framed(UIElement child) => new() { BorderBrush = new SolidColorBrush(Color.FromArgb(0x38, 255, 255, 255)), BorderThickness = new Thickness(1), Child = child };

    Image Picture(string name) => new() { Stretch = Stretch.Fill, Source = _sample.Picture(name, 720), IsHitTestVisible = false };

    Path Outline(string name, double strength, out ScaleTransform scale)
    {
        var line = _sample.Outline(name, out scale);
        line.Stroke = new SolidColorBrush(Color.FromArgb((byte)(255 * strength), 255, 255, 255));
        line.StrokeThickness = 0.9;
        return line;
    }

    // ---- 選ぶ・触れる ----

    void Choose(string id)
    {
        var changed = _chosen != id || Current.Detail is null;
        _chosen = id;
        if (Current.Tag.IsChecked != true)
        {
            Current.Tag.IsChecked = true; // ここからもう一度呼ばれる
            return;
        }
        if (changed)
        {
            if (Current.Detail is null)
            {
                Current.Detail = Current.Make();
                Detail.Children.Add(Current.Detail);
                Live.Sync(); // 作ったばかりの部品に、いまの設定を入れる
            }
            foreach (var part in _parts)
                if (part.Detail is { } detail) detail.Visibility = part.Id == id ? Visibility.Visible : Visibility.Collapsed;
            Details.ChangeView(null, 0, null, true);
        }
        // 選んだ部品の絵の点が、正面の絵になる
        if (changed && IsLoaded && Stack.ActualWidth > 0 && System.AnimationsEnabled && !_come.IsEnabled)
        {
            _flying = true;
            var at = new global::System.Numerics.Vector2((float)Stack.Margin.Left, (float)Stack.Margin.Top);
            Fly((x, y) => Stack.At(id, x, y) + at);
        }
        Show();
        _flying = false;
        Lines(220);
    }

    /// <summary>1 つ上（下）の部品へ。</summary>
    void Step(int by)
    {
        var on = _parts.Where(p => p.Id != "plate" || Shape == "slip").ToList();
        var next = on.IndexOf(Current) + by;
        if (next >= 0 && next < on.Count) Choose(on[next].Id);
    }

    /// <summary>点が飛んでいる（正面の絵は、着いてから替える）。</summary>
    bool _flying;

    void Point(string? id)
    {
        if (_pointed == id) return;
        _pointed = id;
        Show();
    }

    // ---- 見え方 ----

    string Shape => _tryShape ?? Live.Str(Live.Settings, "shape", "soft");

    void Show()
    {
        var ms = System.AnimationsEnabled ? 180 : 0;
        var shape = Shape;
        var slip = shape == "slip";
        // 選んでいた札が無くなったら、1 つ下の「形」へ（触れている間だけの替わりでは動かさない）
        if (_chosen == "plate" && !slip)
        {
            Choose("shape");
            return;
        }
        Stack.Use(slip ? ["screen", "letters", "fill", "shape", "plate"] : ["screen", "letters", "fill", "shape"]);
        Stack.Light(_chosen, _pointed ?? "");
        foreach (var (id, parts) in _sheets)
            foreach (var part in parts) Fade.To(part, id == shape ? 1 : 0, ms);

        var light = (_tryTone ?? Live.Str(Live.Settings, "slip_tone", "auto")) == "light"; // 見本の字は明るいので、自動は黒い札
        var strength = Math.Clamp(_strength ?? Live.Num(Live.Settings["slip_opacity"]) ?? 0.6, 0.2, 0.95);
        _plate.Fill = new SolidColorBrush(light ? Color.FromArgb((byte)(255 * strength), 236, 239, 244) : Color.FromArgb((byte)(255 * strength), 22, 24, 30));

        var stage = Current.Stage;
        _next = new(stage, shape, light, strength, stage >= Stage.Shape, true);
        if (_flying)
        {
            _arrive.Interval = TimeSpan.FromMilliseconds(FlyMs * 0.62);
            _arrive.Stop();
            _arrive.Start();
        }
        else if (!_arrive.IsEnabled) _front.Show(_next, ms);
        foreach (var (id, view) in _choices) view.Show(new(Stage.Shape, id, light, strength, id == "slip", true, Tint: true), ms);
        _overlay?.Show(new(Stage.Shape, shape, light, strength, true, false, Alone: true), ms);
        for (var i = 0; i < Tones.Length; i++) _toneViews[i]?.Show(new(Stage.Plate, "slip", Tones[i].Id == "light", strength, true, false), ms);
        Cipher.To(Caption, Current.Caption);
        Cipher.To(_shapeNote, Shapes.FirstOrDefault(s => s.Id == shape, Shapes[0]).Note);

        foreach (var part in _parts)
        {
            var value = part.Value() ?? "自動";
            Stack.Say(part.Id, part.Name, value);
            AutomationProperties.SetName(part.Tag, $"{part.Name}、{value}");
        }
    }

    // ---- 置き場所 ----

    void Place()
    {
        var (w, h) = (Scene.ActualWidth, Scene.ActualHeight);
        if (w <= 0 || h <= 0) return;
        const double top = 70;
        var narrow = _narrow = w < 720;
        double side = narrow ? 20 : 32, wide = w - side * 2;
        // 右の列（中身）の左端。広い・低い窓では、正面の絵を左の列に入れて、右の列を上から使う
        var at = side + Math.Round(wide * 0.64);
        var beside = !narrow && wide * _front.Ratio > h * 0.4;
        var fw = Math.Round(beside ? wide * 0.61 : wide);
        var fh = Math.Round(fw * _front.Ratio);
        (Front.Width, Front.Height, Front.Margin) = (fw, fh, new Thickness(side, top, 0, 0));
        (FrontLine.Width, FrontLine.Height, FrontLine.Margin) = (fw, fh, Front.Margin);
        var row = top + fh + 5;
        CaptionPlate.Margin = new Thickness(side, top + fh, 0, 0);
        double zone = row + 34, left = h - zone - 10;
        if (!narrow)
        {
            (Stack.Width, Stack.Height, Stack.Margin) = (Math.Round(wide * 0.61), left, new Thickness(side, zone, 0, 0));
            var from = beside ? top - 6 : row;
            (Motion.Width, Motion.Margin) = (w - side - at, new Thickness(at, from, 0, 0));
            (Details.Width, Details.MaxHeight, Details.Margin) = (w - side - at, h - from - 44, new Thickness(at, from + 42, 0, 0));
        }
        else
        {
            // 狭い窓は縦に: 束、画面の動き、中身
            var part = Math.Round(Math.Clamp(left * 0.42, 140, 260));
            (Stack.Width, Stack.Height, Stack.Margin) = (wide, part, new Thickness(side, zone, 0, 0));
            (Motion.Width, Motion.Margin) = (wide, new Thickness(side, zone + part + 2, 0, 0));
            (Details.Width, Details.MaxHeight, Details.Margin) = (wide, Math.Max(80, left - part - 36), new Thickness(side, zone + part + 40, 0, 0));
        }
        Detail.Width = Details.Width;
        Arrange();
        Lines();
    }

    bool _narrow;

    /// <summary>部品・正面の絵・中身をつなぐ線。紙が動くときは、同じ長さと曲線で一緒に動かす。</summary>
    void Lines(double ms = 0)
    {
        if (Scene.ActualWidth <= 0 || Stack.ActualWidth <= 0) return;
        if (!System.AnimationsEnabled) ms = 0;
        var story = new Storyboard();
        var (x, y) = (Stack.Margin.Left, Stack.Margin.Top);
        // 選んだ部品の奥の縁から、正面の絵の下の縁へ、まっすぐ上がる帯
        var (a, b) = Stack.Back(_chosen);
        var bottom = Front.Margin.Top + Front.Height;
        Point p1 = new(a.X + x, a.Y + y), p2 = new(b.X + x, b.Y + y);
        foreach (var (point, property, at) in _beam.Corners(p1, p2, new Point(p2.X, bottom), new Point(p1.X, bottom))) GoTo(point, property, at);
        // 選んだ部品の右の縁から、中身へ
        var right = Stack.Right(_chosen);
        var (rx, ry) = (right.X + x, right.Y + y);
        _link.Visibility = _linkDot.Visibility = _spine.Visibility = _narrow ? Visibility.Collapsed : Visibility.Visible;
        var edge = Details.Margin.Left - 16;
        Go(_link, "X1", rx);
        Go(_link, "X2", edge);
        Go(_link, "Y1", ry);
        Go(_link, "Y2", ry);
        Go(_linkDot, "(Canvas.Left)", rx - 2.5);
        Go(_linkDot, "(Canvas.Top)", ry - 2.5);
        var top = Details.Margin.Top;
        (_spine.X1, _spine.X2) = (edge, edge);
        Go(_spine, "Y1", Math.Min(top, ry));
        Go(_spine, "Y2", Math.Max(ry, Scene.ActualHeight - 14));
        story.Begin();

        KeySpline Curve() => new() { ControlPoint1 = new Point(0.3, 0), ControlPoint2 = new Point(0.1, 1) }; // PartStack の曲線と同じ
        void Go(DependencyObject target, string property, double to)
        {
            var a = new DoubleAnimationUsingKeyFrames { EnableDependentAnimation = true, KeyFrames = { new SplineDoubleKeyFrame { Value = to, KeyTime = TimeSpan.FromMilliseconds(ms), KeySpline = Curve() } } };
            Storyboard.SetTarget(a, target);
            Storyboard.SetTargetProperty(a, property);
            story.Children.Add(a);
        }
        void GoTo(DependencyObject target, string property, Point to)
        {
            var a = new PointAnimationUsingKeyFrames { EnableDependentAnimation = true, KeyFrames = { new SplinePointKeyFrame { Value = to, KeyTime = TimeSpan.FromMilliseconds(ms), KeySpline = Curve() } } };
            Storyboard.SetTarget(a, target);
            Storyboard.SetTargetProperty(a, property);
            story.Children.Add(a);
        }
    }

    /// <summary>4 つの角を動かせる帯: 薄い面と、左右の 2 本の線。</summary>
    sealed class Quad
    {
        readonly PathFigure _face = new() { IsClosed = true, IsFilled = true, Segments = { new LineSegment(), new LineSegment(), new LineSegment() } };
        readonly PathFigure _left = new() { IsFilled = false, Segments = { new LineSegment() } }, _right = new() { IsFilled = false, Segments = { new LineSegment() } };

        public Path Face { get; }
        public Path Sides { get; }

        public Quad()
        {
            Face = new() { Data = new PathGeometry { Figures = { _face } }, Fill = Rising(0x26, 0x08) };
            Sides = new() { Data = new PathGeometry { Figures = { _left, _right } }, Stroke = Rising(0xC0, 0x50), StrokeThickness = 1 };
        }

        /// <summary>下の左右・上の右左の角を、どの部品のどの値で動かすか。</summary>
        public IEnumerable<(DependencyObject, string, Point)> Corners(Point lowLeft, Point lowRight, Point highRight, Point highLeft) =>
        [
            (_face, "StartPoint", lowLeft), (_face.Segments[0], "Point", lowRight), (_face.Segments[1], "Point", highRight), (_face.Segments[2], "Point", highLeft),
            (_left, "StartPoint", lowLeft), (_left.Segments[0], "Point", highLeft), (_right, "StartPoint", lowRight), (_right.Segments[0], "Point", highRight),
        ];
    }

    /// <summary>下（部品）と上（正面の絵）の濃さ。</summary>
    static LinearGradientBrush Rising(byte low, byte high) => new()
    {
        StartPoint = new Point(0, 1), EndPoint = new Point(0, 0),
        GradientStops =
        {
            new GradientStop { Offset = 0, Color = Color.FromArgb(low, 255, 255, 255) },
            new GradientStop { Offset = 1, Color = Color.FromArgb(high, 255, 255, 255) },
        },
    };
}
