using System.Numerics;
using Kasane.Panel.Services;
using Microsoft.UI.Composition;
using Microsoft.UI.Xaml.Controls;
using Windows.UI;

namespace Kasane.Panel.Controls;

/// <summary>
/// 「背景」の段で、消した所の背景を左の端から織る。糸は 1 行ずつ別の速さで進み、まず 1 升おきに渡り、すぐ後ろで間の升が埋まる。
/// 糸が届く前の升には、試しに塗った色がまばらに付いては消える。離すと、同じ糸がほどけて戻る。
/// 「背景」を選ぶ場面では、選んだ列から左右の列へ、同じように広がる（前の形の色は、糸が届いた所から消える）。
/// </summary>
sealed class Weave
{
    /// <summary>升の大きさ（絵の画素）。織り終わるまでと、ほどけきるまで（秒）。</summary>
    const float Cell = 6, Spun = 1.05f, Undone = 0.34f;
    /// <summary>試しに塗る所が、糸の先からどれだけ先まであるか（升）。</summary>
    const float Trial = 34;

    readonly StageSet _set;
    readonly int _across, _rows;
    int _first;
    readonly Vector2 _grid;
    readonly Water.Film _cloth = new(), _ends = new();
    readonly CompositionMaskBrush _dye = Tilt.Compositor.CreateMaskBrush();
    readonly byte[] _a, _b;
    readonly float[] _lead;
    /// <summary>後ろ半分だけを織るときの、その言葉の範囲。</summary>
    readonly (double Left, double Right)? _tail;
    /// <summary>塗る範囲に入っている升と、その割合。</summary>
    (int At, float Cover)[] _in = [];
    string _shape = "";
    float _at, _time, _span = 1, _ragged, _spun = Spun;
    bool _on, _wipe;
    /// <summary>横の升ごとの、織り始める所からの遠さ（負の所は、織らない）。</summary>
    readonly float[] _far;
    Action? _done;

    /// <summary>絵の左上を原点に、絵の画素の単位で描く入れ物。</summary>
    public ContainerVisual All { get; } = Tilt.Compositor.CreateContainerVisual();
    public IEnumerable<Image> Pictures => [_cloth.Picture, _ends.Picture];

    /// <summary>whole なら文の端から端まで、そうでなければ斜めの段に見えている後ろ半分だけを織る。</summary>
    public Weave(StageSet set, bool whole = false)
    {
        _set = set;
        _tail = whole || set.Half is not { } part ? null : set.Inked(part.En, set.En.Right);
        (_across, _rows) = ((int)Math.Ceiling(set.Part.Width / Cell), (int)Math.Ceiling(set.Part.Height / Cell));
        _first = !whole && set.Half is { } half ? Math.Max(0, (int)((half.En - (float)set.Part.X) / Cell)) : 0;
        _grid = new Vector2(_across, _rows) * Cell;
        _far = [.. Enumerable.Range(0, _across).Select(x => x - (float)_first)];
        (_a, _b) = (new byte[_across * _rows], new byte[_across * _rows]);
        _lead = [.. Enumerable.Range(0, _rows).Select(r => Cells.Scatter(r, 7))];
        Layer(_dye, _cloth);
        var silk = Tilt.Compositor.CreateMaskBrush();
        silk.Source = Tilt.Compositor.CreateColorBrush(Color.FromArgb(255, 192, 239, 255));
        Layer(silk, _ends);
        All.Offset = new Vector3((float)set.Part.X, (float)set.Part.Y, 0);
        All.IsVisible = false;

        void Layer(CompositionMaskBrush brush, Water.Film film)
        {
            film.Size(_across, _rows);
            brush.Mask = film.Brush(_grid, default, Cell);
            var sprite = Tilt.Compositor.CreateSpriteVisual();
            (sprite.Brush, sprite.Size) = (brush, _grid);
            All.Children.InsertAtTop(sprite);
        }
    }

    /// <summary>左右のどこから織るか（Part の中の位置。その間は織らない）と、糸の先のばらつき（升）、織り終わるまでの長さ（秒）。</summary>
    public void From(float left, float right, float ragged, float seconds)
    {
        for (var x = 0; x < _across; x++)
        {
            var at = (x + 0.5f) * Cell;
            _far[x] = at < left ? (left - at) / Cell : at > right ? (at - right) / Cell : -1;
        }
        (_ragged, _spun) = (ragged, seconds);
        Measure();
    }

    /// <summary>その位置（Part の中）まで、糸が届くまでの長さ（秒）。</summary>
    public float Until(float at) => Math.Max(0, _far[Math.Clamp((int)(at / Cell), 0, _across - 1)]) / Far * _spun;

    void Measure()
    {
        _span = _in.Length == 0 ? 1 : Math.Max(1, _in.Max(one => _far[one.At % _across]) + 1);
    }

    /// <summary>織る背景の形。</summary>
    public async Task Shape(string shape)
    {
        if (_shape == shape) return;
        _shape = shape;
        // 斜めの段に見えているのは文の後ろ半分だけなので、そこだけで閉じた形を織る
        var patch = _tail is { } tail ? await _set.Close(shape, tail.Left, tail.Right) : null;
        if (_shape != shape) return;
        var (brush, over) = patch is null ? (_set.Brush("ground-" + shape), _set.Part) : (patch.Ground(), patch.At);
        brush.Scale = new Vector2((float)over.Width, (float)over.Height) / _grid;
        brush.Offset = new Vector2((float)(over.X - _set.Part.X), (float)(over.Y - _set.Part.Y));
        float[] cover;
        try
        {
            cover = patch is null ? await _set.Cover("ground-" + shape, _across, _rows, Cell)
                : [.. Enumerable.Range(0, _across * _rows).Select(i => patch.Cover(_set.Part.X + i % _across * Cell, _set.Part.Y + i / _across * Cell, Cell))];
        }
        catch (Exception e) when (e is IOException or InvalidDataException or System.Runtime.InteropServices.COMException) { cover = []; }
        if (_shape != shape) return;

        // 色と範囲は一緒に替える。Draw は新しい範囲しか書かないので、前の形の塗りと糸先を消しておく。
        _dye.Source = brush;
        if (_tail is not null)
        {
            _first = Math.Max(0, (int)(((patch?.Inner.X ?? _set.Half!.Value.En) - _set.Part.X) / Cell));
            for (var x = 0; x < _across; x++) _far[x] = x - _first;
        }
        Array.Clear(_a);
        Array.Clear(_b);
        _in = [.. cover.Select((c, i) => (i, c)).Where(one => one.c > 0.02f && one.i % _across >= _first)];
        Measure();
        if (All.IsVisible) Draw();
        else Write();
    }

    float Lead => _ragged > 0 ? _ragged : _span * 0.16f;
    float Far => _span + Lead + 12;

    /// <summary>織る・ほどく。途中で変わっても、いまの所から続ける。</summary>
    public void Run(bool on, Action done)
    {
        if (_in.Length == 0)
        {
            done();
            return;
        }
        (_on, _wipe, _done) = (on, false, done);
        All.IsVisible = true;
        Frames.Run(Step);
    }

    /// <summary>織り終わった姿から、ほどけるようにする。</summary>
    public void Full() => _at = Far;

    byte[]? _held;

    /// <summary>はじめから織る。wipe なら、織る代わりに、糸が届いた所から消える（次の色に塗り替えられる側）。</summary>
    public void Pour(bool wipe, Action done)
    {
        if (wipe) _held = [.. _a]; // 織りかけなら、いま見えている所だけが消えていく
        Run(true, done);
        (_wipe, _at) = (wipe && _in.Length > 0, 0);
    }

    /// <summary>織り終わった姿を、すぐに出す。</summary>
    public void Show()
    {
        (_on, _wipe, _done, _at) = (true, false, null, Far);
        All.IsVisible = true;
        Draw();
    }

    /// <summary>その位置（Part の中）の、いまの色の濃さ（0〜1）。</summary>
    public float At(float x, float y)
    {
        var (u, v) = ((int)(x / Cell), (int)(y / Cell));
        return !All.IsVisible || x < 0 || y < 0 || u >= _across || v >= _rows ? 0 : _a[v * _across + u] / 255f;
    }

    /// <summary>何も無い姿にする。</summary>
    public void Blank()
    {
        (_on, _wipe, _done, _at) = (false, false, null, 0);
        Array.Clear(_a);
        Array.Clear(_b);
        Write();
    }

    void Write()
    {
        _cloth.Write(_a);
        _ends.Write(_b);
    }

    public void Hide() => (All.IsVisible, _done) = (false, null);

    bool Step(float seconds)
    {
        if (_done is null) return false; // 途中で隠した・すぐに出した
        _time += seconds;
        _at = Math.Clamp(_at + seconds * Far / (_on ? _spun : -Undone), 0, Far);
        Draw();
        if (_on ? _at < Far : _at > 0) return true;
        var done = _done;
        _done = null;
        done.Invoke();
        return false;
    }

    void Draw()
    {
        var (beat, lead) = ((int)(_time * 11), Lead);
        foreach (var (at, cover) in _in)
        {
            var (x, row) = (at % _across, at / _across);
            if (_far[x] < 0)
            {
                (_a[at], _b[at]) = (0, 0);
                continue;
            }
            var d = _at - _lead[row] * lead - _far[x];
            var over = ((x + row) & 1) == 0;
            var (cloth, end) = (0f, 0f);
            if (d > 0)
            {
                cloth = Math.Clamp(over ? d / 2.5f : (d - 4) / 5, 0, 1);
                if (d < 4 && over) end = (1 - d / 4) * (_on ? 0.8f : 0.35f);
            }
            else if (_on && !_wipe && _at > 0 && d > -Trial && Cells.Scatter(x + beat * 31, row + beat * 17) < 0.42f * (1 + d / Trial)) cloth = 0.62f;
            if (_wipe) (cloth, end) = ((1 - cloth) * _held![at] / 255f, 0);
            (_a[at], _b[at]) = ((byte)(cloth * cover * 255), (byte)(end * cover * 255));
        }
        Write();
    }
}
