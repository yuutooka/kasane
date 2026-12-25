using System.Numerics;
using Kasane.Panel.Services;
using Microsoft.UI.Composition;
using Windows.Foundation;
using Color = Windows.UI.Color;

namespace Kasane.Panel.Controls;

/// <summary>
/// 「画面」の場面で、区切りの文の上で起きること。どれも、入れてあるときとないときとで、起きることが 1 つだけ違う。
/// ふだんは終わりの姿で止まっていて、指している間だけ、はじめからくり返す。押すと、その場で切り替わった姿をやり直して見せる。
/// </summary>
public abstract class Toggling : Act
{
    readonly StageSet _set;
    readonly int _piece;
    /// <summary>奇数の間だけ動いている。</summary>
    int _turn;
    Zones.Place _place;

    protected static Compositor Compositor => Tilt.Compositor;
    protected Words Text { get; }
    protected bool On { get; private set; }
    /// <summary>区切りの中の、文の真ん中と大きさ（画面の画素）。</summary>
    protected Vector2 Middle { get; private set; }
    protected Vector2 Size { get; private set; }

    protected Toggling(StageSet set, int piece)
    {
        (_set, _piece, Text) = (set, piece, new Words(set, piece) { Live = false });
        Text.Edge(0, 1);
        All.Children.InsertAtTop(Text.All);
    }

    public sealed override void Put(Zones.Place place, bool whole)
    {
        _place = place;
        Text.Put(place, false);
        var ja = Zones.PiecesOfJa(_set)[_piece];
        Middle = new((float)place.At.Width / 2, place.Origin.Y + (float)(_set.En.Y + _set.En.Height / 2) * place.Zoom);
        Size = new Vector2(ja.Right - ja.Left, (float)_set.En.Height) * place.Zoom;
        Top = Middle.Y - Size.Y * 0.7f;
        Lay(new Vector2((float)place.At.Width, (float)place.At.Height));
        if (_turn % 2 == 0) Still();
    }

    Dress? _dress;

    public sealed override void Wear(Dress dress)
    {
        Text.Wear((_dress = dress).Value);
        if (_turn % 2 == 0) Still();
    }

    public sealed override void Play(bool on)
    {
        if (on == (_turn % 2 == 1)) return;
        _turn++;
        if (on) Loop(_turn);
        else Still();
    }

    public sealed override void Switch(bool on, bool animate)
    {
        Text.Live = On = on; // 色が付いた所だけ、地を塗る
        if (_dress is { } dress) Text.Wear(dress);
        if (_turn % 2 == 0) Still();
        else Loop(_turn += 2);
    }

    async void Loop(int turn)
    {
        bool Gone() => turn != _turn;
        while (!Gone())
        {
            await Once(Gone);
            if (Gone() || !Motion.On) return;
            while (!Gone() && !Pulse.Awake) await Motion.Wait(400, true);
        }
    }

    /// <summary>区切りの大きさに合わせて置く。</summary>
    protected abstract void Lay(Vector2 room);
    /// <summary>終わりの姿。</summary>
    protected abstract void Still();
    /// <summary>はじめから 1 回。gone になったら、そこでやめる。</summary>
    protected abstract Task Once(Func<bool> gone);

    /// <summary>この区切りの訳文の字の中の点（区切りの中の位置）。</summary>
    protected IEnumerable<Vector2> Grains()
    {
        var ja = Zones.PiecesOfJa(_set)[_piece];
        return _set.Motes.Where(m => m.To.X >= ja.Left && m.To.X < ja.Right).Select(m => _place.Origin + (m.To + new Vector2(_place.Ja, 0)) * _place.Zoom);
    }

    /// <summary>升で描いた小さな絵（mark の字の所だけ塗る）。one は升 1 つの大きさ。</summary>
    protected static SpriteVisual Pixels(string[] form, char mark, Color color, float one)
    {
        var (size, brush, visual) = (new Vector2(form[0].Length, form.Length) * one, Compositor.CreateMaskBrush(), Compositor.CreateSpriteVisual());
        (brush.Source, brush.Mask) = (Compositor.CreateColorBrush(color), Cells.Fit(Compositor.CreateSurfaceBrush(Cells.Stencil(form[0].Length, form.Length, (x, y) => form[y][x] == mark)), size, default, size, one));
        (visual.Brush, visual.Size) = (brush, size);
        return visual;
    }

    protected static void Set(Visual visual, float opacity)
    {
        visual.StopAnimation("Opacity");
        visual.Opacity = opacity;
    }
}

/// <summary>上に開いた窓も訳す: 文の上に小さな窓が開く。入れてあれば、その中の文も日本語になる。</summary>
public sealed class Follow : Toggling
{
    readonly ContainerVisual _window = Compositor.CreateContainerVisual();
    readonly SpriteVisual _face = Compositor.CreateSpriteVisual(), _en, _ja;
    readonly ShapeVisual _edge = Compositor.CreateShapeVisual();
    readonly CompositionRectangleGeometry _box = Compositor.CreateRectangleGeometry();
    float _top;

    public Follow(StageSet set, int piece) : base(set, piece)
    {
        _face.Brush = Compositor.CreateColorBrush(Color.FromArgb(0xF6, Neo.BlackColor.R, Neo.BlackColor.G, Neo.BlackColor.B));
        var line = Compositor.CreateSpriteShape(_box);
        (line.StrokeBrush, line.StrokeThickness) = (Compositor.CreateColorBrush(Neo.White(0xB0)), 1);
        _edge.Shapes.Add(line);
        (_en, _ja) = (Say(set, "en"), Say(set, "ja"));
        foreach (var one in new Visual[] { _face, _edge, _en, _ja }) _window.Children.InsertAtTop(one);
        All.Children.InsertAtTop(_window);

        static SpriteVisual Say(StageSet set, string language)
        {
            var (size, _, _, _) = Speech.Lines[language];
            return Sprite(set.Ink("say-" + language, Neo.InkColor), new Rect(0, 0, size.X, size.Y));
        }
    }

    protected override void Lay(Vector2 room)
    {
        var (w, h) = (MathF.Round(Math.Clamp(room.X * 0.8f, 130, 250)), 0f);
        h = MathF.Round(w * 0.34f);
        // 文の少し上に浮かべる
        var (x, y) = (Middle.X - w / 2 + Math.Min(18, (room.X - w) / 2 - 4), Middle.Y - Size.Y * 0.5f - h - 14);
        (_window.Offset, _window.Size) = (new Vector3(MathF.Round(x), _top = Top = MathF.Round(y), 0), new Vector2(w, h));
        (_face.Size, _edge.Size, _box.Offset, _box.Size) = (new Vector2(w, h), new Vector2(w, h), new Vector2(0.5f), new Vector2(w - 1, h - 1));
        foreach (var (one, language) in new[] { (_en, "en"), (_ja, "ja") })
        {
            var (size, top, bottom, _) = Speech.Lines[language];
            var scale = (w - 36) / Math.Max(Speech.Lines["en"].Size.X, Speech.Lines["ja"].Size.X); // 2 つの文を同じ大きさで、枠から少し離して
            (one.Scale, one.Offset) = (new Vector3(scale, scale, 1), new Vector3((w - size.X * scale) / 2, h / 2 - (top + bottom) / 2 * scale, 0));
        }
    }

    protected override void Still()
    {
        Text.Turn(1, 0, 1);
        Move(1, 160);
        Turn(On, 160);
    }

    void Move(float open, double ms)
    {
        Motion.Slide(_window, "Opacity", open, ms);
        Motion.Slide(_window, "Offset.Y", _top + (1 - open) * 12, ms);
    }

    void Turn(bool told, double ms)
    {
        Motion.Slide(_ja, "Opacity", told ? 1 : 0, ms);
        Motion.Slide(_en, "Opacity", told ? 0 : 1, ms);
    }

    protected override async Task Once(Func<bool> gone)
    {
        Move(0, 120);
        await Motion.Wait(420);
        if (gone()) return;
        Turn(false, 1);
        Move(1, 220);
        await Motion.Wait(760);
        if (gone()) return;
        if (On) Turn(true, 180);
        await Motion.Wait(2600);
    }
}

/// <summary>なぞった所だけ訳す: 矢印が英語の上を左右に 2 往復する。入れてあれば、そこだけ日本語になる。</summary>
public sealed class Rub : Toggling
{
    static readonly string[] Arrow =
    [
        "X           ", "XX          ", "X.X         ", "X..X        ", "X...X       ", "X....X      ", "X.....X     ", "X......X    ", "X.......X   ", "X........X  ", "X.........X ", "X......XXXXX",
        "X...X..X    ", "X..XX..X    ", "X.X  X..X   ", "XX   X..X   ", "X     X..X  ", "      X..X  ", "       XX   ",
    ];
    readonly ContainerVisual _arrow = Pointer();

    public Rub(StageSet set, int piece) : base(set, piece) => All.Children.InsertAtTop(_arrow);

    /// <summary>升でかいた矢印。</summary>
    internal static ContainerVisual Pointer()
    {
        var arrow = Compositor.CreateContainerVisual();
        arrow.Children.InsertAtTop(Pixels(Arrow, 'X', Neo.BlackColor, 1));
        arrow.Children.InsertAtTop(Pixels(Arrow, '.', Neo.InkColor, 1));
        return arrow;
    }

    protected override void Lay(Vector2 room) { }

    protected override void Still()
    {
        Text.Turn(On ? 1 : 0, On ? 0 : 1, 140);
        Motion.Slide(_arrow, "Opacity", 0, 120);
    }

    protected override async Task Once(Func<bool> gone)
    {
        const double stroke = 200;
        var (left, right, y) = (Middle.X - Size.X * 0.42f, Middle.X + Size.X * 0.36f, Middle.Y - 2);
        Text.Turn(0, 1, 140);
        await Motion.Wait(320);
        if (gone()) return;
        foreach (var name in new[] { "Offset.X", "Offset.Y" }) _arrow.StopAnimation(name);
        _arrow.Offset = new Vector3(left - 26, y + 20, 0);
        Motion.Slide(_arrow, "Opacity", 1, 120);
        Motion.Slide(_arrow, "Offset.X", left, 220);
        Motion.Slide(_arrow, "Offset.Y", y, 220);
        await Motion.Wait(300);
        for (var i = 0; i < 4; i++)
        {
            if (gone()) return;
            Motion.Slide(_arrow, "Offset.X", i % 2 == 0 ? right : left, stroke);
            Motion.Slide(_arrow, "Offset.Y", y + (i % 2 == 0 ? 3 : -2), stroke);
            await Motion.Wait(stroke + 10);
        }
        if (gone()) return;
        if (On) Text.Turn(1, 0, 160);
        await Motion.Wait(260);
        if (gone()) return;
        Motion.Slide(_arrow, "Offset.Y", y + 30, 320);
        Motion.Slide(_arrow, "Opacity", 0, 260, 80);
        await Motion.Wait(On ? 2500 : 1300);
    }
}

/// <summary>録画にも映す: 撮る枠が文を囲む。枠の中は、録画に映る物。入れてあれば訳文、切ってあれば原文が映る。</summary>
public sealed class Capture : Toggling
{
    readonly ContainerVisual _frame = Compositor.CreateContainerVisual();
    readonly ShapeVisual _corners = Compositor.CreateShapeVisual();
    readonly SpriteVisual _dot = Compositor.CreateSpriteVisual(), _rec = Pixels(Sign.Letter("REC"), '#', Neo.InkColor, 1.8f);

    public Capture(StageSet set, int piece) : base(set, piece)
    {
        (_dot.Brush, _dot.Size) = (Tilt.Dot(Neo.InkColor), new Vector2(10));
        var blink = Compositor.CreateExpressionAnimation("Mod(beat.S, 1.2) < 0.7 ? 1 : 0.15");
        blink.SetReferenceParameter("beat", Pulse.At);
        _dot.StartAnimation("Opacity", blink);
        foreach (var one in new Visual[] { _corners, _dot, _rec }) _frame.Children.InsertAtTop(one);
        All.Children.InsertAtTop(_frame);
    }

    protected override void Lay(Vector2 room)
    {
        var size = new Vector2(MathF.Round(Math.Min(room.X - 12, Size.X + 40)), MathF.Round(Size.Y * 1.9f + 14));
        var arm = Math.Min(16, size.Y * 0.3f);
        (_frame.Size, _frame.Offset, _corners.Size) = (size, new Vector3(MathF.Round(Middle.X - size.X / 2), MathF.Round(Middle.Y - size.Y / 2), 0), size);
        _frame.CenterPoint = new Vector3(size / 2, 0);
        _corners.Shapes.Clear();
        foreach (var (x, y) in new[] { (0, 0), (1, 0), (0, 1), (1, 1) })
        {
            var at = new Vector2(x == 0 ? 1 : size.X - 1, y == 0 ? 1 : size.Y - 1);
            foreach (var to in new[] { new Vector2(x == 0 ? arm : -arm, 0), new Vector2(0, y == 0 ? arm : -arm) })
            {
                var line = Compositor.CreateLineGeometry();
                (line.Start, line.End) = (at, at + to);
                var shape = Compositor.CreateSpriteShape(line);
                (shape.StrokeBrush, shape.StrokeThickness, shape.StrokeStartCap, shape.StrokeEndCap) = (Compositor.CreateColorBrush(Neo.InkColor), 2, CompositionStrokeCap.Square, CompositionStrokeCap.Square);
                _corners.Shapes.Add(shape);
            }
        }
        _rec.Offset = new Vector3(size.X - _rec.Size.X, -_rec.Size.Y - 8, 0);
        _dot.Offset = new Vector3(_rec.Offset.X - 16, _rec.Offset.Y + _rec.Size.Y / 2 - 5, 0);
        Top = _frame.Offset.Y + _rec.Offset.Y - 4;
    }

    protected override void Still()
    {
        Text.Turn(On ? 1 : 0, On ? 0 : 1, 140);
        Zoom(1, 1, 140);
    }

    void Zoom(float scale, float opacity, double ms)
    {
        foreach (var name in new[] { "Scale.X", "Scale.Y" }) Motion.Slide(_frame, name, scale, ms);
        Motion.Slide(_frame, "Opacity", opacity, ms);
    }

    protected override async Task Once(Func<bool> gone)
    {
        Text.Turn(1, 0, 140);
        Zoom(1.22f, 0, 140);
        await Motion.Wait(620);
        if (gone()) return;
        Zoom(1, 1, 260);
        await Motion.Wait(420);
        if (gone()) return;
        if (!On) Text.Turn(0, 1, 180);
        await Motion.Wait(2800);
    }
}

/// <summary>何も残さない: 訳すたびに、訳の点が下の記録に落ちて積もる。入れてあれば、途中で消えて何も積もらない。</summary>
public sealed class Private : Toggling
{
    readonly Swarm _swarm = new();
    readonly SpriteVisual[] _rows = new SpriteVisual[4];
    static readonly float[] Wide = [0.84f, 1, 0.9f, 0.62f];

    public Private(StageSet set, int piece) : base(set, piece)
    {
        for (var i = 0; i < _rows.Length; i++)
        {
            var dots = Compositor.CreateLinearGradientBrush();
            (dots.MappingMode, dots.ExtendMode, dots.StartPoint, dots.EndPoint) = (CompositionMappingMode.Absolute, CompositionGradientExtendMode.Wrap, default, new Vector2(6, 0));
            foreach (var (at, alpha) in new (float, byte)[] { (0, 0xE0), (0.45f, 0xE0), (0.45f, 0), (1, 0) }) dots.ColorStops.Add(Compositor.CreateColorGradientStop(at, Neo.White(alpha)));
            _rows[i] = Compositor.CreateSpriteVisual();
            _rows[i].Brush = dots;
            All.Children.InsertAtTop(_rows[i]);
        }
        All.Children.InsertAtTop(_swarm.All);
    }

    protected override void Lay(Vector2 room)
    {
        var (wide, step) = (MathF.Floor(Math.Min(Size.X * 0.7f, 170) / 6) * 6, room.Y < 400 ? 7f : 9);
        var (x, y) = (MathF.Round(Middle.X - wide / 2), MathF.Round(Middle.Y + Size.Y * 0.5f + (room.Y < 400 ? 18 : 34)));
        for (var i = 0; i < _rows.Length; i++) (_rows[i].Offset, _rows[i].Size) = (new Vector3(x, y + i * step, 0), new Vector2(MathF.Floor(wide * Wide[i] / 6) * 6, 2.7f));
    }

    protected override void Still()
    {
        Text.Turn(1, 0, 1);
        _swarm.Fly([], 1);
        Rows(On ? 0.14f : 1, 200);
    }

    void Rows(float to, double ms)
    {
        foreach (var row in _rows) Motion.Slide(row, "Opacity", to, ms);
    }

    protected override async Task Once(Func<bool> gone)
    {
        const double ms = 620;
        // 1 番上の行が、これから積もる分
        Rows(On ? 0.14f : 1, 200);
        Motion.Slide(_rows[0], "Opacity", 0.14f, 160);
        Text.Turn(0.25f, 0, 160);
        await Motion.Wait(360);
        if (gone()) return;
        Text.Turn(1, 0, 180);
        await Motion.Wait(420);
        if (gone()) return;
        var (dice, row) = (new Random(5), _rows[0]);
        _swarm.Fly([.. Grains().Where((_, i) => i % 2 == 0).Select(from =>
        {
            var to = new Vector2(row.Offset.X + (float)dice.NextDouble() * row.Size.X, row.Offset.Y);
            return new Mote(from, On ? Vector2.Lerp(from, to, 0.35f + 0.4f * dice.NextSingle()) : to, 0.6f + 0.4f * dice.NextSingle(), dice.Next(260));
        })], ms, 0, 2.7f);
        await Motion.Wait(ms + 120);
        if (gone()) return;
        if (!On) Motion.Slide(row, "Opacity", 1, 200);
        await Motion.Wait(2200);
    }
}
