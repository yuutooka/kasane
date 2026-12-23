using System.Numerics;
using Microsoft.UI.Composition;
using Microsoft.UI.Dispatching;
using Microsoft.UI.Input;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Hosting;
using Microsoft.UI.Xaml.Markup;

namespace Kasane.Panel.Controls;

/// <summary>
/// 点でかいた、押せる印。2 つの形を持ち、点が 1 つずつ移って形が替わる: 起動（▶）と停止（■）、中を見る前（重なった 2 枚）と見ている間（離れた 2 枚）。
/// 指すと、次の形へ少しだけ動き、指している間は点の集まりがゆっくり漂い続ける（漂い方は何種類かあり、途切れずに入れ替わる）。
/// 離れると、時間をかけて元の形に戻って止まる。言葉は印に付けず、指したときに出す（Pop）。
/// </summary>
public sealed partial class DotMark : Button
{
    /// <summary>印の大きさ（1 辺）と、点の間。</summary>
    public const double Side = Pitch * 7;
    const double Pitch = 5;
    /// <summary>点の漂い方: それぞれが漂う、左から右へ波打つ、広がって集まる、ゆるく回る。次の漂い方へ移るまでの間（ms）と、戻りきるまで（ms）。</summary>
    const int Drifts = 4;
    const double Turnover = 3400, Return = 1500;

    /// <summary>T は次の形へ進んだ割合、K は点の動き出す順、P は漂いの時計（0〜1 をくり返す）、D0〜D3 は漂い方それぞれの強さ。</summary>
    readonly CompositionPropertySet _now;
    readonly DispatcherQueueTimer _drift, _still;
    readonly float _lean;
    int _drifting = -1;
    bool _moving, _on, _near, _keyed;

    /// <summary>指している・離れた。</summary>
    public event Action<bool>? Near;
    public bool IsNear => _near;
    /// <summary>点の場所（印の左上から）。</summary>
    public IReadOnlyList<Vector2> Dots { get; }

    // ---- 形 ----

    static Vector2 At(double x, double y) => new((float)((x + 3.5) * Pitch), (float)((y + 3.5) * Pitch));
    static Vector2[] Sorted(IEnumerable<Vector2> points) => [.. points.OrderBy(p => p.X).ThenBy(p => p.Y)];

    /// <summary>起動と停止: 25 個の点。▶ は 1・3・5・7・5・3・1 個の 7 段、■ は 5 × 5。</summary>
    public static DotMark Power() => new(
        Sorted(Enumerable.Range(-3, 7).SelectMany(y => Enumerable.Range(0, 7 - 2 * Math.Abs(y)).Select(x => At(x - 3, y)))),
        Sorted(Enumerable.Range(0, 25).Select(i => At((i % 5 - 2) * 1.18, (i / 5 - 2) * 1.18))), 0.3f);

    /// <summary>中を見る: 四角 2 枚。閉じている間はほとんど重なり、開くと離れる（左上の kasane の印と同じ形）。</summary>
    public static DotMark Layers()
    {
        IEnumerable<Vector2> Two(double apart) => new[] { -1, 1 }.SelectMany(s => Enumerable.Range(0, 25).Where(i => i % 5 is 0 or 4 || i / 5 is 0 or 4).Select(i => At(i % 5 - 2 + s * apart, i / 5 - 2 + s * apart)));
        return new([.. Two(0.55)], [.. Two(1.3)], 0.85f);
    }

    /// <summary>lean は、指している間に次の形へ進む割合。</summary>
    DotMark(Vector2[] from, Vector2[] to, float lean)
    {
        (_lean, Dots) = (lean, from);
        (MinWidth, MinHeight, Padding, BorderThickness) = (0, 0, new Thickness(0), new Thickness(0));
        (UseSystemFocusVisuals, FocusVisualMargin) = (true, new Thickness(6));
        Template = (ControlTemplate)XamlReader.Load("<ControlTemplate xmlns='http://schemas.microsoft.com/winfx/2006/xaml/presentation' TargetType='Button'><Grid Background='#01000000'><ContentPresenter Margin='{TemplateBinding Padding}' HorizontalAlignment='{TemplateBinding HorizontalContentAlignment}' VerticalAlignment='Center' /></Grid></ControlTemplate>");
        ProtectedCursor = InputSystemCursor.Create(InputSystemCursorShape.Hand);
        var compositor = Tilt.Compositor;
        _now = compositor.CreatePropertySet();
        foreach (var name in new[] { "T", "K", "P" }) _now.InsertScalar(name, 0);
        for (var i = 0; i < Drifts; i++) _now.InsertScalar("D" + i, 0);

        var sign = new Border { Width = Side, Height = Side };
        var dots = compositor.CreateContainerVisual();
        ElementCompositionPreview.SetElementChildVisual(sign, dots);
        const float r = (float)Pitch * 0.415f, sway = (float)Pitch / 3.9f;
        var (ink, middle, last) = (Tilt.Dot(Neo.InkColor), new Vector2((float)Side / 2), from.Length - 1f);
        for (var i = 0; i < from.Length; i++)
        {
            var dot = compositor.CreateSpriteVisual();
            (dot.Brush, dot.Size) = (ink, new Vector2(r * 2.3f));
            // 形の中の場所（動き出す順は 3 通り: ばらばら、左から、真ん中から）
            var move = compositor.CreateExpressionAnimation("Lerp(a, b, Clamp(now.T * 1.7 - (now.K < 0.5 ? d.X : now.K < 1.5 ? d.Y : d.Z), 0, 1))");
            move.SetReferenceParameter("now", _now);
            move.SetVector2Parameter("a", from[i]);
            move.SetVector2Parameter("b", to[i]);
            move.SetVector3Parameter("d", 0.7f * new Vector3(i * 7 % from.Length / last, (from[i].X + from[i].Y * 0.1f) / ((float)Side * 1.1f), Math.Min(1, (from[i] - middle).Length() / ((float)Side * 0.5f))));
            dot.Properties.InsertVector2("At", from[i]);
            dot.Properties.StartAnimation("At", move);
            // その場所のまわりで漂う。どれも 1 画素ほどで、時計の 1 周の中でちょうど割り切れる速さ（くり返しの継ぎ目が無い）
            var drift = compositor.CreateExpressionAnimation(
                "Vector3(me.At.X - r + now.D0 * a * Sin(now.P * 18.85 + p.X) + (me.At.X - c) * (now.D2 * 0.13 * Sin(now.P * 25.133 - p.Z)) - (me.At.Y - c) * (now.D3 * 0.2 * Sin(now.P * 18.85 - p.Z)),"
                + " me.At.Y - r + now.D0 * a * Cos(now.P * 25.133 + p.Y) + now.D1 * a * 1.29 * Sin(now.P * 37.699 - me.At.X * 0.23) + (me.At.Y - c) * (now.D2 * 0.13 * Sin(now.P * 25.133 - p.Z)) + (me.At.X - c) * (now.D3 * 0.2 * Sin(now.P * 18.85 - p.Z)), 0)");
            drift.SetReferenceParameter("now", _now);
            drift.SetReferenceParameter("me", dot.Properties);
            foreach (var (name, value) in new[] { ("r", r * 1.15f), ("c", middle.X), ("a", 1.05f * sway) }) drift.SetScalarParameter(name, value);
            drift.SetVector3Parameter("p", new Vector3(i * 2.4f, i * 3.9f, (from[i] - middle).Length() * 0.086f));
            dot.StartAnimation("Offset", drift);
            dots.Children.InsertAtTop(dot);
        }
        Content = sign;
        (_drift, _still) = (Timer(Turnover, true, Next), Timer(Return + 200, false, Still));
        PointerEntered += (_, _) => Point(true);
        PointerExited += (_, _) => Point(false);
        PointerCanceled += (_, _) => Point(false);
        GotFocus += (_, _) => { if (_keyed = FocusState == FocusState.Keyboard) Point(true); };
        LostFocus += (_, _) => { if (_keyed) Point(false); }; // マウスで指している間は、ほかの窓に移っても漂ったまま
    }

    public void Point(bool near)
    {
        if (_near == near) return;
        _near = near;
        if (near && !_moving) _now.InsertScalar("K", Random.Shared.Next(3)); // 形が決まっている間だけ、動き出す順を替えられる
        Turn(near ? 300 : Return);
        if (near) Stir();
        else Calm();
        Near?.Invoke(near);
    }

    /// <summary>1 つ目の形（false）か、2 つ目の形（true）か。</summary>
    public void Show(bool on, bool animate = true)
    {
        if (_on == on) return;
        _on = on;
        if (_near) Calm();
        _near = false; // 押したあとは、もう一度指し直すまで、替わった形のまま
        Turn(animate && IsLoaded ? 460 : 1);
    }

    void Turn(double ms) => Motion.Slide(_now, "T", _on ? _near ? 1 - _lean : 1 : _near ? _lean : 0, ms);

    public void Name(string name) => AutomationProperties.SetName(this, name);

    // ---- 漂い: 指している間だけ時計を回す。計算は合成の側だけで、止まっている間は何もしない ----

    void Stir()
    {
        _still.Stop();
        if (!Motion.On) return;
        if (!_moving)
        {
            _moving = true;
            var clock = Tilt.Compositor.CreateScalarKeyFrameAnimation();
            clock.InsertKeyFrame(0, 0);
            clock.InsertKeyFrame(1, 1, Tilt.Compositor.CreateLinearEasingFunction());
            (clock.Duration, clock.IterationBehavior) = (TimeSpan.FromSeconds(14), AnimationIterationBehavior.Forever);
            _now.StartAnimation("P", clock);
        }
        Next();
        _drift.Start();
    }

    /// <summary>別の漂い方へ、混ざりながら移る。</summary>
    void Next()
    {
        var next = Random.Shared.Next(Drifts - 1);
        if (next >= _drifting && _drifting >= 0) next++;
        _drifting = next;
        for (var i = 0; i < Drifts; i++) Motion.Slide(_now, "D" + i, i == next ? 1 : 0, 1000);
    }

    /// <summary>離れた: 漂いながら、ゆっくり元の形に戻って止まる。</summary>
    void Calm()
    {
        _drift.Stop();
        for (var i = 0; i < Drifts; i++) Motion.Slide(_now, "D" + i, 0, Return);
        _still.Start();
    }

    void Still()
    {
        _now.StopAnimation("P");
        _moving = false;
    }

    DispatcherQueueTimer Timer(double ms, bool again, Action then)
    {
        var timer = DispatcherQueue.CreateTimer();
        (timer.Interval, timer.IsRepeating) = (TimeSpan.FromMilliseconds(ms), again);
        timer.Tick += (_, _) => then();
        return timer;
    }
}
