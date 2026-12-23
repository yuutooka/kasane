using System.Numerics;
using System.Text.Json;
using Kasane.Panel.Services;
using Microsoft.UI.Composition;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Hosting;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml.Media.Imaging;
using Windows.Foundation;
using Color = Windows.UI.Color;
using Path = Microsoft.UI.Xaml.Shapes.Path;
using Rectangle = Microsoft.UI.Xaml.Shapes.Rectangle;

namespace Kasane.Panel.Controls;

/// <summary>
/// kasane の仕事を 4 枚の紙で見せる絵（試し）。下から、画面・読んだ字の輪郭・字を消した背景・訳文。本体が進む順で、背景と訳文は本体でも別の層
/// （docs/architecture.md §6.2。訳が届いてから、字を消して背景を作り、訳を描く）。
/// 読んだ字から訳文へ渡る帯が翻訳で、本体と同じく 1 文に 1 つ。読んだ紙の灰色の箱は語で、本体の文字認識も語ごとに箱を持つ。
/// 語に触れると、訳文のどこに当たるかを示す。これは見本のために手で付けた対応で、本体は求めていない。
/// 名札は紙の左の余白に、紙と同じ面で刷る（切り取り線の点で絵と分ける）。翻訳の名札は帯の面に書く。
/// 止まっている間は斜めから見て離れていて、動くと正面を向いて 1 枚に重なる。
/// 動きは合成の明示のアニメーションだけで、毎コマの計算は UI のスレッドの外で進む。止まっている間は何も動かさない。
/// 字の輪郭・消した所の形・語の対応は sheets.json（見本の絵と同じ所。無ければ絵だけを出す）から読む。
/// </summary>
public sealed partial class SheetStack : UserControl
{
    public enum Sheet { Screen, Read, Ground, Text }

    /// <summary>翻訳の見せ方: 文ごとの帯か、語ごとの直線。</summary>
    public enum LinkStyle { Ribbon, Line }

    const float PictureWidth = 1280, PictureHeight = 314;
    /// <summary>離れているときの紙の高さ（絵の幅 690 のとき）。背景と訳文は、どちらも訳が届いた後に作って一緒に重ねるので、近くに置く。</summary>
    static readonly float[] Apart = [-262, -138, 82, 192];
    /// <summary>紙が動く長さ（ms）。</summary>
    const double Ms = 480;

    static readonly Windows.UI.ViewManagement.UISettings System = new();

    readonly Grid _root = new(), _world = new();
    /// <summary>つながりのうち、背景の紙の下を通る所と、突き抜けて訳文の紙へ届く所。</summary>
    readonly Grid _below = new() { IsHitTestVisible = false }, _above = new() { IsHitTestVisible = false };
    readonly Tilt _tilt = new();
    readonly Tilt.Layer[] _layers;
    /// <summary>紙の中の、絵の入る所（名札の余白の右）。</summary>
    readonly Grid[] _bodies = [new(), new(), new(), new()];
    /// <summary>名札と余白を分ける点の列。</summary>
    readonly Tilt.Dots[] _cuts = new Tilt.Dots[4];
    readonly Tilt.Dots[] _grids = [new(Color.FromArgb(0x5C, 0xD8, 0xDE, 0xE0)), new(Color.FromArgb(0x5C, 0xD8, 0xDE, 0xE0))];
    /// <summary>名札: 紙の 4 つと、最後が翻訳（帯の面に書く）。</summary>
    readonly Stub[] _stubs = [new(true, true), new(true, true), new(true, true), new(true, true), new(false, true)];
    readonly Button[] _buttons;
    readonly MatrixTransform _slant = new();
    /// <summary>紙の上の形（字・輪郭）の大きさ。紙の幅に合わせて替える。</summary>
    readonly List<ScaleTransform> _scales = [];
    readonly Compositor _compositor = Tilt.Compositor;
    /// <summary>紙の上の語の箱: 初めから敷く灰色の箱と、触れている間の白い箱・黒い字。</summary>
    sealed record Mark1(Rectangle Box, Rectangle Lit, Path Ink);
    /// <summary>語 1 つ。原文の中の幅（A〜B）と、訳文の中で当たる幅（C〜D。横の位置は見本の絵の中で）。訳文に出ない語は To が無い。</summary>
    sealed record Word(float A, float B, float C, float D, Mark1 From, Mark1? To, Path Below, Path Above);
    readonly List<Word> _words = [];
    /// <summary>1 文の翻訳の帯と、その両端の線。</summary>
    readonly Path _ribbon = new() { Fill = Rising(0x16, 0x62) }, _edge = new() { StrokeThickness = 1, Stroke = Rising(0x50, 0xE0) },
        _edgeAbove = new() { StrokeThickness = 1, Stroke = new SolidColorBrush(Color.FromArgb(0xE0, 255, 255, 255)) };
    /// <summary>文と字の広がり（見本の絵の中で）。</summary>
    (float Left, float Right, float Top, float Bottom) _read, _text;
    readonly CompositionColorBrush[] _frames = new CompositionColorBrush[4];
    readonly CompositionColorBrush _single;
    /// <summary>訳文の字（点が集まってから、左から現れる）。</summary>
    readonly Grid _written = new() { IsHitTestVisible = false };
    readonly InsetClip _writing;
    readonly Dust _dust = new();
    LinkStyle _style = LinkStyle.Ribbon;
    Word? _word;
    bool _pointed;
    readonly CompositionEasingFunction _ease;
    readonly Path? _groundLine;
    /// <summary>絵の幅、名札の余白の幅、紙の高さの単位。</summary>
    float _picture, _margin, _unit;
    bool _open = true;
    Sheet? _marked;

    public SheetStack()
    {
        IsTabStop = false;
        Content = _root;
        _root.Children.Add(_world);
        _ease = _compositor.CreateCubicBezierEasingFunction(new Vector2(0.3f, 0f), new Vector2(0.1f, 1f));
        _layers = [MakeLayer(Sheet.Screen), MakeLayer(Sheet.Read), MakeLayer(Sheet.Ground), MakeLayer(Sheet.Text)];
        _buttons = [.. _stubs.Select(Stub.Host<Button>)];
        for (var i = 0; i < _buttons.Length; i++)
        {
            Sheet? sheet = i < 4 ? (Sheet)i : null;
            _buttons[i].Tapped += (_, e) => e.Handled = true; // 紙の側でもう一度受けない
            _buttons[i].Click += (_, _) => Chosen?.Invoke(sheet);
        }

        var data = Read();
        var ink = new SolidColorBrush(Color.FromArgb(255, 255, 255, 255));
        // 紙の面: 何も無い所も 1 枚の紙に見えるように、ごく薄いガラスを敷く。背景の紙だけは暗くして、下から来るつながりが縁で裏へ沈むように
        Color[] faces = [Color.FromArgb(0x66, 0x0C, 0x10, 0x12), Color.FromArgb(0x12, 255, 255, 255), Color.FromArgb(0xB4, 0x0E, 0x12, 0x15), Color.FromArgb(0x12, 255, 255, 255)];
        for (var i = 0; i < 4; i++)
        {
            var paper = _layers[i].Paper;
            var face = new Rectangle { Fill = new SolidColorBrush(faces[i]), IsHitTestVisible = false };
            _faces[i] = face;
            paper.Children.Add(face);
            paper.Children.Add(_tabs[i] = new() { Fill = TabFill, HorizontalAlignment = HorizontalAlignment.Left, IsHitTestVisible = false });
            if (i is 1 or 3) paper.Children.Add(_grids[i / 2]);
            paper.Children.Add(_cuts[i] = new(Color.FromArgb(0xB0, 0xE8, 0xEC, 0xEE)));
            paper.Children.Add(Tilt.Frame(_frames[i] = _compositor.CreateColorBrush(FrameColor((Sheet)i, false))));
            paper.Children.Add(_bodies[i]);
            paper.Children.Add(_buttons[i]);
        }
        // 1 枚に重なったときの縁は、名札の余白を除いた絵のまわり
        _bodies[3].Children.Add(_singleFrame = Tilt.Frame(_single = _compositor.CreateColorBrush(Color.FromArgb(0x99, 255, 255, 255))));
        // 画面: 窓の絵そのもの
        Add(Sheet.Screen, Picture("before.png"));
        _writing = _compositor.CreateInsetClip();
        ElementCompositionPreview.GetElementVisual(_written).Clip = _writing;
        if (data is not null)
        {
            _read = Spread(data.En);
            _text = Spread(data.Jp);
            // 語の箱は字の下に敷く（触れたときの白い箱と黒い字だけは、上に重ねる）
            MakeWords(data);
            var read = Glyphs(data.En);
            read.Stroke = ink;
            read.StrokeThickness = 0.9;
            read.Fill = new SolidColorBrush(Color.FromArgb(0x8C, 0x0A, 0x0D, 0x0F));
            Add(Sheet.Read, read);
            // 背景: 元の字を消して塗り直した所だけ
            _groundLine = Glyphs(data.Soft);
            _groundLine.Stroke = new SolidColorBrush(Color.FromArgb(0x99, 255, 255, 255));
            _groundLine.StrokeThickness = 0.8;
            Add(Sheet.Ground, Picture("sheets-patch.png"), _groundLine);
            // 訳文: 字だけ
            var text = Glyphs(data.Jp);
            text.Fill = ink;
            _written.Children.Add(text);
            Add(Sheet.Text, _written);
            foreach (var w in _words)
            {
                Add(Sheet.Read, w.From.Lit, w.From.Ink);
                if (w.To is { } to) Add(Sheet.Text, to.Lit, to.Ink);
            }
            _below.Children.Add(_ribbon);
            _below.Children.Add(_edge);
            _above.Children.Add(_edgeAbove);
            Tones(0);
        }

        // 翻訳の名札は、帯の面に書く（帯と同じ傾き）
        var link = _buttons[4];
        link.VerticalAlignment = VerticalAlignment.Top;
        link.RenderTransform = _slant;
        link.PointerEntered += (_, _) => LinkPointed?.Invoke(true);
        link.PointerExited += (_, _) => LinkPointed?.Invoke(false);

        _world.Children.Add(_layers[0].Eye);
        _world.Children.Add(_layers[1].Eye);
        _world.Children.Add(_below);
        _world.Children.Add(link);
        _world.Children.Add(_layers[2].Eye);
        _world.Children.Add(_above);
        _world.Children.Add(_layers[3].Eye);
        _world.Children.Add(_dust);
        SizeChanged += (_, _) => Place();
    }

    readonly Rectangle[] _faces = new Rectangle[4];
    /// <summary>名札の余白の面。下の紙の線が、名札の字に重ならない濃さ。</summary>
    readonly Rectangle[] _tabs = new Rectangle[4];
    internal static SolidColorBrush TabFill => new(Color.FromArgb(0xDC, 0x15, 0x1B, 0x1F));
    readonly Grid _singleFrame;

    /// <summary>紙に触れた（null は離れた）・翻訳の名札に触れた・押した（null は翻訳）。</summary>
    public event Action<Sheet?>? Pointed;
    public event Action<bool>? LinkPointed;
    public event Action<Sheet?>? Chosen;

    /// <summary>紙が離れているか（止まっている間）。</summary>
    public bool Open => _open;

    /// <summary>1 枚に重なったときの絵の場所（この部品の中）。</summary>
    public Rect Single { get; private set; }

    static int At(Sheet? sheet) => sheet is { } s ? (int)s : 4;

    /// <summary>名札（null は翻訳）の、押す所と、名前・値。</summary>
    public Button ButtonOf(Sheet? sheet) => _buttons[At(sheet)];

    public void Say(Sheet? sheet, string name, string value)
    {
        _stubs[At(sheet)].Say(name, value);
        AutomationProperties.SetName(_buttons[At(sheet)], $"{name}、{value}");
    }

    public void UseFont(FontFamily family)
    {
        foreach (var stub in _stubs) stub.UseFont(family);
        PlaceLink();
    }

    /// <summary>紙を離す・重ねる。途中で替えても、今の位置から続く。</summary>
    public void SetOpen(bool open, bool animate = true)
    {
        if (_open == open) return;
        _open = open;
        Tones(animate && System.AnimationsEnabled ? Ms / 2 : 0);
        Pose(animate && System.AnimationsEnabled ? Ms : 0);
    }

    /// <summary>いま明るくしている紙。</summary>
    public Sheet? Marked => _marked;

    /// <summary>1 枚の縁と名札を明るくする（紙に触れている間）。紙は動かさない: 動かすと、翻訳のつながりが紙から離れて見えるため。</summary>
    public void Mark(Sheet? sheet)
    {
        if (_marked == sheet) return;
        _marked = sheet;
        for (var i = 0; i < _frames.Length; i++)
        {
            var mine = sheet is { } s && (int)s == i;
            var a = _compositor.CreateColorKeyFrameAnimation();
            a.InsertKeyFrame(1, FrameColor((Sheet)i, mine));
            a.Duration = TimeSpan.FromMilliseconds(System.AnimationsEnabled ? 140 : 1);
            _frames[i].StartAnimation("Color", a);
            _stubs[i].Light(mine);
        }
    }

    static Color FrameColor(Sheet sheet, bool marked) => Color.FromArgb(marked ? (byte)0xFF : sheet == Sheet.Screen ? (byte)0x99 : (byte)0x6A, 255, 255, 255);

    /// <summary>翻訳の見せ方。</summary>
    public LinkStyle Links
    {
        get => _style;
        set
        {
            if (_style == value) return;
            _style = value;
            Tones(0);
            PlaceLink();
        }
    }

    /// <summary>翻訳の名札に触れている間は、つながりを明るくする。</summary>
    public void MarkLinks(bool on)
    {
        if (_pointed == on) return;
        _pointed = on;
        _stubs[4].Light(on);
        Tones(System.AnimationsEnabled ? 120 : 0);
    }

    void PointAt(Word? word)
    {
        if (_word == word) return;
        _word = word;
        Tones(System.AnimationsEnabled ? 120 : 0);
    }

    /// <summary>確かめる用: 語に触れたときと同じ見た目。</summary>
    public void PreviewWord(int index)
    {
        if (index >= 0 && index < _words.Count) PointAt(_words[index]);
    }

    /// <summary>
    /// つながりと語の箱の濃さ。初めは全部同じ灰色で、触れた語の組だけを白くする。
    /// 訳文の側の箱は、語ごとの直線のときだけ初めから出す（本体は訳文を語に分けていないので）。
    /// 1 枚に重なったら、箱は消す（訳の上に灰色が残って見える）。
    /// </summary>
    void Tones(double ms)
    {
        const double box = 0.20, line = 0.42;
        var ribbon = _style == LinkStyle.Ribbon;
        foreach (var w in _words)
        {
            var mine = _open && _word == w;
            Show(w.From, _open ? box : 0, mine);
            if (w.To is { } to) Show(to, _open && !ribbon ? box : 0, mine);
            var link = w.To is null ? 0 : mine || (_pointed && !ribbon) ? 1 : ribbon ? 0 : line;
            Animate(w.Below, "Opacity", (float)link, ms);
            Animate(w.Above, "Opacity", (float)link, ms);
        }
        Animate(_ribbon, "Opacity", !ribbon ? 0 : _pointed ? 1 : 0.6f, ms);
        Animate(_edge, "Opacity", !ribbon ? 0 : _pointed ? 1 : 0.8f, ms);
        Animate(_edgeAbove, "Opacity", !ribbon ? 0 : _pointed ? 1 : 0.8f, ms);

        void Show(Mark1 mark, double rest, bool lit)
        {
            Animate(mark.Box, "Opacity", (float)rest, ms);
            Animate(mark.Lit, "Opacity", lit ? 1 : 0, ms);
            Animate(mark.Ink, "Opacity", lit ? 1 : 0, ms);
        }
    }

    // ---- 点の流れ ----

    /// <summary>
    /// 読んだ字の点が帯を上がって、訳文の字に集まる（紙が離れたとき）。左から順に着き、着いた所から字が現れる。
    /// from・to は字の中の点（見本の絵の中の位置、左から順）。
    /// </summary>
    public void Translate((float X, float Y, float Light)[] from, (float X, float Y, float Light)[] to, double delay)
    {
        if (!System.AnimationsEnabled || from.Length == 0 || to.Length == 0 || _picture <= 0) return;
        const double fly = 460, sweep = 260;
        var random = new Random(3);
        var motes = new Mote[to.Length];
        for (var i = 0; i < to.Length; i++)
        {
            var a = from[i * from.Length / to.Length];
            var b = to[i];
            motes[i] = new(Screen(a, 1), Screen(b, 3), 0.55f + 0.45f * random.NextSingle(), (float)(delay + b.X / PictureWidth * sweep + random.NextSingle() * 90));
        }
        _dust.Fly(motes, fly);
        // 着いた順に、字を左から現す（点より少し遅れて）
        _writing.StopAnimation("RightInset");
        _writing.RightInset = _picture;
        var write = _compositor.CreateScalarKeyFrameAnimation();
        write.InsertKeyFrame(0, _picture);
        write.InsertKeyFrame(1, 0, _compositor.CreateLinearEasingFunction());
        write.Duration = TimeSpan.FromMilliseconds(sweep + 160);
        write.DelayTime = TimeSpan.FromMilliseconds(delay + fly * 0.72);
        write.DelayBehavior = AnimationDelayBehavior.SetInitialValueBeforeDelay;
        _writing.StartAnimation("RightInset", write);

        Vector2 Screen((float X, float Y, float Light) dot, int sheet)
        {
            var p = Project(X(dot.X), Y(dot.Y), H(sheet));
            return new Vector2((float)p.X, (float)p.Y);
        }
    }

    /// <summary>頁を開いたとき: 名札の字が記号から決まる。</summary>
    public void PlayNames()
    {
        for (var i = 0; i < _stubs.Length; i++) _stubs[i].Play(i * 40);
    }

    /// <summary>離れているときの、紙の真ん中と絵の幅（その紙の中を開く頁が、ここから始まるように）。</summary>
    public (Point Center, double Width) PlaceOf(Sheet sheet) => (Project(X(PictureWidth / 2), 0, H((int)sheet)), _picture);

    // ---- 部品 ----

    Tilt.Layer MakeLayer(Sheet sheet)
    {
        var layer = Tilt.Make();
        layer.Paper.PointerEntered += (_, _) => Pointed?.Invoke(sheet);
        layer.Paper.PointerExited += (_, _) => Pointed?.Invoke(null);
        layer.Paper.Tapped += (_, _) => Chosen?.Invoke(sheet);
        return layer;
    }

    void Add(Sheet sheet, params UIElement[] parts)
    {
        foreach (var part in parts) _bodies[(int)sheet].Children.Add(part);
    }

    static Image Picture(string name)
    {
        var path = KasaneFiles.PathOf(global::System.IO.Path.Combine("panel-samples", name));
        return new Image { Stretch = Stretch.Fill, Source = File.Exists(path) ? new BitmapImage(new Uri(path)) : null };
    }

    /// <summary>点の並び（x, y, x, y, …）を 1 つの形にする。大きさは後から掛ける（作り直さない）。</summary>
    Path Glyphs(float[][] polygons)
    {
        var shape = new PathGeometry { FillRule = FillRule.EvenOdd };
        foreach (var p in polygons)
        {
            if (p.Length < 6) continue;
            var line = new PolyLineSegment();
            for (var i = 2; i + 1 < p.Length; i += 2) line.Points.Add(new Point(p[i] + 0.5, p[i + 1] + 0.5));
            shape.Figures.Add(new PathFigure { StartPoint = new Point(p[0] + 0.5, p[1] + 0.5), IsClosed = true, Segments = { line } });
        }
        var scale = new ScaleTransform();
        shape.Transform = scale;
        _scales.Add(scale);
        return new Path { Data = shape, IsHitTestVisible = false };
    }

    sealed record Data(float[][] En, float[][] Jp, float[][] Soft, float[][][] Words);

    static Data? Read()
    {
        try
        {
            var path = KasaneFiles.PathOf(global::System.IO.Path.Combine("panel-samples", "sheets.json"));
            if (!File.Exists(path)) return null;
            return JsonSerializer.Deserialize<Data>(File.ReadAllText(path), new JsonSerializerOptions { PropertyNameCaseInsensitive = true });
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException or JsonException)
        {
            return null;
        }
    }

    void MakeWords(Data data)
    {
        var taken = new HashSet<float[]>();
        foreach (var w in data.Words)
        {
            var (from, to) = (Within(data.En, w[0][0], w[0][1]), Within(data.Jp, w[1][0], w[1][1]));
            taken.UnionWith(from);
            Make(w[0][0], w[0][1], from, w[1], to);
        }
        // 訳文に出ない語（our）も、読んではいる。隣の字との間が空いた所で語に分ける
        var rest = data.En.Where(p => !taken.Contains(p)).OrderBy(p => Spread([p]).Left).ToList();
        while (rest.Count > 0)
        {
            var word = new List<float[]> { rest[0] };
            foreach (var p in rest.Skip(1))
                if (Spread([p]).Left - Spread([.. word]).Right < 20) word.Add(p);
            rest.RemoveAll(word.Contains);
            var span = Spread([.. word]);
            Make(span.Left, span.Right, [.. word], null, []);
        }

        void Make(float a, float b, float[][] from, float[]? at, float[][] to)
        {
            var word = new Word(a, b, at?[0] ?? 0, at?[1] ?? 0, Mark(Sheet.Read, from), at is null ? null : Mark(Sheet.Text, to), Link(_below), Link(_above));
            foreach (var box in new[] { word.From.Box, word.To?.Box }.OfType<Rectangle>())
            {
                box.PointerEntered += (_, _) => PointAt(word);
                box.PointerExited += (_, _) => PointAt(null);
            }
            _words.Add(word);
        }

        Mark1 Mark(Sheet sheet, float[][] letters)
        {
            var ink = Glyphs(letters);
            ink.Fill = new SolidColorBrush(Color.FromArgb(255, 0x0B, 0x0E, 0x10));
            var mark = new Mark1(Box(), Box(), ink);
            mark.Lit.IsHitTestVisible = false;
            Add(sheet, mark.Box);
            return mark;
        }

        static Path Link(Grid host)
        {
            var path = new Path { StrokeThickness = 1, Stroke = new SolidColorBrush(Color.FromArgb(255, 255, 255, 255)) };
            host.Children.Add(path);
            return path;
        }

        static float[][] Within(float[][] shapes, float left, float right) =>
            [.. shapes.Where(p => Spread([p]) is var s && (s.Left + s.Right) / 2 >= left - 2 && (s.Left + s.Right) / 2 <= right + 2)];
    }

    static (float Left, float Right, float Top, float Bottom) Spread(float[][] shapes)
    {
        var (left, right, top, bottom) = (float.MaxValue, float.MinValue, float.MaxValue, float.MinValue);
        foreach (var p in shapes)
            for (var i = 0; i + 1 < p.Length; i += 2)
            {
                (left, right) = (MathF.Min(left, p[i]), MathF.Max(right, p[i]));
                (top, bottom) = (MathF.Min(top, p[i + 1]), MathF.Max(bottom, p[i + 1]));
            }
        return (left, right, top, bottom);
    }

    static Rectangle Box() => new()
    {
        Fill = new SolidColorBrush(Color.FromArgb(255, 255, 255, 255)), HorizontalAlignment = HorizontalAlignment.Left, VerticalAlignment = VerticalAlignment.Top,
    };

    /// <summary>下（原文）は薄く、上（訳）へ行くほど濃い白。</summary>
    static LinearGradientBrush Rising(byte low, byte high) => new()
    {
        StartPoint = new Point(0, 1), EndPoint = new Point(0, 0),
        GradientStops =
        {
            new GradientStop { Offset = 0, Color = Color.FromArgb(low, 255, 255, 255) },
            new GradientStop { Offset = 1, Color = Color.FromArgb(high, 255, 255, 255) },
        },
    };

    // ---- 配置 ----

    Point Project(float x, float y, float h) => _tilt.Project(x, y, h);
    /// <summary>見本の絵の中の位置を、紙の真ん中からの位置に。</summary>
    float X(float x) => -_tilt.Width / 2 + _margin + x * _picture / PictureWidth;
    float Y(float y) => (y - PictureHeight / 2) * _picture / PictureWidth;
    /// <summary>離れているときの紙の高さ。</summary>
    float H(int sheet) => Apart[sheet] * _unit;

    /// <summary>語の箱が字の上下に空ける幅（見本の絵の中で）。</summary>
    const float Room = 8;

    /// <summary>
    /// つながりの上の点。原文の x が from の所から訳文の x が to の所へ、下から t の割合の高さ（0 は読んだ紙、1 は訳文の紙）。
    /// 字の上を通らないように、原文の奥の縁から、訳文の手前の縁へ渡す。
    /// </summary>
    Point Along(float from, float to, float t) =>
        Project(X(from + (to - from) * t), Y(_read.Top - Room + (_text.Bottom - _read.Top + Room * 2) * t), H(1) + (H(3) - H(1)) * t);

    Point Along(Word w, float t) => Along((w.A + w.B) / 2, (w.C + w.D) / 2, t);

    /// <summary>つながりを引く。背景の紙の高さで 2 つに切り、下は紙の裏、上は紙の手前に置く。</summary>
    void DrawLinks()
    {
        if (_words.Count == 0) return;
        var k = _picture / PictureWidth;
        var cut = (Apart[2] - Apart[1]) / (Apart[3] - Apart[1]);
        foreach (var w in _words)
        {
            Lay(w.From, w.A, w.B, _read);
            if (w.To is not { } to) continue;
            Lay(to, w.C, w.D, _text);
            w.Below.Data = new PathGeometry { Figures = { Line(false, Along(w, 0), Along(w, cut)) } };
            w.Above.Data = new PathGeometry { Figures = { Line(false, Along(w, cut), Along(w, 1)) } };
        }
        Point Left(float t) => Along(_read.Left, _text.Left, t);
        Point Right(float t) => Along(_read.Right, _text.Right, t);
        _ribbon.Data = new PathGeometry { Figures = { Line(true, Left(0), Right(0), Right(cut), Left(cut)) } };
        _edge.Data = new PathGeometry { Figures = { Line(false, Left(0), Left(cut)), Line(false, Right(0), Right(cut)) } };
        _edgeAbove.Data = new PathGeometry { Figures = { Line(false, Left(cut), Left(1)), Line(false, Right(cut), Right(1)) } };

        void Lay(Mark1 mark, float left, float right, (float Left, float Right, float Top, float Bottom) row)
        {
            foreach (var box in new[] { mark.Box, mark.Lit })
            {
                box.Margin = new Thickness((left - 6) * k, (row.Top - Room) * k, 0, 0);
                box.Width = (right - left + 12) * k;
                box.Height = (row.Bottom - row.Top + Room * 2) * k;
            }
        }
    }

    static PathFigure Line(bool closed, params Point[] points)
    {
        var figure = new PathFigure { StartPoint = points[0], IsClosed = closed, IsFilled = closed };
        foreach (var p in points.Skip(1)) figure.Segments.Add(new LineSegment { Point = p });
        return figure;
    }

    /// <summary>翻訳の名札を、帯の左の縁に沿って、読んだ紙と背景の紙の間に置く。横は帯の底の向き、縦は帯の立つ向き。</summary>
    void PlaceLink()
    {
        if (_words.Count == 0 || _picture <= 0)
        {
            _buttons[4].Visibility = Visibility.Collapsed;
            return;
        }
        Point left = Along(_read.Left, _text.Left, 0), right = Along(_read.Right, _text.Right, 0), top = Along(_read.Left, _text.Left, 1);
        var across = Unit(right, left);
        var up = Unit(top, left);
        // 背景の紙の手前の縁より下に収まる高さ（帯の下から）
        var front = Project(X(_read.Left), Y(PictureHeight), H(2));
        var room = left.Y - front.Y;
        var height = _stubs[4].Height;
        var lift = Math.Max(4, (room - height) * 0.42);
        _buttons[4].Visibility = Visibility.Visible;
        var at = new Point(left.X + up.X * (lift + height), left.Y + up.Y * (lift + height));
        _slant.Matrix = new Matrix(across.X, across.Y, -up.X, -up.Y, at.X, at.Y);

        static Point Unit(Point to, Point from)
        {
            var (x, y) = (to.X - from.X, to.Y - from.Y);
            var length = Math.Sqrt(x * x + y * y);
            return new Point(x / length, y / length);
        }
    }

    void Place()
    {
        var (w, h) = ((float)ActualWidth, (float)ActualHeight);
        if (w < 80 || h < 80) return;
        const float share = 0.27f; // 名札の余白は、絵の幅に対して
        _picture = MathF.Min(w * 0.97f / (1 + share), h * 1.12f);
        _margin = Math.Clamp(_picture * share, 116, 196);
        if (_picture + _margin > w * 0.97f) _picture = w * 0.97f - _margin;
        (_tilt.Width, _tilt.Height) = (_picture + _margin, _picture * PictureHeight / PictureWidth);
        // 紙の間は、窓の高さが余れば広げる（狭い窓で、紙だけが小さく固まらないように）
        var sin = MathF.Sin(Tilt.Lean * MathF.PI / 180);
        var flat = (_tilt.Height * 0.98f + _tilt.Width * 0.19f) * 0.643f;
        var stacked = (Apart[3] - Apart[0]) * _picture / 690 * sin;
        _unit = _picture / 690 * Math.Clamp((h * 0.94f - flat) / stacked, 0.6f, 1.75f);
        _tilt.Center = new Vector2(MathF.Round(w / 2), MathF.Round(h / 2 + (Apart[0] + Apart[3]) / 2 * _unit * sin));
        foreach (var layer in _layers) _tilt.Lay(layer);
        foreach (var body in _bodies) body.Margin = new Thickness(_margin, 0, 0, 0);
        foreach (var tab in _tabs) tab.Width = _margin;
        foreach (var scale in _scales) scale.ScaleX = scale.ScaleY = _picture / PictureWidth;
        var letters = Math.Clamp(_picture / 631, 0.72, 1.35);
        foreach (var stub in _stubs) stub.Lay(stub == _stubs[4] ? 190 * letters : _margin, Math.Round(27 * letters, 1), Math.Max(12, Math.Round(14 * letters, 1)), row: false);
        // 切り取り線と、紙の面の点の格子（絵の側だけ）
        const float step = 7;
        foreach (var cut in _cuts) cut.Set(Enumerable.Range(1, (int)(_tilt.Height / step) - 1).Select(i => new Vector2(_margin, i * _tilt.Height / (int)(_tilt.Height / step))), 2.6f);
        var pitch = _picture / 20;
        foreach (var grid in _grids)
            grid.Set(from row in Enumerable.Range(0, (int)(_tilt.Height / pitch) + 1) from column in Enumerable.Range(1, 19)
                     let y = _tilt.Height / 2 + (row - (int)(_tilt.Height / pitch) / 2f) * pitch
                     where y > 6 && y < _tilt.Height - 6
                     select new Vector2(_margin + column * pitch, y), 3f);
        DrawLinks();
        PlaceLink();
        // 1 枚に重なったとき: 絵を窓の幅いっぱい近くまで広げて、真ん中より少し上に（下に、名札の帯が付く）
        var grow = Math.Clamp(Math.Min(w * 0.94f / _picture, h * 0.6f / _tilt.Height), 1, 2.2f);
        var (cw, ch) = (_picture * grow, _tilt.Height * grow);
        var middle = new Vector2(w / 2, h * 0.44f);
        Single = new Rect(middle.X - cw / 2, middle.Y - ch / 2, cw, ch);
        _grow = grow;
        _shift = middle - (_tilt.Center + new Vector2(_margin / 2, 0));
        _world.CenterPoint = new Vector3(_tilt.Center + new Vector2(_margin / 2, 0), 0);
        Pose(0);
        Placed?.Invoke();
    }

    float _grow = 1;
    Vector2 _shift;

    /// <summary>大きさが決まった。</summary>
    public event Action? Placed;

    void Pose(double ms)
    {
        foreach (var layer in _layers)
        {
            Animate(layer.Lean, "Rotation", _open ? Tilt.Lean : 0, ms);
            Animate(layer.Turn, "Rotation", _open ? Tilt.Turn : 0, ms);
        }
        for (var i = 0; i < _layers.Length; i++) Animate(_layers[i].Paper, "Translation", new Vector3(0, 0, _open ? H(i) : i * 0.1f), ms);
        Animate(_world, "Scale", _open ? Vector3.One : new Vector3(_grow, _grow, 1), ms);
        Animate(_world, "Translation", _open ? Vector3.Zero : new Vector3(_shift, 0), ms);
        // 名札の余白・切り取り線・紙の縁は、離れている間だけ。重なったら、絵のまわりの縁 1 つにする
        foreach (var part in _faces.Cast<UIElement>().Concat(_tabs).Concat(_cuts).Concat(_grids)) Animate(part, "Opacity", _open ? 1 : 0, ms * 0.5);
        for (var i = 0; i < 4; i++)
        {
            Animate(_layers[i].Paper.Children.OfType<Grid>().First(g => g is not Tilt.Dots), "Opacity", _open ? 1 : 0, ms * 0.5);
            Animate(_stubs[i], "Opacity", _open ? 1 : 0, ms * 0.4, _open ? ms * 0.4 : 0);
            _buttons[i].IsHitTestVisible = _buttons[i].IsTabStop = _open;
        }
        Animate(_singleFrame, "Opacity", _open ? 0 : 1, ms * 0.5);
        // 重なると、読んだ字の輪郭とつながりの線は役目を終える
        Animate(_layers[1].Eye, "Opacity", _open ? 1 : 0, ms * 0.6, _open ? ms * 0.3 : 0);
        // つながりは紙と一緒には動かないので、閉じるときは紙が動き出す前に消し、離れるときは着いてから出す
        foreach (var host in new UIElement[] { _below, _above, _stubs[4] }) Animate(host, "Opacity", _open ? 1 : 0, _open ? ms * 0.5 : ms * 0.18, _open ? ms * 0.7 : 0);
        _buttons[4].IsHitTestVisible = _buttons[4].IsTabStop = _open;
        // 塗り直した所の輪郭は、離れている間の目印。重なったら、本物と同じく境目は見えない
        if (_groundLine is not null) Animate(_groundLine, "Opacity", _open ? 1 : 0, ms * 0.6);
    }

    ScalarKeyFrameAnimation Scalar(float to, double ms, double delay)
    {
        var a = _compositor.CreateScalarKeyFrameAnimation();
        a.InsertKeyFrame(1, to, _ease);
        a.Duration = TimeSpan.FromMilliseconds(Math.Max(1, ms));
        a.DelayTime = TimeSpan.FromMilliseconds(delay);
        return a;
    }

    void Animate(UIElement element, string property, float to, double ms, double delay = 0)
    {
        var a = Scalar(to, ms, delay);
        a.Target = property;
        element.StartAnimation(a);
    }

    void Animate(UIElement element, string property, Vector3 to, double ms)
    {
        var a = _compositor.CreateVector3KeyFrameAnimation();
        a.Target = property;
        a.InsertKeyFrame(1, to, _ease);
        a.Duration = TimeSpan.FromMilliseconds(Math.Max(1, ms));
        element.StartAnimation(a);
    }
}
