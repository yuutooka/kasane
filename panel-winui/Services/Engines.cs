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
    string? Caution = null);

/// <summary>画面に出す選択肢と言葉（本体の src/panel.rs・src/engine.rs と同じ名前）。</summary>
public static class Engines
{
    public static readonly Engine[] All =
    [
        new("deepl", "DeepL", true, "1 画面 約 1 秒",
            "速く、訳文の質も高い翻訳エンジンです。", "DeepL の API キー", ["DEEPL_API_KEY"]),
        new("claude", "Claude Haiku", true, "最初の訳まで 約 1 秒",
            "訳文の質が最も高い翻訳エンジンです。Claude の利用枠を使います。", "Claude Code（claude コマンド）", []),
        new("sarashina", "Sarashina（無料ベータ）", true, "1 画面 0.5〜1.5 秒",
            "速く、自然な訳文です。無料版では、送信した文章が学習に使われます。", "Sarashina の API キー", ["SARASHINA_API_KEY"],
            "個人の情報が映る画面では使わないでください。"),
        new("azure", "Azure Translator", true, "1 画面 0.2〜0.5 秒",
            "最も速い翻訳エンジンです。短い項目名は誤訳することがあります。送信した文章は保存されません。",
            "API キーとリージョン（無料枠は月 200 万文字）", ["AZURE_TRANSLATOR_KEY", "AZURE_TRANSLATOR_REGION"]),
        new("local", "ローカル（高速）", false, "項目 0.2 秒・文章 0.6 秒",
            "NPU と GPU を同時に使い、この PC の中だけで翻訳します。", "NPU（無い場合は GPU のみ）", []),
        new("local-npu", "ローカル（NPU のみ）", false, "項目 0.2 秒・文章 1.5〜3 秒",
            "GPU を使わずに、この PC の中だけで翻訳します。ゲーム中に向いています。", "NPU", []),
        new("local-quality", "ローカル（高品質）", false, "下訳のあと置き換え",
            "NPU の下訳をすぐに表示し、GPU の大きなモデルの訳文に置き換えます。", "NPU と GPU", []),
    ];

    public static string Label(string id) => All.FirstOrDefault(e => e.Id == id)?.Name ?? id;

    /// <summary>API キーなどが、この PC のユーザー設定かこのパネルの環境にあるか（値は読まない）。</summary>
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
