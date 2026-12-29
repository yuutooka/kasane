using System.Numerics;
using Microsoft.UI.Composition;
using Microsoft.UI.Dispatching;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Hosting;

namespace Kasane.Panel.Controls;

/// <summary>
/// カメラの構え。Focus は見ている点、Zoom は寄り方、Lean と Turn は回り込む角度（度）、Anchor は見ている点が来る画面の位置。
/// Rise は、重なっている段を離す割合（0 = 1 枚に重なっている）。Cut は、文を後ろ半分だけにする割合（字を大きく見せたい場面と、狭い窓）。
/// </summary>
public readonly record struct Shot(Vector3 Focus, float Zoom, float Lean, float Turn, Vector2 Anchor, float Rise, float Cut = 0)
{
    /// <summary>遠近の強さ（小さいほど強い）。</summary>
    public const float Depth = 1700;

    static Matrix4x4 Eye { get; } = Matrix4x4.Identity with { M34 = -1 / Depth };

    public Matrix4x4 Matrix => Matrix4x4.CreateTranslation(-Focus) * Matrix4x4.CreateScale(Zoom)
        * Matrix4x4.CreateRotationZ(Turn * MathF.PI / 180) * Matrix4x4.CreateRotationX(Lean * MathF.PI / 180)
        * Eye * Matrix4x4.CreateTranslation(new Vector3(Anchor, 0));

    /// <summary>空間の点が見える、画面の位置。</summary>
    public Vector2 See(Vector3 at)
    {
        var p = Vector4.Transform(at, Matrix);
        return new Vector2(p.X, p.Y) / p.W;
    }

    /// <summary>See の逆: 画面のその位置に見えている、高さ z の面の上の点。</summary>
    public Vector2 Under(Vector2 seen, float z)
    {
        var m = Matrix;
        var w = z * m.M34 + m.M44;
        var (a, b, c) = (m.M11 - seen.X * m.M14, m.M21 - seen.X * m.M24, seen.X * w - z * m.M31 - m.M41);
        var (d, e, f) = (m.M12 - seen.Y * m.M14, m.M22 - seen.Y * m.M24, seen.Y * w - z * m.M32 - m.M42);
        var k = a * e - b * d;
        return new Vector2(c * e - b * f, a * f - c * d) / k;
    }
}

/// <summary>
/// 試作の窓のカメラ。床も段も名札も、この 1 つの値から同じ式で写すので、物が動くのではなく、見ている側が回り込んだように見える。
/// 動くのは場面が変わるときだけで、止まっている間は何も計算しない。
/// </summary>
public sealed class Camera
{
    /// <summary>回り込む長さ（ms）。</summary>
    public const double Ms = 560;

    readonly Compositor _compositor = Tilt.Compositor;
    readonly CompositionEasingFunction _ease;

    /// <summary>いまの構え（合成の側の値）。段の高さの式からも読む。</summary>
    public CompositionPropertySet At { get; }
    /// <summary>向かっている先の構え。</summary>
    public Shot Shot { get; private set; }

    public Camera()
    {
        _ease = _compositor.CreateCubicBezierEasingFunction(new Vector2(0.32f, 0f), new Vector2(0.08f, 1f));
        At = _compositor.CreatePropertySet();
        At.InsertVector3("Focus", default);
        At.InsertVector2("Anchor", default);
        foreach (var name in new[] { "Zoom", "Lean", "Turn", "Rise", "Cut" }) At.InsertScalar(name, name == "Zoom" ? 1 : 0);
    }

    /// <summary>この要素の中身を、カメラを通して見せる。</summary>
    public void Film(UIElement element)
    {
        var view = _compositor.CreateExpressionAnimation(
            "Matrix4x4.CreateFromTranslation(Vector3(0, 0, 0) - cam.Focus) * Matrix4x4.CreateFromScale(Vector3(cam.Zoom, cam.Zoom, cam.Zoom))"
            + " * Matrix4x4.CreateFromAxisAngle(Vector3(0, 0, 1), cam.Turn) * Matrix4x4.CreateFromAxisAngle(Vector3(1, 0, 0), cam.Lean)"
            + " * eye * Matrix4x4.CreateFromTranslation(Vector3(cam.Anchor.X, cam.Anchor.Y, 0))");
        view.SetReferenceParameter("cam", At);
        view.SetMatrix4x4Parameter("eye", Matrix4x4.Identity with { M34 = -1 / Shot.Depth });
        ElementCompositionPreview.GetElementVisual(element).StartAnimation("TransformMatrix", view);
    }

    /// <summary>
    /// 軽く傾いて戻る: peak まで振れて、home を少しだけ行き過ぎてから収まる。peak が null なら、こらえていた姿 held から、ふっと抜ける。
    /// </summary>
    public void Swing(Shot? peak, Shot home, double ms, Shot? held = null)
    {
        Shot = home;
        var away = peak ?? held ?? home;
        var past = home with { Zoom = home.Zoom - (away.Zoom - home.Zoom) * 0.16f, Lean = home.Lean - (away.Lean - home.Lean) * 0.16f, Turn = home.Turn - (away.Turn - home.Turn) * 0.16f };
        var (soft, sway) = (Bend(0.2f, 0.7f, 0.3f, 1), Bend(0.45f, 0, 0.45f, 1));
        Play(ms, 0, peak is { } p ? [(0.24f, p, soft), (0.62f, past, sway), (1, home, sway)] : [(0.44f, past, Bend(0.5f, 0, 0.3f, 1)), (1, home, sway)]);
    }

    /// <summary>こらえながら 1 押し: to まで押し込んで、back まで少し戻される。Shot（向かっている先）は変えない。</summary>
    public void Shove(Shot to, Shot back, double ms) => Play(ms, 0, [(0.5f, to, Bend(0.15f, 0.8f, 0.3f, 1)), (1, back, Bend(0.4f, 0, 0.6f, 1))]);

    CompositionEasingFunction Bend(float a, float b, float c, float d) => _compositor.CreateCubicBezierEasingFunction(new Vector2(a, b), new Vector2(c, d));

    public void Go(Shot to, double ms = Ms, double delay = 0)
    {
        Shot = to;
        Play(ms, delay, [(1, to, _ease)]);
    }

    void Play(double ms, double delay, (float At, Shot To, CompositionEasingFunction Ease)[] keys)
    {
        const float degree = MathF.PI / 180;
        Move("Focus", _compositor.CreateVector3KeyFrameAnimation(), (a, at, to, ease) => a.InsertKeyFrame(at, to.Focus, ease));
        Move("Anchor", _compositor.CreateVector2KeyFrameAnimation(), (a, at, to, ease) => a.InsertKeyFrame(at, to.Anchor, ease));
        foreach (var (name, value) in new (string, Func<Shot, float>)[] { ("Zoom", s => s.Zoom), ("Lean", s => s.Lean * degree), ("Turn", s => s.Turn * degree), ("Rise", s => s.Rise), ("Cut", s => s.Cut) })
            Move(name, _compositor.CreateScalarKeyFrameAnimation(), (a, at, to, ease) => a.InsertKeyFrame(at, value(to), ease));

        void Move<T>(string name, T animation, Action<T, float, Shot, CompositionEasingFunction> key) where T : KeyFrameAnimation
        {
            foreach (var (at, to, ease) in keys) key(animation, at, to, ease);
            animation.Duration = TimeSpan.FromMilliseconds(Motion.On ? Math.Max(1, ms) : 1);
            animation.DelayTime = TimeSpan.FromMilliseconds(Motion.On ? delay : 0);
            At.StartAnimation(name, animation);
        }
    }
}

/// <summary>試作の窓の動き。Windows の設定で動きを切っていたら、すぐ終わりの姿にする。</summary>
public static class Motion
{
    static readonly Windows.UI.ViewManagement.UISettings System = new();
    /// <summary>確かめる用: Windows の設定は変えずに、動きを切ったときの見え方にする。</summary>
    static readonly bool Off = Environment.GetEnvironmentVariable("KASANE_STAGE_MOTION") == "off";
    public static bool On => !Off && System.AnimationsEnabled;

    static readonly Dictionary<DispatcherQueueTimer, Action> Waiting = [];
    /// <summary>鳴り終わった時計。使い回す（毎回作ると、片付けられるまでの間に溜まっていく）。</summary>
    static readonly Stack<DispatcherQueueTimer> Spare = [];

    // 最後の窓を閉じる途中でも、レイアウトの更新で新たな動きが予約される。配信待ちの分も含めて止める。
    static bool _stopped;
    internal static void Halt()
    {
        _stopped = true;
        foreach (var timer in Waiting.Keys) timer.Stop();
        Waiting.Clear();
    }

    /// <summary>少し待ってから、1 度だけ行う。鳴るまでの間は時計をここで持っておく（どこからも指されていない時計は、途中で片付けられて鳴らないことがある）。
    /// whole は、動きではなく、読むため・様子を見るための長さ（Windows で動きを切っていても縮めない）。</summary>
    public static void After(double ms, Action then, bool whole = false)
    {
        if (_stopped) return;
        var timer = Spare.Count > 0 ? Spare.Pop() : Fresh();
        timer.Interval = TimeSpan.FromMilliseconds(On || whole ? Math.Max(1, ms) : 1);
        Waiting[timer] = then;
        timer.Start();

        static DispatcherQueueTimer Fresh()
        {
            var made = DispatcherQueue.GetForCurrentThread().CreateTimer();
            made.IsRepeating = false;
            made.Tick += (_, _) =>
            {
                if (!Waiting.Remove(made, out var then)) return;
                try { then(); }
                finally { Spare.Push(made); }
            };
            return made;
        }
    }

    /// <summary>同じ時計で待つ。</summary>
    public static Task Wait(double ms, bool whole = false)
    {
        var done = new TaskCompletionSource();
        After(ms, done.SetResult, whole);
        return done.Task;
    }

    static CompositionEasingFunction? _ease;
    static CompositionEasingFunction Ease => _ease ??= Tilt.Compositor.CreateCubicBezierEasingFunction(new Vector2(0.32f, 0f), new Vector2(0.08f, 1f));

    /// <summary>Ease と同じ進み方を、こちらで計算した値（窓の大きさのように、合成の側では動かせない物に使う）。</summary>
    public static double At(double time)
    {
        var (low, high) = (0.0, 1.0);
        for (var i = 0; i < 24; i++)
        {
            var mid = (low + high) / 2;
            if (3 * (1 - mid) * (1 - mid) * mid * 0.32 + 3 * (1 - mid) * mid * mid * 0.08 + mid * mid * mid < time) low = mid;
            else high = mid;
        }
        return 3 * (1 - low) * low * low + low * low * low;
    }

    /// <summary>合成の部品の値を、時間をかけて変える（途中で変えたら、いまの所から）。even なら、一定の速さで進む（加速は、こま送りの絵のほうに描いてあるとき）。</summary>
    public static void Slide(CompositionObject target, string property, float to, double ms, double delay = 0, bool even = false)
    {
        var run = Tilt.Compositor.CreateScalarKeyFrameAnimation();
        run.InsertKeyFrame(1, to, even ? Tilt.Compositor.CreateLinearEasingFunction() : Ease);
        run.Duration = TimeSpan.FromMilliseconds(On ? Math.Max(1, ms) : 1);
        run.DelayTime = TimeSpan.FromMilliseconds(On ? delay : 0);
        target.StartAnimation(property, run);
    }
}
