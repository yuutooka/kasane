using System.Numerics;
using Kasane.Panel.Services;
using Microsoft.UI.Composition;
using Microsoft.UI.Xaml.Controls;
using Windows.Foundation;

namespace Kasane.Panel.Controls;

/// <summary>
/// 選ぶ場面で、列に宿る色と、列から落ちる色。升ごとの濃さを、1 回ごとに自分の時計で動かす。続けて選び直して重なっても、互いに影響しない。
/// どちらも、始めたときに見えていた色（have）から続ける。
/// </summary>
abstract class Ink
{
    protected readonly int Across, Rows;
    readonly ContainerVisual _body = Tilt.Compositor.CreateContainerVisual();
    readonly List<Water.Film> _films = [];
    readonly Vector2 _grid, _screen;
    readonly int _cell;
    protected float Time;
    /// <summary>満ちる・落ちる速さ（1 がふつう）。</summary>
    public float Rate { get; set; } = 1;

    /// <summary>絵の左上を原点に、絵の画素の単位で描く入れ物。</summary>
    public ContainerVisual All { get; } = Tilt.Compositor.CreateContainerVisual();
    /// <summary>写す元（見えない所に置く）。</summary>
    public IEnumerable<Image> Pictures => _films.Select(film => film.Picture);
    public bool Busy { get; private set; }
    /// <summary>どの区切りの色か。</summary>
    public object? For { get; private set; }
    /// <summary>始めた順。いちばん古い物から使い回す。</summary>
    public long Began { get; private set; }

    protected Ink(StageSet set, Cells cells)
    {
        (Across, Rows, _cell) = (cells.Across, cells.Rows, cells.Size);
        (_grid, _screen) = (new Vector2(Across, Rows) * cells.Size, new Vector2((float)set.Screen.Width, (float)set.Screen.Height));
        _body.Offset = new Vector3((float)set.Screen.X, (float)set.Screen.Y, 0);
        All.Children.InsertAtTop(_body);
        All.IsVisible = false;
    }

    protected Water.Film Layer(CompositionSurfaceBrush source)
    {
        var (sprite, brush, film) = (Tilt.Compositor.CreateSpriteVisual(), Tilt.Compositor.CreateMaskBrush(), new Water.Film());
        source.Scale = _screen / _grid;
        film.Size(Across, Rows);
        (brush.Source, brush.Mask) = (source, film.Brush(_grid, default, _cell));
        (sprite.Brush, sprite.Size) = (brush, _grid);
        _body.Children.InsertAtTop(sprite);
        _films.Add(film);
        return film;
    }

    /// <summary>その升の、いま見えている元の色の濃さ（0〜1）。</summary>
    public abstract float At(int x, int y);
    /// <summary>いまの時刻の姿を描く。まだ続くなら true。</summary>
    protected abstract bool Draw();
    protected virtual void Finish() => Stop();
    /// <summary>自分の時計を、どれだけ進めるか。</summary>
    protected virtual float Paced(float seconds) => seconds * Rate;

    protected void Begin(object owner, long turn)
    {
        (For, Began, Time, Busy) = (owner, turn, 0, true);
        All.IsVisible = true;
        Draw();
        Frames.Run(Step);
    }

    public void Stop() => (All.IsVisible, Busy, For) = (false, false, null);

    bool Step(float seconds)
    {
        if (!Busy) return false;
        Time += Paced(seconds);
        if (Draw()) return true;
        Finish();
        return Busy;
    }
}

/// <summary>
/// 選び直した列の色が、インクのように下へ落ちる。色は落ちながら左右の隣へにじみ、上からは灰色が迫って色を塗りつぶし、
/// その灰色も止まらずに後を追って落ちて、元の点が残る。垂れた先と、通り過ぎたあとの所々は、しずくになって離れて落ちる。
/// </summary>
sealed class Fall : Ink
{
    /// <summary>色の上の縁が落ちきるまでと、灰色がそれを追いかける間（秒）。にじんで届く広さ（升）。</summary>
    const float Drop = 0.78f, Behind = 0.26f, Reach = 15;

    readonly Water.Film _colour, _grey;
    readonly byte[] _a, _b;
    readonly float[] _have;
    /// <summary>縦の筋ごとの、落ち始めの遅れと、落ちる速さと、にじむ広さ。</summary>
    readonly (float Late, float Rate, float Wide)[] _streams;
    /// <summary>しずく: 横の場所（升）、離れる時刻と高さ、離れるときの速さ、落ちる重さ（高さは 0〜1、速さは毎秒）、大きさ、灰色か。</summary>
    readonly List<(int X, float When, float Y, float Speed, float Pull, int Size, bool Grey)> _drops = [];
    /// <summary>縦の筋ごとの、隣へにじんだ色が垂れる長さ（0〜1）。その先は、しずくになる。</summary>
    readonly float[] _hang;
    /// <summary>縦の筋ごとの、色の付いている一番下（_from の上からの升の数。無ければ 0）。</summary>
    readonly float[] _low;
    (int Left, int Top, int Right, int Bottom) _from, _near;

    public Fall(StageSet set, Cells cells) : base(set, cells)
    {
        (_a, _b, _have) = (new byte[Across * Rows], new byte[Across * Rows], new float[Across * Rows]);
        (_streams, _low, _hang) = (new (float, float, float)[Across], new float[Across], new float[Across]);
        (_colour, _grey) = (Layer(set.Brush("bare")), Layer(set.Grey()));
    }

    public override float At(int x, int y) => _a[y * Across + x] / 255f;

    /// <summary>from（升の四角）の色を落とす。spill が false なら、隣へはにじまない。</summary>
    public void Start(object owner, (int Left, int Top, int Right, int Bottom) from, Func<int, int, float> have, bool spill, long turn)
    {
        const int rough = 18; // 縁のばらつきが届く広さ
        _from = from;
        var wide = spill ? (int)Reach : 0;
        _near = (Math.Max(0, from.Left - wide), Math.Max(0, from.Top - rough), Math.Min(Across, from.Right + wide), Math.Min(Rows, from.Bottom + rough));
        var seed = (int)(turn % 97);
        for (var x = 0; x < Across; x++)
        {
            // 太い筋と細い筋を重ねて、まとまって落ちる所と、先に垂れる所を作る
            float Wave(float every, int salt)
            {
                var (i, k) = ((int)(x / every), x / every - MathF.Floor(x / every));
                k = k * k * (3 - 2 * k);
                return Cells.Scatter(i + seed, salt) * (1 - k) + Cells.Scatter(i + 1 + seed, salt) * k;
            }
            _streams[x] = (Wave(9, 3) * 0.17f + Cells.Scatter(x + seed, 11) * 0.05f, 0.86f + 0.3f * Wave(5, 23), 0.35f + 0.65f * Wave(4, 41));
            _hang[x] = 0.1f + 0.42f * Wave(3, 59);
        }
        Array.Clear(_a);
        Array.Clear(_b);
        Array.Clear(_low);
        for (var y = _near.Top; y < _near.Bottom; y++)
            for (var x = _near.Left; x < _near.Right; x++)
                if ((_have[y * Across + x] = have(x, y)) > 0.5f && y >= from.Top && y < from.Bottom) _low[x] = y - from.Top + 1;
        Shed(spill, seed);
        Begin(owner, turn);
    }

    /// <summary>しずくの置き場所を決める。</summary>
    void Shed(bool spill, int seed)
    {
        var tall = (float)Math.Max(1, _from.Bottom - _from.Top);
        _drops.Clear();
        // 灰色が通り過ぎたあとに残って、遅れて落ちる
        for (var x = _from.Left + 1; x < _from.Right - 1; x += 3 + (int)(5 * Cells.Scatter(x + seed, 71)))
        {
            var y = 0.06f + 0.66f * Cells.Scatter(x + seed, 83);
            if (y * tall >= _low[x]) continue;
            var (u, (late, rate, _)) = (Until(y), _streams[x]);
            _drops.Add((x, (u * Drop + Behind) / rate + late, y, 0.3f * Speed(u) * rate, 3.1f, Cells.Scatter(x + seed, 97) > 0.55f ? 3 : 2, Cells.Scatter(x + seed, 101) > 0.62f));
        }
        if (!spill) return;
        // 隣へにじんで垂れた先
        for (var x = _near.Left; x < _near.Right; x++)
        {
            var apart = x < _from.Left ? _from.Left - x : x >= _from.Right ? x - _from.Right + 1 : 0;
            if (apart < 2 || Math.Max(_hang[Math.Max(0, x - 1)], _hang[Math.Min(Across - 1, x + 1)]) > _hang[x]) continue; // いちばん長く垂れた筋だけ
            var need = apart / (Reach * _streams[x].Wide);
            var (y, u) = (need * need * 0.9f, Until(_hang[x]));
            if (need < 1 && y * tall < _low[Math.Clamp(x, _from.Left, _from.Right - 1)]) _drops.Add((x, u * Drop / 1.5f + apart * 0.016f, y + _hang[x], Speed(u) * 0.8f, 2.4f, 2, false));
        }

        // その高さまで落ちる時刻（Drop を 1 とする）と、そのときの速さ
        static float Until(float y) => (MathF.Sqrt(0.1764f + 2.32f * y) - 0.42f) / 1.16f;
        static float Speed(float u) => (0.42f + 1.16f * u) / Drop;
    }

    /// <summary>しずく 1 つ。上が細く、下が丸い。</summary>
    bool Bead((int X, float When, float Y, float Speed, float Pull, int Size, bool Grey) drop, float tall)
    {
        var t = Time - drop.When;
        if (t < 0) return true;
        var at = (int)((drop.Y + drop.Speed * t + drop.Pull * t * t / 2) * tall) + _from.Top;
        if (at - drop.Size * 2 > _from.Bottom) return false;
        for (var k = 0; k < drop.Size * 2; k++)
        {
            var y = at - k;
            if (y < _from.Top || y >= _from.Bottom) continue;
            var wide = k == 0 && drop.Size > 2 ? drop.Size - 2 : k < drop.Size ? drop.Size : Math.Max(1, drop.Size - 2);
            var from = drop.X - (wide - 1) / 2;
            for (var x = Math.Max(0, from); x < Math.Min(Across, from + wide); x++)
            {
                var i = y * Across + x;
                (_a[i], _b[i]) = drop.Grey ? (_a[i], (byte)Math.Max(_b[i], 255 - _a[i])) : ((byte)255, (byte)0);
            }
        }
        return true;
    }

    /// <summary>落ち始めてから t 秒後の、縁の高さ（0 が上の端、1 が下の端）。はじめは重く、だんだん速く。</summary>
    static float Down(float t) => t <= 0 ? 0 : 0.42f * t / Drop + 0.58f * (t / Drop) * (t / Drop);

    protected override bool Draw()
    {
        var (tall, left) = ((float)(_from.Bottom - _from.Top), false);
        for (var x = _near.Left; x < _near.Right; x++)
        {
            var (late, rate, wide) = _streams[x];
            var apart = x < _from.Left ? _from.Left - x : x >= _from.Right ? x - _from.Right + 1 : 0;
            var t = (Time - late) * rate - apart * 0.012f;
            var (top, tail) = (Down(t) * tall, Down(t - Behind) * tall);
            // 色の付いていない所へは、上の色が垂れてくる。隣へは、落ちながらにじむ（下へ行くほど遠くまで届き、先の方ほど遅れて垂れる）
            var low = _low[Math.Clamp(x, _from.Left, _from.Right - 1)];
            var (start, run) = (low, Down(Time * 1.5f) * tall);
            if (apart > 0)
            {
                var need = apart / (Reach * wide);
                (start, run) = (need * need * tall * 0.9f, Math.Min(_hang[x], Down((Time - apart * 0.016f) * 1.5f)) * tall);
                if (need >= 1 || start >= low) low = 0;
            }
            for (var y = _near.Top; y < _near.Bottom; y++)
            {
                var (at, i) = (y - _from.Top + 0.5f, y * Across + x);
                var ink = _have[i];
                if (ink < 1 && low > 0 && y >= _from.Top && y < _from.Bottom && at >= start && at <= start + run) ink = 1;
                if (ink <= 0)
                {
                    (_a[i], _b[i]) = (0, 0);
                    continue;
                }
                // 縁の 1〜3 升は、升ごとにばらけて抜ける
                var rough = Cells.Scatter(x, y) * 3.2f;
                var (over, gone) = (Math.Clamp(top - at - rough + 1, 0, 1), Math.Clamp(tail - at - rough + 1, 0, 1));
                _a[i] = (byte)(ink * (1 - over) * 255);
                _b[i] = (byte)(ink * over * (1 - gone) * 255);
                left |= gone < 1;
            }
        }
        foreach (var drop in _drops) left |= Bead(drop, tall);
        _colour.Write(_a);
        _grey.Write(_b);
        return left;
    }
}

/// <summary>
/// 選んだ列に残っていた色（指した跡、前の形の帯、落ちかけの色）が、そのまま自分から広がって、列いっぱいに満ちる。何も残っていなければ、選んだ所から。
/// </summary>
sealed class Swell : Ink
{
    /// <summary>列いっぱいに満ちるまで（秒）。</summary>
    public const float Full = 0.56f;

    readonly Water.Film _colour;
    readonly byte[] _a;
    readonly float[] _have, _when;
    readonly List<int> _all = [];
    /// <summary>縁の、波のかかる升: 番号、縁から何升だけ内側か、縁に沿った位置。</summary>
    readonly List<(int At, float Inside, float Along)> _edge = [];
    float _spill = 1, _sway;
    int _grain;
    Action? _done;

    public Swell(StageSet set, Cells cells) : base(set, cells)
    {
        (_a, _have, _when) = (new byte[Across * Rows], new float[Across * Rows], new float[Across * Rows]);
        _colour = Layer(set.Brush("bare"));
    }

    public override float At(int x, int y) => _a[y * Across + x] / 255f;

    /// <summary>
    /// inside と spill（Shore.Lay と同じ）で決まる形を満たす。縁では、届いた勢いのまま外へ寄せて返し、だんだん弱まって、何もしていないときの波（Shore）にそのまま移る。
    /// from は、色がほとんど残っていないときに広がり始める升。
    /// </summary>
    public void Start(object owner, (int Left, int Top, int Right, int Bottom) box, Func<float, float, float> inside, float spill, int grain, Func<int, int, float> have, Vector2 from, long turn, Action done)
    {
        const int rough = 18;
        var (x0, y0, x1, y1) = (Math.Max(0, box.Left - rough), Math.Max(0, box.Top - rough), Math.Min(Across, box.Right + rough), Math.Min(Rows, box.Bottom + rough));
        _all.Clear();
        _edge.Clear();
        (_grain, _spill, _sway) = (grain, spill, grain % 628 / 100f);
        Array.Clear(_a);
        Array.Clear(_have);
        Array.Fill(_when, float.PositiveInfinity);
        var seeds = 0;
        for (var y = y0; y < y1; y++)
            for (var x = x0; x < x1; x++)
            {
                var i = y * Across + x;
                var deep = inside(x + 0.5f, y + 0.5f);
                // いちばん寄せたときと、いちばん引いたときで替わる升が、縁
                var (inner, most, least) = (Cells.In(deep, spill, x, y, grain), Shore.Level(deep, spill, Most, x, y, grain), Shore.Level(deep, spill, -Most, x, y, grain));
                if (most > 0 && least < 1)
                {
                    _edge.Add((i, deep, Shore.Along(inside, x, y, deep)));
                    if (!inner) _have[i] = have(x, y);
                }
                if (!inner) continue;
                _all.Add(i);
                if ((_have[i] = have(x, y)) < 0.3f) continue;
                (_when[i], seeds) = (0, seeds + 1);
            }
        if (seeds < 12)
            foreach (var i in _all) if (Vector2.Distance(new Vector2(i % Across, i / Across), from) < 2.2f) _when[i] = 0;
        // 近い升から順に。下へは流れやすく、上へは重い
        for (var pass = 0; pass < 2; pass++)
        {
            for (var y = y0; y < y1; y++) for (var x = x0; x < x1; x++) Reach(x, y, 1, 0.84f);
            for (var y = y1 - 1; y >= y0; y--) for (var x = x1 - 1; x >= x0; x--) Reach(x, y, -1, 1.12f);
        }
        void Reach(int x, int y, int back, float weight)
        {
            var (i, best) = (y * Across + x, _when[y * Across + x]);
            if (best <= 0) return;
            var cost = 0.62f + 0.76f * Cells.Scatter(x, y);
            Try(x - back, y, cost);
            Try(x, y - back, cost * weight);
            Try(x - back, y - back, cost * weight * 1.41f);
            Try(x + back, y - back, cost * weight * 1.41f);
            _when[i] = best;

            void Try(int u, int v, float more)
            {
                if (u >= x0 && u < x1 && v >= y0 && v < y1) best = Math.Min(best, _when[v * Across + u] + more);
            }
        }
        var far = _all.Count == 0 ? 1 : Math.Max(1, _all.Max(i => _when[i]));
        // 勢いよく出て、端では静かに止まる
        float Eased(float when) => (Full - Rise) * (1 - MathF.Sqrt(1 - Math.Min(1, when / far)));
        foreach (var i in _all) _when[i] = Eased(_when[i]);
        foreach (var (i, deep, _) in _edge) if (!Cells.In(deep, spill, i % Across, i / Across, grain)) _when[i] = Eased(_when[i]);
        _done = done;
        Begin(owner, turn);
    }

    /// <summary>升 1 つに色が宿るまで（秒）。</summary>
    const float Rise = 0.1f;
    /// <summary>縁で寄せて返す勢いが、すっかり弱まるまで（秒）と、いちばん寄せる・引く割合。</summary>
    const float Calm = 1.5f, Most = 1.3f;

    /// <summary>速めるのは、満ちるまで。縁が静まっていく揺れは、いつもの速さ。</summary>
    protected override float Paced(float seconds) => Time < Full ? seconds * Rate : seconds;

    /// <summary>色が届いてから since 秒後の、寄せて返す勢い（外へが正）。はじめは広がってきた勢いのまま外へ出て、引いて、静まる。</summary>
    float Wash(float since, float along)
    {
        var left = Math.Clamp(1 - since / Calm, 0, 1);
        return 0.95f * left * left * MathF.Exp(-1.5f * since) * MathF.Cos(4.6f * since - 0.55f + 0.8f * MathF.Sin(along * 0.19f + _sway));
    }

    protected override bool Draw()
    {
        var t = (float)Pulse.Now;
        foreach (var i in _all) _a[i] = (byte)(Math.Max(_have[i], Come(i)) * 255);
        foreach (var (i, deep, along) in _edge)
        {
            var since = Time - _when[i];
            var level = since <= 0 ? 0 : Come(i) * Shore.Level(deep, _spill, Math.Clamp(Shore.Lift(along, t) + Wash(since, along), -Most, Most), i % Across, i / Across, _grain);
            // 残っていた色は、縁の外なら、勢いが弱まるのと一緒に引いていく
            var stay = _have[i] * Math.Clamp(1 - Math.Max(0, since) / (Calm * 0.5f), 0, 1);
            _a[i] = (byte)(Math.Max(stay, level) * 255);
        }
        _colour.Write(_a);
        return Time < Full + Calm;

        float Come(int i) => Math.Clamp((Time - _when[i]) / Rise, 0, 1);
    }

    protected override void Finish()
    {
        var done = _done;
        _done = null;
        done?.Invoke();
        Stop();
    }
}
