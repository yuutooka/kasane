using Kasane.Panel.Controls;
using Microsoft.UI.Composition;
using Microsoft.UI.Xaml.Media;
using Windows.Foundation;

namespace Kasane.Panel.Services;

/// <summary>
/// 言葉の幅に合わせて両端を閉じた、背景の形 1 つ（位置の単位は絵の画素）。
/// 焼いてある形は文の端から端までの 1 つなので、文の一部だけを見せる所でそのまま切ると、端が開いたままになる。
/// </summary>
public sealed class Patch(Rect at, float[] top, float[] bottom, LoadedImageSurface ground, LoadedImageSurface trace, LoadedImageSurface? line) : IDisposable
{
    /// <summary>絵の場所（縁の点の分だけ、形より少し広い）と、形そのものの四角。</summary>
    public Rect At { get; } = at;
    public Rect Inner { get; } = new(at.X + Margin, at.Y + Margin, at.Width - Margin * 2, at.Height - Margin * 2);
    internal const int Margin = 4;

    /// <summary>塗った地（字を消した絵の色）、範囲を囲む点、まだ効いていない札の縁の線（札だけ）。</summary>
    public CompositionSurfaceBrush Ground() => Brush(ground);
    public CompositionSurfaceBrush Trace(bool live) => Brush(live || line is null ? trace : line);

    static CompositionSurfaceBrush Brush(LoadedImageSurface surface)
    {
        var brush = Tilt.Compositor.CreateSurfaceBrush(surface);
        brush.Stretch = CompositionStretch.Fill;
        brush.BitmapInterpolationMode = CompositionBitmapInterpolationMode.MagLinearMinLinearMipLinear;
        return brush;
    }

    /// <summary>絵の中の x、y を左上とする、1 辺 cell の升が、どれだけ形に入っているか（0〜1）。</summary>
    public float Cover(double x, double y, float cell)
    {
        var (sum, from) = (0f, (int)Math.Floor(x - At.X));
        for (var i = 0; i < (int)cell; i++)
        {
            if (from + i < 0 || from + i >= top.Length) continue;
            sum += Math.Clamp((float)(Math.Min(bottom[from + i], y - At.Y + cell) - Math.Max(top[from + i], y - At.Y)), 0, cell);
        }
        return sum / cell / (int)cell;
    }

    public void Dispose()
    {
        ground.Dispose();
        trace.Dispose();
        line?.Dispose();
    }
}

public sealed partial class StageSet
{
    /// <summary>焼いてある形の、横の位置（Part の中）ごとの上下の縁と、丸い端の幅と、その端での上下の縁の引っ込み、字から端までの余白。</summary>
    sealed record Outline(float[] Top, float[] Bottom, int Left, int Right, float[] CapTop, float[] CapBottom, float PadLeft, float PadRight);

    readonly Dictionary<string, Task<Outline?>> _outlines = [];
    readonly Dictionary<(string, int, int), Task<Patch?>> _patches = [];
    readonly Queue<(string, int, int)> _made = [];
    WeakReference<(byte[] Pixels, int Width, int Height)?[]>? _bare;

    /// <summary>
    /// 絵の中の left から right までの言葉だけで閉じる形。上下の縁のうねりは焼いてある形のまま、丸い端だけを言葉の両端へ移す。
    /// 字形は、もともと言葉ごとに閉じているので null。
    /// </summary>
    public Task<Patch?> Close(string shape, double left, double right)
    {
        if (shape == "soft") return Task.FromResult<Patch?>(null);
        var key = (shape, (int)Math.Round(left), (int)Math.Round(right));
        if (_patches.TryGetValue(key, out var made)) return made;
        // 窓の大きさを変えるたびに増えないように、古い物から手放す（まだ使われているかもしれないので、片付けは使い終わってから任せる）
        if (_made.Count >= 32) _patches.Remove(_made.Dequeue());
        _made.Enqueue(key);
        return _patches[key] = Make(shape, key.Item2, key.Item3);
    }

    /// <summary>その範囲の中で、実際に字のある所（語の囲みから）。</summary>
    public (double Left, double Right) Inked(double left, double right)
    {
        var inside = Words.Where(w => w.At.Right > left + 4 && w.At.X < right - 4).ToArray();
        return inside.Length == 0 ? (left, right) : (Math.Max(left, inside.Min(w => w.At.X)), Math.Min(right, inside.Max(w => w.At.Right)));
    }

    void Unpatch()
    {
        foreach (var one in _patches.Values) _ = one.ContinueWith(done => { if (done.Status == TaskStatus.RanToCompletion) done.Result?.Dispose(); }, TaskScheduler.FromCurrentSynchronizationContext());
        _patches.Clear();
        _made.Clear();
    }

    async Task<Patch?> Make(string shape, int left, int right)
    {
        try
        {
            if (!_outlines.TryGetValue(shape, out var reading)) _outlines[shape] = reading = Task.Run(() => Measure(shape));
            if (await reading is not { } of) return null;
            var (ground, trace, line, at, top, bottom) = await Task.Run(() => Draw(of, shape, left, right));
            using (ground)
            using (trace)
            using (line)
            {
                var made = await Task.WhenAll(new[] { ground, trace, line }.Where(one => one is not null).Select(one => Surface(one!)));
                return new Patch(at, top, bottom, made[0], made[1], made.Length > 2 ? made[2] : null);
            }
        }
        catch (Exception e) when (e is IOException or InvalidDataException or System.Runtime.InteropServices.COMException) { return null; }
    }

    async Task<Outline?> Measure(string shape)
    {
        var (pixels, w, h) = await ReadPixels(shape == "slip" ? "plate" : "ground-" + shape);
        var (wide, k) = ((int)Part.Width, w / Part.Width);
        var row = (En.Y + En.Height / 2 - Part.Y) * k;
        var (top, bottom) = (new float[wide], new float[wide]);
        bool In(int x, int y) => pixels[(y * w + x) * 4 + 3] >= 128;
        for (var x = 0; x < wide; x++)
        {
            var (at, up) = (Math.Min(w - 1, (int)((x + 0.5) * k)), Math.Clamp((int)row, 0, h - 1));
            if (!In(at, up)) continue; // 空いている所は 0 のまま
            var down = up;
            while (up > 0 && In(at, up - 1)) up--;
            while (down < h - 1 && In(at, down + 1)) down++;
            (top[x], bottom[x]) = ((float)(up / k), (float)((down + 1) / k));
        }
        // 四角と札は訳文の行に、広く覆うは元の文に合わせて塗られている
        var words = shape == "brush" || Ja.Width <= 0 ? En : Ja;
        var (from, to) = (Math.Clamp((int)(words.X - Part.X), 0, wide - 1), Math.Clamp((int)(words.Right - Part.X), 1, wide));
        var solid = Enumerable.Range(from, to - from).Where(x => bottom[x] > 0).ToArray();
        if (solid.Length < 24) return null;
        float Middle(IEnumerable<float> of) => of.Order().ElementAt(solid.Length / 2);
        var (usualTop, usualBottom) = (Middle(solid.Select(x => top[x])), Middle(solid.Select(x => bottom[x])));
        var tall = usualBottom - usualTop;
        // 端: 字の側から外へ、塗りが途切れるまで（四角からはみ出した字だけを消した切れ端は、含めない）
        bool Whole(int x) => bottom[x] - top[x] > tall * (shape == "brush" ? 0.2f : 0.9f);
        var (l, r) = (solid[0], solid[^1]);
        while (l > 0 && Whole(l - 1)) l--;
        while (r < wide - 1 && Whole(r + 1)) r++;
        var (padLeft, padRight) = (Math.Clamp((float)(words.X - Part.X - l), 0, tall * 0.6f), Math.Clamp((float)(r + 1 - (words.Right - Part.X)), 0, tall * 0.6f));
        if (shape != "brush")
        {
            Array.Fill(top, usualTop);
            Array.Fill(bottom, usualBottom);
            return new(top, bottom, 0, wide - 1, [], [], padLeft, padRight);
        }
        // 模様につられた小さな出っ張りをならしてから、丸い端を測る
        for (var (i, seen) = (0, (float[])top.Clone()); i < wide; i++) top[i] = Even(seen, i);
        for (var (i, seen) = (0, (float[])bottom.Clone()); i < wide; i++) bottom[i] = Even(seen, i);
        float Even(float[] of, int x)
        {
            if (x < l || x > r) return 0;
            var near = of[Math.Max(l, x - 10)..(Math.Min(r, x + 10) + 1)];
            Array.Sort(near);
            return near.Skip(near.Length / 4).Take(Math.Max(1, near.Length / 2)).Average();
        }
        int Cap(int x, int step)
        {
            var c = 0;
            while (c < tall * 0.6f && bottom[x + c * step] - top[x + c * step] < tall * 0.92f) c++;
            return c;
        }
        var (a, b) = (Cap(l, 1), Cap(r, -1));
        var (cap, end, inward) = b <= a ? (b, r, -1) : (a, l, 1);
        float[] Inset(Func<int, float> of) => [.. Enumerable.Range(0, cap).Select(d => Math.Max(0, of(end + d * inward)))];
        return new(top, bottom, Math.Min(l + a, r), Math.Max(r - b, l), Inset(x => top[x] - top[end + cap * inward]), Inset(x => bottom[end + cap * inward] - bottom[x]), padLeft, padRight);
    }

    async Task<(Windows.Storage.Streams.InMemoryRandomAccessStream Ground, Windows.Storage.Streams.InMemoryRandomAccessStream Trace, Windows.Storage.Streams.InMemoryRandomAccessStream? Line, Rect At, float[] Top, float[] Bottom)> Draw(Outline of, string shape, int left, int right)
    {
        const int m = Patch.Margin;
        var (x0, x1) = ((int)Math.Round(left - Part.X - of.PadLeft), (int)Math.Round(right - Part.X + of.PadRight));
        var wide = Math.Max(8, x1 - x0);
        var (top, bottom) = (new float[wide], new float[wide]);
        var cap = Math.Min(of.CapTop.Length, wide / 2);
        for (var x = 0; x < wide; x++)
        {
            var from = Math.Clamp(x0 + x, of.Left, of.Right);
            (top[x], bottom[x]) = (of.Top[from], of.Bottom[from]);
            var near = Math.Min(x, wide - 1 - x);
            if (near >= cap) continue;
            top[x] += of.CapTop[near * of.CapTop.Length / cap];
            bottom[x] -= of.CapBottom[near * of.CapTop.Length / cap];
        }
        if (cap > 0) (top, bottom) = (Round(top, 1), Round(bottom, -1));
        var (upper, lower) = (MathF.Floor(top.Min()), MathF.Ceiling(bottom.Max()));
        var at = new Rect(Part.X + x0 - m, Part.Y + upper - m, wide + m * 2, lower - upper + m * 2);
        float[] Local(float[] line) => [.. new float[m], .. line.Select(v => v - upper + m), .. new float[m]];
        (top, bottom) = (Local(top), Local(bottom));

        // 短い言葉では、端の斜めの所が角ばって目に付くので、角だけを丸める
        float[] Round(float[] line, int inward)
        {
            const int soft = 14, corner = 22;
            var made = new float[wide];
            for (var x = 0; x < wide; x++)
            {
                var sum = 0f;
                for (var i = -soft; i <= soft; i++) sum += line[Math.Clamp(x + i, 0, wide - 1)];
                var left = 1 - Math.Min(1, (Math.Min(x, wide - 1 - x) + 0.5f) / corner);
                made[x] = sum / (soft * 2 + 1) + inward * corner * (1 - MathF.Sqrt(1 - left * left));
            }
            return made;
        }

        var (bare, bw, bh) = await Bare();
        var (across, rows, k) = ((int)at.Width, (int)at.Height, bw / Screen.Width);
        int Pixel(int x, int y) => (Math.Clamp((int)((at.Y + y + 0.5 - Screen.Y) * k), 0, bh - 1) * bw + Math.Clamp((int)((at.X + x + 0.5 - Screen.X) * k), 0, bw - 1)) * 4;
        var ground = new byte[across * rows * 4];
        for (var y = 0; y < rows; y++)
            for (var x = 0; x < across; x++)
            {
                var (i, p) = ((y * across + x) * 4, Pixel(x, y));
                (ground[i], ground[i + 1], ground[i + 2]) = (bare[p], bare[p + 1], bare[p + 2]);
                ground[i + 3] = (byte)(Math.Clamp(Math.Min(bottom[x], y + 1) - Math.Max(top[x], y), 0, 1) * 255);
            }

        // 縁の点（札は線）は、2 倍の細かさで描く。点の間と大きさは、焼いてある物（design/tools/make_scene.py）と同じ
        const int fine = 2;
        var cell = Cell > 0 ? Cell : 10;
        var path = new List<(float X, float Y)>();
        for (var x = m; x < across - m; x++) path.Add((x + 0.5f, top[x]));
        for (var x = across - m - 1; x >= m; x--) path.Add((x + 0.5f, bottom[x]));
        (path[0], path[wide - 1]) = ((m, top[m]), (across - m, top[across - m - 1]));
        (path[wide], path[^1]) = ((across - m, bottom[across - m - 1]), (m, bottom[m]));
        path.Add(path[0]);
        var run = new float[path.Count];
        for (var i = 1; i < run.Length; i++) run[i] = run[i - 1] + MathF.Sqrt(MathF.Pow(path[i].X - path[i - 1].X, 2) + MathF.Pow(path[i].Y - path[i - 1].Y, 2));
        var slip = shape == "slip";
        var count = slip ? (int)(run[^1] * fine) : Math.Max(8, (int)MathF.Round(run[^1] / (cell * 0.7f)));
        var ink = new float[across * fine * rows * fine];
        for (var (n, i) = (0, 1); n < count; n++)
        {
            var along = run[^1] * n / count;
            while (i < run.Length - 1 && run[i] < along) i++;
            var part = run[i] > run[i - 1] ? (along - run[i - 1]) / (run[i] - run[i - 1]) : 0;
            Dot((path[i - 1].X + (path[i].X - path[i - 1].X) * part) * fine, (path[i - 1].Y + (path[i].Y - path[i - 1].Y) * part) * fine, cell * (slip ? 0.08f : 0.155f) * fine);
        }
        void Dot(float x, float y, float r)
        {
            for (var v = Math.Max(0, (int)(y - r - 1)); v <= Math.Min(rows * fine - 1, (int)(y + r + 1)); v++)
                for (var u = Math.Max(0, (int)(x - r - 1)); u <= Math.Min(across * fine - 1, (int)(x + r + 1)); u++)
                    ink[v * across * fine + u] = Math.Max(ink[v * across * fine + u], Math.Clamp(r + 0.5f - MathF.Sqrt((u + 0.5f - x) * (u + 0.5f - x) + (v + 0.5f - y) * (v + 0.5f - y)), 0, 1));
        }
        byte[] White(Func<int, float> strength)
        {
            var made = new byte[ink.Length * 4];
            for (var i = 0; i < ink.Length; i++)
            {
                made[i * 4] = made[i * 4 + 1] = made[i * 4 + 2] = 255;
                made[i * 4 + 3] = (byte)(ink[i] * strength(i % (across * fine) / fine) * 255);
            }
            return made;
        }
        // 札は本当に見える板なので、後ろが暗くて板の縁が見えない所にだけ、線を出す
        var seen = new float[across];
        if (slip)
        {
            var light = Enumerable.Range(0, across).Select(x => Enumerable.Range(m, rows - m * 2).Average(y => Pixel(x, y) is var p ? (bare[p] + bare[p + 1] + bare[p + 2]) / 3f : 0)).ToArray();
            for (var x = 0; x < across; x++) seen[x] = Math.Clamp(1 - 0.6f * MathF.Abs(light[Math.Max(0, x - 15)..Math.Min(across, x + 16)].Average() - 28) / 20, 0, 1);
        }
        return (await Encode(ground, across, rows), await Encode(White(x => slip ? seen[x] : 1), across * fine, rows * fine),
            slip ? await Encode(White(_ => 1), across * fine, rows * fine) : null, at, top, bottom);
    }

    /// <summary>字を消した絵の画素。続けて使う間だけ持っておく。</summary>
    async Task<(byte[] Pixels, int Width, int Height)> Bare()
    {
        if (_bare?.TryGetTarget(out var held) == true && held[0] is { } kept) return kept;
        var read = await ReadPixels("bare");
        _bare = new([read]);
        return read;
    }
}
