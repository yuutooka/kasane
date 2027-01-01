using System.ComponentModel;
using System.Diagnostics;
using Microsoft.UI.Dispatching;
using Windows.Media.Ocr;

namespace Kasane.Panel.Services;

/// <summary>Windows に入っている OCR の言語（見分け方は、本体の src/lang.rs の ocr_tags と同じ）。</summary>
public static partial class OcrPacks
{
    static readonly Dictionary<string, string[]> Tags = new()
    {
        ["en"] = ["en-US", "en-GB", "en"], ["ko"] = ["ko-KR", "ko"], ["zh-Hans"] = ["zh-Hans-CN", "zh-Hans", "zh-CN"], ["zh-Hant"] = ["zh-Hant-TW", "zh-Hant", "zh-TW", "zh-Hant-HK", "zh-HK"],
        ["de"] = ["de-DE", "de"], ["fr"] = ["fr-FR", "fr-CA", "fr"], ["es"] = ["es-ES", "es-MX", "es"], ["it"] = ["it-IT", "it"], ["pt"] = ["pt-BR", "pt-PT", "pt"], ["ru"] = ["ru-RU", "ru"],
    };
    static HashSet<string>? _have;

    /// <summary>見本の絵が無く、選択肢に出していない言語の名前（設定の頁か CLI で選んだとき、「英語」と見せないため）。</summary>
    public static string? Plain(string source) => source switch
    {
        "de" => "ドイツ語", "fr" => "フランス語", "es" => "スペイン語", "it" => "イタリア語", "pt" => "ポルトガル語", "ru" => "ロシア語", _ => null,
    };

    /// <summary>その言語（source_lang の値）の OCR が入っているか（まだ調べていなければ null）。</summary>
    public static bool? Has(string source) => _have is { } have && Tags.TryGetValue(source, out var tags) ? tags.Any(have.Contains) : null;

    /// <summary>入れないと読めないか（ドイツ語などは、無くても英語の OCR で読める）。まだ調べていなければ、要るとは言わない。</summary>
    public static bool Needed(string source) =>
        Has(source) == false && (source is not ("de" or "fr" or "es" or "it" or "pt") || Has("en") == false);

    /// <summary>入っている OCR の言語。調べられなければ null。</summary>
    static Func<HashSet<string>?> _look = () =>
    {
        try
        {
            return OcrEngine.AvailableRecognizerLanguages.Select(l => l.LanguageTag).ToHashSet(StringComparer.OrdinalIgnoreCase);
        }
        catch (System.Runtime.InteropServices.COMException)
        {
            return null; // 調べられないときは、入っていないとは言わない
        }
    };

    // ---- 言語パックを入れる ----

    /// <summary>入れる言語パック（本体の src/lang.rs の capability と同じ）。</summary>
    static readonly Dictionary<string, string> Packs = new()
    {
        ["en"] = "Language.OCR~~~en-US~0.0.1.0", ["ko"] = "Language.OCR~~~ko-KR~0.0.1.0", ["zh-Hans"] = "Language.OCR~~~zh-CN~0.0.1.0",
        ["zh-Hant"] = "Language.OCR~~~zh-TW~0.0.1.0", ["de"] = "Language.OCR~~~de-DE~0.0.1.0", ["fr"] = "Language.OCR~~~fr-FR~0.0.1.0",
        ["es"] = "Language.OCR~~~es-ES~0.0.1.0", ["it"] = "Language.OCR~~~it-IT~0.0.1.0", ["pt"] = "Language.OCR~~~pt-BR~0.0.1.0",
        ["ru"] = "Language.OCR~~~ru-RU~0.0.1.0",
    };

    const int Refused = 1223; // ERROR_CANCELLED: 管理者の確認で「いいえ」
    const int NeedsRestart = 3010; // ERROR_SUCCESS_REBOOT_REQUIRED

    /// <summary>言語パックを入れて、終了コードを返す。管理者の確認は Windows が出す。</summary>
    static Func<string, Task<int>> _run = pack => Task.Run(() =>
    {
        var system = Environment.SystemDirectory;
        try
        {
            using var dism = Process.Start(new ProcessStartInfo(Path.Combine(system, "dism.exe"),
                $"/Online /Add-Capability /CapabilityName:{pack} /NoRestart /Quiet")
            {
                UseShellExecute = true, Verb = "runas", WindowStyle = ProcessWindowStyle.Hidden, WorkingDirectory = system,
            });
            if (dism is null) return -1;
            dism.WaitForExit();
            return dism.ExitCode;
        }
        catch (Win32Exception e)
        {
            return e.NativeErrorCode;
        }
    });

    /// <summary>言語パックを入れる。使えるようになったか、ならなければその理由（やめたときは空）。</summary>
    public static async Task<(bool Done, string Told)> Install(string source)
    {
        var code = await _run(Packs[source]);
        if (code == Refused) return (false, "");
        if (code is not (0 or NeedsRestart))
            return (false, $"インストールできませんでした（0x{code:X8}）。Windows の設定からも追加できます。");
        _have = await Task.Run(_look) ?? _have;
        if (Has(source) == true) return (true, "");
        return (false, code == NeedsRestart
            ? "言語パックをインストールしました。Windows を再起動すると使えます。"
            : "言語パックをインストールしました。パネルを開き直すと使えます。");
    }

    /// <summary>裏で調べて、終わったら done を UI のスレッドで呼ぶ。</summary>
    public static void Refresh(DispatcherQueue queue, Action done) => Task.Run(() =>
    {
        if (_look() is not { } have) return;
        queue.TryEnqueue(() =>
        {
            _have = have;
            done();
        });
    });
}
