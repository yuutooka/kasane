using System.Numerics;
using Microsoft.UI.Composition;
using Microsoft.UI.Input;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Hosting;
using Microsoft.UI.Xaml.Markup;

namespace Kasane.Panel.Controls;

/// <summary>
/// 点でかいた、押せる印。2 つの形を持ち、点が 1 つずつ移って形が替わる: 起動（▶）と停止（■）、中を見る前（重なった 2 枚）と見ている間（離れた 2 枚）。
/// 動きは 2 つを重ねる。形の変化（どの点がどこへ行くか）と、点の物理（Beads: 揺れて戻る・押し合う・矢印に引きずられる）。
/// 起動の印は、押した向きに詰めて待ち、本体の返事で形を決める。右の印だけは指している間も漂う。
/// </summary>
public sealed partial class DotMark : Button
{
    /// <summary>印の大きさ（1 辺）と、点の間。</summary>
    public const double Side = Pitch * 7;
    const double Pitch = 5;

    /// <summary>点どうしが当たるか（見比べている。窓では K で替わる）。</summary>
    public static bool Touch { get; set; } = Environment.GetEnvironmentVariable("KASANE_STAGE_TOUCH") != "none";

    readonly Beads _beads;
    readonly bool _power;
    readonly SpriteVisual[] _dots;
    readonly Vector2[] _from, _to;
    /// <summary>点の動き出す順（0〜1）: ばらばら、左から、真ん中から。いま使っている順と、点ごとの、次の形へ進んだ割合。</summary>
    readonly float[][] _orders;
    readonly float[] _went;
    int _order;
    /// <summary>指したとき、次の形へなりかける割合。</summary>
    readonly float _lean;
    /// <summary>この印の時計（秒。動いている間だけ進む）と、形が替わりはじめたとき・指したとき。</summary>
    float _time, _turned = -9, _peeked = -9;
    float _pressUntil = -1;
    // 「閉じる」を押すと、2 枚の間隔をホームの形まで 84% 詰める。
    const float PressedGap = 0.16f;
    bool _pressed;
    float _released = -9;
    bool _on, _near, _keyed, _busy;
    (Vector2 At, double Time)? _passed;

    /// <summary>指している・離れた。</summary>
    public event Action<bool>? Near;
    public bool IsNear => _near;
    /// <summary>点の場所（印の左上から）。</summary>
    public IReadOnlyList<Vector2> Dots => _from;

    // ---- 形 ----

    static Vector2 At(double x, double y) => new((float)((x + 3.5) * Pitch), (float)((y + 3.5) * Pitch));
    static Vector2[] Sorted(IEnumerable<Vector2> points) => [.. points.OrderBy(p => p.X).ThenBy(p => p.Y)];

    /// <summary>起動と停止: 25 個の点。▶ は 1・3・5・7・5・3・1 個の 7 段、■ は 5 × 5。</summary>
    public static DotMark Power() => new(
        Sorted(Enumerable.Range(-3, 7).SelectMany(y => Enumerable.Range(0, 7 - 2 * Math.Abs(y)).Select(x => At(x - 3, y)))),
        Sorted(Enumerable.Range(0, 25).Select(i => At((i % 5 - 2) * 1.18, (i / 5 - 2) * 1.18))), 0.0f, power: true);

    /// <summary>中を見る: 四角 2 枚。閉じている間はほとんど重なり、開くと離れる（左上の kasane の印と同じ形）。</summary>
    public static DotMark Layers()
    {
        IEnumerable<Vector2> Two(double apart) => new[] { -1, 1 }.SelectMany(s => Enumerable.Range(0, 25).Where(i => i % 5 is 0 or 4 || i / 5 is 0 or 4).Select(i => At(i % 5 - 2 + s * apart, i / 5 - 2 + s * apart)));
        return new([.. Two(0.55)], [.. Two(1.3)], 0.95f);
    }

    DotMark(Vector2[] from, Vector2[] to, float lean, bool power = false)
    {
        _power = power;
        (_from, _to, _lean, _went) = (from, to, lean, new float[from.Length]);
        (MinWidth, MinHeight, Padding, BorderThickness) = (0, 0, new Thickness(0), new Thickness(0));
        (UseSystemFocusVisuals, FocusVisualMargin) = (true, new Thickness(6));
        Template = (ControlTemplate)XamlReader.Load("<ControlTemplate xmlns='http://schemas.microsoft.com/winfx/2006/xaml/presentation' TargetType='Button'><Grid Background='#01000000'><ContentPresenter Margin='{TemplateBinding Padding}' HorizontalAlignment='{TemplateBinding HorizontalContentAlignment}' VerticalAlignment='Center' /></Grid></ControlTemplate>");
        ProtectedCursor = InputSystemCursor.Create(InputSystemCursorShape.Hand);

        const float r = (float)Pitch * 0.415f;
        _beads = new Beads(from) { Radius = r };
        var (middle, last) = (new Vector2((float)Side / 2), from.Length - 1f);
        _orders =
        [
            [.. from.Select((_, i) => i * 7 % from.Length / last)],
            [.. from.Select(p => (p.X + p.Y * 0.1f) / ((float)Side * 1.1f))],
            [.. from.Select(p => Math.Min(1, (p - middle).Length() / ((float)Side * 0.5f)))],
        ];
        var sign = new Border { Width = Side, Height = Side };
        var (compositor, ink) = (Tilt.Compositor, Tilt.Dot(Neo.InkColor));
        var dots = compositor.CreateContainerVisual();
        ElementCompositionPreview.SetElementChildVisual(sign, dots);
        _dots = [.. from.Select(_ =>
        {
            var dot = compositor.CreateSpriteVisual();
            (dot.Brush, dot.Size, dot.AnchorPoint) = (ink, new Vector2(r * 2.3f), new Vector2(0.5f));
            dots.Children.InsertAtTop(dot);
            return dot;
        })];
        Place();
        Content = sign;
        // マウス・タッチ・スペースキーと、押したまま外れたときの取り消しは Button に任せる。
        if (!power) RegisterPropertyChangedCallback(IsPressedProperty, (_, _) => PressLayers(IsPressed));
        PointerEntered += (_, _) => Point(true);
        PointerExited += (_, _) => Point(false);
        PointerCanceled += (_, _) => Point(false);
        GotFocus += (_, _) => { if (_keyed = FocusState == FocusState.Keyboard) Point(true); };
        LostFocus += (_, _) => { if (_keyed) Point(false); }; // マウスで指している間は、ほかの窓に移っても漂ったまま
    }

    public void Name(string name) => AutomationProperties.SetName(this, name);

    // ---- 様子 ----

    /// <summary>「中を見る」では次の形を予告し、「閉じる」では四角を離したまま点だけを揺らす。</summary>
    public void Point(bool near)
    {
        if (_near == near) return;
        _near = near;
        if (near && !_on && !_busy) _peeked = _time;
        Wake();
        Near?.Invoke(near);
    }

    internal void PressLayers(bool down)
    {
        if (!_on || _pressed == down) return;
        _pressed = down;
        if (!down) _released = _time;
        Wake();
    }

    /// <summary>1 つ目の形（false）か、2 つ目の形（true）か。busy は、頼んだことがまだ終わっていない（その形になりきれない）間。</summary>
    public void Show(bool on, bool busy = false, bool animate = true)
    {
        if (_on == on && _busy == busy) return;
        if (_power && busy && animate && IsLoaded && Motion.On) _pressUntil = _time + 0.105f;
        else if (_on != on) _pressUntil = -1; // 起動失敗などで元に戻った
        if (_on != on)
        {
            if (_pressed) PressLayers(false);
            if (on) _released = -9;
            _near = false; // 押したあとは、もう一度指し直すまで、替わった形のまま
            _order = Random.Shared.Next(_orders.Length);
        }
        (_on, _busy, _turned, _peeked) = (on, busy, _time, -9);
        if (animate && IsLoaded) Wake();
        else Place();
    }

    /// <summary>矢印が通った（at は印の左上から、time は ms）。近くの点が引きずられる。</summary>
    public void Pass(Vector2 at, double time)
    {
        if (_power) return;
        if (_passed is { } last)
        {
            if (time <= last.Time) return;
            if (time - last.Time < 120 && Vector2.Distance(at, new Vector2((float)Side / 2)) < 140 + Vector2.Distance(at, last.At))
            {
                // 「閉じる」は素早く横切っても、点が大きく飛び出さないようにする。
                _beads.Brush(last.At, at, (float)(time - last.Time) / 1000, 15, maxSpeed: _on ? 16 : 105);
                Wake();
            }
        }
        _passed = (at, time);
    }

    // ---- 動き ----

    void Wake()
    {
        if (Motion.On && IsLoaded) Frames.Run(Step);
        else Place();
    }

    /// <summary>いまの形に、すぐ置く。</summary>
    void Place()
    {
        for (var i = 0; i < _dots.Length; i++)
        {
            _went[i] = _on != _busy ? 1 : 0;
            _beads.Home[i] = Vector2.Lerp(_from[i], _to[i], _pressed ? PressedGap : _went[i]);
        }
        _beads.Rest();
        Draw();
    }

    void Draw()
    {
        for (var i = 0; i < _dots.Length; i++) _dots[i].Offset = new Vector3(_beads.At[i], 0);
    }

    bool Step(float passed)
    {
        _time += passed;
        if (_power) return StepPower(passed);
        var (turn, x) = (_time - _turned, (_time - _peeked) / 0.13f);
        var lean = x is >= 0 and < 12 ? _lean * x * MathF.Exp(1 - x) : 0;
        var order = _orders[_order];
        var releasing = _time - _released < 0.32f;
        for (var i = 0; i < _dots.Length; i++)
        {
            // 離してホームに戻るときは、途中で 2 枚を開き直さず、そのまま重ねる。
            if (releasing || turn >= order[i] * 0.2f) _went[i] = _on ? 1 : 0;
            var gap = _pressed ? PressedGap : _went[i] + (_on ? -lean : lean);
            _beads.Home[i] = Vector2.Lerp(_from[i], _to[i], gap);
        }
        (_beads.Pull, _beads.Damp) = _pressed ? (40f, 1f) : releasing ? (25f, 0.78f)
            : turn < 0.9f ? (19f, 0.5f) : (13f, 0.34f);
        // 重なりを通過するときに、別の四角の点どうしが引っかからないようにする。
        _beads.Touch = Touch && !_pressed && !releasing;
        var sway = _near && !_pressed ? 0.85f : 0;
        _beads.Sway += (sway - _beads.Sway) * (1 - MathF.Exp(-passed * (sway > _beads.Sway ? 2.2f : 1.7f)));
        if (sway == 0 && _beads.Sway < 0.02f) _beads.Sway = 0;
        var moving = _beads.Advance(passed);
        Draw();
        return moving || _busy || _near || turn < 0.3f || lean > 0.002f;
    }

    // 待つ間は元の形を保つ。点ごとに揺らさず、先端より後ろ側を強く押し込む。
    bool StepPower(float passed)
    {
        var pressing = _busy || _time < _pressUntil;
        var square = _on != pressing;
        var shape = square ? _to : _from;
        var direction = square ? -1f : 1f;
        var press = pressing ? 1f : _near ? 0.32f : 0f;
        for (var i = 0; i < shape.Length; i++)
        {
            var p = shape[i];
            p.X += press * (direction * 2.8f - (p.X - (float)Side / 2) * 0.13f);
            _beads.Home[i] = p;
        }
        (_beads.Pull, _beads.Damp) = pressing ? (38f, 0.82f) : (29f, 0.74f);
        var moving = _beads.Advance(passed);
        Draw();
        return moving || _time < _pressUntil;
    }
}
