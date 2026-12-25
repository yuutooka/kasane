using System.Numerics;
using Microsoft.UI.Composition;
using Windows.Foundation;

namespace Kasane.Panel.Controls;

/// <summary>
/// 矢印の通った道から、点が元の色に戻る。升ごとに道までの最短距離を覚えておき、手が止まると、道の全体から広がりきる。
/// 計算するのは、色を広げてよい所（区切りの中）の升だけで、動いている間だけ。
/// </summary>
sealed class ColourTrail(Water.Film film)
{
    Water.Net _grid;
    /// <summary>色を広げてよい所の、升の範囲（右と下は含まない）。</summary>
    (int Left, int Top, int Right, int Bottom) _in;
    float[] _distance = [], _grain = [];
    byte[] _alpha = [], _before = [];
    float _elapsed, _duration, _radius, _far;
    bool _active, _fading, _wide;

    public bool Spreading => _active && _wide && !_fading;
    /// <summary>引いて、すっかり消えた。</summary>
    public Action? Gone { get; init; }

    /// <summary>窓の大きさと点の格子に合わせる。within は、色を広げてよい所（窓の中の位置）。通った道の太さも、そこの大きさから決める。</summary>
    public CompositionSurfaceBrush Lay(Vector2 size, Vector2 grid, float cell, Rect within)
    {
        var on = Water.Net.Of(size, grid, cell);
        if (_distance.Length != on.Count || _grid.Across != on.Across)
        {
            (_distance, _grain, _alpha, _before) = (new float[on.Count], new float[on.Count], new byte[on.Count], new byte[on.Count]);
            for (var i = 0; i < _grain.Length; i++) _grain[i] = Cells.Scatter(i % on.Across, i / on.Across);
        }
        _grid = on;
        int Edge(double v, float from, int last) => Math.Clamp((int)Math.Floor((v - from) / cell), 0, last);
        _in = (Edge(within.X, on.At.X, on.Across), Edge(within.Y, on.At.Y, on.Rows), Edge(within.Right - 0.5, on.At.X, on.Across - 1) + 1, Edge(within.Bottom - 0.5, on.At.Y, on.Rows - 1) + 1);
        _radius = Math.Clamp((float)Math.Min(within.Width, within.Height) * 0.17f / cell, 4, 28);
        film.Size(on.Across, on.Rows);
        Cut(false);
        return film.Brush(size, on.At, cell);
    }

    public void Cut(bool full)
    {
        _active = false;
        Array.Fill(_distance, float.PositiveInfinity);
        Array.Fill(_alpha, full ? (byte)255 : (byte)0);
        film.Write(_alpha);
    }

    /// <summary>窓の中のその位置に、もう色が付いているか。</summary>
    public bool Covers(Vector2 at)
    {
        var cell = (at - _grid.At) / _grid.Cell;
        var (x, y) = ((int)MathF.Floor(cell.X), (int)MathF.Floor(cell.Y));
        return x >= _in.Left && y >= _in.Top && x < _in.Right && y < _in.Bottom && _alpha[y * _grid.Across + x] > 127;
    }

    /// <summary>道を延ばす。速く動いても点の列にならないように、前の位置と今の位置を結んだ線までの近さを測る。</summary>
    public void Stroke(Point from, Point to)
    {
        var a = _grid.Find(from);
        var path = _grid.Find(to) - a;
        var length2 = Math.Max(0.0001f, path.LengthSquared());
        for (var y = _in.Top; y < _in.Bottom; y++)
            for (var x = _in.Left; x < _in.Right; x++)
            {
                var (i, p) = (y * _grid.Across + x, new Vector2(x, y) - a);
                var t = Math.Clamp(Vector2.Dot(p, path) / length2, 0, 1);
                _distance[i] = Math.Min(_distance[i], (p - path * t).Length() * (0.68f + 0.64f * _grain[i]));
            }
        Wake();
    }

    /// <summary>道のまわりに色を出す・wide なら端まで広げる・fade なら引く。</summary>
    public void Start(Point at, bool wide, bool fade, double ms)
    {
        (_elapsed, _duration, _wide, _fading) = (0, (float)ms / 1000, wide, fade);
        _alpha.CopyTo(_before, 0);
        if (!fade)
        {
            Stroke(at, at);
            _far = _radius;
            for (var y = _in.Top; y < _in.Bottom; y++)
                for (var x = _in.Left; x < _in.Right; x++) _far = Math.Max(_far, _distance[y * _grid.Across + x]);
        }
        Wake();
    }

    void Wake()
    {
        if (_active) return;
        _active = true;
        Frames.Run(Step);
    }

    static float Smooth(float t)
    {
        t = Math.Clamp(t, 0, 1);
        return t * t * (3 - 2 * t);
    }

    bool Step(float seconds)
    {
        if (!_active) return false;
        _elapsed += seconds;
        var t = Math.Min(1, _elapsed / _duration);
        // 広がり始めの急な飛び出しを抑える。指先の近くだけはすぐ反応させる。
        var ease = _wide ? Smooth(t) : 1 - MathF.Pow(1 - t, 2.4f);
        var edge = _wide ? _radius + (_far - _radius + 3) * ease : _radius * ease;
        var moving = false;
        for (var y = _in.Top; y < _in.Bottom; y++)
            for (var x = _in.Left; x < _in.Right; x++)
            {
                var i = y * _grid.Across + x;
                if (_fading)
                {
                    // 色が残っている升だけ、少しずつ違う時刻から点の絵へ透かす
                    if (_before[i] > 0) _alpha[i] = (byte)MathF.Round(_before[i] * (1 - Smooth((t - 0.46f - _grain[i] * 0.12f) / 0.42f)));
                    continue;
                }
                if (_alpha[i] == 255) continue;
                var target = Math.Max(_before[i], 255 * Smooth((edge - _distance[i] + 2) / 4));
                var next = Math.Min(target, _alpha[i] + seconds * 3200);
                _alpha[i] = (byte)MathF.Round(next);
                moving |= next < target;
            }
        film.Write(_alpha);
        _active = t < 1 || moving;
        if (_fading && !_active) Gone?.Invoke();
        return _active;
    }
}
