using System.Text.Json.Nodes;
using Kasane.Panel.Controls;
using Kasane.Panel.Services;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Windows.Foundation;
using Lane = Kasane.Panel.Controls.World.Lane;

namespace Kasane.Panel.Pages;

/// <summary>試作の窓の、段ごとに選べる物と、その言葉。</summary>
public sealed partial class StagePage
{
    /// <summary>試験のときと、触ってみる用の写し（KASANE_TRY）では、本物の kasane の起動・停止も、API キーの書き込みもしない（見た目だけ変える）。</summary>
    static readonly bool Trial = Environment.GetEnvironmentVariable("KASANE_TRY") is not null
        || Environment.GetEnvironmentVariable("KASANE_TEST_AT") is not null && Environment.GetEnvironmentVariable("KASANE_TEST_REAL") is null; // KASANE_TEST_REAL は、別の置き場所（KASANE_HOME）の本物で、起動と停止を確かめるときだけ

    static readonly Dictionary<Scene, Lane> LaneOf = new() { [Scene.Screen] = Lane.Screen, [Scene.Read] = Lane.Read, [Scene.Turn] = Lane.Turn, [Scene.Ground] = Lane.Ground, [Scene.Text] = Lane.Text };
    static Scene SceneOf(Lane lane) => LaneOf.First(p => p.Value == lane).Key;

    // ---- 言葉: 絵に語らせて、できるだけ減らす。どれも、それだけ見て何のことか分かる短い名前にし（続けて読まないと通じない言い方はしない）、指したときだけ出す ----

    /// <summary>段の名前。</summary>
    static string What(Lane lane) => lane switch { Lane.Screen => "画面", Lane.Read => "文字認識", Lane.Turn => "翻訳", Lane.Ground => "背景", _ => "訳文" };
    static string Told(Lane lane) => lane switch { Lane.Screen => "ここから字を探す", Lane.Read => "字の場所と中身を読む", Lane.Turn => "読んだ文を日本語にする", Lane.Ground => "元の字を消して塗る", _ => "同じ場所に訳を重ねる" };

    /// <summary>背景の形。</summary>
    static readonly Choice[] Shapes =
    [
        new("soft", "字形", "原文を、字の形に沿って消す", "soft"), new("rect", "矩形", "原文を、行ごとに四角く消す", "rect"),
        new("brush", "広く覆う", "原文を、まわりまで広く消す", "brush"), new("slip", "札", "原文を消して、色の板を敷く", "slip"),
    ];
    /// <summary>訳文の出し方。Rest と Pointed は、ふだんと指したときに訳文が出ているか。</summary>
    static readonly Choice[] Modes =
    [
        new("always", "いつも訳文", "指しても変わらない", null, true, true), new("replace", "指すと原文", "ふだんは訳文", null, true, false),
        new("hover", "指すと訳文", "ふだんは原文", null, false, true), new("off", "原文のまま", "訳文を重ねない", null, false, false),
    ];
    /// <summary>画面のどこを訳すか・どこに残るか。それぞれ別に、入れたり切ったりする。Id は設定の名前。</summary>
    static readonly Choice[] Screens =
    [
        new("follow", "上に開いた窓も訳す", "同じアプリが手前に開いた窓やメニューも訳す"),
        new("rub", "なぞって訳す", "文の上でマウスを 2 往復すると、その段落だけ訳す。訳していない窓でも使える"),
        new("capture", "録画にも映す", "録画・スクリーンショット・画面の共有に、訳文も入れる"),
        new("private", "何も残さない", "訳した文も記録も、この PC に残さない"),
    ];
    /// <summary>読む言語。</summary>
    static readonly Choice[] Tongues =
    [
        new("en", "英語", "いちばんよく読める", Draw: [Sign.Door]),
        new("ko", "韓国語", "", Draw: [Sign.DoorKo]),
        new("zh-Hans", "中国語（簡体字）", "", Draw: [Sign.DoorHans]),
        new("zh-Hant", "中国語（繁体字）", "", Draw: [Sign.DoorHant]),
        new("auto", "自動", "窓ごとに、4 つの言語から見分ける", Draw: [Sign.Door, Sign.DoorKo, Sign.DoorHans, Sign.DoorHant]),
    ];
    /// <summary>翻訳エンジン。前の 4 つは文を外へ送り、後の 4 つはこの PC の中だけで訳す。説明は、どこで訳すか・速さ・質の順。</summary>
    static readonly Choice[] Turns =
    [
        new("deepl", "DeepL", "文を DeepL へ送る。1 秒ほどで訳が出る。訳の質が高い", Word: "DEEPL"),
        new("claude", "Claude Haiku", "文を Claude へ送る（利用枠を使う）。1 秒ほどで訳が出はじめる。訳の質がいちばん高い", Word: "CLAUDE"),
        new("sarashina", "Sarashina", "無料版では、送った文が学習に使われる。個人の情報が映る画面では使わない。0.5〜1.5 秒で訳が出る", Word: "SARASHINA"),
        new("azure", "Azure Translator", "文を Azure へ送る（保存はされない）。0.2〜0.5 秒で訳が出る。短い項目名は誤訳することがある", Word: "AZURE"),
        new("local", "ローカル（高速）", "NPU と GPU で、この PC の中だけで訳す。短い文は 0.2 秒、長い文は 0.6 秒", Word: "NPU+GPU"),
        new("local-light", "ローカル（最軽量）", "CPU だけで、この PC の中で訳す。短い文は 0.04 秒、長い文は 0.4 秒。訳の質は少し下がる", Word: "CPU"),
        new("local-npu", "ローカル（NPU のみ）", "NPU だけで、この PC の中で訳す。短い文は 0.2 秒、長い文は 1.5〜3 秒。GPU が空くので、ゲーム中に向く", Word: "NPU"),
        new("local-quality", "ローカル（高品質）", "NPU の下訳をすぐ出し、GPU の大きなモデルの訳に替える。どちらも、この PC の中", Word: "NPU>GPU"),
    ];
    /// <summary>1 つの文の訳が出るまでの長さ（Engines の速さの、文章のほう。高品質は、下訳とあとの訳）。</summary>
    static Route.Way WayOf(string id) => id switch
    {
        "deepl" or "claude" or "sarashina" => new(1000), "azure" => new(350), "local" => new(600), "local-light" => new(400), "local-npu" => new(2200), _ => new(600, 3000),
    };

    /// <summary>まだ試験中の物の、名前の横に付ける言葉。</summary>
    const string Early = "まだ不安定";

    static string Named(Choice[] all, string id) => (all.FirstOrDefault(c => c.Id == id) ?? all[0]).Name;

    // ---- 場面を作る ----

    Zones ChoicesOf(Scene scene)
    {
        if (_choices.TryGetValue(scene, out var choices))
        {
            if (choices != _stale) return choices;
            Shed(scene, choices);
        }
        var key = scene switch { Scene.Ground => "shape", Scene.Text => "mode", Scene.Read => "source_lang", _ => "engine" };
        choices = scene switch
        {
            Scene.Screen => new Zones(_set, _cells, Screens, Board.Fours, many: true, make: (choice, i) => choice.Id switch { "follow" => new Follow(_set, i), "rub" => new Rub(_set, i), "capture" => new Capture(_set, i), _ => new Private(_set, i) }) { Now = id => (id == "rub" ? Early : null, null) }, // 入れてあるかは、色と印で分かる
            Scene.Ground => new Zones(_set, _cells, Shapes) { SelectionOnly = true },
            Scene.Text => new Zones(_set, _cells, Modes) { Quiet = true },
            Scene.Read => new Zones(_set, _cells, Tongues, Board.Columns, make: (choice, _) => new Speech(_set, choice.Id == "auto" ? ["en", "ko", "zh-Hans", "zh-Hant"] : [choice.Id])) { Now = TongueNow },
            _ => new Zones(_set, _cells, Turns, Board.Route, way: WayOf) { Now = EngineNow, Locked = Locked, Key = id => LocalEngines.Lacking(id) ? "のモデルを入れる" : Locked(id) == true ? "の API キーを入れる" : "の API キーを替える" },
        };
        if (scene == Scene.Turn)
        {
            choices.Wanted += (id, spot) =>
            {
                if (!LocalEngines.Lacking(id))
                {
                    if (Engines.All.First(e => e.Id == id) is { KeyVariables.Length: > 0 } engine) Keys.Show(engine, spot, Have);
                    else choices.Release(false); // 開いている間に、モデルが入った
                    return;
                }
                // モデルは、前のパネルの「翻訳エンジン」で落とす（容量・配布元・ライセンスを見てから）
                choices.Release(false);
                if (LocalEngines.Of(id) == ModelState.Missing) Lacked?.Invoke(id);
            };
            choices.Moved += spot => Keys.Lay(spot);
        }
        choices.Picked += id => Live.Set(key, scene == Scene.Read ? ReadLanguages.Now.With(id).Text : id); // サブの言語は残す
        choices.Toggled += (id, on) => Live.Set(id, on);
        choices.Closed += () => Go(Scene.Inside);
        choices.Named += Part; // 指した物の名前が出たら、はじめての説明は引っ込める
        _choices[scene] = choices;
        _stage.Children.Insert(_stage.Children.IndexOf(_note), choices);
        Say();
        return choices;
    }

    /// <summary>API キー・Windows の OCR の有無を、場面を開くたびに確かめ直す（窓を開いたまま、外で足した・消したときのため）。</summary>
    void Check(Scene scene, Zones choices)
    {
        if (scene == Scene.Turn)
        {
            Engines.RefreshVariables(DispatcherQueue, () => { choices.Remark(); Say(); });
            LocalEngines.Refresh(DispatcherQueue);
        }
        if (scene == Scene.Read) OcrPacks.Refresh(DispatcherQueue, choices.Remark);
    }

    /// <summary>その言語が、いま読めるか・訳せるか。</summary>
    static (string? State, string? Told) TongueNow(string id)
    {
        if (id != "en" && Live.Str(Live.Settings, "engine", "deepl") == "local-light") return ("英語だけ", "いまの翻訳（ローカル・最軽量）は、英語しか訳せない");
        if (id == "auto") return (new[] { "ko", "zh-Hans", "zh-Hant" }.All(one => OcrPacks.Has(one) == false) ? "英語だけ" : Early, null);
        return OcrPacks.Has(id) == false ? ("OCR が要る", "Windows に、この言語の OCR が入っていない。入れるには、管理者の許可が要る") : (id == "en" ? null : Early, null);
    }

    // ---- 翻訳エンジンの API キー ----

    /// <summary>この窓で入れた物の名前（書いたあと、有無を確かめ直すまでの間も、ある物として扱う）。</summary>
    static readonly HashSet<string> Given = [];
    static readonly bool Bare = Environment.GetEnvironmentVariable("KASANE_STAGE_KEYS") == "none";
    KeyEntry? _keys;

    KeyEntry Keys
    {
        get
        {
            if (_keys is not null) return _keys;
            _keys = new KeyEntry { Save = Save, Get = engine => { if (Environment.GetEnvironmentVariable("KASANE_TEST_AT") is null) _ = Windows.System.Launcher.LaunchUriAsync(new Uri(engine.KeyPage!)); } };
            _keys.Opened += () => { if (_choices.TryGetValue(Scene.Turn, out var turns)) turns.Unlock(); };
            _keys.Closed += opened =>
            {
                if (!_choices.TryGetValue(Scene.Turn, out var choices)) return;
                choices.Release(opened);
                if (_scene == Scene.Turn) choices.Enter(FocusState.Pointer);
            };
            _stage.Children.Insert(_stage.Children.IndexOf(_note), _keys);
            _keys.UpdateLayout();
            return _keys;
        }
    }

    static bool Have(string name) => Given.Contains(name) || !Bare && Engines.Present(name) != false; // まだ確かめていない間は、ある物として見せる
    /// <summary>足りない物があるか（要らない物なら null）: API キーか、ローカルのモデル。</summary>
    static bool? Locked(string id) => LocalEngines.Lacking(id) ? true : Engines.All.FirstOrDefault(e => e.Id == id)?.KeyVariables is { Length: > 0 } names ? names.Any(name => !Have(name)) : null;

    async Task<string?> Save(Engine engine, IReadOnlyList<(string Name, string Value)> given)
    {
        try
        {
            if (!Trial) await Task.Run(() => { foreach (var (name, value) in given) Credentials.Write(name, value); });
        }
        catch (System.ComponentModel.Win32Exception e)
        {
            return e.Message; // 値は出さない。理由だけ
        }
        // 錠が開くのは、点が届いてから（Zones.Release）
        Given.UnionWith(given.Select(g => g.Name));
        Engines.RefreshVariables(DispatcherQueue, () => { if (!Trial) Given.Clear(); }); // 確かめ直したら、あとは本当の有無で見せる
        // 入れたエンジンを使う。同じエンジンのままでも、本体に作り直させる（前の鍵・鍵の無い状態のままにしない）
        Live.Set("engine", engine.Id);
        if (Trial) Obey(engine.Id, true);
        else Live.Send("reload_engine");
        return null;
    }

    /// <summary>何が足りないか（Locked のとき）。</summary>
    static string Want(string id) => LocalEngines.Lacking(id) ? "モデルが要る" : "API キーが要る";

    /// <summary>前に見た、使えないローカルのエンジン。</summary>
    string _lacking = "";

    /// <summary>ローカルのモデルの有無が変わったときだけ、合わせ直す（落としている間の進みは、ここには出さない）。</summary>
    void Modelled()
    {
        var now = string.Join(' ', Engines.All.Select(e => e.Id).Where(LocalEngines.Lacking));
        if (now == _lacking) return;
        _lacking = now;
        if (_choices.TryGetValue(Scene.Turn, out var turns)) turns.Remark();
        Say();
    }

    /// <summary>モデルの入っていないエンジンが選ばれた（前のパネルで、入れる所を開いてもらう）。</summary>
    public event Action<string>? Lacked;

    /// <summary>翻訳エンジンの、いまの様子。</summary>
    (string? State, string? Told) EngineNow(string id)
    {
        if (LocalEngines.Of(id) == ModelState.Unsupported) return ("この PC では使えない", "AMD Ryzen AI の NPU（XDNA2）が要る");
        if (Locked(id) == true) return (Want(id), LocalEngines.Lacking(id) ? "押すと、入れる所を開く" : null);
        if (Live.Str(Live.Settings, "engine", "deepl") != id || Status is not { } status) return (null, null);
        if (Live.Str(status, "loading", "") == id) return ("読み込み中", null);
        if (Live.Str(status, "state", "") == "error") return ("使えない", Short(Live.Str(status, "message", "")));
        return (Live.Str(status, "engine", "") == id ? "使用中" : "切り替え待ち", null);
    }

    /// <summary>本体の知らせを、短い 2 行までに折る。</summary>
    static string? Short(string text)
    {
        const int wide = 30;
        text = text.Replace('\n', ' ').Replace('。', ' ').Trim();
        return text.Length == 0 ? null : text.Length <= wide ? text : text[..wide] + "。" + (text.Length <= wide * 2 ? text[wide..] : text[wide..(wide * 2 - 1)] + "…");
    }

    // ---- いまの設定と状態 ----

    void Say()
    {
        if (Trial) Obey(Live.Str(Live.Settings, "engine", "deepl"));
        var windows = Covered.Length;
        var before = _pointed is { } on ? _values.GetValueOrDefault(on) : null;
        var begun = Running && _ran == false && _scene == Scene.Home;
        // 動き出した: 「RUN」の点が文に入り、文から色が流れ出す。起動の印は、色がそこへ届いたときに四角になりきる
        if (begun && _cue.Kind == Cue.Kinds.Run) _world.Drink([.. _cue.Dots.Select(p => new Point(p.X + _cue.Margin.Left, p.Y + _cue.Margin.Top))]);
        if (!Running) _forming = false;
        else if (begun && Motion.On && Herald) _forming = true;
        _power.Show(Running || Starting, Starting || Stopping || _forming);
        _power.Name(Starting ? "kasane を起動しています" : Stopping ? "kasane を終了しています" : Running ? "kasane を停止" : "kasane を起動");
        // 停止を頼んでも、本当に終わるまでは、絵は動いているまま（少しずつ引きながら待つ）
        _world.Power(Running || Stopping && _world.Lit, Spoken);
        _world.Yield(Stopping);
        _world.Strain((Starting || Stopping) && _scene == Scene.Home);
        Count(windows);
        _world.Wake(Starting);
        Linger();
        // 色が下まで届いてから、次にすることを出す
        if (begun)
        {
            var turn = ++_fills;
            _filling = true;
            var (wide, tall) = (_stage.ActualWidth, _stage.ActualHeight);
            Motion.After(Math.Max(300, Herald ? _world.Arrive(new Point(wide / 2, tall - Foot / 2)) + 120 : 1150), () =>
            {
                if (turn != _fills) return;
                _filling = false;
                Guide();
            });
            if (_forming)
                Motion.After(_world.Arrive(new Point(Edge + DotMark.Side / 2, tall - Foot / 2)), () =>
                {
                    if (turn != _fills || !_forming) return;
                    _forming = false;
                    _power.Show(true);
                });
        }
        _ran = Running;
        Guide();
        var picked = Live.Str(Live.Settings, "engine", "deepl");
        var mode = Live.Str(Live.Settings, "mode", "always");
        var shape = Live.Str(Live.Settings, "shape", "rect");
        if (Shapes.All(s => s.Id != shape)) shape = "rect"; // 知らない値は、本体と同じく標準として見せる
        var light = Live.Str(Live.Settings, "slip_tone", "auto") == "light";
        var strength = (float)(Live.Settings["slip_opacity"] is JsonValue v && v.TryGetValue<double>(out var given) ? given : 0.6);
        Name(Lane.Screen, windows > 0 ? $"{windows} つの窓" : "アプリの画面");
        var tongue = ReadLanguages.Now.Main;
        Name(Lane.Read, OcrPacks.Plain(tongue) ?? Named(Tongues, tongue));
        Name(Lane.Turn, Named(Turns, Live.Str(Status, "engine", picked)));
        Name(Lane.Ground, Named(Shapes, shape));
        Name(Lane.Text, Named(Modes, mode));
        Retell(shape, light, strength);
        _world.Shape(shape, light, strength);
        foreach (var choices in _choices.Values) choices.Dress(shape, light, strength);
        foreach (var (scene, value) in new[] { (Scene.Ground, shape), (Scene.Text, mode), (Scene.Turn, picked), (Scene.Read, ReadLanguages.Now.Main) })
            if (_choices.TryGetValue(scene, out var choices)) choices.Choose(value);

        if (_choices.TryGetValue(Scene.Screen, out var screen))
            foreach (var one in Screens) screen.Set(one.Id, Live.Bool(Live.Settings, one.Id, false));

        // 指したままの間に様子が変わったら、出ている札もかき直す
        if (_choices.TryGetValue(_scene, out var open)) open.Restate();
        else if (_scene == Scene.Inside && _pointed is { } shown && before != _values[shown])
        {
            Point(null);
            Point(shown);
        }

        void Name(Lane lane, string value)
        {
            _values[lane] = value;
            AutomationProperties.SetName(_lanes[lane], $"{What(lane)}、{value}。{Telling(lane)}");
        }
    }
}
