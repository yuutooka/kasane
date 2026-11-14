using Microsoft.Win32;

namespace Kasane.Panel.Services;

/// <summary>
/// 和文の書体の選択肢（本体の settings.json の `font`。src/panel.rs）。本体は DirectWrite の書体の名前で描くので、
/// Id はその名前（"auto" は元の字から選ぶ）。この PC に入っている物だけを出す（Windows の書体の登録を見る）。
/// </summary>
public static class JapaneseFonts
{
    /// <summary>候補: DirectWrite の書体の名前と、パネルに出す名前。Windows 11 の日本語の環境に入っている物と、よく入れる物</summary>
    static readonly (string Id, string Label)[] Candidates =
    [
        ("Yu Gothic UI", "游ゴシック UI"),
        ("Yu Gothic", "游ゴシック"),
        ("Yu Mincho", "游明朝"),
        ("Meiryo", "メイリオ"),
        ("BIZ UDPGothic", "BIZ UDPゴシック"),
        ("BIZ UDPMincho", "BIZ UDP明朝"),
        ("UD Digi Kyokasho NP", "UD デジタル教科書体 NP"),
        ("MS PGothic", "ＭＳ Ｐゴシック"),
        ("MS PMincho", "ＭＳ Ｐ明朝"),
        ("Noto Sans JP", "Noto Sans JP"),
        ("Noto Serif JP", "Noto Serif JP"),
    ];

    /// <summary>
    /// 先頭は「自動」。続けて入っている候補。今の設定 `current` が候補に無い名前なら（settings.json に手で書いた物）、
    /// 最後に足す（選び直しても消えないように）。
    /// </summary>
    public static List<(string Id, string Label)> Installed(string current)
    {
        var names = Registered();
        var list = new List<(string Id, string Label)> { ("auto", "自動（元の字に合わせる）") };
        list.AddRange(Candidates.Where(c => names.Any(n => n.Contains(c.Id, StringComparison.OrdinalIgnoreCase))));
        current = current.Trim();
        if (current.Length > 0 && !current.Equals("auto", StringComparison.OrdinalIgnoreCase) && list.All(f => f.Id != current))
            list.Add((current, current));
        return list;
    }

    /// <summary>登録された書体の名前（「BIZ UDGothic &amp; BIZ UDPGothic (TrueType)」のような値の名前）。この PC 全体と、この利用者だけの物</summary>
    static List<string> Registered()
    {
        const string key = @"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Fonts";
        var names = new List<string>();
        foreach (var root in new[] { Registry.LocalMachine, Registry.CurrentUser })
        {
            try
            {
                using var k = root.OpenSubKey(key);
                if (k is not null) names.AddRange(k.GetValueNames());
            }
            catch (System.Security.SecurityException)
            {
            }
        }
        return names;
    }
}
