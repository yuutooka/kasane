using System.Numerics;
using Kasane.Panel.Services;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Automation.Peers;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Hosting;
using Windows.Foundation;

namespace Kasane.Panel.Controls;

/// <summary>
/// 翻訳エンジンの場面の、1 つの文。文の点が、選んだ（指した）エンジンのある所まで行き、訳になって戻ってくる: この PC の外なら窓の上の縁の外へ、中なら下の印の点の上へ。
/// 点が出てから訳が出るまでは、そのエンジンの本当の速さ。待っている間は本体と同じように、元の文が残っている。
/// 鍵がまだ無いエンジンでは、点は錠に当たって止まり、元の文のまま落ちてくる。
/// 少し間をおいてくり返し、窓が手前に無い間は休む。
/// </summary>
public sealed partial class Route : UserControl
{
    /// <summary>訳が出るまでの長さ（ms）。Later は、先に下訳を出すエンジンで、良い訳に置き換わるまでの長さ（無ければ 0）。</summary>
    public readonly record struct Way(double Ms, double Later = 0);

    /// <summary>原文を見せておく間、訳を見せておく間、点が片道を渡る長さの上限（ms）。</summary>
    const double Before = 560, After = 3600, Leg = 420;

    readonly StageSet _set;
    readonly Func<string, Way> _way;
    readonly Words _words;
    readonly Dust _going = new(), _coming = new();
    Vector2 _origin;
    float _zoom = 1;
    int _turn;
    string _id = "";
    IReadOnlyList<Vector2> _to = [];
    bool _held, _shut;
    /// <summary>休んでいる間に出しておくのは、訳文か。</summary>
    bool _told = true;

    /// <summary>飛ぶ点。印より上、説明の札より下に重ねる（読んでいる字の上は通らない）。</summary>
    public Grid Air { get; }

    public Route(StageSet set, Func<string, Way> way)
    {
        (_set, _way, _words) = (set, way, new Words(set) { Live = false }); // 文は点の上にあるので、地は塗らない
        (IsTabStop, IsHitTestVisible) = (false, false);
        AutomationProperties.SetAccessibilityView(this, AccessibilityView.Raw);
        var host = new Border();
        ElementCompositionPreview.SetElementChildVisual(host, _words.All);
        _words.Edge(0, 1);
        Content = host;
        Air = new Grid { IsHitTestVisible = false, Children = { _going, _coming } };
        Loaded += (_, _) => Pulse.Woke += Wake;
        Unloaded += (_, _) => Pulse.Woke -= Wake;
    }

    public void Lay(Vector2 origin, float zoom, Vector2 size)
    {
        (_origin, _zoom) = (origin, zoom);
        _words.Put(new(new Rect(0, 0, size.X, size.Y), origin, zoom), true);
    }

    public void Wear(Dress dress)
    {
        _words.Wear(dress);
        if (_turn % 2 == 0 || !Motion.On) _words.Turn(_told ? 1 : 0, _told ? 0 : 1, 1);
    }

    /// <summary>to は、行き先の点（窓の中の位置）。shut なら、そこから先へは行けない（錠の印の点）。</summary>
    public void Go(string id, IReadOnlyList<Vector2> to, double delay, bool shut = false)
    {
        if (!Motion.On)
        {
            _told = !shut;
            _words.Turn(shut ? 0 : 1, shut ? 1 : 0, 1);
            return;
        }
        (_id, _to, _held, _shut) = (id, to, false, shut);
        _turn += _turn % 2 == 0 ? 1 : 2; // 奇数の間は動いている
        Loop(_turn, delay);
    }

    /// <summary>訳文（told でなければ、元の文）が出たまま、休む。</summary>
    public void Rest(bool told = true)
    {
        (_turn, _held, _told) = (_turn + (_turn % 2 == 0 ? 2 : 1), false, told);
        _words.Turn(told ? 1 : 0, told ? 0 : 1, 140);
        foreach (var dust in new[] { _going, _coming }) dust.Fly([], 1);
    }

    /// <summary>元の文が出たまま、休む（鍵を入れている間）。</summary>
    public void Hold() => Rest(false);

    void Wake()
    {
        if (_held) Go(_id, _to, 500, _shut);
    }

    async void Loop(int turn, double delay)
    {
        bool Gone() => turn != _turn;
        foreach (var dust in new[] { _going, _coming }) dust.Fly([], 1);
        await Motion.Wait(delay);
        while (!Gone())
        {
            if (!Pulse.Awake)
            {
                _held = true;
                return;
            }
            _words.Turn(0, 1, 160);
            await Motion.Wait(Before);
            if (Gone()) return;
            if (_shut)
            {
                _words.Turn(0, 0.3f, 180);
                await Refuse(turn);
                if (Gone()) return;
                _words.Turn(0, 1, 160);
                await Motion.Wait(After * 0.6);
                if (!Motion.On) return;
                continue;
            }
            var way = _way(_id);
            _words.Turn(0, 0.3f, 180);
            await Trip(way.Ms, 380, turn);
            if (Gone()) return;
            _words.Turn(way.Later > 0 ? 0.42f : 1, 0, 150);
            if (way.Later > 0)
            {
                // 下訳を出したまま、もう一度、奥のモデルまで行って戻る
                await Motion.Wait(240);
                if (Gone()) return;
                await Trip(way.Later - way.Ms, 130, turn);
                if (Gone()) return;
                _words.Turn(1, 0, 260);
            }
            await Motion.Wait(After);
            if (!Motion.On) return;
        }
    }

    /// <summary>点が錠の印に当たって止まり（印の形に光る）、来た所へ落ちて戻る。</summary>
    async Task Refuse(int turn)
    {
        const double up = 400, stop = 260, down = 460;
        var (dice, every, size) = (new Random(turn), Math.Max(1, _set.Motes.Length / 260), Math.Clamp(_zoom * 4.2f, 2.4f, 4.6f));
        var half = new Vector2(size / 2);
        var sent = _set.Motes.Where((_, i) => i % every == 0).Select(m => (From: _origin + m.From * _zoom - half, There: _to[dice.Next(_to.Count)] - half, Light: 0.75f + 0.25f * dice.NextSingle(), Late: dice.NextSingle() * 130)).ToArray();
        _going.Fly([.. sent.Select(m => new Mote(m.From, m.There, m.Light, m.Late))], up - 130, stop, size, 1);
        await Motion.Wait(up + stop * 0.7);
        if (turn != _turn) return;
        _coming.Fly([.. sent.Select(m => new Mote(m.There, m.From, m.Light, m.Late))], down - 130, 0, size, -1);
        await Motion.Wait(down - 60);
    }

    /// <summary>点が行って、向こうで待ち、戻る。合わせて ms。count は、点のおよその数。</summary>
    async Task Trip(double ms, int count, int turn)
    {
        var (leg, dice, every) = (Math.Min(ms / 2, Leg), new Random(turn), Math.Max(1, _set.Motes.Length / count));
        var (stagger, size) = (leg * 0.36, Math.Clamp(_zoom * 4.2f, 2.4f, 4.6f));
        var (half, middle, far) = (new Vector2(size / 2), _to.Average(p => p.X), (float)_set.En.Width * _zoom);
        Vector2 At(Vector2 p) => _origin + p * _zoom - half;
        // 行き先に近い字ほど、早く動き出し、早く戻る
        float Late(Vector2 p) => (float)(stagger * (Math.Min(1, Math.Abs(p.X - middle) / far) * 0.7 + dice.NextDouble() * 0.3));
        var sent = _set.Motes.Where((_, i) => i % every == 0).Select(m => (From: At(m.From), To: At(m.To), There: _to[dice.Next(_to.Count)] - half, Light: 0.75f + 0.25f * dice.NextSingle())).ToArray();
        var back = ms - leg;
        _going.Fly([.. sent.Select(m => new Mote(m.From, m.There, m.Light, Late(m.From)))], leg - stagger, Math.Max(0, back - leg), size, 1);
        await Motion.Wait(back);
        if (turn != _turn) return;
        _coming.Fly([.. sent.Select(m => new Mote(m.There, m.To, m.Light, Late(m.To)))], leg - stagger, 0, size, -1);
        await Motion.Wait(leg - stagger * 0.4);
    }
}
