using System.Buffers.Binary;
using System.IO.Compression;
using System.Numerics;
using System.Text;
using Kasane.Panel.Services;
using Microsoft.UI.Composition;
using Microsoft.UI.Xaml.Media;

namespace Kasane.Panel.Controls;

/// <summary>
/// 画面を作っている点の格子の、升ごとの入れ替わり。中心に近い升ほど早く、少しずつばらついて替わるので、点がぱらぱらと元の色に変わって見える。
/// 途中の姿は前もって 1 枚に並べておき、動かすときは合成の側で型をずらすだけ。止まっている間は何も計算しない。
/// </summary>
public sealed class Cells
{
    /// <summary>
    /// 入れ替わりの見せ方（見比べている。窓では L で替わる。KASANE_STAGE_TURN でも選べる）:
    /// water 水面のように、矢印の動きから輪が広がり、色がその後ろを追いかける（Water）、
    /// first 色が戻るときはぱらぱら広がり、形どうしはその場でぱっと替わる、wave いつもぱらぱら広がる、short 短く控えめに、cut 動かさずにぱっと替わる。
    /// </summary>
    public static readonly string[] Ways = ["first", "wave", "short", "cut", "water"];
    public static string Way { get; set; } = Environment.GetEnvironmentVariable("KASANE_STAGE_TURN") is { Length: > 0 } given ? given : Ways[0];

    /// <summary>指した所のまわりに出る・窓いっぱいに広がる・形どうしが替わる、それぞれの長さ（ms）。</summary>
    public static (double Near, double Wide, double Swap) Pace => Way switch { "wave" or "water" => (220, 520, 520), "short" => (110, 170, 170), "cut" => (0, 0, 0), _ => (220, 520, 0) };

    /// <summary>全体に広がりきる段。段 0 は、どの升も替わっていない。</summary>
    public const int Last = 25;

    readonly Compositor _compositor = Tilt.Compositor;
    readonly LoadedImageSurface _waves;
    /// <summary>型の中心から端までの升の数（どこから広がっても、画面の端に届く）。</summary>
    readonly int _nx, _ny;

    /// <summary>地面の上で、色が流れ落ちる向き。落ち始めたときの見え方に合わせる: 選ぶ場面も起動と停止も、正面から見ているので、まっすぐ下（design/tools/make_scene.py も同じ。中を見る間だけは、回り込んだカメラに合わせて斜め）。</summary>
    static readonly Vector2 Down = new(0, 1);

    /// <summary>画面の升の数と、升の大きさ（絵の画素）。</summary>
    public int Across { get; }
    public int Rows { get; }
    public int Size { get; }

    public Cells(StageSet set)
    {
        Size = set.Cell > 0 ? set.Cell : 8;
        (Across, Rows) = ((int)Math.Round(set.Screen.Width) / Size, (int)Math.Round(set.Screen.Height) / Size);
        (_nx, _ny) = (Across + 1, Rows + 1);
        var (w, h) = (_nx * 2 + 1, _ny * 2 + 1);
        // 点の格子を地面と見立てて、手前へ下る向きへは速く、上る向きへはゆっくり広がる。筋ごとに速さが違うので、色がこぼれたように見える
        var far = new Vector2(_nx, _ny * 1.3f).Length();
        var turn = new byte[w * h];
        for (var i = 0; i < turn.Length; i++)
        {
            var (x, y) = (i % w, i / w);
            var (dx, dy) = ((float)(x - _nx), (float)(y - _ny));
            var (along, across) = (dy * Down.Y + dx * Down.X, dx * Down.Y - dy * Down.X);
            var away = new Vector2(across, along * (along > 0 ? 0.62f : 1.3f)).Length();
            var luck = (Scatter(x, y) - 0.5f) * 0.6f + (Scatter((int)MathF.Floor(across + 4096), (int)MathF.Floor(along / 7 + 4096)) - 0.5f) * 0.8f;
            var when = Math.Clamp(away * (1 + 0.7f * luck) + 5 * luck, 0, far) / far;
            turn[i] = (byte)Math.Clamp(MathF.Ceiling(Last * MathF.Pow(when, 1 / 1.7f)), 1, Last); // はじめの段ほど、狭い範囲を細かく
        }
        _waves = Stencil(w, h * (Last + 1), (x, y) => turn[y % h * w + x] <= y / h);
        _sparks = [.. Enumerable.Range(0, Embers).Select(i => Stencil(w, h, (x, y) =>
        {
            var (dx, dy) = ((x - _nx) / 62f, (y - _ny) / 24f);
            return Scatter(x + i * 611, y + i * h) < 0.12f + 0.15f * MathF.Exp(-dx * dx - dy * dy);
        }))];
    }

    // ---- まばらな升: 止まっている間、眠っている色が所々でともる ----

    /// <summary>ともる升の組の数。</summary>
    public const int Embers = 3;
    readonly LoadedImageSurface[] _sparks;
    static readonly (double Cycle, double From)[] Beats = [(7.8, 0), (7.8, 1 / 3.0), (7.8, 2 / 3.0)];

    /// <summary>i 組目が、いま光っている強さの式（すっとともって、ゆっくり消える）。</summary>
    public static string Spark(int i) => FormattableString.Invariant($"Clamp(Mod(beat.S / {Beats[i].Cycle} + {Beats[i].From}, 1) * 11, 0, 1) * Clamp(1.25 - Mod(beat.S / {Beats[i].Cycle} + {Beats[i].From}, 1) * 1.7, 0, 1)");

    /// <summary>i 組目の型。now の X・Y（字の所）に近いほど多い。ともるたびに、少し違う所へずれる。</summary>
    public CompositionSurfaceBrush Sparks(int i, CompositionPropertySet now, Vector2 box, Vector2 grid, float cell)
    {
        var brush = Fit(_compositor.CreateSurfaceBrush(_sparks[i]), box, default, new Vector2(_nx * 2 + 1, _ny * 2 + 1) * cell, cell);
        string Luck(double by, int wide) => FormattableString.Invariant($"Floor(Mod(Abs(Sin(Floor(beat.S / {Beats[i].Cycle} + {Beats[i].From}) * {by} + {i})) * 43.758, 1) * {wide * 2 + 1}) - {wide}");
        var run = _compositor.CreateExpressionAnimation(
            $"Vector2(grid.X + (Floor((now.X - grid.X) / cell) - nx + 0.5 + {Luck(12.9898, 9)}) * cell, grid.Y + (Floor((now.Y - grid.Y) / cell) - ny + 0.5 + {Luck(78.233, 3)}) * cell)");
        run.SetReferenceParameter("now", now);
        run.SetReferenceParameter("beat", Pulse.At);
        run.SetVector2Parameter("grid", grid);
        foreach (var (name, value) in new (string, float)[] { ("cell", cell), ("nx", _nx), ("ny", _ny) }) run.SetScalarParameter(name, value);
        brush.StartAnimation("Offset", run);
        return brush;
    }

    /// <summary>
    /// 画面いっぱいの四角に掛ける型: 字の所から色が流れ、輪郭の線でせき止められながら満ちていく（絵ごとに焼いてある。design/tools/make_scene.py）。now の T が段、ahead は何段か先を行く割合。
    /// </summary>
    public CompositionSurfaceBrush Fall(StageSet set, CompositionPropertySet now, int ahead = 0)
    {
        var box = new Vector2((float)set.Screen.Width, (float)set.Screen.Height);
        var brush = Fit(set.Brush("fall"), box, default, new Vector2(Across, Rows * (Last + 1)) * Size, Size);
        var run = _compositor.CreateExpressionAnimation("Vector2(half, half - (now.T < 0.5 ? 0 : Min(last, Round(now.T) + ahead)) * tall)");
        run.SetReferenceParameter("now", now);
        foreach (var (name, value) in new (string, float)[] { ("half", Size / 2f), ("tall", Rows * Size), ("last", Last), ("ahead", ahead) }) run.SetScalarParameter(name, value);
        brush.StartAnimation("Offset", run);
        return brush;
    }

    /// <summary>
    /// 四角（大きさ box）に掛ける型。now の X・Y（四角の中の位置）から、T 段目まで広がった所だけが見える。grid は格子の左上、cell は升の大きさ（どちらも四角の中の単位）。
    /// ahead は、何段か先を行く割合（元の絵が戻る前に、升 1 つずつの色が先に出る）。
    /// </summary>
    public CompositionSurfaceBrush Wave(CompositionPropertySet now, Vector2 box, Vector2 grid, float cell, int ahead = 0)
    {
        var rows = _ny * 2 + 1;
        var brush = Fit(_compositor.CreateSurfaceBrush(_waves), box, default, new Vector2(_nx * 2 + 1, rows * (Last + 1)) * cell, cell);
        var run = _compositor.CreateExpressionAnimation(
            "Vector2(grid.X + (Floor((now.X - grid.X) / cell) - nx + 0.5) * cell, grid.Y + (Floor((now.Y - grid.Y) / cell) - ny + 0.5 - (now.T < 0.5 ? 0 : Min(last, Round(now.T) + ahead)) * rows) * cell)");
        run.SetReferenceParameter("now", now);
        run.SetVector2Parameter("grid", grid);
        foreach (var (name, value) in new (string, float)[] { ("cell", cell), ("nx", _nx), ("ny", _ny), ("rows", rows), ("last", Last), ("ahead", ahead) }) run.SetScalarParameter(name, value);
        brush.StartAnimation("Offset", run);
        return brush;
    }

    /// <summary>縁から d 升だけ内側の升が、列の形に入っているか。</summary>
    public static bool In(float d, float spill, int x, int y, int grain) => Over(d, spill, x, y, grain) > 0;

    /// <summary>その升が、型に入るまでの余り（正なら入っている）。grain を替えると、縁のばらけ方が替わる。</summary>
    public static float Over(float d, float spill, int x, int y, int grain) => Odds(d, spill) - Toss(x, y, grain);

    /// <summary>縁から d 升だけ内側の升が、型に入る見込み（1 以上なら、必ず入る）。</summary>
    public static float Odds(float d, float spill) => d > 0 ? 0.52f + d / spill / 1.3f : 0.52f * MathF.Exp(d / spill);

    /// <summary>その升の出目（0〜1）。見込みより小さければ、型に入る。</summary>
    public static float Toss(int x, int y, int grain) => Scatter(x + 900 + grain % 4096 * 13, y + 700 + grain % 61 * 29);

    /// <summary>縁に沿った、ゆるいうねり（-1〜1）。grain ごとに違う形になる。</summary>
    public static float Wander(float along, int grain)
    {
        float Wave(float every, int salt)
        {
            var (i, k) = ((int)MathF.Floor(along / every), along / every - MathF.Floor(along / every));
            k = k * k * (3 - 2 * k);
            return Dice(i + 500, grain, salt) * (1 - k) + Dice(i + 501, grain, salt) * k;
        }
        return (Wave(15, 71) * 0.62f + Wave(5.3f, 73) * 0.38f) * 2 - 1;
    }

    /// <summary>
    /// 1 画素が 1 升の絵を、四角 box の中の at から size の大きさに、角ばったまま引き伸ばす。one は 1 升の大きさ。
    /// 合成の側は、端がにじまないように、絵の縁を半画素ずつ内側から読む。升が大きいとそのぶんずれて見えるので、半升だけ内側に置いて打ち消す。
    /// </summary>
    public static CompositionSurfaceBrush Fit(CompositionSurfaceBrush brush, Vector2 box, Vector2 at, Vector2 size, float one)
    {
        brush.Stretch = CompositionStretch.Fill;
        brush.BitmapInterpolationMode = CompositionBitmapInterpolationMode.NearestNeighbor;
        (brush.Scale, brush.Offset) = ((size - new Vector2(one)) / box, at + new Vector2(one / 2));
        return brush;
    }

    /// <summary>升ごとのばらつき（0〜1）。1 升ずつと、2 升・5 升のかたまりを混ぜる。</summary>
    internal static float Scatter(int x, int y) => Dice(x, y, 1) * 0.5f + Dice(x / 2, y / 2, 2) * 0.28f + Dice(x / 5, y / 5, 3) * 0.22f;

    static float Dice(int x, int y, int seed)
    {
        unchecked
        {
            var n = (uint)(x * 374761393 + y * 668265263 + seed * 1274126177);
            n = (n ^ (n >> 13)) * 1274126177;
            return ((n ^ (n >> 16)) & 0xFFFF) / 65535f;
        }
    }

    /// <summary>
    /// 升ごとに 1 つずつの、小さな四角い点の 1 列。from は、いちばん端の升の左上。
    /// くり返す階調の筆（区切りの点と同じかき方）は使わない: 部品の間に挟むと、その部品の字と面に、後ろの絵が半分透けて重なる（2026-12-23、鍵の欄）。
    /// </summary>
    internal static ContainerVisual Row(Vector2 from, float length, bool down, float cell, byte light)
    {
        var (compositor, dot) = (Tilt.Compositor, Math.Max(1.5f, cell * 0.36f));
        var (row, ink) = (compositor.CreateContainerVisual(), compositor.CreateColorBrush(Neo.White(light)));
        for (var i = 0; i < (int)MathF.Round(length / cell); i++)
        {
            var one = compositor.CreateSpriteVisual();
            (one.Brush, one.Size, one.Offset) = (ink, new Vector2(dot), new Vector3(from + new Vector2((cell - dot) / 2) + (down ? new Vector2(0, i * cell) : new Vector2(i * cell, 0)), 0));
            row.Children.InsertAtTop(one);
        }
        return row;
    }

    /// <summary>白か透明かだけの、小さな絵（1 升が 1 画素の PNG を組み立てて読ませる）。</summary>
    internal static LoadedImageSurface Stencil(int w, int h, Func<int, int, bool> on)
    {
        var body = new MemoryStream();
        using (var zip = new ZLibStream(body, CompressionLevel.Fastest, true))
        {
            var row = new byte[1 + (w + 7) / 8];
            for (var y = 0; y < h; y++)
            {
                Array.Clear(row);
                for (var x = 0; x < w; x++) if (on(x, y)) row[1 + x / 8] |= (byte)(0x80 >> (x % 8));
                zip.Write(row);
            }
        }
        var file = new MemoryStream();
        file.Write([0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]);
        var head = new byte[13];
        BinaryPrimitives.WriteInt32BigEndian(head, w);
        BinaryPrimitives.WriteInt32BigEndian(head.AsSpan(4), h);
        (head[8], head[9]) = (1, 3); // 1 画素 1 ビット、色は表から
        Chunk("IHDR", head);
        Chunk("PLTE", [255, 255, 255, 255, 255, 255]);
        Chunk("tRNS", [0, 255]);
        Chunk("IDAT", body.ToArray());
        Chunk("IEND", []);
        file.Position = 0;
        return LoadedImageSurface.StartLoadFromStream(file.AsRandomAccessStream());

        void Chunk(string name, byte[] data)
        {
            byte[] all = [.. Encoding.ASCII.GetBytes(name), .. data];
            var number = new byte[4];
            BinaryPrimitives.WriteInt32BigEndian(number, data.Length);
            file.Write(number);
            file.Write(all);
            var sum = ~0u;
            foreach (var one in all)
            {
                sum ^= one;
                for (var k = 0; k < 8; k++) sum = (sum >> 1) ^ (0xEDB88320 & (0 - (sum & 1)));
            }
            BinaryPrimitives.WriteUInt32BigEndian(number, ~sum);
            file.Write(number);
        }
    }
}
