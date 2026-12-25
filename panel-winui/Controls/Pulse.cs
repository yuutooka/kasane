using Microsoft.UI.Composition;
using Microsoft.UI.Dispatching;

namespace Kasane.Panel.Controls;

/// <summary>
/// 場面をゆっくり動かしておく時計。ひとりでに動く物は、どれもこの時計の値（S: 秒）だけから式で決まる。
/// 値を進めるのは 1 秒に Beats 回だけなので、画面を描き直すのもその回数で済み、止めれば何も計算しない。
/// 窓が手前に無い間と、Windows の省電力の間は、だんだん遅くなって止まる（急に止めない）。Windows で動きを切っていたら、初めから動かさない。
/// </summary>
public static class Pulse
{
    /// <summary>1 秒に進める回数。ゆっくりした動きなので、画面の更新より少なくて足りる。</summary>
    static readonly int Beats = int.TryParse(Environment.GetEnvironmentVariable("KASANE_STAGE_BEATS"), out var n) ? n : 24;
    static CompositionPropertySet? _at;
    static DispatcherQueueTimer? _turn;
    static long _last;
    static double _now = 11, _rate; // 動かないときにも、途中の姿に見える時刻から
    static bool _on, _saving;

    /// <summary>窓が手前にあって、動いてよいか。手前に来たら Woke が鳴る。省電力の間も、指したときに見せる動きは止めない。</summary>
    public static bool Awake => _on;
    public static event Action? Woke;
    /// <summary>時計が進むたびに（1 秒に Beats 回）。引数は、いまの時刻（At の S と同じ）。</summary>
    public static event Action<double>? Beat;
    public static double Now => _now;

    public static CompositionPropertySet At
    {
        get
        {
            if (_at is not null) return _at;
            _at = Tilt.Compositor.CreatePropertySet();
            _at.InsertScalar("S", (float)_now);
            _at.InsertScalar("Go", (float)_rate);
            return _at;
        }
    }

    public static void Run(bool on)
    {
        if (_on == on) return;
        _on = on;
        Kick();
        if (on) Woke?.Invoke();
    }

    /// <summary>省電力の間は、ひとりでに動く物を止めておく。</summary>
    public static void Save(bool on)
    {
        if (_saving == on) return;
        _saving = on;
        Kick();
    }

    /// <summary>窓を閉じた: ゆっくり止めずに、すぐ止める（続けて鳴ると、もう無い絵を動かそうとして落ちる）。</summary>
    public static void Halt()
    {
        (_on, _rate) = (false, 0);
        _turn?.Stop();
    }

    static bool Moving => _on && !_saving && Motion.On;

    static void Kick()
    {
        if (!Moving) return;
        if (_turn is null)
        {
            _turn = DispatcherQueue.GetForCurrentThread().CreateTimer();
            _turn.Interval = TimeSpan.FromMilliseconds(1000.0 / Beats);
            _turn.Tick += (_, _) => Turn();
        }
        if (!_turn.IsRunning)
        {
            _last = Environment.TickCount64;
            _turn.Start();
        }
    }

    static void Turn()
    {
        var (now, past) = (Environment.TickCount64, 0.0);
        past = Math.Min(0.1, (now - _last) / 1000.0);
        _last = now;
        _rate = Math.Clamp(_rate + (Moving ? past : -past), 0, 1);
        _now = (_now + past * _rate) % 3600;
        At.InsertScalar("S", (float)_now);
        At.InsertScalar("Go", (float)_rate); // 進む速さ（0〜1）。止まると途中の姿が残る物を、一緒に消すのに使う
        Beat?.Invoke(_now);
        if (_rate <= 0 && !Moving) _turn!.Stop();
    }
}
