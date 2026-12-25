using System.Numerics;
using Kasane.Panel.Services;
using Microsoft.UI.Composition;
using Microsoft.UI.Xaml.Controls;

namespace Kasane.Panel.Controls;

/// <summary>
/// 動いている間に停止の印を指すと、印の所から水が引くように、絵が点に戻りかける（止めたあとの姿が、手元だけ先に見える）。
/// 引いた縁は寄せては返し、その先の絵にも、縁から出た波がゆっくり渡っていく。離すと満ちて元の絵に戻る。
/// 押すと、本当に止まるまでの間は縁が少しずつ進み続け、止まったら、その速さのまま画面の端まで引く。
/// 縁では、絵がまず升の色の点になり、奥へ入るほど色が抜ける。広さは速さを保ったまま目標を追うので、途中で気が変わっても止まらない。
/// </summary>
sealed class Tide
{
    /// <summary>色の点でいる幅と、灰の点に替わりきるまでの幅（升）。</summary>
    const float Coloured = 5, Turned = 6;
    /// <summary>止めたときに引く速さ（1 秒に進む升の数の、始めと増え方）。</summary>
    const float Rush = 30, Gather = 330;

    readonly int _across, _rows;
    readonly Water.Film _ground = new(), _colour = new(), _grey = new();
    readonly SpriteVisual _sea, _buds, _dots;
    readonly float[] _luck;
    readonly byte[] _a, _b, _c;
    Vector2 _from;
    float _time, _reach, _speed, _goal, _since;
    bool _all, _yield;
    float _most, _drift, _stir;
    Action? _done;

    /// <summary>端まで引いている途中か。</summary>
    public bool Leaving => _all && _done is not null;

    /// <summary>絵の左上を原点に、絵の画素の単位で描く入れ物。</summary>
    public ContainerVisual All { get; } = Tilt.Compositor.CreateContainerVisual();
    public IEnumerable<Image> Pictures => [_ground.Picture, _colour.Picture, _grey.Picture];

    public Tide(StageSet set, Cells cells)
    {
        (_across, _rows) = (cells.Across, cells.Rows);
        var count = _across * _rows;
        (_luck, _a, _b, _c) = (new float[count], new byte[count], new byte[count], new byte[count]);
        for (var i = 0; i < count; i++) _luck[i] = Cells.Scatter(i % _across, i / _across);
        var (grid, screen) = (new Vector2(_across, _rows) * cells.Size, new Vector2((float)set.Screen.Width, (float)set.Screen.Height));
        CompositionSurfaceBrush Whole(string name)
        {
            var brush = set.Brush(name);
            brush.Scale = screen / grid;
            return brush;
        }
        SpriteVisual Layer(CompositionBrush source, Water.Film film, float opacity)
        {
            var (sprite, brush) = (Tilt.Compositor.CreateSpriteVisual(), Tilt.Compositor.CreateMaskBrush());
            film.Size(_across, _rows);
            (brush.Source, brush.Mask) = (source, film.Brush(grid, default, cells.Size));
            (sprite.Brush, sprite.Size, sprite.Opacity) = (brush, grid, opacity);
            All.Children.InsertAtTop(sprite);
            return sprite;
        }
        _sea = Layer(Tilt.Compositor.CreateColorBrush(Neo.GroundColor), _ground, 1);
        _dots = Layer(Whole(set.Has("rest") ? "rest" : "grain"), _grey, 0.82f); // World の、止まっている間の点と同じ濃さ
        _buds = Layer(Whole("glow"), _colour, 1);
        All.IsVisible = false;
    }

    /// <summary>from（升）から wide（升）まで引く。</summary>
    public void Draw(Vector2 from, float wide)
    {
        if (_reach <= 0) (_from, _speed, _time) = (from, 0, 0);
        if (!_yield) _goal = wide;
        _all = false;
        Frames.Run(Step);
    }

    /// <summary>停止が終わるのを待っている間か。待つ間は、most（升）まで、進むほどゆっくりになりながら引き続ける。</summary>
    public void Yield(bool on, float most)
    {
        if (_all || _yield == on) return;
        (_yield, _most) = (on, most);
        if (on) Frames.Run(Step);
        else if (_goal > 0) Fill(); // 終わらずに、動いている姿へ戻った
    }

    /// <summary>満ちて、元の絵に戻る。</summary>
    public void Fill()
    {
        if (!All.IsVisible && _goal <= 0) return;
        (_goal, _all, _yield, _done) = (0, false, false, null);
        Frames.Run(Step);
    }

    /// <summary>いまの所から、画面の端まで引く。引ききったら done（床が同じ姿になっているので、そこで Clear する）。</summary>
    public void Run(Vector2 from, Action done)
    {
        if (_reach <= 0) (_from, _speed, _time) = (from, 0, 0);
        (_all, _yield, _since, _done) = (true, false, 0, done);
        Frames.Run(Step);
    }

    /// <summary>すぐに、何も無い所へ戻す。</summary>
    public void Clear()
    {
        (_reach, _speed, _goal, _drift, _stir, _all, _yield, _done, All.IsVisible) = (0, 0, 0, 0, 0, false, false, null, false);
    }

    /// <summary>縁から出る波の間（升）と、いまどこまで進んだか。</summary>
    const float Between = 27;
    float _ran;

    bool Step(float seconds)
    {
        _time += seconds;
        if (_all)
        {
            _since += seconds;
            _speed = MathF.Max(_speed, Rush) + Gather * seconds * Math.Min(1, _since / 0.25f);
        }
        else
        {
            _drift += ((_yield ? 0.55f : 0) - _drift) * Math.Min(1, seconds * 3);
            if (_yield) _goal += (_most - _goal) * _drift * seconds;
            var stiff = Tempo.Now.Tide * (_goal > 0 ? 1 : 1.35f);
            _speed += (stiff * stiff * (_goal - _reach) - 2 * stiff * _speed) * seconds;
        }
        _reach = MathF.Max(0, _reach + _speed * seconds);
        _stir += ((_all || _goal <= 0 ? 0 : _yield ? 1 : 0.72f) - _stir) * Math.Min(1, seconds * (_all ? 5 : 2.2f));
        _ran = (_ran + seconds * (_yield ? 13 : 8.5f)) % Between;
        if (!_all && _goal <= 0 && _reach < 0.4f)
        {
            Clear();
            return false;
        }
        var left = Write();
        All.IsVisible = true;
        if (!_all || left) return true;
        var done = _done;
        _done = null;
        done?.Invoke();
        return false;
    }

    /// <summary>まだ引いていない升が残っているか。</summary>
    bool Write()
    {
        static byte Part(float v)
        {
            v = Math.Clamp(v, 0, 1);
            return (byte)MathF.Round(v * v * (3 - 2 * v) * 255);
        }
        var left = false;
        // 縁の寄せ返し。広がりきるまでは小さく、落ち着くほど大きく
        var sway = Math.Min(1, _reach / 22);
        var breath = 2.4f * MathF.Sin(_time * 1.75f);
        for (var y = 0; y < _rows; y++)
        {
            var dy = (y - _from.Y) * (_all ? 1.35f : 1.7f); // 上へは低く、岸に沿って横に長く
            var rows = 1.5f * MathF.Sin(y * 0.31f - _time * 1.3f);
            for (var x = 0; x < _across; x++)
            {
                var i = y * _across + x;
                var dx = x - _from.X;
                var away = MathF.Sqrt(dx * dx + dy * dy);
                var wave = breath + rows + 1.9f * MathF.Sin(x * 0.17f + _time * 1.05f + y * 0.09f);
                var deep = _reach + sway * wave - away + (_luck[i] - 0.5f) * 7;
                left |= deep < Coloured + Turned;
                var (gone, grey) = (Math.Clamp(deep / 2.2f, 0, 1), (deep - Coloured) / Turned);
                if (deep < 0 && _stir > 0.02f)
                {
                    // 縁の先の絵: 波の通る所だけ、升の色の点になって、また絵に戻る。縁から離れるほど、まばらになる
                    var at = (-deep - _ran + rows + Between * 9) % Between - Between * 0.5f;
                    var crest = MathF.Exp(-at * at / 9) * _stir * MathF.Exp(deep / 74);
                    gone = MathF.Max(gone, Math.Clamp((crest - _luck[i] * 0.9f) / 0.22f, 0, 1) * 0.86f);
                }
                (_a[i], _b[i], _c[i]) = (Part(gone), Part(gone * (1 - Math.Clamp(grey, 0, 1))), Part(grey));
            }
        }
        _ground.Write(_a);
        _colour.Write(_b);
        _grey.Write(_c);
        return left;
    }
}
