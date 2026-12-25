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
/// 訳している窓がまだ無い間は、下の真ん中に訳しはじめるキー（CTRL・ALT・T）を出し、はじめの 1 度だけ、矢印とキーの動きで始め方を見せる。
/// 窓を訳しはじめると、キーは訳している窓の印に替わり、文は本物と同じ出し方（指すと原文、など）になる。訳している窓が無い間も、文を指すと、その場で訳になる。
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
    string Telling(Lane lane) => lane == Lane.Screen && Covered.Length > 0 ? Titles : Told(lane);

    /// <summary>訳している窓の名前を、3 つまで。</summary>
    string Titles => Covered is var names ? string.Join('。', names.Take(3).Select(n => n.Replace('。', ' ') is var one && one.Length > 26 ? one[..25] + "…" : one)) + (names.Length > 3 ? $"。ほか {names.Length - 3} つ" : "") : "";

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
        else Tip(_powerTip, near, Running ? "停止" : "起動", false);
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
            else Motion.After(900, () => { if (turn == _lingers && _scene == Scene.Home) PowerTip(true); }, true);
        }
        else if (_power.IsNear) PowerTip(true);
        else if (_powerTip.Shown) Motion.After(Math.Max(1, 700 - (Environment.TickCount64 - _lingered)), () => { if (turn == _lingers && !_power.IsNear) PowerTip(false); }, true);
    }

    // ---- 題名の横の、動いているかの印 ----

    /// <summary>いちばん手前のほかの場面で、題名の横に出す（いちばん手前では、下の真ん中に同じことが出ている）。置くのは窓の側。</summary>
    public Badge Badge { get; } = new();
    readonly Pop _badgeTip = new();
    /// <summary>これまでに訳した文の数（本体が覚えた文の数。増えたら、新しい文を訳した）。</summary>
    int _count = -1;

    /// <summary>動いている（動き出すのを待っている間も）か・止まっているかが変わった。</summary>
    public event Action<bool>? Woken;
    bool? _woken;

    void Count(int windows)
    {
        if (_woken != (Running || Starting)) Woken?.Invoke((_woken = Running || Starting).Value);
        var now = (int)(Live.Num(Status?["tm"]) ?? -1);
        var fresh = windows > 0 && _count >= 0 && now > _count;
        _count = now;
        Badge.Set(!Running ? Starting ? Badge.Kinds.Wait : Badge.Kinds.Off : Live.Str(Status, "state", "") == "error" ? Badge.Kinds.Trouble : Live.Str(Status, "loading", "").Length > 0 ? Badge.Kinds.Wait : windows > 0 ? Badge.Kinds.Work : Badge.Kinds.Idle, windows);
        var (name, value, told) = BadgeWords();
        Badge.Name(string.Join("。", new[] { name, value, told }.Where(t => !string.IsNullOrEmpty(t))));
        if (_badgeTip.Shown && (name, value, told) != _badgeSaid)
        {
            _badgeTip.Hide(false);
            BadgeTip(true);
        }
        _world.Work(windows > 0, now);
        if (_choices.TryGetValue(Scene.Turn, out var turns)) turns.Busy = windows > 0;
        if (fresh)
        {
            Badge.Beat();
            _cue.Beat();
        }
        if (Trial) Pace();
    }

    /// <summary>試しの間、窓を訳していることにしたら、ときどき新しい文を訳したことにする。</summary>
    async void Pace()
    {
        if (_pacing || Covered.Length == 0) return;
        _pacing = true;
        while (Covered.Length > 0 && _pretend is { } now)
        {
            await Motion.Wait(4600 + Random.Shared.Next(3600), true);
            if (_pretend != now) continue;
            now["tm"] = (int)(Live.Num(now["tm"]) ?? 0) + 1;
            Say();
        }
        _pacing = false;
    }

    bool _pacing;
    (string, string?, string?) _badgeSaid;

    (string Name, string? Value, string? Told) BadgeWords()
    {
        var engine = Live.Str(Live.Settings, "engine", "deepl");
        if (Doing is { } doing) return (doing, null, null);
        if (!Running) return ("いまは止まっている", null, "押すと、起動する");
        if (Live.Str(Status, "state", "") == "error") return (Named(Turns, engine), Locked(engine) == true ? "API キーが要る" : "使えない", Short(Live.Str(Status, "message", "")));
        if (Live.Str(Status, "loading", "") is { Length: > 0 } loading) return (Named(Turns, loading), "読み込み中", null);
        return Covered.Length > 0 ? ($"{Covered.Length} つの窓を翻訳中", null, Titles) : ("訳す窓を待っている", null, "訳したい窓の上で、Ctrl+Alt+T を押す");
    }

    /// <summary>題名の帯の中の、印の右どなりに出す。帯に収まらない窓では、その下に。brief なら、帯に収まるときだけ、短い間だけ出す。</summary>
    void BadgeTip(bool near, bool brief = false)
    {
        if (!near || _folding || _scene == Scene.Home)
        {
            _badgeTip.Hide();
            return;
        }
        var (name, value, told) = _badgeSaid = BadgeWords();
        _badgeTip.Set(name, value, told, big: 18, beside: true);
        var (x, room) = (Badge.Margin.Left + Badge.Width + 2, _stage.ActualWidth - 150); // 右は、最小化・最大化・閉じるの並び
        var (inside, whole) = (x + _badgeTip.Tab.Width <= room, x + _badgeTip.Width <= room);
        if (brief && !inside) return;
        if (!whole) _badgeTip.Set(name, value, told, big: 18);
        _badgeTip.Move(inside ? Snap(x, (NeoWindow.BarHeight - _badgeTip.Tab.Height) / 2) : Snap(Math.Clamp(x, 14, Math.Max(14, _stage.ActualWidth - _badgeTip.Width - 14)), NeoWindow.BarHeight), false);
        _badgeTip.Show([new(-24, 10), new(-18, 14), new(-12, 10)], 60, -9);
        if (!brief) Motion.After(420, () => { if (Badge.IsNear) _badgeTip.Tell(); });
        else Motion.After(2800, () => { if (!Badge.IsNear) _badgeTip.Hide(); }, true);
    }

    // ---- はじめて入った場面で、1 度だけ出す短い説明 ----

    readonly Pop[] _notes = [new(), new()];
    /// <summary>もう見せた場面。試しの間は、開くたびに見せる。</summary>
    readonly HashSet<string> _met = Trial ? [] : [.. Prefs.Met];
    int _meeting;

    static string? About(Scene scene) => scene switch
    {
        Scene.Screen => "どこを訳すか・どこに残すかを決める。いくつでも入れられる", Scene.Read => "読む言語を選ぶ", Scene.Ground => "原文の消し方を選ぶ", Scene.Text => "訳文を、いつ見せるかを選ぶ", _ => null,
    };

    /// <summary>その場面をはじめて開いたら、題名の横に、何を選ぶ所かを少しの間だけ出す。翻訳の場面では、上と下の並びの違いを、それぞれの並びのそばに。出したら true。</summary>
    bool Meet(Scene scene)
    {
        Part();
        if (!LaneOf.ContainsKey(scene) || !_met.Add(scene.ToString())) return false;
        if (!Trial) Prefs.Met = [.. _met];
        var turn = _meeting;
        void After(double ms, Action then, bool whole = false) => Motion.After(ms, () => { if (turn == _meeting && !_folding) then(); }, whole);
        if (scene == Scene.Turn)
        {
            After(1100, () => Note(0, "この 4 つは、文をネットの向こうへ送って訳す", null));
            After(2700, () => Note(1, "この 4 つは、この PC の中だけで訳す", null));
        }
        else After(900, () => Note(0, About(scene)!, Badge.Margin.Left + Badge.Width + 2));
        After(9000, Part, true);
        return true;

        // beside は、題名の帯の中の場所。帯に入りきらなければ（狭い窓）、場面の中の空いた所へ
        void Note(int at, string words, double? beside)
        {
            var (note, right) = (_notes[at], _stage.ActualWidth - 14);
            note.Set("", words);
            if (note.Width > right - 14 && words.LastIndexOf('。') is >= 0 and var cut) note.Set("", words[(cut + 1)..]);
            var inside = beside is { } x && x + note.Width <= _stage.ActualWidth - 150; // 右は、最小化・最大化・閉じるの並び
            note.Move(inside ? Snap(beside!.Value, (NeoWindow.BarHeight - note.Tab.Height) / 2) : Snap(beside is null ? Math.Min(Edge, Math.Max(14, right - note.Width)) : Math.Max(14, right - note.Width), _choices[scene].Spare(note.Tab.Height, at == 1)), false);
            note.Show(null, 0, at == 0 ? -9 : 9);
        }
    }

    /// <summary>説明を引っ込める。</summary>
    void Part()
    {
        _meeting++;
        foreach (var note in _notes) note.Hide();
    }

    // ---- 次にすること ----

    void Begin()
    {
        Badge.Near += near => BadgeTip(near);
        Badge.Click += (_, _) => { if (!Running) Toggle(); }; // 止めるのは、いちばん手前の印だけ（訳している途中で、うっかり止めないように）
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
        else if (!Running) { } // 消えていく間は、前の物のまま
        else if (Live.Str(Status, "state", "") == "error") _cue.Set(Cue.Kinds.Trouble, Word(engine), Locked(engine) == true, room);
        else if (loading.Length > 0) _cue.Set(Cue.Kinds.Wait, Word(loading), wide: room);
        else if (Covered.Length > 0) _cue.Set(Cue.Kinds.Windows, Covered.Length.ToString());
        else _cue.Set(Cue.Kinds.Keys, wide: room);
        var on = _scene == Scene.Home && !_folding && !_filling && (Failed is not null || Running);
        var (name, value, told) = CueWords();
        _cue.Name(string.Join("。", new[] { name, value, told }.Where(t => !string.IsNullOrEmpty(t))));
        Seat();
        if (_cueTip.Shown && (name, value, told) != _cueSaid)
        {
            _cueTip.Hide(false);
            if (on) CueTip(true);
        }
        _cue.Show(on, !_folding);
        // はじめて窓を訳せた: この窓はもう閉じてよいと、1 度だけ知らせる。次からは、キーだけを出しておく（見本は、押せば見られる）
        if (on && _cue.Kind == Cue.Kinds.Windows && !_learned)
        {
            _learned = true;
            if (!Trial) Prefs.Learned = true;
            Motion.After(900, () =>
            {
                if (_scene != Scene.Home || _cue.Kind != Cue.Kinds.Windows || _cue.IsNear) return;
                _first = true;
                CueTip(true);
                Motion.After(5600, () =>
                {
                    _first = false;
                    if (!_cue.IsNear) _cueTip.Hide();
                }, true);
            });
        }
        if (!Running) _taught = false;
        if (!on || _cue.Kind != Cue.Kinds.Keys) Teach(false);
        else if (!_taught && !_learned)
        {
            _taught = true;
            Teach(true);
        }
        Speak();
    }

    // ---- いちばん手前の文 ----

    /// <summary>文を指しているか。起動の印を指した見え方にしてあるか。</summary>
    bool _reading, _peeked;
    readonly Pop _stoppedTip = new();
    bool _warning;
    int _warningId;
    /// <summary>矢印がいま文の上にあるか。通り過ぎただけのときは、訳にしない。</summary>
    bool _onLine;
    int _overs;

    void Read(bool on)
    {
        if (!on) HideStoppedTip();
        if (_onLine == on) return;
        _onLine = on;
        var turn = ++_overs;
        if (on && _reading) { Speak(); return; }
        Motion.After(on ? 110 : 50, () =>
        {
            if (turn != _overs || _reading == on) return;
            _reading = on;
            if (on && _shown) _shown = false; // 見本で出ていた訳は、ここからは、指しているかどうかで決まる
            Speak();
        });
    }

    /// <summary>文に、いま訳が出ているはずか: 窓を訳している間は、訳文の出し方の設定どおり（指すと原文、など）。訳していない間は、指している間だけ。</summary>
    bool Spoken => Covered.Length == 0 ? _reading || _shown : Live.Str(Live.Settings, "mode", "replace") switch { "always" => true, "hover" => _reading, "off" => false, _ => !_reading };

    void PlaceStoppedTip()
    {
        static double Fit(double p, double size, double room) =>
            Math.Clamp(p - size / 2, 0, Math.Max(0, room - size));
        var centre = _world.LineCentre;
        _stoppedTip.Move(Snap(Fit(centre.X, _stoppedTip.Width, _stage.ActualWidth),
            Fit(centre.Y, _stoppedTip.Height, _stage.ActualHeight)), false);
    }

    void HideStoppedTip()
    {
        if (!_warning) return;
        _warning = false;
        _warningId++;
        _stoppedTip.Hide();
        _world.PreviewStopped(false);
    }

    bool StoppedLine => _scene == Scene.Home && _onLine && !_folding && !_power.IsNear
        && !Running && Doing is null && Failed is null;

    void ShowStoppedTip(bool clicked)
    {
        if (!_warning)
        {
            _warning = true;
            var id = ++_warningId;
            _world.PreviewStopped(true);
            Motion.After(310, () =>
            {
                if (id != _warningId || !StoppedLine) return;
                _stoppedTip.Set("", "kasane停止中...", big: 20);
                PlaceStoppedTip();
                _stoppedTip.Show(rise: 0);
            });
        }
        _world.NudgeOriginal(clicked);
    }

    void ClickHome()
    {
        if (StoppedLine && _look.FocusState != FocusState.Keyboard)
        {
            _reading = true;
            ShowStoppedTip(true);
            return;
        }
        Go(Scene.Inside);
    }

    /// <summary>停止中は原文を薄くし、その中央に知らせを重ねる。</summary>
    void Speak()
    {
        var peek = _scene == Scene.Home && Running && _power.IsNear;
        if (peek != _peeked) _world.Peek(_peeked = peek);
        if (!StoppedLine || !_reading) HideStoppedTip();
        else if (!_warning) ShowStoppedTip(false);
        _world.Speak(Running && Spoken);
    }

    /// <summary>窓を訳せたことがあるか。この窓は閉じてよいと、いま知らせているか。</summary>
    bool _learned = !Trial && Prefs.Learned, _first;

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
        Cue.Kinds.Windows => ($"{Covered.Length} つの窓を翻訳中", null, _first ? "この窓は、閉じておいてよい" : string.Join("、", Covered) is var all && all.Length > 24 ? all[..23] + "…" : all), // 上の文にかぶらないように、1 行だけ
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
        Motion.After(9000, () => { if (!_cue.IsNear) _cueTip.Hide(); }, true);
    }

    /// <summary>押した: キーなら、見本の動きをすぐにやり直す。訳している窓なら、どこを訳すかを選ぶ場面へ。翻訳エンジンなら、選ぶ場面へ。起動できなかったときは、記録を開く。</summary>
    void Answer()
    {
        switch (_cue.Kind)
        {
            case Cue.Kinds.Keys:
                Teach(false);
                Teach(true, true);
                break;
            case Cue.Kinds.Windows:
                Go(Scene.Screen);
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
    /// <summary>見本の中で、いま訳が出ているか。矢印を出しているか。動かしてから、もう見せたか。</summary>
    bool _shown, _handed, _taught;

    /// <summary>
    /// 矢印が文の上へ来て、キーが順に押されると、訳が出る。もう一度押されると、原文に戻る。これを 1 度だけ見せる（もう一度は、キーを押すと見られる）。
    /// 窓が手前に無い間と、本当にキーを押している間は待つ。
    /// </summary>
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
                await Motion.Wait(400, true);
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
            if (!Gone()) Teach(false);
            return;
        }
    }

    /// <summary>本物の矢印が来て、しばらくいる: 見本はやめる。出ている訳は、読めるように少し残してから、原文に戻す。</summary>
    void Yield()
    {
        if (_lesson % 2 == 0) return;
        var shown = _shown;
        Teach(false);
        if (!shown) return;
        _shown = true;
        var turn = _lesson;
        Motion.After(1500, () =>
        {
            if (turn != _lesson || !_shown) return;
            _shown = false;
            Speak();
        }, true);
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
            await Motion.Wait(30, true);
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
        if (over) Motion.After(420, () => { if (_over) Yield(); }); // 通り過ぎるだけなら、続ける
    }
}
