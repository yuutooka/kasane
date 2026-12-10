//! 読む言語（設定 `source_lang`）と、字の書きの見分け（ハングル・漢字・かな）。試験的。
//!
//! kasane は英語の画面を読む作りから始まった。韓国語・中国語（簡体字・繁体字）の画面も読めるように、OCR の言語・
//! 翻訳器に渡す言語と、英語を前提にした決まり（英字の数・大文字・文の終わりの記号・語の間の空白・字の高さ）を、
//! ここで字の書きごとに分ける。英語の OCR（en-US・en-GB）はハングル・漢字を出さないので、英語の画面では、ここの
//! 決まりを足しても今までと同じに動く。
//!
//! - 決めた言語（`en`・`ko`・`zh-Hans`・`zh-Hant`）: その言語の OCR で読む。K2・R1（ラテン文字で学んだ NPU の行の
//!   検出と読み）は英語のときだけ使う（漢字の行を「日本語」として捨てる・ハングルを英字に読み替えるおそれがある）
//! - 自動（`auto`）: 窓ごとに、入っている OCR（韓・中・日）で 1 回ずつ読み、ハングル・漢字・かなの数で選ぶ
//!   （`pick`）。かなが多い（日本語の画面）・どれも少ないときは英語。30 秒ごとと、窓を選び直したときに選び直す
//! - 中国語・韓国語の窓の中でも、ハングル・漢字の無い文（英語のメニュー・名前）は英語として訳す（`of_text`）

/// 読む言語。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum Source {
    #[default]
    En,
    Ko,
    ZhHans,
    ZhHant,
}

impl Source {
    #[cfg(test)]
    pub const ALL: [Source; 4] = [Source::En, Source::Ko, Source::ZhHans, Source::ZhHant];

    /// 設定・翻訳の記録での名前（BCP 47）
    pub fn code(self) -> &'static str {
        match self {
            Source::En => "en",
            Source::Ko => "ko",
            Source::ZhHans => "zh-Hans",
            Source::ZhHant => "zh-Hant",
        }
    }

    pub fn parse(s: &str) -> Option<Source> {
        match s.trim().to_ascii_lowercase().as_str() {
            "en" | "en-us" | "en-gb" | "english" => Some(Source::En),
            "ko" | "ko-kr" | "korean" => Some(Source::Ko),
            "zh-hans" | "zh-cn" | "zh-sg" | "zh" | "zh-hans-cn" => Some(Source::ZhHans),
            "zh-hant" | "zh-tw" | "zh-hk" | "zh-mo" | "zh-hant-tw" => Some(Source::ZhHant),
            _ => None,
        }
    }

    /// Windows の OCR の言語の候補（入っている物を前から使う）
    pub fn ocr_tags(self) -> &'static [&'static str] {
        match self {
            Source::En => &["en-US", "en-GB", "en"],
            Source::Ko => &["ko-KR", "ko"],
            Source::ZhHans => &["zh-Hans-CN", "zh-Hans", "zh-CN"],
            Source::ZhHant => &["zh-Hant-TW", "zh-Hant", "zh-TW", "zh-Hant-HK", "zh-HK"],
        }
    }

    /// 入れる OCR の言語パック（`Add-WindowsCapability -Online -Name …`。管理者の許可が要る）
    pub fn ocr_capability(self) -> &'static str {
        match self {
            Source::En => "Language.OCR~~~en-US~0.0.1.0",
            Source::Ko => "Language.OCR~~~ko-KR~0.0.1.0",
            Source::ZhHans => "Language.OCR~~~zh-CN~0.0.1.0",
            Source::ZhHant => "Language.OCR~~~zh-TW~0.0.1.0",
        }
    }

    /// Azure AI Translator の `from`
    pub fn azure(self) -> &'static str {
        self.code()
    }

    /// DeepL の `source_lang`（中国語は簡体・繁体をまとめて ZH）
    pub fn deepl(self) -> &'static str {
        match self {
            Source::En => "EN",
            Source::Ko => "KO",
            Source::ZhHans | Source::ZhHant => "ZH",
        }
    }

    /// 英語での名前（翻訳器への指示に使う）
    pub fn english_name(self) -> &'static str {
        match self {
            Source::En => "English",
            Source::Ko => "Korean",
            Source::ZhHans => "Simplified Chinese",
            Source::ZhHant => "Traditional Chinese",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Source::En => "英語",
            Source::Ko => "韓国語",
            Source::ZhHans => "中国語（簡体字）",
            Source::ZhHant => "中国語（繁体字）",
        }
    }

    /// ラテン文字の言語（K2・R1・英語の辞書が使える）
    pub fn latin(self) -> bool {
        self == Source::En
    }
}

/// 設定 `source_lang`: 決めた言語か、窓ごとに画面から選ぶか。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceLang {
    Fixed(Source),
    Auto,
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
        Source::parse(s).map(SourceLang::Fixed)
    }

    pub fn name(self) -> &'static str {
        match self {
            SourceLang::Fixed(s) => s.code(),
            SourceLang::Auto => "auto",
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

/// 文の字の重み: 英字は 1、ハングル・漢字・かなは 2（1 字で英語の短い語くらいの意味を持つ）。英語の決まりの
/// 「英字が 2 字以上」を、1 字の漢字の札（「攻」）・ハングルの 1 音節の札にも当てるため
pub fn letter_weight(text: &str) -> usize {
    text.chars()
        .map(|c| {
            if c.is_ascii_alphabetic() {
                1
            } else if is_wide_letter(c) {
                2
            } else {
                0
            }
        })
        .sum()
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
        Source::En => Source::En,
        Source::Ko if has(is_hangul) || has(is_han) => Source::Ko,
        Source::ZhHans | Source::ZhHant if has(is_han) => window,
        _ => Source::En,
    }
}

/// UIA で読んだ文を訳すか（窓の言語 `source` で）。英語は `uia::english_line`。韓国語はハングルのある文、中国語は
/// かなの無い漢字の文（かなは日本語の文）。どちらの窓でも、英語の行は英語として訳す
pub fn source_line(text: &str, source: Source) -> bool {
    if crate::uia::english_line(text) || source == Source::En {
        return crate::uia::english_line(text);
    }
    let count = |f: fn(char) -> bool| text.chars().filter(|&c| f(c)).count();
    match source {
        Source::Ko => count(is_hangul) >= 1 && count(is_kana) == 0,
        Source::ZhHans | Source::ZhHant => count(is_han) >= 1 && count(is_kana) == 0 && count(is_hangul) == 0,
        Source::En => false,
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
        assert_eq!(SourceLang::parse("fr"), None);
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
}
