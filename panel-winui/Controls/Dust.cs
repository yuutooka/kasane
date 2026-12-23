using System.Numerics;
using Microsoft.UI.Composition;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Automation.Peers;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Hosting;
using Color = Windows.UI.Color;

namespace Kasane.Panel.Controls;

/// <summary>飛ぶ点 1 つ: 出る所と着く所（Dust の中の位置）、明るさ（0〜1）、出るまでの間（ms）。</summary>
public readonly record struct Mote(Vector2 From, Vector2 To, float Light, float Delay);

/// <summary>
/// 点の集まりが、出る所から着く所へ移って消える（着いた所で、本物の絵や字が替わって現れる）。
/// 点は使い回し、飛んでいないときは見えない所で休む。新しく飛ばすと、前の点はその場で切り上げる。
/// </summary>
public sealed partial class Dust : UserControl
{
    const int Levels = 8;

    readonly Compositor _compositor;
    readonly ContainerVisual _host;
    readonly List<SpriteVisual> _motes = [];
    readonly CompositionBrush[] _brushes = new CompositionBrush[Levels];
    readonly CompositionEasingFunction _ease;

    public Dust()
    {
        IsTabStop = false;
        IsHitTestVisible = false;
        AutomationProperties.SetAccessibilityView(this, AccessibilityView.Raw);
        _compositor = Tilt.Compositor;
        _ease = _compositor.CreateCubicBezierEasingFunction(new Vector2(0.45f, 0f), new Vector2(0.12f, 1f));
        for (var i = 0; i < Levels; i++)
        {
            var t = i / (float)(Levels - 1);
            byte Mix(int low, int high) => (byte)(low + (high - low) * t);
            _brushes[i] = Tilt.Dot(Color.FromArgb(255, Mix(0x6A, 0xF5), Mix(0x6A, 0xF5), Mix(0x6E, 0xF3)));
        }
        _host = _compositor.CreateContainerVisual();
        _host.BorderMode = CompositionBorderMode.Soft;
        ElementCompositionPreview.SetElementChildVisual(this, _host);
    }

    /// <summary>点を飛ばす。ms は 1 つの点が渡る長さ。</summary>
    public void Fly(IReadOnlyList<Mote> motes, double ms)
    {
        while (_motes.Count < motes.Count)
        {
            var fresh = _compositor.CreateSpriteVisual();
            fresh.Opacity = 0;
            _motes.Add(fresh);
            _host.Children.InsertAtTop(fresh);
        }
        for (var i = 0; i < _motes.Count; i++)
        {
            var visual = _motes[i];
            visual.StopAnimation("Offset");
            visual.StopAnimation("Opacity");
            visual.Opacity = 0;
            if (i >= motes.Count) continue;
            var mote = motes[i];
            visual.Brush = _brushes[Math.Clamp((int)MathF.Round(mote.Light * (Levels - 1)), 0, Levels - 1)];
            visual.Size = new Vector2(i % 5 == 0 ? 3.8f : 2.7f);
            visual.Offset = new Vector3(mote.From, 0);
            var delay = TimeSpan.FromMilliseconds(mote.Delay);
            var go = _compositor.CreateVector3KeyFrameAnimation();
            go.InsertKeyFrame(1, new Vector3(mote.To, 0), _ease);
            go.Duration = TimeSpan.FromMilliseconds(ms);
            go.DelayTime = delay;
            visual.StartAnimation("Offset", go);
            var show = _compositor.CreateScalarKeyFrameAnimation();
            show.InsertKeyFrame(0.1f, 1);
            show.InsertKeyFrame(0.78f, 1);
            show.InsertKeyFrame(1, 0);
            show.Duration = TimeSpan.FromMilliseconds(ms * 1.25);
            show.DelayTime = delay;
            visual.StartAnimation("Opacity", show);
        }
    }
}
