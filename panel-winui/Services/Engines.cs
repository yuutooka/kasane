using System.Collections.Concurrent;
using Microsoft.UI.Dispatching;

namespace Kasane.Panel.Services;

/// <summary>翻訳エンジン 1 つ（本体での名前と、画面に出す言葉）。</summary>
public sealed record Engine(
    string Id,
    string Name,
    bool UsesInternet,
    string Speed,
    string Description,
    string Needs,
    string[] KeyVariables,
    string? Caution = null,
    string? KeyPage = null); // API キーを作る（写す）公式の頁

/// <summary>API キーなどがある所（本体は資格情報マネージャーを環境変数より先に読む: src/keys.rs）。</summary>
public enum KeySource { None, Credential, Environment }

/// <summary>画面に出す選択肢と言葉（本体の src/panel.rs・src/engine.rs と同じ名前）。</summary>
public static class Engines
{
    public static readonly Engine[] All =
    [
        new("deepl", "DeepL", true, "1 画面 約 1 秒",
            "速く、訳文の質も高い翻訳エンジンです。", "DeepL の API キー", ["DEEPL_API_KEY"],
            KeyPage: "https://www.deepl.com/en/your-account/keys"),
        new("claude", "Claude Haiku", true, "最初の訳まで 約 1 秒",
            "訳文の質が最も高い翻訳エンジンです。Claude の利用枠を使います。", "Claude Code（claude コマンド）", []),
        new("sarashina", "Sarashina（無料ベータ）", true, "1 画面 0.5〜1.5 秒",
            "速く、自然な訳文です。無料版では、送信した文章が学習に使われます。", "Sarashina の API キー", ["SARASHINA_API_KEY"],
            "個人の情報が映る画面では使わないでください。", "https://chat.sarashina.ai/dashboard/api-keys"),
        new("azure", "Azure Translator", true, "1 画面 0.2〜0.5 秒",
            "最も速い翻訳エンジンです。短い項目名は誤訳することがあります。送信した文章は保存されません。",
            "API キーとリージョン（無料枠は月 200 万文字）", ["AZURE_TRANSLATOR_KEY", "AZURE_TRANSLATOR_REGION"],
            KeyPage: "https://learn.microsoft.com/ja-jp/azure/ai-services/translator/how-to/create-translator-resource"),
        new("local", "ローカル（高速）", false, "項目 0.2 秒・文章 0.6 秒",
            "GPU と、あれば NPU も同時に使い、この PC の中だけで翻訳します。", "GPU（あれば NPU も）", []),
        new("local-light", "ローカル（最軽量・CPU）", false, "項目 0.04 秒・文章 0.4 秒",
            "CPU だけで、この PC の中で翻訳します。最も軽くて速い代わりに、訳文の質は少し下がります。",
            "CPU のみ（GPU・NPU は使わない。メモリ 約 400 MB）", []),
        new("local-npu", "ローカル（NPU のみ）", false, "項目 0.2 秒・文章 1.5〜3 秒",
            "GPU を使わずに、この PC の中だけで翻訳します。ゲーム中に向いています。", "NPU（AMD Ryzen AI の XDNA2）", []),
        new("local-quality", "ローカル（高品質）", false, "下訳をすぐ表示・あとで置き換え",
            "GPU の大きなモデルで翻訳します。NPU があれば、先に下訳を表示します。", "GPU（メモリ 約 9 GB）", []),
    ];

    public static string Label(string id) => All.FirstOrDefault(e => e.Id == id)?.Name ?? id;

    static readonly ConcurrentDictionary<string, KeySource> _found = new();

    /// <summary>API キーなどがあるか（裏で確かめた物。まだ確かめていなければ null）。</summary>
    public static bool? Present(string name) => Where(name) is { } s ? s != KeySource.None : null;

    /// <summary>API キーなどを本体が読む所（裏で確かめた物。まだ確かめていなければ null）。</summary>
    public static KeySource? Where(string name) => _found.TryGetValue(name, out var s) ? s : null;

    /// <summary>
    /// API キーなどの有無を、裏のスレッドで確かめ直す（資格情報マネージャーと、レジストリにあるユーザーとこの PC の
    /// 環境変数を読むので、UI のスレッドでは読まない）。終わったら done を UI のスレッドで呼ぶ。
    /// </summary>
    public static void RefreshVariables(DispatcherQueue queue, Action done) => Task.Run(() =>
    {
        foreach (var name in All.SelectMany(e => e.KeyVariables).Distinct()) _found[name] = Find(name);
        queue.TryEnqueue(() => done());
    });

    /// <summary>本体と同じ順（資格情報マネージャー、無ければ環境変数）で、ある所を確かめる（値は見ない）。裏のスレッドで呼ぶ。</summary>
    public static KeySource Find(string name) =>
        Credentials.Exists(name) ? KeySource.Credential
        : HasVariable(name) ? KeySource.Environment
        : KeySource.None;

    /// <summary>API キーなどが、この PC のユーザー設定かこのパネルの環境にあるか（値は見せない）。裏のスレッドで呼ぶ。</summary>
    public static bool HasVariable(string name) =>
        !string.IsNullOrEmpty(Environment.GetEnvironmentVariable(name))
        || !string.IsNullOrEmpty(Environment.GetEnvironmentVariable(name, EnvironmentVariableTarget.User))
        || !string.IsNullOrEmpty(Environment.GetEnvironmentVariable(name, EnvironmentVariableTarget.Machine));

    /// <summary>表示モード（settings.json の mode / modes）。</summary>
    public static readonly (string Id, string Label)[] Modes =
    [
        ("replace", "翻訳を表示（ポイントで原文）"),
        ("always", "常に翻訳"),
        ("hover", "ポイントしたときだけ翻訳"),
        ("off", "原文のみ"),
    ];
}
