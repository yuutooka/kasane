using System.Numerics;
using Kasane.Panel.Services;
using Microsoft.UI.Composition;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media;

namespace Kasane.Panel.Controls;

/// <summary>
/// 設定画面の軌跡は点に戻る。停止中の絵は彩度と不透明度を別々に動かし、写真のまま残す。
/// 絵（見本の画面）の升にそろえてあるので、All は、絵の左上と拡大に合わせて置けばよい。位置はどれも、升の数で渡す。
/// </summary>
sealed class Stain
{
    const float Never = float.PositiveInfinity;

    readonly int _across, _rows;
    readonly Water.Film _colour = new(), _grey = new();
    readonly Water.Film? _tone;
    readonly SpriteVisual _baseLayer, _colourLayer;
    readonly SpriteVisual? _toneLayer;
    readonly float[] _start, _dry, _thin, _v, _s, _luck;
    readonly byte[] _into;
    readonly bool _paint;
    float _now, _fade = 0.24f;
    bool _running, _greyed;

    /// <summary>絵の左上を原点に、絵の画素の単位で描く入れ物。</summary>
    public ContainerVisual All { get; } = Tilt.Compositor.CreateContainerVisual();
    /// <summary>写す元（見えない所に置く）。</summary>
    public IEnumerable<Image> Pictures => _tone is null
        ? [_colour.Picture, _grey.Picture] : [_colour.Picture, _grey.Picture, _tone.Picture];

    public Stain(StageSet set, Cells cells, bool paint = false)
    {
        _paint = paint;
        (_across, _rows) = (cells.Across, cells.Rows);
        var count = _across * _rows;
        (_start, _dry, _thin, _v, _s, _luck, _into) = (new float[count], new float[count], new float[count], new float[count], new float[count], new float[count], new byte[count]);
        for (var i = 0; i < count; i++) _luck[i] = Cells.Scatter(i % _across, i / _across);
        var (grid, screen) = (new Vector2(_across, _rows) * cells.Size, new Vector2((float)set.Screen.Width, (float)set.Screen.Height));
        if (!paint) _tone = new Water.Film();
        SpriteVisual Layer(CompositionSurfaceBrush source, Water.Film film, float opacity)
        {
            var (sprite, brush) = (Tilt.Compositor.CreateSpriteVisual(), Tilt.Compositor.CreateMaskBrush());
            film.Size(_across, _rows);
            var mask = film.Brush(paint ? screen : grid, default, cells.Size);
            if (paint) mask.BitmapInterpolationMode = CompositionBitmapInterpolationMode.MagLinearMinLinearMipLinear;
            (brush.Source, brush.Mask) = (source, mask);
            (sprite.Brush, sprite.Size, sprite.Opacity, sprite.IsVisible) = (brush, paint ? screen : grid, opacity, false);
            All.Children.InsertAtTop(sprite);
            return sprite;
        }
        CompositionSurfaceBrush Whole(string name)
        {
            var brush = set.Brush(name);
            brush.Scale = screen / grid;
            return brush;
        }
        // 停止中は写真を原寸で重ねる。点の絵は下の床にしかない。
        _baseLayer = paint ? Layer(set.Grey(), _grey, 1)
            : Layer(Whole(set.Has("settled") ? "settled" : "grain"), _grey, 0.9f);
        if (_tone is not null) _toneLayer = Layer(set.Grey(), _tone, 1);
        _colourLayer = Layer(paint ? set.Brush("bare") : Whole("bare"), _colour, 1);
        Clear();
    }

    string _painted = "";
    int _paintVersion;
    /// <summary>いま使っている 2 枚。つかんでおかないと片付けられて、絵が消える。</summary>
    (LoadedImageSurface Colour, LoadedImageSurface Grey)? _pair;

    /// <summary>停止中の文のまわりに出す絵を、いまの背景の形に合わせて作る（同じ形なら何もしない）。</summary>
    public async Task SetPaint(StageSet set, string shape)
    {
        if (_painted == shape) return;
        _painted = shape;
        var version = ++_paintVersion;
        var colour = (CompositionMaskBrush)_colourLayer.Brush;
        var grey = (CompositionMaskBrush)_baseLayer.Brush;
        // 読み込み中や型の無い見本で、前の設定の色が残らないようにする。
        colour.Source = set.Brush("bare");
        grey.Source = set.Grey();
        try
        {
            var pair = await set.Paint(shape);
            var last = version == _paintVersion ? _pair : pair;
            if (version == _paintVersion)
            {
                _pair = pair;
                colour.Source = Tilt.Compositor.CreateSurfaceBrush(pair.Colour);
                grey.Source = Tilt.Compositor.CreateSurfaceBrush(pair.Grey);
            }
            last?.Colour.Dispose();
            last?.Grey.Dispose();
        }
        catch (Exception error) { System.Diagnostics.Debug.WriteLine(error); }
    }

    /// <summary>すぐに、何も無い所へ戻す。</summary>
    public void Clear()
    {
        Array.Fill(_start, Never);
        Array.Fill(_dry, -1);
        Array.Fill(_thin, -1);
        Array.Clear(_v);
        Array.Clear(_s);
        _greyed = true; // 前の形を 1 度だけ消す
        Write();
        _baseLayer.IsVisible = _colourLayer.IsVisible = false;
    }

    void Run()
    {
        if (_running) return;
        _running = true;
        Frames.Run(Step);
    }

    // ---- 通った道 ----

    /// <summary>
    /// from から to まで通った。近い升はすぐ、遠い升ほど遅れてにじみ（離れたあとも広がる）、遠い升ほど先に乾く。wide は、にじむ広さ（升）。linger は余韻の長さ（秒）。
    /// </summary>
    public void Wet(Vector2 from, Vector2 to, float wide, float linger = 1.6f)
    {
        const float late = 0.43f;
        (_fade, var core, var reach) = (linger * 0.5f, wide * 0.24f, wide / 0.62f);
        var steps = Math.Max(1, (int)MathF.Ceiling(Vector2.Distance(from, to) / 1.5f));
        for (var k = 1; k <= steps; k++)
        {
            var at = Vector2.Lerp(from, to, k / (float)steps);
            for (var y = Math.Max(0, (int)(at.Y - reach)); y <= Math.Min(_rows - 1, (int)(at.Y + reach)); y++)
                for (var x = Math.Max(0, (int)(at.X - reach)); x <= Math.Min(_across - 1, (int)(at.X + reach)); x++)
                {
                    var i = y * _across + x;
                    var far = new Vector2(x - at.X, y - at.Y).Length() * (0.62f + 0.76f * _luck[i]);
                    if (far >= wide) continue;
                    var out_ = Math.Clamp((far - core) / (wide - core), 0, 1);
                    var when = _now + (out_ > 0 ? -late * MathF.Log(1 - out_ * 0.94f) : 0);
                    if (_v[i] <= 0 && _now > _dry[i] || when < _start[i]) _start[i] = when;
                    if (_dry[i] < Never) _dry[i] = Math.Max(_dry[i], when + linger * (0.42f * (1 - out_) + 0.12f + 0.3f * _luck[i]));
                }
        }
        Run();
    }

    /// <summary>
    /// もう色が付いている所として始め、そこから乾かす（上に重ねた絵が引くときに、同じ色のまま受け取る）。covered は、その升が付いていたか。at から遠い所ほど先に乾く。
    /// </summary>
    public void Ebb(Func<int, int, bool> covered, Vector2 at, float linger)
    {
        _fade = linger * 0.5f;
        var span = new Vector2(_across, _rows).Length();
        for (var i = 0; i < _v.Length; i++)
        {
            var (x, y) = (i % _across, i / _across);
            if (!covered(x, y)) continue;
            var far = Math.Min(1, new Vector2(x - at.X, y - at.Y).Length() / span * 1.6f);
            (_v[i], _s[i], _start[i]) = (1, 0, Never);
            _dry[i] = _now + linger * (0.1f + 0.45f * (1 - far) + 0.35f * _luck[i]);
        }
        _colourLayer.IsVisible = true; // 重ねた絵を外すコマに、間に合わせる
        Write();
        Run();
    }

    // ---- 止まっている文を指したとき ----

    /// <summary>先に色が届いた所から、広がりを止めずに無彩色に移る。指している間は絵の濃さを保つ。</summary>
    public void Pour(byte[] turns, int upto, float seconds)
    {
        if (turns.Length != _v.Length) return;
        for (var i = 0; i < _v.Length; i++)
        {
            if (turns[i] > upto) continue;
            // はじめは速く、だんだんゆっくり
            var part = 1 - MathF.Pow(1 - Math.Max(0, turns[i] - 1) / (float)upto, 0.62f);
            var arrive = _now + seconds * part * (0.94f + 0.12f * _luck[i]);
            _start[i] = _v[i] < 1 ? arrive : Never;
            _dry[i] = arrive + 0.56f + 0.12f * _luck[i];
            _thin[i] = Never;
        }
        Run();
    }

    /// <summary>離したら残った色を抜き、灰色の絵を上から透かして床の点に戻す。</summary>
    public void ReleasePaint()
    {
        var (top, low) = (_rows, 0);
        for (var i = 0; i < _v.Length; i++)
            if (_s[i] > 0) (top, low) = (Math.Min(top, i / _across), Math.Max(low, i / _across));
        for (var i = 0; i < _v.Length; i++)
        {
            _start[i] = Never;
            if (_s[i] <= 0) continue;
            var y = (i / _across - top) / (float)Math.Max(1, low - top);
            var delay = 0.72f * y + 0.18f * _luck[i];
            _dry[i] = Math.Min(_dry[i], _now + 0.55f * delay);
            _thin[i] = Math.Min(_thin[i], Math.Max(_now + 0.23f, _dry[i] + Desaturate + 0.18f) + 0.42f * delay);
        }
        Run();
    }

    const float Desaturate = 0.84f;

    // v は色の量、s は絵全体の濃さ。指し直したら現在の濃さから色を戻す。
    bool PaintStep(int i, float seconds, ref float v, ref float s)
    {
        if (_now >= _dry[i])
        {
            v = Math.Max(0, v - seconds / Desaturate);
            if (_now >= _thin[i]) s = Math.Max(0, s - seconds / 0.95f);
            return v > 0 || s > 0 && _thin[i] < Never;
        }
        if (_now >= _start[i])
        {
            v = Math.Min(1, v + seconds / 0.32f);
            s = Math.Max(s, v);
            if (v >= 1) _start[i] = Never;
        }
        return _start[i] < Never || _dry[i] < Never;
    }

    // ---- 1 こまずつ ----

    bool Step(float seconds)
    {
        _now += seconds;
        var (live, colour, grey) = (false, false, false);
        for (var i = 0; i < _v.Length; i++)
        {
            var (v, s) = (_v[i], _s[i]);
            if (v <= 0 && s <= 0 && _start[i] == Never) continue;
            if (_paint)
            {
                live |= PaintStep(i, seconds, ref v, ref s);
                (_v[i], _s[i]) = (v, s);
                colour |= v > 0;
                grey |= s > v;
                continue;
            }
            if (_now >= _dry[i])
            {
                if (v > 0)
                {
                    v = Math.Max(0, v - seconds / _fade);
                    s = Math.Max(s, 1 - v);
                    live = true;
                }
                if (v <= 0) _start[i] = Never;
            }
            else if (_now >= _start[i])
            {
                if (v < 1) v = Math.Min(1, v + seconds / 0.16f);
                if (v >= 1) _start[i] = Never;
                live = true;
            }
            else live |= _start[i] < Never;
            live |= v > 0 && _dry[i] < Never;
            if (v >= 1) s = 0;
            else if (s > 0 && v <= 0)
            {
                s = Math.Max(0, s - seconds / (0.9f + 1.1f * _luck[i]));
                live |= s > 0;
            }
            (_v[i], _s[i]) = (v, s);
            (colour, grey) = (colour || v > 0, grey || s > 0);
        }
        (_greyed, _colourLayer.IsVisible, _baseLayer.IsVisible) = (_greyed || grey, colour, grey);
        Write();
        _running = live;
        return live;
    }

    void Write()
    {
        static byte Smooth(float v)
        {
            v = Math.Clamp(v, 0, 1);
            return (byte)MathF.Round(v * v * (3 - 2 * v) * 255);
        }
        if (_paint)
        {
            for (var i = 0; i < _v.Length; i++) _into[i] = Smooth(_v[i]);
            _colour.Write(_into);
            if (!_greyed) return;
            // 上の色と下の無彩色を重ねた合計が、常に指定の濃さになるようにする。
            for (var i = 0; i < _s.Length; i++)
            {
                int colour = _into[i], coverage = Smooth(_s[i]);
                _into[i] = colour == 255 ? (byte)255 : (byte)((coverage - colour) * 255 / (255 - colour));
            }
            _grey.Write(_into);
            _greyed = _baseLayer.IsVisible;
            return;
        }
        // 乾く前半は同じ絵の無彩色版を下に敷き、明るさを残したまま色だけ抜く。
        // 後半で初めて無彩色の絵を引き、下の点を見せる。
        var drying = false;
        for (var i = 0; i < _v.Length; i++)
        {
            // 乾きかけた所をもう一度なぞったら、同じ順を逆にたどって色を戻す。
            var dry = _s[i] > 0 && _v[i] > 0;
            drying |= dry;
            _into[i] = Smooth(dry ? (_v[i] - 0.42f) / 0.58f : _v[i]);
        }
        _colour.Write(_into);
        _toneLayer!.IsVisible = drying;
        if (drying)
        {
            for (var i = 0; i < _v.Length; i++)
                _into[i] = _s[i] > 0 ? Smooth(_v[i] / 0.42f) : (byte)0;
            _tone!.Write(_into);
        }
        if (!_greyed) return;
        for (var i = 0; i < _s.Length; i++) _into[i] = (byte)MathF.Round(Math.Min(1, _s[i] * 1.3f) * 255);
        _grey.Write(_into);
        _greyed = _baseLayer.IsVisible;
    }
}
