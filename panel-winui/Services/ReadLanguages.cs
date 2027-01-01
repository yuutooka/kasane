namespace Kasane.Panel.Services;

/// <summary>
/// 読む言語の設定（source_lang）を、メインの言語とサブの言語に分けた物。「en+ko+zh-Hans」の書き方と、一緒に選べる組は、
/// 本体の src/lang.rs（SourceLang::parse・Source::can_join）と同じ。
/// </summary>
public sealed partial record ReadLanguages(string Main, string[] Subs)
{
    /// <summary>メインに選べる値（本体の lang::TABLE と同じ並びと、窓ごとに選ぶ auto）。</summary>
    public static readonly string[] Mains = ["en", "ko", "zh-Hans", "zh-Hant", "de", "fr", "es", "it", "pt", "ru", "auto"];

    static readonly string[] CanBeSub = ["ko", "zh-Hans", "zh-Hant"];

    /// <summary>設定の値を読む。本体が読めない値は、本体と同じく英語。</summary>
    public static ReadLanguages Of(string value)
    {
        var parts = value.Split('+');
        if (!Mains.Contains(parts[0])) return new("en", []);
        var made = new ReadLanguages(parts[0], []);
        foreach (var sub in parts.Skip(1))
        {
            if (!made.CanAdd.Contains(sub)) return new("en", []);
            made = made.Add(sub);
        }
        return made;
    }

    /// <summary>いまの設定。</summary>
    public static ReadLanguages Now => Of(Live.Str(Live.Settings, "source_lang", "en"));

    public string Text => string.Join('+', Subs.Prepend(Main));

    /// <summary>いまサブに足せる言語: 字を見れば、メインとも、ほかのサブとも分けられる物だけ。</summary>
    public string[] CanAdd => Main == "auto" ? [] : [.. CanBeSub.Where(id => Subs.Prepend(Main).All(used => Chinese(used) != Chinese(id) || !CanBeSub.Contains(used)))];

    /// <summary>メインを替える。一緒に選べなくなるサブは外す。</summary>
    public ReadLanguages With(string main) => Subs.Aggregate(new ReadLanguages(main, []), (made, sub) => made.Add(sub));

    /// <summary>サブを足す（足せない言語なら、そのまま）。</summary>
    public ReadLanguages Add(string sub) => CanAdd.Contains(sub) ? this with { Subs = [.. Subs, sub] } : this;

    public ReadLanguages Without(string sub) => this with { Subs = [.. Subs.Where(id => id != sub)] };

    static bool Chinese(string id) => id.StartsWith("zh");

    public static string Name(string id) => id switch
    {
        "en" => "英語", "ko" => "韓国語", "zh-Hans" => "中国語（簡体字）", "zh-Hant" => "中国語（繁体字）",
        "de" => "ドイツ語", "fr" => "フランス語", "es" => "スペイン語", "it" => "イタリア語", "pt" => "ポルトガル語", "ru" => "ロシア語",
        "auto" => "自動（英語・韓国語・中国語）", _ => id,
    };
}
