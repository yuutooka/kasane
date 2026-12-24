using System.Numerics;
using Microsoft.UI.Composition;
using Color = Windows.UI.Color;

namespace Kasane.Panel.Controls;

/// <summary>飛ぶ点 1 つ: 出る所と着く所（入れ物の中の位置）、明るさ（0〜1）、出るまでの間（ms）。</summary>
public readonly record struct Mote(Vector2 From, Vector2 To, float Light, float Delay);

/// <summary>
/// 点の集まりが、出る所から着く所へ移って消える（着いた所で、本物の絵や字が替わって現れる）。
/// 点は使い回し、飛んでいないときは見えない所で休む。新しく飛ばすと、前の点はその場で切り上げる。
/// </summary>
public sealed class Swarm
{
    const int Levels = 8;

    readonly Compositor _compositor = Tilt.Compositor;
    readonly List<SpriteVisual> _motes = [];
    readonly CompositionBrush[] _brushes = new CompositionBrush[Levels];
    readonly CompositionEasingFunction _ease, _early, _late;

    public ContainerVisual All { get; }

    public Swarm()
    {
        CompositionEasingFunction Bezier(float a, float b, float c, float d) => _compositor.CreateCubicBezierEasingFunction(new Vector2(a, b), new Vector2(c, d));
        (_ease, _early, _late) = (Bezier(0.45f, 0, 0.12f, 1), Bezier(0.2f, 0.35f, 0.3f, 1), Bezier(0.62f, 0, 0.45f, 0.92f));
        for (var i = 0; i < Levels; i++)
        {
            var t = i / (float)(Levels - 1);
            byte Mix(int low, int high) => (byte)(low + (high - low) * t);
            _brushes[i] = Tilt.Dot(Color.FromArgb(255, Mix(0x6A, 0xF5), Mix(0x6A, 0xF5), Mix(0x6E, 0xF3)));
        }
        All = _compositor.CreateContainerVisual();
        All.BorderMode = CompositionBorderMode.Soft;
    }

    /// <summary>
    /// 点を飛ばす。ms は 1 つの点が渡る長さ、hold は着いた所に残っている長さ（その間は、まばらにまたたく）、size は点の大きさ。
    /// bend が正なら、先に横へ寄ってから縦に進む（吸い込まれる）。負なら、先に縦へ進んでから横に広がる（降り注ぐ）。0 なら、まっすぐ。
    /// </summary>
    public void Fly(IReadOnlyList<Mote> motes, double ms, double hold = 0, float size = 2.7f, int bend = 0)
    {
        while (_motes.Count < motes.Count)
        {
            var fresh = _compositor.CreateSpriteVisual();
            fresh.Opacity = 0;
            _motes.Add(fresh);
            All.Children.InsertAtTop(fresh);
        }
        for (var i = 0; i < _motes.Count; i++)
        {
            var visual = _motes[i];
            foreach (var name in new[] { "Offset", "Offset.X", "Offset.Y", "Opacity" }) visual.StopAnimation(name);
            visual.Opacity = 0;
            if (i >= motes.Count) continue;
            var mote = motes[i];
            visual.Brush = _brushes[Math.Clamp((int)MathF.Round(mote.Light * (Levels - 1)), 0, Levels - 1)];
            visual.Size = new Vector2(i % 5 == 0 ? size * 1.4f : size);
            visual.Offset = new Vector3(mote.From, 0);
            var delay = TimeSpan.FromMilliseconds(mote.Delay);
            if (bend == 0)
            {
                var go = _compositor.CreateVector3KeyFrameAnimation();
                go.InsertKeyFrame(1, new Vector3(mote.To, 0), _ease);
                Run("Offset", go);
            }
            else
                foreach (var (name, to, ease) in new[] { ("Offset.X", mote.To.X, bend > 0 ? _early : _late), ("Offset.Y", mote.To.Y, bend > 0 ? _late : _early) })
                {
                    var go = _compositor.CreateScalarKeyFrameAnimation();
                    go.InsertKeyFrame(1, to, ease);
                    Run(name, go);
                }
            var show = _compositor.CreateScalarKeyFrameAnimation();
            var whole = ms * 1.25 + hold;
            show.InsertKeyFrame((float)(ms * 0.125 / whole), 1);
            // 着いた所で長く待つ間は、1 つずつ違う拍子でまたたく
            for (var (at, n) = (ms * 1.1 + i * 37 % 260, 0); at < ms * 0.9 + hold; at += 210, n++) show.InsertKeyFrame((float)(at / whole), n % 2 == 0 ? 0.25f : 1);
            show.InsertKeyFrame((float)((ms * 0.975 + hold) / whole), 1);
            show.InsertKeyFrame(1, 0);
            show.Duration = TimeSpan.FromMilliseconds(whole);
            show.DelayTime = delay;
            visual.StartAnimation("Opacity", show);

            void Run(string name, KeyFrameAnimation go)
            {
                (go.Duration, go.DelayTime) = (TimeSpan.FromMilliseconds(ms), delay);
                visual.StartAnimation(name, go);
            }
        }
    }
}
