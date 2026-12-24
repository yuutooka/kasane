using Microsoft.UI.Dispatching;
using Windows.Media.Ocr;

namespace Kasane.Panel.Services;

/// <summary>Windows に入っている OCR の言語（見分け方は、本体の src/lang.rs の ocr_tags と同じ）。</summary>
public static class OcrPacks
{
    static readonly Dictionary<string, string[]> Tags = new()
    {
        ["en"] = ["en-US", "en-GB", "en"], ["ko"] = ["ko-KR", "ko"], ["zh-Hans"] = ["zh-Hans-CN", "zh-Hans", "zh-CN"], ["zh-Hant"] = ["zh-Hant-TW", "zh-Hant", "zh-TW", "zh-Hant-HK", "zh-HK"],
    };
    static HashSet<string>? _have;

    /// <summary>その言語（source_lang の値）の OCR が入っているか（まだ調べていなければ null）。</summary>
    public static bool? Has(string source) => _have is null ? null : Tags[source].Any(_have.Contains);

    /// <summary>裏で調べて、終わったら done を UI のスレッドで呼ぶ。</summary>
    public static void Refresh(DispatcherQueue queue, Action done) => Task.Run(() =>
    {
        HashSet<string> have;
        try
        {
            have = OcrEngine.AvailableRecognizerLanguages.Select(l => l.LanguageTag).ToHashSet(StringComparer.OrdinalIgnoreCase);
        }
        catch (System.Runtime.InteropServices.COMException)
        {
            return; // 調べられないときは、入っていないとは言わない
        }
        queue.TryEnqueue(() =>
        {
            _have = have;
            done();
        });
    });
}
