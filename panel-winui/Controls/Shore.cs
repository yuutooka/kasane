using System.Numerics;
using Kasane.Panel.Services;
using Microsoft.UI.Composition;
using Microsoft.UI.Xaml.Controls;

namespace Kasane.Panel.Controls;

/// <summary>
/// 選んでいる列の色。何もしていない間、水際のように、縁に沿って小さな波が寄せては引く。
/// 決まった拍で一斉に濃くなったり薄くなったりせず、周期の違う 3 つの波が、縁の上を別々の向きへ流れていく。
/// 時計は Pulse と同じなので、窓が後ろにいる間と省電力の間は止まる。
/// 色が広がってくる間の縁（Swell）も同じ式で描く: 広がってきた勢いが縁で寄せて返し、弱まって、そのままこの波になる（途中で絵を差し替えた所が見えない）。
/// </summary>
sealed class Shore
{
    /// <summary>波が届くいちばん外（縁のばらつきの広さに対する割合）と、升が出きるまでの幅。</summary>
    public const float Far = 1.5f;
    const float Soft = 0.13f;

    /// <summary>縁に沿った位置（左右の縁では上下に、上下の縁では左右に流れる）。d は、その升が縁から何升だけ内側か。</summary>
    public static float Along(Func<float, float, float> inside, int x, int y, float d)
    {
        var next = inside(x + 1.5f, y + 0.5f);
        return MathF.Abs(next - d) > 0.5f ? y + (next > d ? 0 : 53) : x + 117;
    }

    /// <summary>何もしていないときの波が、その位置で縁を外へ押し出している割合（0〜1）。</summary>
    public static float Lift(float s, float t)
    {
        var wave = 0.5f * MathF.Sin(s * 0.15f - t * 0.74f) + 0.3f * MathF.Sin(s * 0.37f + t * 0.46f + 1.3f) + 0.42f * MathF.Sin(s * 0.063f - t * 0.27f + 4.1f);
        return Math.Clamp(0.36f + 0.7f * wave, 0, 1);
    }

    /// <summary>縁を lift だけ外へ（負なら内へ）動かしたときの、その升の濃さ（0〜1）。決まった形（Cells.In）に入っている升は、lift が 0 以上なら 1。</summary>
    public static float Level(float inside, float spill, float lift, int x, int y, int grain)
    {
        var over = Cells.Over(inside + spill * Far * lift, spill, x, y, grain) + (Cells.In(inside, spill, x, y, grain) ? Soft : 0);
        var v = Math.Clamp(over / Soft, 0, 1);
        return v * v * (3 - 2 * v);
    }

    readonly Water.Film _film = new();
    readonly byte[] _a;
    readonly int _across, _rows;
    /// <summary>波のかかる升（決まった形の外側）: 番号、縁から何升だけ内側か（外なので、ふつうは負）、縁に沿った位置。</summary>
    readonly List<(int At, int X, int Y, float Inside, float Along)> _wet = [];
    float _spill = 1;
    int _grain;
    int _beats;
    bool _on;

    public SpriteVisual All { get; } = Tilt.Compositor.CreateSpriteVisual();
    /// <summary>同じ形の灰色（動きを切っているときや、続けて選び直したときに、色が抜けていくのに使う）。</summary>
    public SpriteVisual Faded { get; } = Tilt.Compositor.CreateSpriteVisual();
    public Image Picture => _film.Picture;

    public Shore(StageSet set, Cells cells)
    {
        (_across, _rows) = (cells.Across, cells.Rows);
        _a = new byte[_across * _rows];
        _film.Size(_across, _rows);
        var grid = new Vector2(_across, _rows) * cells.Size;
        foreach (var (one, picture) in new[] { (All, set.Brush("bare")), (Faded, set.Grey()) })
        {
            var brush = Tilt.Compositor.CreateMaskBrush();
            picture.Scale = new Vector2((float)set.Screen.Width, (float)set.Screen.Height) / grid;
            (brush.Source, brush.Mask) = (picture, _film.Brush(grid, default, cells.Size));
            (one.Brush, one.Size, one.Offset) = (brush, grid, new Vector3((float)set.Screen.X, (float)set.Screen.Y, 0));
        }
    }

    /// <summary>
    /// 形が決まった: inside は、その升が縁から何升だけ内側か（外なら負）。縁では升ごとにばらけ、外へは spill 升ほどのうちに消える。
    /// 広がってくる色（Swell）と同じ描き方なので、入れ替わっても見た目が変わらない。waves が false なら、波を付けない。
    /// </summary>
    public void Lay(Func<float, float, float> inside, float spill, int grain, bool waves)
    {
        (_spill, _grain) = (spill, grain);
        _wet.Clear();
        for (var y = 0; y < _rows; y++)
            for (var x = 0; x < _across; x++)
            {
                var d = inside(x + 0.5f, y + 0.5f);
                var held = Cells.In(d, spill, x, y, grain);
                _a[y * _across + x] = (byte)(held ? 255 : 0);
                if (!waves || held || d < -spill * 4 || !Cells.In(d + spill * Far, spill, x, y, grain)) continue;
                _wet.Add((y * _across + x, x, y, d, Along(inside, x, y, d)));
            }
        Draw(Pulse.Now);
    }

    /// <summary>その升の、いま見えている色の濃さ（0〜1）。</summary>
    public float At(int x, int y) => _a[y * _across + x] / 255f;

    /// <summary>いまの形を写し取る（このあと描き直しても、変わらない）。</summary>
    public Func<int, int, bool> Now()
    {
        var was = (byte[])_a.Clone();
        return (x, y) => x >= 0 && y >= 0 && x < _across && y < _rows && was[y * _across + x] > 127;
    }

    public void Run(bool on)
    {
        if (_on == on) return;
        _on = on;
        if (on) Pulse.Beat += Tick;
        else Pulse.Beat -= Tick;
    }

    void Tick(double now)
    {
        if (++_beats % 2 == 0) Draw(now); // ゆっくりした動きなので、時計の半分で足りる
    }

    void Draw(double now)
    {
        var t = (float)now;
        foreach (var (at, x, y, inside, s) in _wet) _a[at] = (byte)MathF.Round(Level(inside, _spill, Lift(s, t), x, y, _grain) * 255);
        _film.Write(_a);
    }
}
