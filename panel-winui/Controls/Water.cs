using System.Diagnostics;
using System.Numerics;
using System.Runtime.InteropServices;
using System.Runtime.InteropServices.WindowsRuntime;
using Microsoft.UI.Composition;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Automation.Peers;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Hosting;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml.Media.Imaging;
using Windows.Foundation;

namespace Kasane.Panel.Controls;

/// <summary>
/// 水面: 画面を作っている点の格子を、水の面と見立てる。矢印が動くと、そこから輪が広がり、重なり合い、窓の縁で返る（波の式を、升ごとに解いている）。
/// 高い所では点がふくらんで絵の色になり（Rings）、低い所では絵が少し点に戻る。輪のすぐ後ろを、設定が効いた姿の絵が、升 1 つずつ追いかける（Front）。
/// 計算するのは、動いている間だけ。静まったら時計も止める。
/// </summary>
sealed class Water
{
    /// <summary>輪の速さ（1 秒に進む升の数）、波の式の 1 歩（秒）、輪が弱まる速さ。</summary>
    const float Speed = 125, Step = 1 / 240f, Calming = 2.3f;
    /// <summary>絵が追いかける速さ（1 秒に進む升の数）と、遠くほど遅れる割合。</summary>
    const float Chase = 120, Late = 700;

    /// <summary>升ごとの濃さを、毎コマかき替えられる型（1 升が 1 画素）。XAML の絵を窓の外に置き、合成の側へ写して使う。</summary>
    public sealed class Film
    {
        readonly CompositionVisualSurface _seen = Tilt.Compositor.CreateVisualSurface();
        WriteableBitmap? _bitmap;
        Stream? _into;
        byte[] _bytes = [];
        Vector2 _size;

        /// <summary>写す元（見えない所に置く）。</summary>
        public Image Picture { get; } = new() { Stretch = Stretch.Fill, UseLayoutRounding = false, IsHitTestVisible = false };

        public Film()
        {
            AutomationProperties.SetAccessibilityView(Picture, AccessibilityView.Raw);
            Canvas.SetLeft(Picture, -4000);
        }

        public void Size(int across, int rows)
        {
            if (_size == new Vector2(across, rows)) return;
            _size = new Vector2(across, rows);
            _bitmap = new WriteableBitmap(across, rows);
            _into = _bitmap.PixelBuffer.AsStream();
            _bytes = new byte[across * rows * 4]; // 色は黒のまま、濃さだけを使う
            (Picture.Source, Picture.Width, Picture.Height) = (_bitmap, across, rows);
            _seen.SourceVisual = ElementCompositionPreview.GetElementVisual(Picture);
            _seen.SourceSize = _size;
        }

        public CompositionSurfaceBrush Brush(Vector2 box, Vector2 grid, float cell) => Cells.Fit(Tilt.Compositor.CreateSurfaceBrush(_seen), box, grid, _size * cell, cell);

        public void Write(byte[] alpha)
        {
            if (_bitmap is null || _into is null) return;
            for (var i = 0; i < alpha.Length; i++) _bytes[i * 4 + 3] = alpha[i];
            _into.Position = 0;
            _into.Write(_bytes);
            _bitmap.Invalidate();
        }
    }

    /// <summary>点の格子: いちばん左上の升の左上（窓のすぐ外）、升の大きさ、升の数。</summary>
    internal readonly record struct Net(Vector2 At, float Cell, int Across, int Rows)
    {
        public static Net Of(Vector2 size, Vector2 grid, float cell)
        {
            grid -= new Vector2(MathF.Ceiling(grid.X / cell), MathF.Ceiling(grid.Y / cell)) * cell;
            return new(grid, cell, Math.Max(1, (int)MathF.Ceiling((size.X - grid.X) / cell)), Math.Max(1, (int)MathF.Ceiling((size.Y - grid.Y) / cell)));
        }

        public Vector2 Find(Point p) => new(((float)p.X - At.X) / Cell - 0.5f, ((float)p.Y - At.Y) / Cell - 0.5f);
        public Vector2 Cellof(int i) => new(i % Across, i / Across);
        public int Count => Across * Rows;
    }

    /// <summary>輪を追いかける絵 1 枚ぶんの、升ごとの時刻: 色が届くときと、引くとき。</summary>
    public sealed class Front
    {
        public Film Film { get; } = new();
        internal Net On;
        internal float[] Come = [], Gone = [];
        internal byte[] Alpha = [];
        internal float Until = -1;
        internal bool Dirty;
        /// <summary>広がっている途中で止めてあるか。</summary>
        public bool Halted { get; internal set; }
    }

    readonly List<Front> _fronts = [];
    readonly List<(float From, float Power, float Beat, float X, float Y, float Wide)> _drops = [];
    readonly Stopwatch _clock = new();
    /// <summary>高さと、その変わる速さ（まわりに 1 升ずつ余分に持つ）。行ごとの、波を見せる割合。</summary>
    float[] _h = [], _v = [], _calm = [];
    byte[] _alpha = [];
    Net _on;
    int _across, _rows;
    float _now, _shown;
    bool _running;

    public Film Rings { get; } = new();

    public Front Make()
    {
        var front = new Front();
        _fronts.Add(front);
        return front;
    }

    /// <summary>水面を、窓の大きさと、点の格子の左上・升の大きさに合わせる。calm は、窓の中の高さから、波を見せる割合（文や印の行では静かにする）。</summary>
    public void Lay(Vector2 size, Vector2 grid, float cell, Func<float, float> calm)
    {
        var on = Net.Of(size, grid, cell);
        if (on != _on)
        {
            _on = on;
            (_across, _rows) = (on.Across, on.Rows);
            if (_alpha.Length != on.Count || _calm.Length != _rows) (_h, _v, _calm, _alpha) = (new float[(_across + 2) * (_rows + 2)], new float[(_across + 2) * (_rows + 2)], new float[_rows], new byte[on.Count]);
            Rings.Size(_across, _rows);
            Still();
        }
        for (var y = 0; y < _rows; y++) _calm[y] = calm(on.At.Y + (y + 0.5f) * cell);
    }

    /// <summary>絵 1 枚を、その点の格子に合わせる（まだ、どこも見えない）。</summary>
    public void Lay(Front front, Vector2 size, Vector2 grid, float cell)
    {
        front.On = Net.Of(size, grid, cell);
        if (front.Come.Length != front.On.Count) (front.Come, front.Gone, front.Alpha) = (new float[front.On.Count], new float[front.On.Count], new byte[front.On.Count]);
        front.Film.Size(front.On.Across, front.On.Rows);
        Cut(front, false);
    }

    public CompositionSurfaceBrush Brush(Vector2 box) => Rings.Brush(box, _on.At, _on.Cell);
    public CompositionSurfaceBrush Brush(Front front, Vector2 box) => front.Film.Brush(box, front.On.At, front.On.Cell);

    /// <summary>波を消す。</summary>
    void Still()
    {
        Array.Clear(_h);
        Array.Clear(_v);
        _drops.Clear();
    }

    /// <summary>そこに 1 しずく落とす（水面を 1 回半ゆらすので、輪は 2〜3 本になる）。</summary>
    public void Drop(Point where, float power, float wide = 2.7f, float beat = 0.15f)
    {
        if (_across == 0) return;
        Run();
        var at = _on.Find(where);
        _drops.Add((_now, power, beat, at.X, at.Y, wide));
    }

    /// <summary>そこから色が広がる。within の外へは出ない。fresh でなければ、広がっている途中に、そこからも広がる。広がりきるまでの長さ（ms）を返す。</summary>
    public double Flow(Front front, Point where, Rect within, bool fresh = true)
    {
        Run();
        var (on, end) = (front.On, _now);
        var (at, from, to) = (on.Find(where), on.Find(new Point(within.X, within.Y)), on.Find(new Point(within.Right, within.Bottom)));
        for (var i = 0; i < on.Count; i++)
        {
            var cell = on.Cellof(i);
            if (fresh) (front.Come[i], front.Gone[i]) = (float.PositiveInfinity, float.PositiveInfinity);
            if (cell.X < from.X - 1 || cell.Y < from.Y - 1 || cell.X > to.X + 1 || cell.Y > to.Y + 1) continue;
            var away = Math.Max(0, Vector2.Distance(at, cell) + (Luck(i % on.Across, i / on.Across) - 0.5f) * 7);
            front.Come[i] = Math.Min(front.Come[i], _now + away / Chase * (1 + away / Late));
            end = Math.Max(end, front.Come[i]);
        }
        (front.Until, front.Halted) = (end + 0.05f, false);
        return (end - _now) * 1000;
    }

    static float Luck(int x, int y) => Cells.Scatter(x + 40, y + 60);

    /// <summary>広がっている途中なら、いま届いている所で止める（Flow の fresh でないほうで、続きから広がる）。</summary>
    public void Halt(Front front)
    {
        if (front.Halted || front.Until <= _now) return;
        for (var i = 0; i < front.Come.Length; i++) if (front.Come[i] > _now) front.Come[i] = float.PositiveInfinity;
        (front.Until, front.Halted) = (_now + 0.05f, true);
    }

    /// <summary>残りを、ms のうちに広げきる。</summary>
    public void Hurry(Front front, double ms)
    {
        Run();
        var left = front.Until - _now;
        if (left <= ms / 1000) return;
        var pace = (float)(ms / 1000) / left;
        for (var i = 0; i < front.Come.Length; i++) if (front.Come[i] > _now) front.Come[i] = _now + (front.Come[i] - _now) * pace;
        front.Until = _now + (float)(ms / 1000) + 0.05f;
    }

    /// <summary>遠くから順に、ms かけて、そこへ引いていく。</summary>
    public void Ebb(Front front, Point where, double ms)
    {
        Run();
        var (on, far) = (front.On, 1f);
        var at = on.Find(where);
        for (var i = 0; i < on.Count; i++) if (front.Come[i] <= _now) far = Math.Max(far, Vector2.Distance(at, on.Cellof(i)));
        for (var i = 0; i < on.Count; i++)
        {
            if (front.Come[i] > _now) front.Come[i] = float.PositiveInfinity;
            else front.Gone[i] = Math.Min(front.Gone[i], _now + (float)(ms / 1000) * Math.Clamp(1 - Vector2.Distance(at, on.Cellof(i)) / far + (Luck(i % on.Across, i / on.Across) - 0.5f) * 0.22f, 0, 1));
        }
        front.Until = _now + (float)(ms / 1000) + 0.05f;
    }

    /// <summary>一気に、全部見せる・全部消す。</summary>
    public void Cut(Front front, bool full)
    {
        if (front.Come.Length == 0) return;
        Array.Fill(front.Come, full ? float.NegativeInfinity : float.PositiveInfinity);
        Array.Fill(front.Gone, float.PositiveInfinity);
        (front.Until, front.Dirty, front.Halted) = (-1, false, false);
        Write(front, false);
    }

    // ---- 時計 ----

    void Run()
    {
        if (_running) return;
        (_running, _shown) = (true, 0);
        if (!_clock.IsRunning) _clock.Start();
        _now = (float)_clock.Elapsed.TotalSeconds;
        CompositionTarget.Rendering += Beat;
    }

    void Beat(object? sender, object e)
    {
        var time = (float)_clock.Elapsed.TotalSeconds;
        if (time - _shown < 0.012f) return; // 画面の更新が速くても、1 秒に 80 回まで
        _shown = time;
        if (time - _now > 0.1f) _now = time - 0.1f; // 窓が隠れていたあとなどは、間を飛ばす
        while (_now + Step <= time) Next();
        var moving = Write();
        foreach (var front in _fronts)
        {
            var busy = _now <= front.Until;
            if (busy || front.Dirty) Write(front, moving);
            front.Dirty = busy || moving;
        }
        if (moving || _fronts.Any(f => f.Dirty)) return;
        Still();
        CompositionTarget.Rendering -= Beat;
        _running = false;
    }

    /// <summary>波の式を 1 歩進める。</summary>
    void Next()
    {
        _now += Step;
        var wide = _across + 2;
        for (var i = _drops.Count - 1; i >= 0; i--)
        {
            var drop = _drops[i];
            var s = (_now - drop.From) / drop.Beat;
            if (s > 1.5f)
            {
                _drops.RemoveAt(i);
                continue;
            }
            var push = drop.Power * MathF.Sin(2 * MathF.PI * s) * MathF.Sin(MathF.PI * s / 1.5f) * Step * 26;
            var reach = (int)MathF.Ceiling(drop.Wide * 3);
            for (var y = Math.Max(0, (int)drop.Y - reach); y <= Math.Min(_rows - 1, (int)drop.Y + reach); y++)
                for (var x = Math.Max(0, (int)drop.X - reach); x <= Math.Min(_across - 1, (int)drop.X + reach); x++)
                    _h[(y + 1) * wide + x + 1] += push * MathF.Exp(-((x - drop.X) * (x - drop.X) + (y - drop.Y) * (y - drop.Y)) / (2 * drop.Wide * drop.Wide));
        }
        // 縁の外は、縁と同じ高さにする（輪が、縁で返る）
        Array.Copy(_h, wide, _h, 0, wide);
        Array.Copy(_h, _rows * wide, _h, (_rows + 1) * wide, wide);
        for (var y = 0; y < _rows + 2; y++) (_h[y * wide], _h[y * wide + wide - 1]) = (_h[y * wide + 1], _h[y * wide + wide - 2]);
        var (stiff, keep) = (new Vector<float>(Speed * Step * Speed * Step), new Vector<float>(1 - Calming * Step));
        for (var y = 1; y <= _rows; y++)
        {
            Span<float> h = _h.AsSpan(y * wide + 1, _across), v = _v.AsSpan(y * wide + 1, _across);
            Span<float> up = _h.AsSpan((y - 1) * wide + 1, _across), down = _h.AsSpan((y + 1) * wide + 1, _across), left = _h.AsSpan(y * wide, _across), right = _h.AsSpan(y * wide + 2, _across);
            var x = 0;
            for (; x <= _across - Vector<float>.Count; x += Vector<float>.Count)
            {
                var here = new Vector<float>(h[x..]);
                var pull = new Vector<float>(up[x..]) + new Vector<float>(down[x..]) + new Vector<float>(left[x..]) + new Vector<float>(right[x..]) - here * 4;
                ((new Vector<float>(v[x..]) + pull * stiff) * keep).CopyTo(v[x..]);
            }
            for (; x < _across; x++) v[x] = (v[x] + (up[x] + down[x] + left[x] + right[x] - 4 * h[x]) * stiff[0]) * keep[0];
        }
        var all = MemoryMarshal.Cast<float, Vector<float>>(_h.AsSpan());
        var speed = MemoryMarshal.Cast<float, Vector<float>>(_v.AsSpan());
        for (var i = 0; i < all.Length; i++) all[i] += speed[i];
        for (var i = all.Length * Vector<float>.Count; i < _h.Length; i++) _h[i] += _v[i];
    }

    /// <summary>高さを、見せる強さ（0〜1）にする。</summary>
    static float Seen(float height) => height <= 0 ? 0 : 6 * height / (1 + 6 * height);

    /// <summary>高い所の型。まだ動いて見えるか。</summary>
    bool Write()
    {
        var most = 0f;
        for (var y = 0; y < _rows; y++)
        {
            var row = _h.AsSpan((y + 1) * (_across + 2) + 1, _across);
            var calm = _calm[y];
            for (var x = 0; x < _across; x++)
            {
                var seen = Seen(row[x]);
                most = Math.Max(most, Math.Max(seen, -row[x] * 6));
                _alpha[y * _across + x] = (byte)(Math.Max(0, seen - 0.03f) * calm * 262);
            }
        }
        var moving = most > 0.045f || _drops.Count > 0;
        if (!moving) Array.Clear(_alpha);
        Rings.Write(_alpha);
        return moving;
    }

    /// <summary>追いかける絵の型: 色が届いた升だけ。低い所では、少し点に戻る。</summary>
    void Write(Front front, bool moving)
    {
        var (on, waves) = (front.On, moving && front.On == _on);
        for (var y = 0; y < on.Rows; y++)
        {
            var calm = waves ? _calm[y] * 150 : 0;
            for (var x = 0; x < on.Across; x++)
            {
                var i = y * on.Across + x;
                front.Alpha[i] = front.Come[i] > _now || _now >= front.Gone[i] ? (byte)0 : waves ? (byte)(255 - calm * Seen(-_h[(y + 1) * (_across + 2) + x + 1])) : (byte)255;
            }
        }
        front.Film.Write(front.Alpha);
    }
}
