using Kasane.Panel.Controls;
using Kasane.Panel.Services;
using Microsoft.UI.Xaml;
using static Kasane.Panel.Controls.World;

namespace Kasane.Panel.Pages;

/// <summary>
/// 読む言語（source_lang）を選ぶと、画面の文も、その言語の同じ文に替わる。景色と訳文は同じで、文と、その消し跡・塗る範囲だけが違う組
/// （Assets/scene/ko など。design/tools/make_sample.ps1 で、本物の kasane に通して焼く）に、場面ごと差し替える。
/// 「自動」のときは英文のまま、止まっている間だけ、文がほかの言語に順に移り変わる。指すと英文に戻ってから、いつもの動きになる。
/// </summary>
public sealed partial class StagePage
{
    static readonly string[] Heard = ["ko", "zh-Hans", "zh-Hant"];

    /// <summary>いま画面の文に使っている言語と、設定がそう言っていた値。</summary>
    string _tongue = "en", _asked = "en";
    /// <summary>差し替えている間、上に残しておく前の場面。</summary>
    (World World, StageSet Set)? _before;
    /// <summary>言語を選んだ場面そのもの。前の組で描いてあるので、閉じたら外して、次は新しい組で作る。</summary>
    Zones? _stale;
    StageSet? _worn;

    void Retell(string shape, bool light, float strength)
    {
        var asked = Live.Str(Live.Settings, "source_lang", "en");
        if (asked == _asked) return;
        _asked = asked;
        var set = _set.In(asked == "auto" ? "en" : asked);
        var tongue = set is null || asked == "auto" ? "en" : asked;
        set ??= _set.In("en")!;
        if (tongue != _tongue)
        {
            Cover();
            var (old, last) = (_world, _set);
            (_tongue, _set, _before) = (tongue, set, (old, last));
            // ほかの選ぶ場面は、次に開くときに新しい組で作り直す。いま開いている場面は、閉じるまでそのまま
            foreach (var (scene, choices) in _choices.ToArray())
                if (scene == _scene) _stale = choices;
                else Take(scene, choices);
            old.Placed -= Place;
            _world = new World(set, _cells);
            _stage.Children.Insert(_stage.Children.IndexOf(old), _world); // 読み終わるまで、前の場面の下に置く
            _world.Placed += Place;
            _world.UpdateLayout();
            _world.Shape(shape, light, strength);
            _world.Power(Running || Stopping && old.Lit, Spoken, false);
            if (LaneOf.TryGetValue(_scene, out var lane)) _world.Enter(lane, false, _scene != Scene.Turn || _world.Told);
            else if (_scene == Scene.Inside) _world.Split(true, false);
            _ = Reveal(old, set);
        }
        var others = asked == "auto" ? Heard.Select(id => _set.In(id)).OfType<StageSet>().ToArray() : [];
        if (others.Length > 0 || _world.Voices > 1) _world.Offer(others);
        if (others.Length > 0) _ = Wander();
    }

    async Task Reveal(World old, StageSet set)
    {
        await Task.WhenAny(set.Ready, Task.Delay(2500));
        if (_before?.World != old) return;
        if (_scene != Scene.Home || !Motion.On)
        {
            Cover();
            return;
        }
        // 半透明にして重ねると、場面の中の点まで透けて見えるので、左から右へ拭き取る（自動のときの移り変わりと同じ向き）
        old.Wipe(620);
        Motion.After(660, () => { if (_before?.World == old) Cover(); }, true);
    }

    /// <summary>前の場面を外す。</summary>
    void Cover()
    {
        if (_before is not { } before) return;
        _before = null;
        _stage.Children.Remove(before.World);
        before.World.Forget();
        Sweep();
        if (_stale is null) before.Set.Forget();
        else _worn = before.Set; // まだ開いている場面が使っている
    }

    void Take(Scene scene, Zones choices)
    {
        _choices.Remove(scene);
        _stage.Children.Remove(choices);
    }

    /// <summary>前の組で描いてあった場面が閉じたら、外して、絵も手放す。</summary>
    void Shed(Scene scene, Zones choices)
    {
        if (choices != _stale) return;
        _stale = null;
        Take(scene, choices);
        if (_worn is { } worn && worn != _set) worn.Forget();
        _worn = null;
        Sweep();
    }

    int _sweeps;

    /// <summary>
    /// 外した場面を、少ししてから裏で片付ける。場面の絵は画面を描く側にあって、こちらの使用量には小さくしか見えないので、放っておくとなかなか片付かない。
    /// </summary>
    void Sweep()
    {
        var turn = ++_sweeps;
        Motion.After(1500, () => { if (turn == _sweeps) GC.Collect(2, GCCollectionMode.Forced, blocking: false); }, true);
    }

    // ---- 自動: 止まっている文が、言語から言語へ移り変わる ----

    bool _wandering;

    bool Idle => _asked == "auto" && _scene == Scene.Home && !_folding && !_onLine && !Running && Doing is null && _world.Voices > 1;

    async Task Wander()
    {
        if (_wandering || !Motion.On) return;
        _wandering = true;
        while (_asked == "auto")
        {
            await Motion.Wait(3600, true);
            if (Idle && Pulse.Awake) _world.Utter((_world.Uttered + 1) % _world.Voices);
        }
        _wandering = false;
    }

    /// <summary>指した・動き出した・中を開いたときは、この場面を焼いた文（英文）に戻す。</summary>
    void Hush()
    {
        if (_world.Uttered != 0 && !Idle) _world.Utter(0, ms: 180);
    }
}
