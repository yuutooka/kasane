using System.Numerics;
using System.Text.Json.Nodes;
using Kasane.Panel.Controls;
using Kasane.Panel.Services;
using Microsoft.UI.Composition;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation.Peers;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Hosting;
using Windows.Foundation;
using Lane = Kasane.Panel.Controls.World.Lane;

namespace Kasane.Panel.Pages;

/// <summary>
/// 試作の窓の、起動・停止と、そのあとの案内。押すと、まず輪郭の線だけが広がって待ち、本当に動き出したら、その線の中へ色が流れ込む。
/// 訳している窓がまだ無い間は、下の真ん中に訳しはじめるキー（CTRL・ALT・T）を出し、矢印とキーの動きで始め方を見せる。窓を訳しはじめると、キーは消えて、訳が出たままになる。
/// </summary>
public sealed partial class StagePage
{
    readonly Cue _cue = new();
    readonly Pop _cueTip = new();
    /// <summary>始め方を見せる矢印（本物の矢印と見分けが付くように、升でかく）。</summary>
    readonly Border _hand = new() { IsHitTestVisible = false };
    readonly ContainerVisual _arrow = Rub.Pointer();

    // ---- いまの様子。試しの間は、本物の kasane を動かさず、見た目だけの物を使う ----

    /// <summary>試しの間の、本体の様子（status.json と同じ形。null は止まっている）・起動を待っているか・起動できなかった理由。</summary>
    JsonObject? _pretend;
    bool _pretendStart, _pretendStop;
    string? _pretendFail;
    int _pretends;

    JsonObject? Status => Trial ? _pretend : Starter.Stopping ? null : Live.Status;
    bool Running => Status is not null;
    bool Starting => !Running && (Trial ? _pretendStart : Starter.Starting);
    /// <summary>停止を頼んで、まだ終わっていない（絵はすぐ止まった姿にして、起動の印だけが、終わるのを待つ）。</summary>
    bool Stopping => !Starting && (Trial ? _pretendStop : Starter.Stopping);
    string? Failed => Trial ? _pretendFail : Starter.Failed is { } why ? Starter.Reason ?? why : null;
    /// <summary>訳している窓の名前。</summary>
    string[] Covered => [.. (Status?["windows"] as JsonArray)?.Select(w => w?.GetValue<string>() ?? "").Where(w => w.Length > 0) ?? []];

    static JsonObject Pretend(int windows = 0, string state = "ready", string? loading = null, string message = "") => new()
    {
        ["engine"] = Live.Str(Live.Settings, "engine", "deepl"), ["state"] = state, ["loading"] = loading, ["message"] = message,
        ["windows"] = new JsonArray([.. Enumerable.Range(0, windows).Select(i => (JsonNode?)JsonValue.Create($"窓 {i + 1}"))]),
    };

    /// <summary>試しの間、選び直した翻訳エンジンを、本体の代わりに読み込む。anew なら、同じエンジンでも読み込み直す。</summary>
    void Obey(string engine, bool anew = false)
    {
        if (_pretend is not { } now || !anew && (Live.Str(now, "engine", "") == engine || Live.Str(now, "loading", "") == engine)) return;
        (now["state"], now["loading"], now["message"]) = ("loading", engine, "");
        Motion.After(1100, () =>
        {
            if (_pretend != now || Live.Str(now, "loading", "") != engine) return;
            (now["engine"], now["state"], now["loading"]) = (engine, "ready", null);
            Say();
        });
    }

    /// <summary>起動の印を押した。</summary>
    void Toggle()
    {
        _powerTip.Hide();
        if (!Trial)
        {
            if (Starter.Starting) return; // 動き出した直後までは、続けて押されても受け取らない
            if (Running) Starter.Stop();
            else Starter.Start();
            return;
        }
        if (_pretendStart || _pretendStop) return;
        (_pretendFail, _pretendStart, _pretendStop, _pretend) = (null, !Running, Running, null);
        // 試しの間は、2 回に 1 回、わざと時間をかける（起動中・終了中の見え方のため）
        var (turn, long_) = (++_pretends, _pretends % 4 is 3 or 0);
        Motion.After(double.TryParse(Environment.GetEnvironmentVariable("KASANE_STAGE_SLOW"), out var slow) ? slow : long_ ? 2900 : _pretendStart ? 700 : 350, () =>
        {
            if (turn != _pretends) return;
            var started = _pretendStart;
            (_pretendStart, _pretendStop) = (false, false);
            if (started)
            {
                _pretendFail = Environment.GetEnvironmentVariable("KASANE_STAGE_FAIL");
                _pretend = _pretendFail is null ? Pretend() : null;
            }
            Say();
        });
        Say();
    }

    /// <summary>段を指したときの短い説明。画面の段は、訳している窓があれば、その名前。</summary>
    string Telling(Lane lane) => lane == Lane.Screen && Covered is { Length: > 0 } names
        ? string.Join('。', names.Take(3).Select(n => n.Replace('。', ' ') is var one && one.Length > 26 ? one[..25] + "…" : one)) + (names.Length > 3 ? $"。ほか {names.Length - 3} つ" : "")
        : Told(lane);

    /// <summary>頼んだ起動・停止が、まだ終わっていない間の言葉。</summary>
    string? Doing => Starting ? "起動中…" : Stopping ? "終了中…" : null;
    string? _doing;
    int _lingers;
    long _lingered;

    /// <summary>起動の印の横に出す言葉: ふだんは名前。終わるのを待っている間は、小さな黒い札。</summary>
    void PowerTip(bool near)
    {
        if (Doing is { } doing)
        {
            if (near && !_powerTip.Shown) _lingered = Environment.TickCount64;
            Tip(_powerTip, near, "", false, value: doing);
        }
        else Tip(_powerTip, near, Running ? "停止" : "起動", false, Running ? "この窓を閉じても、翻訳は続く" : null);
    }

    /// <summary>起動・停止に時間がかかっているときだけ、指していなくても「起動中…」「終了中…」を出す。終わったら引っ込める（出てすぐ消えないように、少しは見せる）。</summary>
    void Linger()
    {
        if (_doing == Doing)
        {
            if (_powerTip.Shown) PowerTip(true);
            return;
        }
        _doing = Doing;
        var turn = ++_lingers;
        if (_doing is not null)
        {
            if (_powerTip.Shown) PowerTip(true);
            else Motion.After(900, () => { if (turn == _lingers && _scene == Scene.Home) PowerTip(true); });
        }
        else if (_power.IsNear) PowerTip(true);
        else if (_powerTip.Shown) Motion.After(Math.Max(1, 700 - (Environment.TickCount64 - _lingered)), () => { if (turn == _lingers && !_power.IsNear) PowerTip(false); });
    }

    // ---- 次にすること ----

    void Begin()
    {
        ElementCompositionPreview.SetElementChildVisual(_hand, _arrow);
        _arrow.Opacity = 0;
        Starter.Changed += failed =>
        {
            Say();
            if (failed) Complain();
        };
        _cue.Click += (_, _) => Answer();
        _cue.Near += CueTip;
    }

    /// <summary>下の真ん中に出す物を、いまの様子に合わせる。</summary>
    void Guide()
    {
        var engine = Live.Str(Live.Settings, "engine", "deepl");
        var loading = Live.Str(Status, "loading", "");
        string Word(string id) => Turns.FirstOrDefault(t => t.Id == id)?.Word ?? "";
        var room = Math.Max(120, _stage.ActualWidth - 2 * (Edge + DotMark.Side + 20));
        if (Failed is not null) _cue.Set(Cue.Kinds.Failed);
        else if (!Running) _cue.Set(_cue.Visibility == Visibility.Visible ? _cue.Kind : Cue.Kinds.None);
        else if (Live.Str(Status, "state", "") == "error") _cue.Set(Cue.Kinds.Trouble, Word(engine), Locked(engine) == true, room);
        else if (loading.Length > 0) _cue.Set(Cue.Kinds.Wait, Word(loading), wide: room);
        else if (Covered.Length == 0) _cue.Set(Cue.Kinds.Keys);
        var on = _scene == Scene.Home && !_folding && !_filling && (Failed is not null || Running && (Covered.Length == 0 || _cue.Kind is Cue.Kinds.Trouble or Cue.Kinds.Wait && (loading.Length > 0 || Live.Str(Status, "state", "") == "error")));
        var (name, value, told) = CueWords();
        _cue.Name(string.Join("。", new[] { name, value, told }.Where(t => !string.IsNullOrEmpty(t))));
        Seat();
        if (_cueTip.Shown && (name, value, told) != _cueSaid)
        {
            _cueTip.Hide(false);
            if (on) CueTip(true);
        }
        _cue.Show(on, !_folding);
        // 1 度でも窓を訳せた人には、キーだけを出しておく（見本は、押せば見られる）
        if (!Trial && Covered.Length > 0 && !Prefs.Learned) Prefs.Learned = true;
        if (!on || _cue.Kind != Cue.Kinds.Keys || Trial || !Prefs.Learned) Teach(on && _cue.Kind == Cue.Kinds.Keys);
        if (!_shown) _world.Speak(Running && Covered.Length > 0); // 見本の途中で終わったら、元の文に戻す
    }

    /// <summary>前に見たときに動いていたか（null は、まだ見ていない）。動き出して、色が流れ込んでいる途中か。</summary>
    bool? _ran;
    bool _filling;

    /// <summary>下の真ん中に置く。左右の印とは重ねない。</summary>
    void Seat()
    {
        var at = Snap((_stage.ActualWidth - _cue.Width) / 2, _stage.ActualHeight - (Foot + _cue.Height) / 2);
        _cue.Margin = new Thickness(Math.Max(0, at.X), Math.Max(0, at.Y), 0, 0);
        _power.Width = Math.Max(Edge + DotMark.Side + 8, _cue.IsHitTestVisible ? Math.Min(at.X - 4, _stage.ActualWidth * 0.5) : Math.Max(160, _stage.ActualWidth * 0.5)); // 左下は、広い所を押しても効く
    }

    /// <summary>指したときの言葉。</summary>
    (string Name, string? Value, string? Told) CueWords() => _cue.Kind switch
    {
        Cue.Kinds.Keys => ("カーソルの下の窓を訳す", null, "もう一度押すと、やめる"),
        Cue.Kinds.Wait => (Named(Turns, Live.Str(Status, "loading", "")), "読み込み中", null),
        Cue.Kinds.Trouble when Locked(Live.Str(Live.Settings, "engine", "deepl")) == true => (Named(Turns, Live.Str(Live.Settings, "engine", "deepl")), "API キーが要る", null),
        Cue.Kinds.Trouble => (Named(Turns, Live.Str(Live.Settings, "engine", "deepl")), "使えない", Short(Live.Str(Status, "message", ""))),
        Cue.Kinds.Failed => ("起動できない", null, Short(Failed ?? "")),
        _ => ("", null, null),
    };

    /// <summary>いま出している言葉。</summary>
    (string, string?, string?) _cueSaid;

    void CueTip(bool near)
    {
        if (!near || _folding || _scene != Scene.Home || _cue.Kind == Cue.Kinds.None)
        {
            _cueTip.Hide();
            return;
        }
        var (name, value, told) = _cueSaid = CueWords();
        // 説明は横に開く（上の文に重ねない）。窓に収まらなければ、下に
        for (var beside = told is not null; ; beside = false)
        {
            _cueTip.Set(name, value, told, big: _stage.ActualWidth < 480 ? 16 : 20, beside: beside);
            if (!beside || _cueTip.Width <= _stage.ActualWidth - 16) break;
        }
        var at = Snap((_stage.ActualWidth - _cueTip.Width) / 2, _cue.Margin.Top - _cueTip.Height + 1);
        _cueTip.Move(at, false);
        _cueTip.Show([.. _cue.Dots.Select(p => new Point(p.X + _cue.Margin.Left - at.X, p.Y + _cue.Margin.Top - at.Y))], 50);
        Motion.After(420, () => { if (_cueTip.Shown) _cueTip.Tell(); });
    }

    /// <summary>起動できなかった: 指さなくても、理由をしばらく見せる。</summary>
    void Complain()
    {
        if (_scene != Scene.Home) return;
        CueTip(true);
        (FrameworkElementAutomationPeer.FromElement(_cue) ?? FrameworkElementAutomationPeer.CreatePeerForElement(_cue))?
            .RaiseNotificationEvent(AutomationNotificationKind.ActionAborted, AutomationNotificationProcessing.ImportantMostRecent, $"起動できない。{Failed}", "start");
        Motion.After(9000, () => { if (!_cue.IsNear) _cueTip.Hide(); });
    }

    /// <summary>押した: キーなら、見本の動きをすぐにやり直す。翻訳エンジンなら、選ぶ場面へ。起動できなかったときは、記録を開く。</summary>
    void Answer()
    {
        switch (_cue.Kind)
        {
            case Cue.Kinds.Keys:
                Teach(false);
                Teach(true, true);
                break;
            case Cue.Kinds.Failed:
                if (!Trial) Launcher.Open(KasaneFiles.PathOf("kasane.log"));
                break;
            default:
                Go(Scene.Turn);
                break;
        }
    }

    // ---- 始め方を、動きで見せる ----

    /// <summary>奇数の間だけ見せている。</summary>
    int _lesson;
    /// <summary>見本の中で、いま訳が出ているか。矢印を出しているか。</summary>
    bool _shown, _handed;

    /// <summary>矢印が文の上へ来て、キーが順に押されると、訳が出る。もう一度押されると、原文に戻る。窓が手前に無い間と、本当にキーを押している間は休む。</summary>
    async void Teach(bool on, bool now = false)
    {
        if (on == (_lesson % 2 == 1)) return;
        var turn = ++_lesson;
        bool Gone() => turn != _lesson;
        if (!on)
        {
            _shown = false;
            Hand(false);
            return;
        }
        if (!Motion.On) return;
        await Motion.Wait(now ? 60 : 300);
        while (!Gone())
        {
            if (!Pulse.Awake || _feeling)
            {
                await Motion.Wait(400);
                continue;
            }
            Hand(true);
            await Motion.Wait(840);
            if (!Gone()) await _cue.Push(Gone);
            if (Gone()) return;
            _world.Speak(_shown = true);
            await Motion.Wait(3400);
            if (!Gone()) await _cue.Push(Gone);
            if (Gone()) return;
            _world.Speak(_shown = false);
            await Motion.Wait(900);
            if (Gone()) return;
            Hand(false);
            await Motion.Wait(3800);
        }
    }

    // ---- 本当に押したキー ----

    /// <summary>キーを押している間か（離すまで、押されているかを見続ける）。</summary>
    bool _feeling;

    /// <summary>CTRL か ALT が押された: 3 つとも離れるまで、押しているキーを白く見せる。試しの間は、そろったら、窓を訳しはじめた・やめたことにする。</summary>
    async void Feel(Func<(bool Ctrl, bool Alt, bool T)>? keys = null)
    {
        if (_feeling || _cue.Kind != Cue.Kinds.Keys || !_cue.IsHitTestVisible) return;
        _feeling = true;
        keys ??= () => (Down(0x11), Down(0x12), Down(0x54));
        for (var struck = false; ;)
        {
            var (ctrl, alt, t) = keys();
            _cue.Hold(ctrl, alt, t);
            if (!ctrl && !alt && !t) break;
            if (Trial && !struck && ctrl && alt && t)
            {
                struck = true;
                await Motion.Wait(140);
                _pretend = Pretend(Covered.Length > 0 ? 0 : 1);
                Say();
            }
            await Motion.Wait(30);
        }
        _feeling = false;
    }

    static bool Down(int key) => (GetAsyncKeyState(key) & 0x8000) != 0;

    [System.Runtime.InteropServices.DllImport("user32.dll")]
    static extern short GetAsyncKeyState(int key);

    /// <summary>見本の矢印が、右下から文の上へ来る・去る。本物の矢印が絵の上にある間は、見せない。</summary>
    void Hand(bool on)
    {
        _handed = on;
        var to = _world.Hand;
        var from = to + new Vector2(70, 46);
        if (on)
        {
            foreach (var name in new[] { "Offset.X", "Offset.Y" }) _arrow.StopAnimation(name);
            _arrow.Offset = new Vector3(Snap(from.X, from.Y), 0);
            to = Snap(to.X, to.Y);
            Motion.Slide(_arrow, "Offset.X", to.X, 700);
            Motion.Slide(_arrow, "Offset.Y", to.Y, 700);
        }
        Motion.Slide(_arrow, "Opacity", on && !_over ? 1 : 0, on ? 160 : 240);
    }

    /// <summary>本物の矢印が、絵の上にあるか。</summary>
    bool _over;

    void Over(bool over)
    {
        if (_over == over) return;
        _over = over;
        if (_handed) Motion.Slide(_arrow, "Opacity", over ? 0 : 1, 140);
    }
}
