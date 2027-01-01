//! 読む言語（設定 `source_lang`）と、字の書きの見分け（ハングル・漢字・かな・キリル文字）。試験的。
//!
//! kasane は英語の画面を読む作りから始まった。韓国語・中国語（簡体字・繁体字）の画面も読めるように、OCR の言語・
//! 翻訳器に渡す言語と、英語を前提にした決まり（英字の数・大文字・文の終わりの記号・語の間の空白・字の高さ）を、
//! ここで字の書きごとに分ける。英語の OCR（en-US・en-GB）はハングル・漢字を出さないので、英語の画面では、ここの
//! 決まりを足しても今までと同じに動く。
//!
//! 言語ごとに違うのは表 `TABLE` の 1 行（OCR の名前・翻訳器に渡す名前・字の体系）だけで、決まりは字の体系（`Writing`）で
//! 分ける。
//!
//! - 決めた言語（`TABLE`）: その言語の OCR で読む。ラテン文字の言語は、OCR が入っていなければ英語の OCR で読む。K2・R1
//!   （英語で学んだ NPU の行の検出と読み）は英語のときだけ使う（漢字の行を「日本語」として捨てる・ハングルや
//!   アクセント付きの語を英字に読み替えるおそれがある）
//! - 自動（`auto`）: 窓ごとに、入っている OCR（韓・中・日）で 1 回ずつ読み、ハングル・漢字・かなの数で選ぶ
//!   （`pick`）。かなが多い（日本語の画面）・どれも少ないときは英語。30 秒ごとと、窓を選び直したときに選び直す
//! - 中国語・韓国語の窓の中でも、ハングル・漢字の無い文（英語のメニュー・名前）は英語として訳す（`of_text`）

/// 読む言語。足すときは、ここと `TABLE` に 1 行ずつ（同じ順）、パネルの選択肢（`Schema.cs`・`RecognitionPage`・`OcrPacks.cs`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum Source {
    #[default]
    En,
    Ko,
    ZhHans,
    ZhHant,
    De,
    Fr,
    Es,
    It,
    Pt,
    Ru,
}

/// 言語の字の体系。行の決まり・字の大きさ・OCR の代わりが利くかは、言語ではなくこれで決まる。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Writing {
    Latin,
    Cyrillic,
    Hangul,
    Han,
}

/// 1 つの言語について、ほかの所が知りたいこと。
pub struct Row {
    pub source: Source,
    pub writing: Writing,
    /// 設定・翻訳の記録での名前（BCP 47）。Azure の `from` も同じ
    code: &'static str,
    /// 設定で受け付ける別名（小文字）
    aliases: &'static [&'static str],
    /// Windows の OCR の言語の候補（入っている物を前から使う）
    ocr: &'static [&'static str],
    /// 入れる OCR の言語パック（`Add-WindowsCapability -Online -Name …`。管理者の許可が要る）
    capability: &'static str,
    /// DeepL の `source_lang`（中国語は簡体・繁体をまとめて ZH）
    deepl: &'static str,
    /// 英語での名前（翻訳器への指示に使う）
    english_name: &'static str,
    label: &'static str,
}

#[rustfmt::skip]
const TABLE: [Row; 10] = [
    Row { source: Source::En, writing: Writing::Latin, code: "en", aliases: &["en-us", "en-gb", "english"],
          ocr: &["en-US", "en-GB", "en"], capability: "Language.OCR~~~en-US~0.0.1.0", deepl: "EN",
          english_name: "English", label: "英語" },
    Row { source: Source::Ko, writing: Writing::Hangul, code: "ko", aliases: &["ko-kr", "korean"],
          ocr: &["ko-KR", "ko"], capability: "Language.OCR~~~ko-KR~0.0.1.0", deepl: "KO",
          english_name: "Korean", label: "韓国語" },
    Row { source: Source::ZhHans, writing: Writing::Han, code: "zh-Hans", aliases: &["zh-cn", "zh-sg", "zh", "zh-hans-cn"],
          ocr: &["zh-Hans-CN", "zh-Hans", "zh-CN"], capability: "Language.OCR~~~zh-CN~0.0.1.0", deepl: "ZH",
          english_name: "Simplified Chinese", label: "中国語（簡体字）" },
    Row { source: Source::ZhHant, writing: Writing::Han, code: "zh-Hant", aliases: &["zh-tw", "zh-hk", "zh-mo", "zh-hant-tw"],
          ocr: &["zh-Hant-TW", "zh-Hant", "zh-TW", "zh-Hant-HK", "zh-HK"], capability: "Language.OCR~~~zh-TW~0.0.1.0", deepl: "ZH",
          english_name: "Traditional Chinese", label: "中国語（繁体字）" },
    Row { source: Source::De, writing: Writing::Latin, code: "de", aliases: &["de-de", "de-at", "de-ch", "german"],
          ocr: &["de-DE", "de"], capability: "Language.OCR~~~de-DE~0.0.1.0", deepl: "DE",
          english_name: "German", label: "ドイツ語" },
    Row { source: Source::Fr, writing: Writing::Latin, code: "fr", aliases: &["fr-fr", "fr-ca", "french"],
          ocr: &["fr-FR", "fr-CA", "fr"], capability: "Language.OCR~~~fr-FR~0.0.1.0", deepl: "FR",
          english_name: "French", label: "フランス語" },
    Row { source: Source::Es, writing: Writing::Latin, code: "es", aliases: &["es-es", "es-mx", "spanish"],
          ocr: &["es-ES", "es-MX", "es"], capability: "Language.OCR~~~es-ES~0.0.1.0", deepl: "ES",
          english_name: "Spanish", label: "スペイン語" },
    Row { source: Source::It, writing: Writing::Latin, code: "it", aliases: &["it-it", "italian"],
          ocr: &["it-IT", "it"], capability: "Language.OCR~~~it-IT~0.0.1.0", deepl: "IT",
          english_name: "Italian", label: "イタリア語" },
    Row { source: Source::Pt, writing: Writing::Latin, code: "pt", aliases: &["pt-br", "pt-pt", "portuguese"],
          ocr: &["pt-BR", "pt-PT", "pt"], capability: "Language.OCR~~~pt-BR~0.0.1.0", deepl: "PT",
          english_name: "Portuguese", label: "ポルトガル語" },
    Row { source: Source::Ru, writing: Writing::Cyrillic, code: "ru", aliases: &["ru-ru", "russian"],
          ocr: &["ru-RU", "ru"], capability: "Language.OCR~~~ru-RU~0.0.1.0", deepl: "RU",
          english_name: "Russian", label: "ロシア語" },
];

impl Source {
    #[cfg(test)]
    pub const ALL: [Source; 10] = [
        Source::En,
        Source::Ko,
        Source::ZhHans,
        Source::ZhHant,
        Source::De,
        Source::Fr,
        Source::Es,
        Source::It,
        Source::Pt,
        Source::Ru,
    ];

    fn row(self) -> &'static Row {
        &TABLE[self as usize]
    }

    pub fn code(self) -> &'static str {
        self.row().code
    }

    pub fn parse(s: &str) -> Option<Source> {
        let s = s.trim().to_ascii_lowercase();
        TABLE
            .iter()
            .find(|r| r.code.eq_ignore_ascii_case(&s) || r.aliases.contains(&s.as_str()))
            .map(|r| r.source)
    }

    pub fn ocr_tags(self) -> &'static [&'static str] {
        self.row().ocr
    }

    pub fn ocr_capability(self) -> &'static str {
        self.row().capability
    }

    pub fn azure(self) -> &'static str {
        self.code()
    }

    pub fn deepl(self) -> &'static str {
        self.row().deepl
    }

    pub fn english_name(self) -> &'static str {
        self.row().english_name
    }

    pub fn label(self) -> &'static str {
        self.row().label
    }

    pub fn writing(self) -> Writing {
        self.row().writing
    }

    /// 英語か（K2・R1・英語の辞書・英日専用の翻訳モデルが使える）
    pub fn english(self) -> bool {
        self == Source::En
    }

    /// メイン `main` のサブに選べるか: 字を見れば、メインの言語と分けられる言語だけ。ロシア語は、読みをまだ確かめていない
    /// ので選べない（キリル文字は英字と同じ形が多く、「HOME」を「НОМЕ」と読むおそれがある）
    pub fn can_join(self, main: Source) -> bool {
        matches!(self.writing(), Writing::Hangul | Writing::Han) && self.writing() != main.writing()
    }

    /// ラテン文字の言語か（その言語の OCR が無くても、英語の OCR で読める。アクセントは一部くずれる）
    pub fn latin(self) -> bool {
        self.writing() == Writing::Latin
    }
}

/// 一緒に読むサブの言語（`SourceLang::Mixed`）
pub type Subs = [Option<Source>; 2];

/// 設定 `source_lang`: 決めた言語か、窓ごとに画面から選ぶか、メインの言語に加えてサブの言語も読むか（「en+ko+zh-Hans」）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceLang {
    Fixed(Source),
    Auto,
    /// メインと、裏で読んで後から足すサブ（mixed.rs）
    Mixed(Source, Subs),
}

impl Default for SourceLang {
    fn default() -> Self {
        SourceLang::Fixed(Source::En)
    }
}

impl SourceLang {
    pub fn parse(s: &str) -> Option<SourceLang> {
        if s.trim().eq_ignore_ascii_case("auto") {
            return Some(SourceLang::Auto);
        }
        let mut parts = s.split('+');
        let main = Source::parse(parts.next()?)?;
        let mut subs: Subs = [None; 2];
        for (i, part) in parts.enumerate() {
            let sub = Source::parse(part)?;
            let taken = subs.iter().flatten().any(|s| s.writing() == sub.writing());
            if taken || !sub.can_join(main) {
                return None;
            }
            *subs.get_mut(i)? = Some(sub);
        }
        Some(if subs[0].is_none() { SourceLang::Fixed(main) } else { SourceLang::Mixed(main, subs) })
    }

    pub fn name(self) -> String {
        match self {
            SourceLang::Fixed(s) => s.code().to_string(),
            SourceLang::Auto => "auto".to_string(),
            SourceLang::Mixed(main, subs) => {
                std::iter::once(main).chain(subs.into_iter().flatten()).map(Source::code).collect::<Vec<_>>().join("+")
            }
        }
    }

    /// サブの言語（`Mixed` のときだけ）
    pub fn subs(self) -> Subs {
        match self {
            SourceLang::Mixed(_, subs) => subs,
            _ => [None; 2],
        }
    }
}

/// ハングル（音節・字母）
pub fn is_hangul(c: char) -> bool {
    matches!(c as u32, 0xAC00..=0xD7A3 | 0x1100..=0x11FF | 0x3130..=0x318F | 0xA960..=0xA97F | 0xD7B0..=0xD7FF)
}

/// 漢字（CJK 統合漢字と拡張・互換）
pub fn is_han(c: char) -> bool {
    matches!(c as u32, 0x4E00..=0x9FFF | 0x3400..=0x4DBF | 0xF900..=0xFAFF | 0x20000..=0x2FA1F | 0x3007)
}

/// かな（ひらがな・カタカナ・半角カナ）
pub fn is_kana(c: char) -> bool {
    matches!(c as u32, 0x3041..=0x309F | 0x30A0..=0x30FF | 0x31F0..=0x31FF | 0xFF66..=0xFF9F)
}

/// キリル文字
pub fn is_cyrillic(c: char) -> bool {
    matches!(c as u32, 0x0400..=0x052F)
}

/// アクセント付きなどの、ASCII に無いラテン文字（ä・é・ß・ñ・ł）
pub fn is_accented(c: char) -> bool {
    matches!(c as u32, 0x00C0..=0x024F | 0x1E00..=0x1EFF) && c.is_alphabetic()
}

/// 訳す言語の字か（ラテン・キリル・ハングル・漢字・かな）
pub fn is_letter(c: char) -> bool {
    c.is_ascii_alphabetic() || is_accented(c) || is_cyrillic(c) || is_wide_letter(c)
}

/// 1 字で語の重みを持つ字（ハングル・漢字・かな。注音の字も）
pub fn is_wide_letter(c: char) -> bool {
    is_hangul(c) || is_han(c) || is_kana(c) || matches!(c as u32, 0x3100..=0x312F | 0x31A0..=0x31BF)
}

/// 中国語・日本語の句読点と全角の記号（、。，．！？：；「」・全角の英数字と記号）
pub fn is_wide_punct(c: char) -> bool {
    matches!(c as u32, 0x3000..=0x303F | 0xFF01..=0xFF65 | 0xFE30..=0xFE4F | 0x2026)
}

/// 中国語・日本語の文の終わりの記号
pub const WIDE_ENDS: [char; 4] = ['。', '！', '？', '：'];
/// 中国語・日本語の、文が続く形の記号（読点・中黒・ダッシュ）
pub const WIDE_CONTINUES: [char; 5] = ['，', '、', '；', '―', '—'];

/// 文の字の重み: 英字・キリル文字は 1、ハングル・漢字・かなは 2（1 字で英語の短い語くらいの意味を持つ）。英語の決まりの
/// 「英字が 2 字以上」を、1 字の漢字の札（「攻」）・ハングルの 1 音節の札にも当てるため。アクセント付きの字は、英字と並んだ、
/// 字だけの語の中でだけ 1（「Öl」「Où」）。英語の OCR はアイコンや残弾の数を「é」「251/9æy」と読むことがあり、それは今までどおり
/// 数えない
pub fn letter_weight(text: &str) -> usize {
    text.split_whitespace()
        .map(|word| {
            let core = word.trim_matches(|c: char| !c.is_alphanumeric());
            let accents = core.chars().any(|c| c.is_ascii_alphabetic()) && core.chars().all(is_letter);
            word.chars()
                .map(|c| {
                    if c.is_ascii_alphabetic() || is_cyrillic(c) || accents && is_accented(c) {
                        1
                    } else if is_wide_letter(c) {
                        2
                    } else {
                        0
                    }
                })
                .sum::<usize>()
        })
        .sum()
}

/// 小数点と桁の区切りが英語と逆の言語（独・仏・西・伊・葡・露）の数を、英語の書き方にそろえた文: 「1.234,56」→「1,234.56」、
/// 「12,5」→「12.5」。仏・露は、桁を区切る空白も「,」にする。変える所が無ければ None。翻訳器は区切りをそのまま写すことが
/// あり（「380.000 人」）、訳の数との照合（`jastyle::numbers_kept`）も英語の書き方で数える。1 字を 1 字に替えるだけなので、文の中の
/// 位置（色の区間）はずれない。日付・時刻・版・IP と、「1,234」のように決められない物は変えない
pub fn english_digits(text: &str, source: Source) -> Option<String> {
    if source.english() || !matches!(source.writing(), Writing::Latin | Writing::Cyrillic) {
        return None;
    }
    let spaced = matches!(source, Source::Fr | Source::Ru);
    let mut out = text.as_bytes().to_vec();
    let digits = |from: usize| text.as_bytes()[from..].iter().take_while(|b| b.is_ascii_digit()).count();
    let mut at = 0;
    while at < text.len() {
        if digits(at) == 0 {
            at += 1;
            continue;
        }
        // 数 1 つ: 数字の並びと、その間の区切り（位置）
        let start = at;
        let mut parts = vec![&text[at..at + digits(at)]];
        let mut seps: Vec<usize> = Vec::new();
        at += parts[0].len();
        while at + 1 < text.len() && digits(at + 1) > 0 {
            let sep = text.as_bytes()[at];
            if !(sep == b'.' || sep == b',' || spaced && sep == b' ' && digits(at + 1) == 3) {
                break;
            }
            seps.push(at);
            parts.push(&text[at + 1..at + 1 + digits(at + 1)]);
            at += 1 + digits(at + 1);
        }
        if text[..start].ends_with(char::is_alphabetic) {
            continue; // 版（v1.234）・型番
        }
        let byte = |i: usize| text.as_bytes()[seps[i]];
        // 最後の「,」は小数点、その前は「.」（か空白）で 3 桁ずつ
        let decimal = !seps.is_empty() && byte(seps.len() - 1) == b',';
        let groups = seps.len() - usize::from(decimal);
        let ip = groups == 3 && !decimal && parts.iter().all(|p| p.parse::<u32>().is_ok_and(|n| n <= 255));
        let grouped = groups > 0
            && (0..groups).all(|i| byte(i) != b',' && byte(i) == byte(0) && parts[i + 1].len() == 3)
            && parts[0].len() <= 3
            && !parts[0].starts_with('0')
            && !ip;
        let tail = parts[parts.len() - 1];
        // 「1,234」は英語の書き方の 1234 かもしれない
        let sure = grouped || tail.len() != 3 || parts[0] == "0";
        if groups > 0 && !grouped || decimal && !sure {
            continue;
        }
        for &i in &seps[..groups] {
            out[i] = b',';
        }
        if decimal {
            out[seps[groups]] = b'.';
        }
    }
    let out = String::from_utf8(out).ok()?;
    (out != text).then_some(out)
}

/// 語の数のあらまし: 空白で切った語（ハングル・英語）に、空白の無い中国語・日本語の字の並びは 2 字で 1 語と数える。
/// 英語の決まり（「1〜2 語の行は名前・見出し」「5 語以上なら文」）を、空白の無い中国語の文にも当てるため
pub fn word_count(text: &str) -> usize {
    text.split_whitespace()
        .map(|w| {
            let wide = w.chars().filter(|&c| is_han(c) || is_kana(c)).count();
            if wide >= 3 {
                wide.div_ceil(2)
            } else {
                1
            }
        })
        .sum()
}

/// 文の書きが中国語・日本語・韓国語か（字の重みの半分以上がハングル・漢字・かな）
pub fn mostly_wide(text: &str) -> bool {
    let wide = text.chars().filter(|&c| is_wide_letter(c)).count();
    wide > 0 && 2 * wide >= text.chars().filter(|c| c.is_ascii_alphabetic()).count()
}

/// 字の画素の高さ（いちばん上の字の頭〜字の濃い所の下）の、和文の em に対する比。英字は大文字・背の高い字の高さ
/// （0.71。`look/style.rs` の見立て）、漢字・ハングルは Yu Gothic UI の漢字の高さ（0.92。Malgun Gothic のハングル
/// 0.915・Microsoft YaHei の漢字 0.925 とほぼ同じ: 2026-11-27 に字の絵の行の濃さで測った）。中国語・韓国語の字を
/// 英字の比で見ると、和文が 3 割大きくなる
pub fn ink_em(text: &str) -> f32 {
    if mostly_wide(text) {
        WIDE_INK_EM
    } else {
        LATIN_INK_EM
    }
}

pub const LATIN_INK_EM: f32 = 0.71;
pub const WIDE_INK_EM: f32 = 0.92;

/// 文の言語（窓の言語 `window` の中で、ブロックごと）: 中国語・韓国語の窓でも、ハングル・漢字の無い文（英語の
/// メニュー・名前）は英語として訳す。韓国語の窓の漢字だけの文は韓国語（漢字語の札）
pub fn of_text(text: &str, window: Source) -> Source {
    let has = |f: fn(char) -> bool| text.chars().any(f);
    match window {
        Source::Ko if has(is_hangul) || has(is_han) => Source::Ko,
        Source::ZhHans | Source::ZhHant if has(is_han) => window,
        Source::Ru if has(is_cyrillic) => Source::Ru,
        // 同じラテン文字の言語の窓では、字だけでは英語と分けられないので、窓の言語とみなす
        _ if window.latin() => window,
        _ => Source::En,
    }
}

/// サブの言語もある窓での、文の言語（`subs` が空なら `of_text` と同じ）
pub fn of_mixed(text: &str, main: Source, subs: Subs) -> Source {
    let has = |f: fn(char) -> bool| text.chars().any(f);
    let writing = if has(is_hangul) {
        Writing::Hangul
    } else if has(is_han) {
        Writing::Han
    } else {
        return of_text(text, main);
    };
    subs.into_iter().flatten().find(|s| s.writing() == writing).unwrap_or_else(|| of_text(text, main))
}

/// UIA で読んだ文を訳すか（窓の言語 `source` で）。英語は `uia::english_line`。韓国語はハングルのある文、中国語は
/// かなの無い漢字の文（かなは日本語の文）。どちらの窓でも、英語の行は英語として訳す
pub fn source_line(text: &str, source: Source) -> bool {
    if crate::uia::english_line(text) || source.english() {
        return crate::uia::english_line(text);
    }
    let count = |f: fn(char) -> bool| text.chars().filter(|&c| f(c)).count();
    match source.writing() {
        Writing::Latin => crate::uia::letter_line(text, |c| c.is_ascii_alphabetic() || is_accented(c)),
        Writing::Cyrillic => crate::uia::letter_line(text, is_cyrillic),
        Writing::Hangul => count(is_hangul) >= 1 && count(is_kana) == 0,
        Writing::Han => count(is_han) >= 1 && count(is_kana) == 0 && count(is_hangul) == 0,
    }
}

/// 2 つの切れ端（左 `a`、右 `b`）をつなぐ間に空白を置くか: 中国語・日本語の字（漢字・かな・全角の記号）どうしの間は
/// 置かない（中国語の OCR は 1 字ずつを語として返す）。英字・数字・ハングルの間は置く
pub fn space_between(a: &str, b: &str) -> bool {
    let tight = |c: char| is_han(c) || is_kana(c) || is_wide_punct(c);
    match (a.chars().next_back(), b.chars().next()) {
        (Some(x), Some(y)) => !(tight(x) && (tight(y) || y.is_ascii_digit()) || x.is_ascii_digit() && tight(y)),
        _ => false,
    }
}

/// 語を並べた文（`space_between` で空白を置く）
pub fn join_words<'a>(words: impl IntoIterator<Item = &'a str>) -> String {
    let mut out = String::new();
    for w in words {
        if w.is_empty() {
            continue;
        }
        if !out.is_empty() && space_between(&out, w) {
            out.push(' ');
        }
        out.push_str(w);
    }
    out
}

/// その言語でふつうに使う字か（None は日本語）: 文字コードの表の、よく使う字の区画（韓国語は KS X 1001 の 2,350 字、簡体字は
/// GB 2312 の第 1 級 3,755 字、繁体字は Big5 の常用 5,401 字、日本語は JIS 第 1 水準 2,965 字）。英字などの言語はいつも true
pub fn everyday(c: char, source: Option<Source>) -> bool {
    use windows::Win32::Globalization::WideCharToMultiByte;
    let (page, first, last, trail) = match source {
        Some(Source::Ko) => (949, 0xA1, 0xFE, 0xA1),
        Some(Source::ZhHans) => (936, 0xB0, 0xD7, 0xA1),
        Some(Source::ZhHant) => (950, 0xA4, 0xC6, 0x40),
        None => (932, 0x88, 0x98, 0x40),
        _ => return true,
    };
    let mut wide = [0u16; 2];
    let mut out = [0u8; 4];
    let mut lost = windows::core::BOOL(0);
    let n = unsafe { WideCharToMultiByte(page, 0, c.encode_utf16(&mut wide), Some(&mut out), None, Some(&mut lost)) };
    n == 2 && !lost.as_bool() && (first..=last).contains(&out[0]) && out[1] >= trail
}

/// 漢字の文が簡体字か繁体字か: Windows の字の対応（LCMapStringEx の簡体・繁体への写し）で、写すと変わる字を数える。
/// 繁体字へ写して変わる字（简・体）が多ければ簡体字、簡体字へ写して変わる字（簡・體）が多ければ繁体字。
/// 決まらない（両方にある字だけ）ときは None
pub fn han_script(text: &str) -> Option<Source> {
    use windows::core::w;
    use windows::Win32::Foundation::LPARAM;
    use windows::Win32::Globalization::{LCMapStringEx, LCMAP_SIMPLIFIED_CHINESE, LCMAP_TRADITIONAL_CHINESE};
    let src: Vec<u16> = text.chars().filter(|&c| is_han(c) && (c as u32) < 0x10000).map(|c| c as u16).collect();
    if src.is_empty() {
        return None;
    }
    let map = |flag: u32| -> Option<Vec<u16>> {
        let mut out = vec![0u16; src.len()];
        let n = unsafe { LCMapStringEx(w!("zh-CN"), flag, &src, Some(&mut out), None, None, LPARAM(0)) };
        (n as usize == src.len()).then_some(out)
    };
    let (to_trad, to_simp) = (map(LCMAP_TRADITIONAL_CHINESE)?, map(LCMAP_SIMPLIFIED_CHINESE)?);
    let simplified = src.iter().zip(&to_trad).filter(|(a, b)| a != b).count();
    let traditional = src.iter().zip(&to_simp).filter(|(a, b)| a != b).count();
    match simplified.cmp(&traditional) {
        std::cmp::Ordering::Greater => Some(Source::ZhHans),
        std::cmp::Ordering::Less => Some(Source::ZhHant),
        std::cmp::Ordering::Equal => None,
    }
}

/// 自動（`auto`）で、窓の言語を選ぶ材料: 言語ごとの OCR で窓を読んだ文（入っていない言語は無い）。英語の OCR では
/// 読まない（ハングル・漢字が少なければ英語なので要らない）。
#[derive(Default, Debug)]
pub struct Trial {
    pub ko: Option<String>,
    /// 中国語（簡体字の OCR、無ければ繁体字の OCR）で読んだ文
    pub zh: Option<String>,
    /// 日本語の OCR で読んだ文（日本語の画面を中国語と取り違えないため）
    pub ja: Option<String>,
}

impl Trial {
    /// 記録用: OCR ごとの、かな・漢字・ハングルの数（`KASANE_DEBUG`）
    pub fn counts(&self) -> String {
        let count = |s: &Option<String>, f: fn(char) -> bool| s.as_deref().map(|s| s.chars().filter(|&c| f(c)).count());
        format!(
            "ja かな {:?} 漢字 {:?}・ko ハングル {:?} 漢字 {:?}・zh 漢字 {:?} ハングル {:?}",
            count(&self.ja, is_kana),
            count(&self.ja, is_han),
            count(&self.ko, is_hangul),
            count(&self.ko, is_han),
            count(&self.zh, is_han),
            count(&self.zh, is_hangul)
        )
    }
}

/// 自動で選ぶとき、その書きの字がこれだけ読めたら、その言語の画面とみなす
const AUTO_MIN_CHARS: usize = 4;

/// 窓の言語を選ぶ（`Trial` から）。どの OCR もほかの書きの字を自分の書きに読み違える（2026-11-27 の合成の画面: 韓国語の
/// 画面を日本語の OCR はかな 18・漢字 30 と読み、日本語の画面を韓国語の OCR はハングル 6・漢字 66 と読んだ）ので、
/// それぞれの OCR が自分の書きの字をどれだけ読んだかを比べる:
/// 1. 韓国語の OCR が読んだハングルが、日本語の OCR が読んだかなの 2 倍以上で、中国語の OCR が読んだ漢字の半分以上 → 韓国語
/// 2. 日本語の OCR がかなを読み、かなが日本語の OCR の読んだかな・漢字の 2 割以上（日本語の画面）→ 英語（今までどおり、
///    日本語は訳さない）
/// 3. 中国語の OCR が漢字を読んだ → 簡体字か繁体字（`han_script`。決まらなければ、読んだ OCR の言語）
/// 4. どれも少なければ英語
pub fn pick(t: &Trial, zh_engine: Source) -> Source {
    let count =
        |s: &Option<String>, f: fn(char) -> bool| s.as_deref().map_or(0, |s| s.chars().filter(|&c| f(c)).count());
    let (kana, ja_han) = (count(&t.ja, is_kana), count(&t.ja, is_han));
    let (hangul, han) = (count(&t.ko, is_hangul), count(&t.zh, is_han));
    if hangul >= AUTO_MIN_CHARS && hangul >= 2 * kana && hangul * 2 >= han {
        return Source::Ko;
    }
    if kana >= AUTO_MIN_CHARS && kana * 5 >= kana + ja_han {
        return Source::En;
    }
    if han >= AUTO_MIN_CHARS {
        return t.zh.as_deref().and_then(han_script).unwrap_or(zh_engine);
    }
    Source::En
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn everyday_letters_of_each_language() {
        for (source, yes, no) in [
            (Some(Source::Ko), "설정게임겟징", "흏릫뼌긌"),
            (Some(Source::ZhHans), "设置绕远冲垮", "戰黹囗製時"),
            (Some(Source::ZhHant), "設定戰爭", "设绕黹"),
            (None, "設定製時開", "设黹囗"),
        ] {
            assert!(yes.chars().all(|c| everyday(c, source)), "{yes}");
            assert!(!no.chars().any(|c| everyday(c, source)), "{no}");
        }
        assert!(everyday('a', Some(Source::En)));
    }

    #[test]
    fn a_window_with_sub_languages_picks_one_per_text() {
        let subs = [Some(Source::Ko), Some(Source::ZhHans)];
        assert_eq!(of_mixed("게임 시작", Source::En, subs), Source::Ko);
        assert_eq!(of_mixed("开始游戏", Source::En, subs), Source::ZhHans);
        assert_eq!(of_mixed("Start game", Source::En, subs), Source::En);
        assert_eq!(of_mixed("Spiel starten", Source::De, [Some(Source::Ko), None]), Source::De);
        assert_eq!(of_mixed("开始游戏", Source::Ko, [Some(Source::ZhHans), None]), Source::ZhHans);
        assert_eq!(of_mixed("第3章 시작", Source::Ko, [Some(Source::ZhHans), None]), Source::Ko);
        assert_eq!(of_mixed("게임 시작", Source::En, [None; 2]), Source::En, "サブが無ければ、今までと同じ");
    }

    #[test]
    fn continental_numbers_become_english_ones() {
        let de = |s: &str| english_digits(s, Source::De).unwrap_or_else(|| s.to_string());
        assert_eq!(de("rund 380.000 Soldaten und 170.000 Zivilisten"), "rund 380,000 Soldaten und 170,000 Zivilisten");
        assert_eq!(de("Preis: 1.234,56 €, Lautstärke 12,5 %, 0,125 l"), "Preis: 1,234.56 €, Lautstärke 12.5 %, 0.125 l");
        assert_eq!(de("Etwa 1.200.000."), "Etwa 1,200,000.");
        // 日付・時刻・版・IP・英語の書き方・決められない物は変えない
        for s in ["am 21.03.1944", "16.30 Uhr", "v1.234", "192.168.100.200", "1,234.56", "1,234", "1, 2 und 3", "Nr. 5", "im Jahr 1944."] {
            assert_eq!(english_digits(s, Source::De), None, "{s}");
        }
        // 仏語・露語は、桁を空白で区切る
        assert_eq!(english_digits("380 000 soldats, 12,5 %", Source::Fr).as_deref(), Some("380,000 soldats, 12.5 %"));
        assert_eq!(english_digits("около 1 200 000 человек", Source::Ru).as_deref(), Some("около 1,200,000 человек"));
        assert_eq!(english_digits("en 1944 300 soldats", Source::Fr), None);
        assert_eq!(english_digits("380 000", Source::De), None);
        // 英語・韓国語・中国語の数は、もとから同じ書き方
        for source in [Source::En, Source::Ko, Source::ZhHans] {
            assert_eq!(english_digits("380.000 12,5", source), None);
        }
        // そろえた後は、訳の数と合う（そろえないと、違う数とみなして訳し直していた）
        let kept = crate::tl::jastyle::numbers_kept;
        assert!(kept(&de("rund 380.000 Soldaten"), "約380,000人の兵士") && kept(&de("rund 380.000 Soldaten"), "約38万人の兵士"));
        assert!(kept(&de("Lautstärke 12,5 %"), "音量 12.5%") && !kept(&de("Lautstärke 12,5 %"), "音量 125%"));
    }

    #[test]
    fn scripts_are_told_apart() {
        assert!(is_hangul('한') && !is_han('한') && !is_kana('한'));
        assert!(is_han('设') && is_han('設') && !is_hangul('设'));
        assert!(is_kana('の') && is_kana('ア') && !is_han('の'));
        assert!(!is_wide_letter('A') && !is_wide_letter('。') && is_wide_punct('。') && is_wide_punct('，'));
    }

    #[test]
    fn settings_names_round_trip() {
        for s in Source::ALL {
            assert_eq!(Source::parse(s.code()), Some(s));
            assert_eq!(SourceLang::parse(s.code()), Some(SourceLang::Fixed(s)));
        }
        assert_eq!(SourceLang::parse("auto"), Some(SourceLang::Auto));
        assert_eq!(SourceLang::parse("zh-TW"), Some(SourceLang::Fixed(Source::ZhHant)));
        assert_eq!(SourceLang::parse("xx"), None);
        // メイン + サブ
        let mixed = SourceLang::parse("en+ko+zh-cn").unwrap();
        assert_eq!(mixed, SourceLang::Mixed(Source::En, [Some(Source::Ko), Some(Source::ZhHans)]));
        assert_eq!((mixed.name().as_str(), mixed.subs()), ("en+ko+zh-Hans", [Some(Source::Ko), Some(Source::ZhHans)]));
        assert_eq!(SourceLang::parse("de+ko"), Some(SourceLang::Mixed(Source::De, [Some(Source::Ko), None])));
        assert_eq!(SourceLang::parse("ko + zh-Hant").map(|s| s.name()).as_deref(), Some("ko+zh-Hant"));
        assert_eq!(SourceLang::default().subs(), [None; 2]);
        // 同じ文字の言語どうし（字では見分けられない）・確かめていないロシア語・3 つ目・重なりは断る
        for bad in ["en+de", "en+ru", "zh-Hans+zh-Hant", "en+ko+ko", "ko+ko", "en+ko+zh-Hans+zh-Hant", "auto+ko", "en+", "+ko", "en+auto"] {
            assert_eq!(SourceLang::parse(bad), None, "{bad}");
        }
        assert_eq!(SourceLang::default().name(), "en");
    }

    #[test]
    fn one_wide_letter_weighs_like_a_short_word() {
        assert_eq!(letter_weight("HP"), 2);
        assert_eq!(letter_weight("攻"), 2);
        assert_eq!(letter_weight("공격 +15"), 4);
        assert_eq!(letter_weight("12 / 30"), 0);
    }

    #[test]
    fn chinese_runs_count_as_words_by_two_letters() {
        assert_eq!(word_count("开始游戏"), 2);
        assert_eq!(word_count("设置"), 1);
        assert_eq!(word_count("你好，我是来自北方的旅行者"), 6);
        assert_eq!(word_count("게임을 시작합니다"), 2);
        assert_eq!(word_count("Start the game"), 3);
    }

    #[test]
    fn chinese_words_join_without_spaces_but_latin_and_hangul_keep_them() {
        assert_eq!(join_words(["开", "始", "游", "戏"]), "开始游戏");
        assert_eq!(join_words(["获", "得", "100", "金", "币"]), "获得100金币");
        assert_eq!(join_words(["使用", "HP", "药水"]), "使用 HP 药水");
        assert_eq!(join_words(["게임을", "시작합니다"]), "게임을 시작합니다");
        assert_eq!(join_words(["你好", "，", "世界"]), "你好，世界");
        assert_eq!(join_words(["Save", "changes?"]), "Save changes?");
    }

    #[test]
    fn mixed_screens_translate_english_blocks_as_english() {
        assert_eq!(of_text("设置", Source::ZhHans), Source::ZhHans);
        assert_eq!(of_text("OPTIONS", Source::ZhHans), Source::En);
        assert_eq!(of_text("게임 시작", Source::Ko), Source::Ko);
        assert_eq!(of_text("Level 3", Source::Ko), Source::En);
        assert_eq!(of_text("게임", Source::En), Source::En);
    }

    #[test]
    fn uia_lines_follow_the_window_language() {
        assert!(source_line("게임 시작", Source::Ko));
        assert!(!source_line("게임 시작", Source::En));
        assert!(source_line("开始游戏", Source::ZhHans));
        assert!(!source_line("ゲームを始める", Source::ZhHans), "かなのある文は日本語");
        assert!(source_line("Start game", Source::ZhHant), "英語の行は英語として訳す");
        assert!(!source_line("12:30", Source::Ko));
    }

    #[test]
    fn wide_text_uses_the_kanji_height() {
        assert_eq!(ink_em("Settings"), LATIN_INK_EM);
        assert_eq!(ink_em("设置"), WIDE_INK_EM);
        assert_eq!(ink_em("HP 회복"), WIDE_INK_EM);
        assert_eq!(ink_em("Use 1 포션 for the Strength"), LATIN_INK_EM);
    }

    #[test]
    fn simplified_and_traditional_are_told_apart() {
        assert_eq!(han_script("设置开始游戏"), Some(Source::ZhHans));
        assert_eq!(han_script("設置開始遊戲"), Some(Source::ZhHant));
        assert_eq!(han_script("大小"), None);
    }

    #[test]
    fn auto_picks_the_script_that_was_read() {
        let s = |t: &str| Some(t.to_string());
        let korean = Trial { ko: s("게임 시작 설정 종료"), zh: s("刈 冫"), ja: s("ケ") };
        assert_eq!(pick(&korean, Source::ZhHans), Source::Ko);
        // 日本語の OCR は、ハングルをかなに読み違える（合成の画面: かな 18・漢字 30、ハングル 86）
        let korean = Trial { ko: s("게임을 시작합니다"), zh: s("刈冫"), ja: s("ケイ設") };
        assert_eq!(pick(&korean, Source::ZhHans), Source::Ko);
        // 韓国語の OCR は、日本語の画面のかなをハングルに少し読み違える（かな 40、ハングル 6）
        let japanese = Trial { ko: s("겐 設定"), zh: s("设定开始"), ja: s("ゲームを始める") };
        assert_eq!(pick(&japanese, Source::ZhHans), Source::En);
        let chinese = Trial { ko: s("셩"), zh: s("开始游戏 设置 退出"), ja: s("开始游戏") };
        assert_eq!(pick(&chinese, Source::ZhHans), Source::ZhHans);
        let japanese = Trial { ko: None, zh: s("开始游戏"), ja: s("ゲームを始める 設定") };
        assert_eq!(pick(&japanese, Source::ZhHans), Source::En);
        let english = Trial { ko: s("Start game"), zh: s("Start game"), ja: None };
        assert_eq!(pick(&english, Source::ZhHans), Source::En);
    }

    /// 操作パネルの「言語パックをインストール」（OcrPacks.cs）が入れる物は、この表と同じ
    #[test]
    fn panel_installs_the_same_packs() {
        const PANEL: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/panel-winui/Services/OcrPacks.cs"));
        for r in &TABLE {
            let pair = format!("[\"{}\"] = \"{}\"", r.code, r.capability);
            assert!(PANEL.contains(&pair), "OcrPacks.cs に {pair} がありません");
        }
    }

    #[test]
    fn every_language_has_its_own_row() {
        for s in Source::ALL {
            assert_eq!(s.row().source, s, "表の並びは Source と同じ順");
            assert!(!s.ocr_tags().is_empty() && s.ocr_capability().starts_with("Language.OCR~~~"));
        }
        let codes: std::collections::HashSet<_> = Source::ALL.iter().map(|s| s.code()).collect();
        assert_eq!(codes.len(), Source::ALL.len());
        assert_eq!((Source::De.code(), Source::De.deepl(), Source::De.azure()), ("de", "DE", "de"));
        assert_eq!((Source::ZhHant.deepl(), Source::Ru.deepl()), ("ZH", "RU"));
        assert_eq!(Source::parse("de-DE"), Some(Source::De));
        assert_eq!(Source::parse("pt-BR"), Some(Source::Pt));
    }

    #[test]
    fn only_languages_in_latin_letters_can_borrow_the_english_ocr() {
        assert!(Source::De.latin() && Source::Fr.latin() && Source::En.latin());
        assert!(!Source::Ru.latin() && !Source::Ko.latin() && !Source::ZhHans.latin());
        assert!(Source::En.english() && !Source::De.english());
    }

    #[test]
    fn accented_and_cyrillic_letters_count_as_letters() {
        assert_eq!(letter_weight("Öl"), 2);
        assert_eq!(letter_weight("Да"), 2);
        assert_eq!(letter_weight("Настройки"), 9);
        // 英字の無い所のアクセント付きの 1 字は、模様の読み違いのまま（英語の画面の動きを変えない）
        assert_eq!(letter_weight("é 12"), 0);
        // 数や記号と混ざった読み違い（実画面のアイコン・残弾の数）は、英字だけを数える
        for noise in ["251/9æy", "-FÄ5", "3. ß'J14#"] {
            assert_eq!(letter_weight(noise), 1, "{noise}");
        }
        assert_eq!(letter_weight("«Où ?»"), 2);
        assert!(is_letter('ß') && is_letter('ё') && is_letter('한') && !is_letter('×') && !is_letter('7'));
    }

    #[test]
    fn russian_windows_keep_english_labels_english() {
        assert_eq!(of_text("Настройки", Source::Ru), Source::Ru);
        assert_eq!(of_text("OK", Source::Ru), Source::En);
        assert_eq!(of_text("Einstellungen", Source::De), Source::De);
        assert_eq!(of_text("Настройки", Source::En), Source::En);
    }

    #[test]
    fn uia_lines_in_european_languages() {
        assert!(source_line("Сохранить изменения?", Source::Ru));
        assert!(source_line("Options", Source::Ru), "英語の行は英語として訳す");
        assert!(!source_line("Сохранить изменения?", Source::En));
        assert!(source_line("Öl", Source::De));
        assert!(!source_line("設定を開く", Source::De));
        assert!(!source_line("12:30", Source::Ru));
    }
}
