using System.Numerics;
using Kasane.Panel.Services;
using Microsoft.UI.Composition;
using Microsoft.UI.Xaml.Controls;
using Windows.Foundation;

namespace Kasane.Panel.Controls;

/// <summary>
/// 縦に並ぶ段の 1 つで、文の後ろに塗られた形。選び直すと、選んだ段に近い側の縁から新しい形の色が入る:
/// 下の段へは筋になって垂れ、上の段へは水かさが増すように満ちる。前の形の色は、新しい色が覆うまで残り、はみ出す所は同じ先で消える。
/// </summary>
sealed class Band(StageSet set, Canvas pictures)
{
    /// <summary>1 枚の布: 場所（絵の画素）と、升ごとの濃さ。</summary>
    sealed class Cloth
    {
        public readonly ContainerVisual All = Tilt.Compositor.CreateContainerVisual();
        public readonly Water.Film Film = new();
        public Rect At;
        public int Left, Top, Across, Rows;
        public byte[] Now = [], Held = [];
        public Func<double, double, float> Cover = (_, _) => 0;
        public bool Seen => All.IsVisible;
    }

    readonly List<Cloth> _all = [];
    readonly float _cell = set.Cell > 0 ? set.Cell : 10;
    Cloth? _new;
    float _at, _seconds;
    bool _down, _busy;
    int _seed;

    /// <summary>絵の左上を原点に、絵の画素の単位で描く入れ物。</summary>
    public ContainerVisual All { get; } = Tilt.Compositor.CreateContainerVisual();

    /// <summary>何も敷いていない姿にする。</summary>
    public void Hide()
    {
        foreach (var one in _all) one.All.IsVisible = false;
        (_new, _busy) = (null, false);
    }

    /// <summary>
    /// at の四角に、layers（下から順に、色と、その色を伸ばす四角）を敷く。seconds が 0 ならすぐに、そうでなければ down の向きに流し込む。
    /// cover は、絵の中の升がどれだけ形に入っているか。
    /// </summary>
    public void Lay(Rect at, (CompositionBrush Colour, Rect Over)[] layers, Func<double, double, float> cover, bool down, float seconds)
    {
        var next = _all.Find(one => !one.Seen);
        if (next is null && _all.Count >= 4) next = _all.First(one => one != _new); // 続けて何度も選び直したときは、いちばん古い物を使い回す
        if (next is null)
        {
            _all.Add(next = new Cloth());
            pictures.Children.Add(next.Film.Picture);
        }
        foreach (var one in _all) if (one.Seen && one != next) one.Held = [.. one.Now]; // 流れている途中なら、いま見えている所だけが残る
        (next.At, next.Cover) = (at, cover);
        (next.Left, next.Top) = ((int)Math.Floor((at.X - set.Screen.X) / _cell), (int)Math.Floor((at.Y - set.Screen.Y) / _cell));
        (next.Across, next.Rows) = ((int)Math.Ceiling((at.Right - set.Screen.X) / _cell) - next.Left, (int)Math.Ceiling((at.Bottom - set.Screen.Y) / _cell) - next.Top);
        next.Now = new byte[next.Across * next.Rows];
        next.Film.Size(next.Across, next.Rows);
        next.All.Children.RemoveAll();
        foreach (var (colour, over) in layers)
        {
            var (sprite, brush, box) = (Tilt.Compositor.CreateSpriteVisual(), Tilt.Compositor.CreateMaskBrush(), new Vector2((float)over.Width, (float)over.Height));
            brush.Source = colour;
            brush.Mask = next.Film.Brush(box, new Vector2((float)(set.Screen.X + next.Left * _cell - over.X), (float)(set.Screen.Y + next.Top * _cell - over.Y)), _cell);
            (sprite.Brush, sprite.Offset, sprite.Size) = (brush, new Vector3((float)over.X, (float)over.Y, 0), box);
            next.All.Children.InsertAtTop(sprite);
        }
        if (next.All.Parent is not null) All.Children.Remove(next.All);
        All.Children.InsertAtTop(next.All);
        next.All.IsVisible = true;
        (_new, _down, _seconds, _at, _seed) = (next, down, seconds, 0, Random.Shared.Next(1, 4000));
        if (seconds <= 0 || !Motion.On)
        {
            Settle();
            return;
        }
        Draw();
        if (!_busy) Frames.Run(Step);
        _busy = true;
    }

    /// <summary>絵の中のその位置に、いま付いている色の濃さ（0〜1）。</summary>
    public float At(double x, double y)
    {
        var most = 0f;
        foreach (var one in _all)
        {
            if (!one.Seen) continue;
            var (u, v) = ((int)Math.Floor((x - set.Screen.X) / _cell) - one.Left, (int)Math.Floor((y - set.Screen.Y) / _cell) - one.Top);
            if (u < 0 || v < 0 || u >= one.Across || v >= one.Rows) continue;
            most = Math.Max(most, one.Now[v * one.Across + u] / 255f * one.Cover(set.Screen.X + (u + one.Left) * _cell, set.Screen.Y + (v + one.Top) * _cell));
        }
        return most;
    }

    void Settle()
    {
        Array.Fill(_new!.Now, (byte)255);
        _new.Film.Write(_new.Now);
        foreach (var one in _all) if (one != _new) one.All.IsVisible = false;
        _busy = false;
    }

    bool Step(float seconds)
    {
        if (!_busy || _new is null) return _busy = false;
        _at += seconds / _seconds;
        if (_at >= 1)
        {
            Settle();
            return false;
        }
        Draw();
        return true;
    }

    void Draw()
    {
        var to = _new!;
        // 先は、見えている物ぜんぶの上の縁から下の縁まで進む
        var seen = _all.Where(one => one.Seen).ToArray();
        var (first, last) = (seen.Min(one => one.Top), seen.Max(one => one.Top + one.Rows));
        // 垂れる筋は長さがまちまち、増える水かさは、ほぼ平らで少し波打つ
        var uneven = _down ? 0.75f : 0.16f;
        var reach = _down ? 0.35f * _at + 0.65f * _at * _at : 1 - (1 - _at) * (1 - _at);
        float Over(int x, int y)
        {
            var lead = _down ? 0.5f + 0.5f * Cells.Wander(x * 1.6f, _seed) : 0.5f + 0.3f * MathF.Sin(x * 0.27f + _seed + _at * 5) + 0.2f * MathF.Sin(x * 0.61f - _at * 7);
            var far = _down ? y + 0.5f - first : last - y - 0.5f;
            return Math.Clamp((reach * (1 + uneven) - uneven * lead) * (last - first) - far + 1 - Cells.Scatter(x + _seed, y) * 0.8f, 0, 1);
        }
        for (var y = 0; y < to.Rows; y++)
            for (var x = 0; x < to.Across; x++) to.Now[y * to.Across + x] = (byte)(Over(x + to.Left, y + to.Top) * 255);
        to.Film.Write(to.Now);
        foreach (var one in seen)
        {
            if (one == to) continue;
            for (var y = 0; y < one.Rows; y++)
                for (var x = 0; x < one.Across; x++)
                {
                    // 新しい色がすっかり覆ってから外す（半分ずつ重ねると、そこだけ暗く沈む）
                    var i = y * one.Across + x;
                    one.Now[i] = Over(x + one.Left, y + one.Top) < 1 ? one.Held[i] : (byte)0;
                }
            one.Film.Write(one.Now);
        }
    }
}
