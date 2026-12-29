using System.Diagnostics;
using System.Numerics;
using Microsoft.UI.Xaml.Media;

namespace Kasane.Panel.Controls;

/// <summary>
/// 点の集まりの物理（この窓の、点でかいた物のための部品）。点は 1 つずつ、空間の中の自分の場所（Home）へばねで引かれていて、押されると揺れて戻る。
/// 形が替わるときは、点の行き先だけが替わる。集まり全体を 1 枚の絵のように回したり、伸び縮みさせたりはしない。
/// 当たる集まり（Touch）では、点どうしが重ならずに押し合う。当たらない集まりは、すり抜ける。
/// </summary>
public sealed class Beads
{
    const float Step = 1 / 240f;

    /// <summary>いまの場所と、行き先。</summary>
    public Vector2[] At { get; }
    public Vector2[] Home { get; }
    readonly Vector2[] _go;
    /// <summary>左から並べた順（当たりは、隣り合う物だけ調べる）。</summary>
    readonly int[] _line;
    float _time, _left;

    /// <summary>点の半径と、点どうしが当たるか。</summary>
    public float Radius { get; init; } = 2;
    public bool Touch { get; set; }
    /// <summary>ばねの速さ（1 秒に進む角度）と、揺れの収まりやすさ（1 で、揺れずに戻る）。</summary>
    public float Pull { get; set; } = 13;
    public float Damp { get; set; } = 0.34f;
    /// <summary>空間のゆるい流れに運ばれる幅。流れは場所ごとに決まっているので、近くの点は似た向きへ動く。</summary>
    public float Sway { get; set; }

    public Beads(IReadOnlyList<Vector2> homes)
    {
        (At, Home, _go) = ([.. homes], [.. homes], new Vector2[homes.Count]);
        _line = [.. Enumerable.Range(0, homes.Count).OrderBy(i => homes[i].X)];
    }

    /// <summary>行き先に、すぐ置く。</summary>
    public void Rest()
    {
        Home.CopyTo(At, 0);
        Array.Clear(_go);
    }

    /// <summary>何かが from から to へ、seconds の間に通り抜けた: 近くの点が引きずられ、少し押しのけられる。ゆっくりならほとんど動かず、速いほど強い。</summary>
    public void Brush(Vector2 from, Vector2 to, float seconds, float reach, float maxSpeed)
    {
        var way = to - from;
        var length = way.Length();
        if (length < 0.01f || seconds <= 0) return;
        var hard = 0.07f + Math.Clamp((length / seconds - 350) / 1500, 0, 1);
        for (var i = 0; i < At.Length; i++)
        {
            var near = from + way * Math.Clamp(Vector2.Dot(At[i] - from, way) / (length * length), 0, 1);
            var away = At[i] - near;
            var far = away.Length();
            if (far > reach * 2.5f) continue;
            var push = MathF.Exp(-far * far / (reach * reach)) * hard * Math.Min(length, reach * 1.8f);
            _go[i] += way / length * push * 3.4f + away / Math.Max(1, far) * push * 1.5f;
            if (_go[i].Length() is var speed && speed > maxSpeed) _go[i] *= maxSpeed / speed;
        }
    }

    /// <summary>時間を進める。まだ動いていれば true（false になったら、もう呼ばなくてよい）。</summary>
    public bool Advance(float seconds)
    {
        for (_left += seconds; _left >= Step; _left -= Step) Next();
        if (Sway > 0.01f) return true;
        for (var i = 0; i < At.Length; i++) if (_go[i].LengthSquared() > 0.2f || Vector2.DistanceSquared(At[i], Home[i]) > 0.002f) return true;
        Rest();
        return false;
    }

    void Next()
    {
        _time += Step;
        var (stiff, drag) = (Pull * Pull, 2 * Damp * Pull);
        for (var i = 0; i < At.Length; i++)
        {
            var pull = Home[i] - At[i];
            if (Sway > 0) pull += Sway * Stream(At[i], _time);
            _go[i] += (pull * stiff - _go[i] * drag) * Step;
            At[i] += _go[i] * Step;
        }
        if (Touch) Collide();
    }

    /// <summary>場所と時刻で決まる、ゆるい流れ（長さは 1 くらい）。</summary>
    static Vector2 Stream(Vector2 at, float t) => new(
        0.62f * MathF.Sin(0.17f * at.Y + 0.83f * t) + 0.38f * MathF.Sin(0.1f * at.X + 0.12f * at.Y - 0.57f * t + 1.7f),
        0.62f * MathF.Cos(0.15f * at.X - 0.71f * t) + 0.38f * MathF.Sin(0.11f * at.Y - 0.08f * at.X + 0.63f * t + 0.4f));

    /// <summary>重なった点どうしを離して、ぶつかった分だけ速さを渡す。</summary>
    void Collide()
    {
        for (var k = 1; k < _line.Length; k++)
        {
            var (one, j) = (_line[k], k - 1);
            for (; j >= 0 && At[_line[j]].X > At[one].X; j--) _line[j + 1] = _line[j];
            _line[j + 1] = one;
        }
        var wide = Radius * 2;
        for (var k = 0; k < _line.Length; k++)
            for (var n = k + 1; n < _line.Length && At[_line[n]].X - At[_line[k]].X < wide; n++)
            {
                var (a, b) = (_line[k], _line[n]);
                var way = At[b] - At[a];
                var far = way.Length();
                if (far >= wide) continue;
                // 行き先がもともと重なっている 2 つは、そこまでは近づいてよい
                var room = Math.Min(wide, Vector2.Distance(Home[a], Home[b]));
                if (far >= room || far < 0.001f) continue;
                way /= far;
                var (part, meet) = ((room - far) * 0.5f, Vector2.Dot(_go[b] - _go[a], way));
                (At[a], At[b]) = (At[a] - way * part, At[b] + way * part);
                if (meet >= 0) continue;
                (_go[a], _go[b]) = (_go[a] + way * meet * 0.62f, _go[b] - way * meet * 0.62f);
            }
    }
}

/// <summary>画面の更新に合わせて、動いている間だけ計算する物の時計。みんな静まったら、時計も止まる。</summary>
static class Frames
{
    static readonly List<Func<float, bool>> Running = [];
    static readonly Stopwatch Clock = new();
    static double _last;

    /// <summary>画面が更新されるたびに step を呼ぶ（引数は、前からの秒。1 秒に 80 回まで）。false を返したら、終わり。</summary>
    public static void Run(Func<float, bool> step)
    {
        if (Running.Contains(step)) return;
        Running.Add(step);
        if (Running.Count > 1) return;
        Clock.Restart();
        _last = 0;
        CompositionTarget.Rendering += Beat;
    }

    static void Beat(object? sender, object e)
    {
        var now = Clock.Elapsed.TotalSeconds;
        if (now - _last < 0.012) return;
        var passed = (float)Math.Min(0.05, now - _last);
        _last = now;
        for (var i = Running.Count - 1; i >= 0; i--) if (!Running[i](passed)) Running.RemoveAt(i);
        if (Running.Count == 0) CompositionTarget.Rendering -= Beat;
    }
}
