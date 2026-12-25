using System.Numerics;
using Kasane.Panel.Services;
using Microsoft.UI.Composition;
using Microsoft.UI.Xaml.Controls;
using Windows.Foundation;

namespace Kasane.Panel.Controls;

/// <summary>いまの背景の形と、札の色・濃さ。</summary>
public readonly record struct Dress(string Shape, bool Light, float Strength);

/// <summary>選ぶ場面（Zones）で、画面の絵の上に載る物。区切りごとに 1 つと、窓いっぱいに広げて見せる絵のために 1 つずつ作る。</summary>
public abstract class Act
{
    public ContainerVisual All { get; } = Tilt.Compositor.CreateContainerVisual();

    /// <summary>載せた物のいちばん上（区切りの中の高さ）。説明は、これより上に出す。</summary>
    public float Top { get; protected set; }

    /// <summary>区切りの四角に合わせて置く。whole は、窓いっぱいの 1 枚として。</summary>
    public abstract void Put(Zones.Place place, bool whole);

    /// <summary>背景の形や札の色が変わった。</summary>
    public virtual void Wear(Dress dress) { }

    /// <summary>指している間だけ動く物を、動かす・ふだんの姿に戻す。</summary>
    public virtual void Play(bool on) { }

    /// <summary>入れた・切った（いくつでも入れられる場面）。animate は、目の前で押されたか。</summary>
    public virtual void Switch(bool on, bool animate) { }

    protected static SpriteVisual Sprite(CompositionBrush brush, Rect rect)
    {
        var visual = Tilt.Compositor.CreateSpriteVisual();
        (visual.Brush, visual.Offset, visual.Size) = (brush, new Vector3((float)rect.X, (float)rect.Y, 0), new Vector2((float)rect.Width, (float)rect.Height));
        return visual;
    }
}

/// <summary>画面の文のひとそろい（位置の単位は絵の画素）: 塗った地・札・塗った範囲を囲む点（札は、暗くて見えない縁だけの線）と訳文、または原文。</summary>
public sealed class Words : Act
{
    readonly StageSet _set;
    readonly SpriteVisual _ground, _plate, _line, _en, _ja;
    /// <summary>訳文の側（塗った地から上）と、原文の側。</summary>
    readonly ContainerVisual _after = Tilt.Compositor.CreateContainerVisual(), _before = Tilt.Compositor.CreateContainerVisual();
    readonly int _piece;
    readonly string? _shape;
    /// <summary>選んだ形で、隣の列の文も訳して見せる間の、その形（null は、この列の形）。</summary>
    public string? PreviewShape { get; set; }
    /// <summary>1 つの文が、全部の列を通して続いているか。</summary>
    public bool Continuous { get; set; }
    string _form = "soft";
    bool _whole;

    /// <summary>訳文が出ているか。</summary>
    public bool Told { get; set; } = true;

    /// <summary>元の色が付いている所か。点の所はまだ効いていないので、地も札も塗らず、塗る範囲だけを囲む。</summary>
    public bool Live { get; set; } = true;

    /// <summary>piece は、文を区切ったうちの何番目か（窓いっぱいのときは使わない）。shape は、いまの設定によらず決まっている背景の形（無ければ設定のまま）。</summary>
    public Words(StageSet set, int piece = 0, string? shape = null)
    {
        _band.IsVisible = false;
        (_set, _piece, _shape) = (set, piece, shape);
        _ground = Sprite(set.Brush("ground-soft"), set.Part);
        _plate = Sprite(set.Ink("plate", Neo.BlackColor), set.Part);
        _line = Sprite(set.Brush("trace-soft"), set.Part);
        _en = Sprite(set.Ink("en", Neo.InkColor), set.Part);
        _ja = Sprite(set.Ink("ja", Neo.InkColor), set.Part);
        foreach (var one in new[] { _ground, _plate, _ja, _en, _line }) one.Clip = Tilt.Compositor.CreateInsetClip();
        foreach (var one in new Visual[] { _ground, _band, _plate, _ja }) _after.Children.InsertAtTop(one);
        _before.Children.InsertAtTop(_en);
        foreach (var side in new Visual[] { _after, _before, _line }) All.Children.InsertAtTop(side);
    }

    public override void Wear(Dress dress)
    {
        _form = PreviewShape ?? _shape ?? dress.Shape;
        _hint = null;
        var slip = _form == "slip";
        _ground.Brush = _set.Brush("ground-" + _form);
        _line.Brush = _set.Brush(slip && !Live ? "line-slip" : "trace-" + _form);
        ((CompositionColorBrush)((CompositionMaskBrush)_plate.Brush).Source).Color = World.PlateColor(dress.Light);
        (_plate.Opacity, _plate.IsVisible, _strength, _light) = (dress.Strength, slip && Live, dress.Strength, dress.Light);
        Lay();
        _ja.Brush = _set.Ink(_set.Of("ja", _form), slip && Live && dress.Light ? World.DarkInk : Neo.InkColor);
        foreach (var (side, seen) in new[] { (_after, Told), (_before, !Told) })
        {
            side.StopAnimation("Opacity");
            (side.IsVisible, side.Opacity) = (seen, seen ? 1 : 0);
        }
    }

    /// <summary>塗った地は、窓いっぱいに見せるときだけ。区切りの中の絵にはもう字が無く、重ねると、下の縁の影の上に明るく浮いてしまう。</summary>
    void Lay() => _ground.IsVisible = Live && (_whole || PreviewShape is not null && !Continuous);

    // ---- 縦に並ぶ段: その語だけで閉じた形 ----

    readonly ContainerVisual _band = Tilt.Compositor.CreateContainerVisual();
    Band? _fill;
    float _strength;
    bool _light;
    /// <summary>色を写す元を置いておく所。あれば、段の中では、その語だけで閉じた形を使う。</summary>
    public Canvas? Films { get; set; }
    /// <summary>次に形が替わるときの、色の流れ込む向き（下の段へは上から、上の段へは下から）と長さ（秒）。null なら、すぐに替わる。</summary>
    public (bool Down, float Seconds)? Pouring { get; set; }
    /// <summary>この語の範囲（原文と、寄せた訳文の、広いほう）。</summary>
    (double Left, double Right) _span;
    int _enclosing;
    /// <summary>いま敷いてある形（語の範囲・濃さ・色が違えば、別の物）。</summary>
    (string, (double, double), float, bool)? _laid;

    /// <summary>絵の中のその位置に、いま敷いてある色の濃さ（0〜1）。</summary>
    public float At(double x, double y) => _fill is null || !_band.IsVisible ? 0 : _fill.At(x, y);

    /// <summary>この語だけで閉じた形を、前もって作っておく（選んだときに待たせないように）。</summary>
    public void Prepare(string shape)
    {
        if (Films is not null && _span != default) _ = _set.Close(shape, _span.Left, _span.Right);
    }

    /// <summary>塗りと囲みを、この語だけで閉じた形にする。</summary>
    async void Enclose(bool moved)
    {
        var (turn, form, live, filled, pour) = (++_enclosing, _form, Live, _ground.IsVisible, Pouring);
        Pouring = null;
        (_ground.IsVisible, _plate.IsVisible) = (false, false);
        if (moved && form != "soft")
        {
            // 窓の大きさを変えている間は、止まってから作り直す
            _line.IsVisible = false;
            await Task.Delay(120);
            if (turn != _enclosing) return;
        }
        var making = _set.Close(form, _span.Left, _span.Right);
        if (!making.IsCompleted && form != "soft") _line.IsVisible = false; // 端の開いた形は、作っている間も見せない
        var patch = await making;
        if (turn != _enclosing) return;
        _line.IsVisible = true;
        if (patch is not null) Rim(patch, live);
        if (!filled)
        {
            _band.IsVisible = false;
            _fill?.Hide();
            _laid = null;
            // 色の付いた段の札は、形だけを敷く
            if (form == "slip" && live) Fill([Board(patch)], patch, default);
            return;
        }
        if (_laid == (form, _span, _strength, _light) && pour is null) return;
        _laid = (form, _span, _strength, _light);
        if (patch is null) Fill([(Part(), Piece)], null, pour);
        else Fill(form == "slip" ? [(patch.Ground(), patch.At), Board(patch)] : [(patch.Ground(), patch.At)], patch, pour);
    }

    /// <summary>1 枚に続いた文に戻る: 塗りも囲みも、文の端から端までの 1 つの形に。</summary>
    void Unclose()
    {
        if (_enclosing == 0) return;
        _enclosing = 0;
        _fill?.Hide();
        (_band.IsVisible, _laid, _line.IsVisible) = (false, null, true);
        if (_form.Length == 0) return;
        _line.Brush = _set.Brush(_form == "slip" && !Live ? "line-slip" : "trace-" + (_hint ?? _form));
        _plate.IsVisible = _form == "slip" && Live;
    }

    /// <summary>その語の所だけの、絵の四角。</summary>
    Rect Piece => new(Math.Max(_set.Part.X, Zones.PiecesOfEn(_set)[_piece].Left), _set.Part.Y, Zones.PiecesOfEn(_set)[_piece].Right - Math.Max(_set.Part.X, Zones.PiecesOfEn(_set)[_piece].Left), _set.Part.Height);

    /// <summary>字の形に沿った塗りの、その語の所。</summary>
    CompositionBrush Part()
    {
        var (brush, at) = (_set.Brush("ground-soft"), Piece);
        brush.Scale = new Vector2((float)(_set.Part.Width / at.Width), (float)(_set.Part.Height / at.Height));
        brush.Offset = new Vector2((float)(_set.Part.X - at.X), (float)(_set.Part.Y - at.Y));
        return brush;
    }

    (CompositionBrush, Rect) Board(Patch? patch)
    {
        var colour = World.PlateColor(_light);
        return (Tilt.Compositor.CreateColorBrush(Windows.UI.Color.FromArgb((byte)(_strength * 255), colour.R, colour.G, colour.B)), patch?.Inner ?? default);
    }

    void Fill((CompositionBrush, Rect)[] layers, Patch? patch, (bool Down, float Seconds)? pour)
    {
        if (_fill is null) _band.Children.InsertAtTop((_fill = new Band(_set, Films!)).All);
        _band.IsVisible = true;
        _fill.Lay(patch?.At ?? Piece, layers, patch is null ? (_, _) => 0 : (x, y) => patch.Cover(x, y, _set.Cell > 0 ? _set.Cell : 10), pour?.Down ?? true, pour?.Seconds ?? 0);
    }

    /// <summary>囲みの点を、閉じた形の場所に置く。</summary>
    void Rim(Patch patch, bool live)
    {
        _line.Brush = patch.Trace(live);
        (_line.Offset, _line.Size) = (new Vector3((float)patch.At.X, (float)patch.At.Y, 0), new Vector2((float)patch.At.Width, (float)patch.At.Height));
        var clip = (InsetClip)_line.Clip;
        (clip.LeftInset, clip.RightInset) = (0, 0);
    }

    // ---- 訳文の出し方を選ぶ場面: その出し方で、訳文が出たり引いたりする様子 ----

    /// <summary>ふだんと、指したときに出ているのは訳文か。決まっていれば、見せている間、升の矢印が文に乗って外れるたびに替わる（替わらない設定では、乗っても替わらない）。</summary>
    public (bool Usual, bool Pointed)? Points { get; set; }
    /// <summary>指していない間に、選んでいる所がひとりで見せるときの姿: ふだんの姿から始めて、間を長くとる（乗っても替わらない設定では、動かさない）。</summary>
    public bool Slow { get; set; }
    ContainerVisual? _arrow;
    Vector2 _spot;
    /// <summary>奇数の間だけ動いている。</summary>
    int _turn;

    public override void Play(bool on)
    {
        if (on == (_turn % 2 == 1) || on && (Points is not var (usual, pointed) || Slow && usual == pointed)) return;
        _turn++;
        if (on)
        {
            if (Motion.On) Point(_turn);
            return;
        }
        if (_arrow is not null) Motion.Slide(_arrow, "Opacity", 0, 80);
        Turn(Told ? 1 : 0, Told ? 0 : 1, 100);
    }

    /// <summary>いま出ている文のまま、止める（絵ごと引くときに、消えぎわに文が入れ替わって見えないように）。</summary>
    public void Halt()
    {
        if (_turn % 2 == 0) return;
        _turn++;
        if (_arrow is not null) Motion.Slide(_arrow, "Opacity", 0, 80);
    }

    async void Point(int turn)
    {
        var (usual, pointed) = Points!.Value;
        if (_arrow is null)
        {
            All.Children.InsertAtTop(_arrow = Rub.Pointer());
            _arrow.Opacity = 0;
        }
        // いま出ている姿から始まる（指したときの姿なら、矢印はもう文の上にある）
        var (on, wait) = (!Slow && (usual == pointed || Told == pointed), Slow ? 1500 : 1300);
        Hand(0, 140);
        while (true)
        {
            await Motion.Wait(wait);
            while (turn == _turn && !Pulse.Awake) await Motion.Wait(400, true);
            if (turn != _turn || !Motion.On) return;
            on = !on;
            Hand(300, on ? 160 : 260);
            await Motion.Wait(on ? 230 : 150);
            if (turn != _turn) return;
            var told = on ? pointed : usual;
            if (usual != pointed) Turn(told ? 1 : 0, told ? 0 : 1, 160);
            wait = Slow ? on ? 1700 : 3000 : on ? 1300 : 1100;
        }

        void Hand(double ms, double fade)
        {
            var one = 1 / All.Scale.X;
            _arrow.Scale = new Vector3(one, one, 1);
            var to = _spot + (on ? default : new Vector2(54, 40)) * one;
            foreach (var (name, at) in new[] { ("Offset.X", to.X), ("Offset.Y", to.Y) }) Motion.Slide(_arrow, name, at, Math.Max(1, ms));
            Motion.Slide(_arrow, "Opacity", on ? 1 : 0, fade);
        }
    }

    /// <summary>塗った範囲を囲む点の濃さ。</summary>
    public void Edge(float to, double ms) => Motion.Slide(_line, "Opacity", to, ms);

    string? _hint;

    /// <summary>塗った範囲を囲む点だけを、その形に替えて見せる（null で、元の形に戻す）。文と塗りは替えない。</summary>
    public void Outline(string? shape)
    {
        if (shape == _form) shape = null;
        if (_hint == shape || _form.Length == 0) return;
        _hint = shape;
        _line.StopAnimation("Opacity");
        _line.Opacity = 0;
        if (Films is not null && !Continuous && !_whole)
        {
            Hint(shape ?? _form, shape is not null);
            return;
        }
        _line.Brush = _set.Brush(shape is null && _form == "slip" && !Live ? "line-slip" : "trace-" + (shape ?? _form));
        Edge(shape is null ? 0.5f : 0.9f, 260);
    }

    /// <summary>段の中では、その語だけで閉じた形で囲む。</summary>
    async void Hint(string shape, bool told)
    {
        var turn = _enclosing;
        var patch = await _set.Close(shape, _span.Left, _span.Right);
        if (turn != _enclosing || (_hint ?? _form) != shape) return;
        if (patch is not null) Rim(patch, Live && !told);
        else
        {
            _line.Brush = _set.Brush("trace-" + shape);
            Trim(_line, 0);
        }
        Edge(told ? 0.9f : Live ? 0.5f : 0.38f, 260);
    }

    /// <summary>窓いっぱいの絵から、この語の所だけを残す。</summary>
    void Trim(SpriteVisual one, float shift)
    {
        var en = Zones.PiecesOfEn(_set)[_piece];
        Put(one, shift, en.Left - (float)_set.Part.X, (float)_set.Part.Right - en.Right);
    }

    /// <summary>原文から訳文へ、すっと替わる。</summary>
    public void RevealTranslation()
    {
        (_after.Opacity, _before.Opacity) = (0, 1);
        Turn(1, 0, 210);
    }

    /// <summary>原文と訳文を、混ぜながら替える（told は訳文の濃さ）。</summary>
    public void Turn(float told, float before, double ms)
    {
        (_after.IsVisible, _before.IsVisible) = (true, true);
        Motion.Slide(_after, "Opacity", told, ms);
        Motion.Slide(_before, "Opacity", before, ms);
    }

    public override void Put(Zones.Place place, bool whole)
    {
        (All.Offset, All.Scale) = (new Vector3(place.Origin, 0), new Vector3(place.Zoom, place.Zoom, 1));
        _whole = whole;
        Lay();
        whole |= Continuous;
        if (whole || Films is null) Unclose();
        var word = whole ? ((float)_set.En.X, (float)_set.En.Right, 0) : Zones.PiecesOfEn(_set)[_piece] is var held ? (held.Left, held.Right, place.En) : default;
        _spot = new Vector2(word.Item1 + (word.Item2 - word.Item1) * 0.6f + word.Item3, (float)(_set.En.Y + _set.En.Height * 0.55));
        if (whole)
        {
            foreach (var one in new[] { _ground, _plate, _line, _en, _ja }) Put(one, 0, 0, 0);
            return;
        }
        // 区切り 1 つ分: その語だけを残して、真ん中に寄せる。字の形に沿って塗るときは地もその語だけ、ほかの形は文の端から端まで続いている
        var (en, ja) = (Zones.PiecesOfEn(_set)[_piece], Zones.PiecesOfJa(_set)[_piece]);
        var (x, right) = ((float)_set.Part.X, (float)_set.Part.Right);
        var soft = _form == "soft";
        // 札だけは、出ている文といっしょに寄せる（札の端と字の間は、本物と同じ）
        // 元の文は訳文より長いことがあるので、いちばん右の区切りでは、札の端が窓から出ない所まで
        var edge = ((float)place.At.Width - place.Origin.X - 8) / place.Zoom - _set.Plate;
        var plate = Told ? place.Ja : _piece == Zones.PiecesOfEn(_set).Length - 1 ? Math.Min(place.En + en.Right - ja.Right, edge) : place.En;
        foreach (var (one, along) in new[] { (_ground, false), (_plate, true), (_line, _form == "slip") }) Put(one, along ? plate : place.En, soft ? en.Left - x : 0, soft ? right - en.Right : 0);
        Put(_en, place.En, en.Left - x, right - en.Right);
        Put(_ja, place.Ja, ja.Left - x, right - ja.Right);
        if (Films is null) return;
        var (inked, told) = (_set.Inked(en.Left, en.Right), (Left: (double)ja.Left + place.Ja, Right: (double)ja.Right + place.Ja));
        // 訳文を真ん中に置いて、原文も覆える広さ
        var (middle, half) = ((told.Left + told.Right) / 2, (told.Right - told.Left) / 2);
        half = Math.Max(half, Math.Max(middle - inked.Left - place.En, inked.Right + place.En - middle));
        var (last, span) = (_span, (Math.Round(middle - half), Math.Round(middle + half)));
        _span = span;
        Enclose(last != default && last != span);
    }

    void Put(SpriteVisual one, float shift, float left, float right)
    {
        one.Offset = new Vector3((float)_set.Part.X + shift, (float)_set.Part.Y, 0);
        one.Size = new Vector2((float)_set.Part.Width, (float)_set.Part.Height);
        var clip = (InsetClip)one.Clip;
        (clip.LeftInset, clip.RightInset) = (Math.Max(0, left), Math.Max(0, right));
    }
}

/// <summary>
/// 「文字認識」の場面の 1 文（design/tools/make_say.py で描いた、どの言語でも同じ意味の文）。読めた語から順に枠が付いて明るくなり、全部読めると日本語になる。
/// 言語を自動にしたときは、文の言語が次々に替わる。
/// </summary>
public sealed class Speech : Act
{
    /// <summary>文の絵ごとの、大きさと、字の上下の縁と、語の左右の縁。</summary>
    internal static readonly Dictionary<string, (Vector2 Size, float Top, float Bottom, float[] Words)> Lines = Read();

    sealed record Line(ContainerVisual All, SpriteVisual[] Words, CompositionSpriteShape[] Frames, float Wide, float Middle);

    readonly Line[] _lines;
    readonly SpriteVisual _band, _ja;
    /// <summary>画面の文の行の高さ（絵の画素）。</summary>
    readonly float _row;
    /// <summary>奇数の間だけ動いている。</summary>
    int _turn;

    static Dictionary<string, (Vector2, float, float, float[])> Read()
    {
        using var file = System.Text.Json.JsonDocument.Parse(File.ReadAllText(Path.Combine(AppContext.BaseDirectory, "Assets", "scene", "say.json")));
        static float[] Numbers(System.Text.Json.JsonElement one, string name) => [.. one.GetProperty(name).EnumerateArray().Select(v => v.GetSingle())];
        return file.RootElement.EnumerateObject().ToDictionary(p => p.Name, p => (new Vector2(Numbers(p.Value, "size")[0], Numbers(p.Value, "size")[1]), Numbers(p.Value, "rows")[0], Numbers(p.Value, "rows")[1], Numbers(p.Value, "words")));
    }

    public Speech(StageSet set, params string[] languages)
    {
        _row = (float)(set.En.Y + set.En.Height / 2);
        _band = Sprite(Fog(), default);
        All.Children.InsertAtTop(_band);
        _lines = [.. languages.Select(language => Make(set, language))];
        var size = Lines["ja"].Size;
        _ja = Sprite(set.Ink("say-ja", Neo.InkColor), new Rect(0, 0, size.X, size.Y));
        All.Children.InsertAtTop(_ja);
        Blank();
    }

    /// <summary>どんな絵の上でも読めるように、字の後ろに敷く帯（上下はにじませる）。</summary>
    static CompositionLinearGradientBrush Fog()
    {
        var fog = Tilt.Compositor.CreateLinearGradientBrush();
        (fog.StartPoint, fog.EndPoint) = (new Vector2(0, 0), new Vector2(0, 1));
        foreach (var (at, alpha) in new (float, byte)[] { (0, 0), (0.32f, 0xB4), (0.68f, 0xB4), (1, 0) })
            fog.ColorStops.Add(Tilt.Compositor.CreateColorGradientStop(at, Windows.UI.Color.FromArgb(alpha, Neo.GroundColor.R, Neo.GroundColor.G, Neo.GroundColor.B)));
        return fog;
    }

    Line Make(StageSet set, string language)
    {
        var (size, top, bottom, spans) = Lines[language];
        var (all, shapes) = (Tilt.Compositor.CreateContainerVisual(), Tilt.Compositor.CreateShapeVisual());
        shapes.Size = size;
        var (words, frames) = (new List<SpriteVisual>(), new List<CompositionSpriteShape>());
        foreach (var span in spans.Chunk(2))
        {
            var word = Sprite(set.Ink("say-" + language, Neo.InkColor), new Rect(0, 0, size.X, size.Y));
            var clip = Tilt.Compositor.CreateInsetClip();
            (clip.LeftInset, clip.RightInset) = (span[0] - 2, size.X - span[1] - 2);
            word.Clip = clip;
            all.Children.InsertAtTop(word);
            words.Add(word);
            var box = Tilt.Compositor.CreateRectangleGeometry();
            (box.Offset, box.Size, box.TrimEnd) = (new Vector2(span[0] - 5, top - 9), new Vector2(span[1] - span[0] + 10, bottom - top + 18), 0);
            var frame = Tilt.Compositor.CreateSpriteShape(box);
            (frame.StrokeBrush, frame.StrokeThickness) = (Tilt.Compositor.CreateColorBrush(Neo.InkColor), 2.6f);
            shapes.Shapes.Add(frame);
            frames.Add(frame);
        }
        all.Children.InsertAtTop(shapes);
        All.Children.InsertAtTop(all);
        return new(all, [.. words], [.. frames], size.X, (top + bottom) / 2);
    }

    /// <summary>何も出ていない姿にする。</summary>
    void Blank()
    {
        foreach (var one in _lines.Select(l => (Visual)l.All).Concat([_ja, _band]))
        {
            one.StopAnimation("Opacity");
            one.Opacity = 0;
        }
    }

    /// <summary>窓いっぱいの 1 枚では画面の文の行に、縦に並ぶ狭い窓ではその段の下の縁に置く。</summary>
    public override void Put(Zones.Place place, bool whole)
    {
        var at = place.At;
        var scale = Math.Clamp((float)at.Width / 1000 * 0.46f, 0.3f, 0.8f);
        var (x, y) = ((float)(at.X + at.Width / 2), whole ? place.Origin.Y + _row * place.Zoom : (float)at.Bottom - 22);
        (_band.Offset, _band.Size) = (new Vector3((float)at.X, y - 150 * scale, 0), new Vector2((float)at.Width, 300 * scale));
        foreach (var line in _lines) Set(line.All, line.Wide, line.Middle);
        Set(_ja, Lines["ja"].Size.X, (Lines["ja"].Top + Lines["ja"].Bottom) / 2);
        Blank();

        void Set(Visual visual, float wide, float middle) => (visual.Scale, visual.Offset) = (new Vector3(scale, scale, 1), new Vector3(MathF.Round(x - wide * scale / 2), MathF.Round(y - middle * scale), 0));
    }

    public override void Play(bool on)
    {
        if (on == (_turn % 2 == 1)) return;
        _turn++;
        if (on) Loop(_turn);
    }

    async void Loop(int turn)
    {
        // 次々に替わるときは、1 つずつを短く
        var (lead, step, hold) = _lines.Length > 1 ? (110, 42, 230) : (240, 85, 560);
        Motion.Slide(_band, "Opacity", 1, 200);
        while (turn == _turn)
        {
            Motion.Slide(_ja, "Opacity", 0, 100);
            foreach (var line in _lines)
            {
                foreach (var word in line.Words)
                {
                    word.StopAnimation("Opacity");
                    word.Opacity = 0.34f;
                }
                foreach (var frame in line.Frames)
                {
                    frame.Geometry.StopAnimation("TrimEnd");
                    frame.Geometry.TrimEnd = 0;
                }
                Motion.Slide(line.All, "Opacity", 1, 140);
                for (var i = 0; i < line.Words.Length; i++)
                {
                    Motion.Slide(line.Frames[i].Geometry, "TrimEnd", 1, step * 2.6, lead + i * step);
                    Motion.Slide(line.Words[i], "Opacity", 1, 120, lead + i * step + step);
                }
                await Motion.Wait(lead + line.Words.Length * step + hold);
                if (turn != _turn) return;
                Motion.Slide(line.All, "Opacity", 0, 120);
                await Motion.Wait(90);
                if (turn != _turn) return;
            }
            Motion.Slide(_ja, "Opacity", 1, 180);
            await Motion.Wait(2600);
            while (turn == _turn && !Pulse.Awake) await Motion.Wait(400, true);
            if (!Motion.On) return;
        }
    }
}
