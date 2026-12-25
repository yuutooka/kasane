using System.Numerics;
using Kasane.Panel.Services;
using Microsoft.UI.Composition;

namespace Kasane.Panel.Controls;

/// <summary>
/// 翻訳の段は原文から始まり、訳し終えたあとも原文に戻る。
/// 訳しはじめたときと、新しい文を訳したときは、点の集まりが左の外から右へ 1 度渡り、通った所から訳文に替わる。
/// 指しても同じように渡る（訳していなくても、訳すとどうなるかが見える）。離すと、来た道をさっと戻る。
/// </summary>
sealed class Turning
{
    /// <summary>点の大きさ（見比べている。窓では D で替わる。KASANE_STAGE_DOT でも選べる）: whole はじめの大きさ、small 小さめ、fine もっと小さめ（小さいほど、数を増やす）。</summary>
    public static readonly string[] Dots = ["whole", "small", "fine"];
    public static string Dot { get; set; } = Environment.GetEnvironmentVariable("KASANE_STAGE_DOT") is { Length: > 0 } given ? given : Dots[0];
    public static float Scale => Dot switch { "small" => 0.7f, "fine" => 0.48f, _ => 1 };

    readonly Compositor _compositor = Tilt.Compositor;
    readonly StageSet _set;
    /// <summary>F は、点の集まりの先頭の、横の位置（絵の画素）。</summary>
    readonly CompositionPropertySet _state;
    readonly Action<CompositionObject, string, string> _follow;
    readonly string _seen;
    readonly ContainerVisual _swarm;
    readonly List<(SpriteVisual One, float Wide)> _flow = [], _sweep = [];
    /// <summary>渡り始める所と、渡り終わる所。</summary>
    readonly float _from, _to;

    public Turning(StageSet set, ContainerVisual lane, CompositionPropertySet state, string seen, Action<CompositionObject, string, string> follow)
    {
        (_set, _state, _seen, _follow) = (set, state, seen, follow);
        var (left, _, right) = set.Turned;
        var wide = right - left;
        (_from, _to) = (left - 0.21f * wide, right + 0.2f * wide);
        state.InsertScalar("F", _from);
        var plain = set.Has("said");
        // 先頭が通ると、字は点だけになって消え、少し後ろから、点だけの訳文、訳文の順に現れる（位置は、文の幅に対する割合）
        if (!plain) Put("turn-ja", (-0.14f, 0), (-0.07f, 255));
        Put(plain ? "said" : "turn-en", (-0.05f, 0), (0.01f, 255));
        Put(plain ? "said-dust" : "said-dots", (-0.09f, 0), (-0.05f, 255), (-0.01f, 255), (0.04f, 0));
        Put("told-dots", (-0.17f, 0), (-0.12f, 255), (-0.05f, 255), (0, 0));
        Put("told", (-0.14f, 255), (-0.07f, 0));
        lane.Children.InsertAtTop(_swarm = _compositor.CreateContainerVisual());
        if (plain) return;

        var ball = Tilt.Dot(Neo.InkColor);
        foreach (var (mote, i) in set.Flow.Select((m, i) => (m, i)))
        {
            var e = FormattableString.Invariant($"Mod(beat.S / {3.6 + i % 5 * 0.55} + {i * 0.618 % 1}, 1)");
            var dot = Ball(ball, _flow, i % 4 == 0 ? 5.4f : 4.2f);
            follow(dot, "Opacity", FormattableString.Invariant($"{seen} * Clamp({e} * 7, 0, 1) * Clamp((1 - {e}) * 7, 0, 1) * {(i % 3 == 0 ? 1 : 0.75)} * Clamp(({left + 0.42f * wide} - state.F) / {0.1f * wide}, 0, 1)"));
            Go(dot, mote, e, (i * 0.414f % 1 - 0.5f) * 34, 0);
            lane.Children.InsertAtTop(dot);
        }

        void Put(string name, params (float At, byte Light)[] stops)
        {
            var (ink, brush) = (_compositor.CreateLinearGradientBrush(), _compositor.CreateMaskBrush());
            var (a, b) = (stops[0].At, stops[^1].At);
            ink.MappingMode = CompositionMappingMode.Absolute;
            foreach (var (at, light) in stops) ink.ColorStops.Add(_compositor.CreateColorGradientStop((at - a) / (b - a), Windows.UI.Color.FromArgb(light, Neo.InkColor.R, Neo.InkColor.G, Neo.InkColor.B)));
            foreach (var (name_, at) in new[] { ("StartPoint", a), ("EndPoint", b) }) follow(ink, name_, FormattableString.Invariant($"Vector2(state.F + {at * wide - (float)set.Part.X}, 0)"));
            (brush.Source, brush.Mask) = (ink, set.Brush(name));
            var one = _compositor.CreateSpriteVisual();
            (one.Brush, one.Offset, one.Size) = (brush, new Vector3((float)set.Part.X, (float)set.Part.Y, 0), new Vector2((float)set.Part.Width, (float)set.Part.Height));
            follow(one, "Opacity", seen);
            lane.Children.InsertAtTop(one);
        }
    }

    /// <summary>渡っていく点。数が多いので、はじめて中を見るときに作る。</summary>
    void Fill()
    {
        if (_sweep.Count > 0) return;
        var (ball, dice) = (Tilt.Dot(Neo.InkColor), new Random(17));
        foreach (var mote in _set.Sweep)
        {
            var dot = Ball(ball, _sweep, 3.4f + 1.8f * dice.NextSingle());
            var e = FormattableString.Invariant($"Clamp((state.F - {mote.From.X}) / {Math.Max(8, (mote.To.X - mote.From.X) * 1.1f)}, 0, 1)");
            _follow(dot, "Opacity", FormattableString.Invariant($"{_seen} * Clamp({e} * 8, 0, 1) * Clamp((1 - {e}) * 6, 0, 1) * {0.62f + 0.38f * dice.NextSingle()}"));
            Go(dot, mote, e, (dice.NextSingle() - 0.5f) * 40, 26 * dice.NextSingle());
            _swarm.Children.InsertAtTop(dot);
        }
        Resize();
    }

    SpriteVisual Ball(CompositionBrush brush, List<(SpriteVisual, float)> all, float wide)
    {
        var dot = _compositor.CreateSpriteVisual();
        (dot.Brush, dot.AnchorPoint, dot.Size) = (brush, new Vector2(0.5f), new Vector2(wide * Scale));
        all.Add((dot, wide));
        return dot;
    }

    /// <summary>進んだ割合 e で、出る所から着く所へ。途中は、縦に sway だけふくらみ、段の面から lift だけ浮く。</summary>
    void Go(SpriteVisual dot, (Vector2 From, Vector2 To) mote, string e, float sway, float lift) => _follow(dot, "Offset", FormattableString.Invariant(
        $"Lerp(Vector3({mote.From.X}, {mote.From.Y}, 0), Vector3({mote.To.X}, {mote.To.Y}, 0), {e} * {e} * (3 - 2 * {e})) + Vector3(0, {sway}, {lift}) * Sin({e} * 3.1416)"));

    /// <summary>指した・離れた。</summary>
    public void Sweep(bool on)
    {
        _pointed = on;
        Aim();
    }

    /// <summary>窓を訳しているか・これまでに訳した文の数が変わった。seen は、いま段が見えているか。</summary>
    public void Work(bool on, int count, bool seen)
    {
        var fresh = on && (!_working || _count >= 0 && count > _count);
        _count = count;
        _working = on;
        if (fresh && seen && Motion.On) Pass();
    }

    bool _pointed, _working, _passing, _across;
    int _count = -1;
    long _passed;

    /// <summary>点が 1 度渡って、訳文になり、また原文へ戻る。続けて訳している間も、くり返しすぎない。</summary>
    async void Pass()
    {
        if (_passing || Environment.TickCount64 - _passed < 4000) return;
        _passing = true;
        Aim();
        await Motion.Wait(Cross + 1190);
        (_passing, _passed) = (false, Environment.TickCount64);
        Aim();
    }

    /// <summary>渡りきるまで・戻りきるまでの長さ（ms）。</summary>
    const double Cross = 1250, Recross = 420;

    /// <summary>点の集まりを渡らせる・戻す。</summary>
    void Aim()
    {
        var on = _pointed || _passing;
        if (_set.Sweep.Length == 0 || _across == on) return;
        _across = on;
        if (on) Fill();
        var run = _compositor.CreateScalarKeyFrameAnimation();
        run.InsertKeyFrame(1, on ? _to : _from, _compositor.CreateCubicBezierEasingFunction(on ? new Vector2(0.3f, 0.1f) : new Vector2(0.3f, 0), on ? new Vector2(0.55f, 0.95f) : new Vector2(0.4f, 1)));
        run.Duration = TimeSpan.FromMilliseconds(!Motion.On ? 1 : on ? Cross : Recross);
        if (on && Motion.On) run.DelayTime = TimeSpan.FromMilliseconds(70);
        _state.StartAnimation("F", run);
    }

    /// <summary>点の大きさを、いまの Dot に合わせる。</summary>
    public void Resize()
    {
        foreach (var (one, wide) in _flow.Concat(_sweep)) one.Size = new Vector2(wide * Scale);
        // はじめの大きさでは半分だけ。小さいほど、数で補う
        foreach (var ((one, _), i) in _sweep.Select((s, i) => (s, i))) one.IsVisible = Scale < 0.6f || i % 4 < (Scale < 1 ? 3 : 2);
    }
}
