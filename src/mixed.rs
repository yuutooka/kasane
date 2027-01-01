//! サブの言語（設定 `source_lang` = 「en+ko+zh-Hans」の 2 つ目から）: メインの言語の読みとは別に、裏で同じ絵を
//! それぞれの言語の OCR で同時に読み、場所ごとにどの言語の文字かを決める。試験的。

use crate::geom::Rect;
use crate::lang::{self, Source, Subs, Writing};
use crate::ocr::{Line, Ocr, Word};

/// 1 つの OCR の読み（言語。None は日本語）
pub type Read = (Option<Source>, Vec<Line>, Vec<Vec<Word>>);

/// サブの言語（か日本語）の文字があった所
#[derive(Clone, Debug)]
pub struct Found {
    /// None は日本語（訳さずに残す所）
    pub source: Option<Source>,
    pub lines: Vec<Line>,
    pub words: Vec<Vec<Word>>,
    /// 行を囲む箱
    pub area: Rect,
}

/// サブの言語を読む OCR。メインがハングル・漢字の言語なら、それも（メインの行をサブと取り違えないため）。日本語の OCR も
/// あれば使う（日本語を中国語と取り違えないため）
pub struct Judges {
    engines: Vec<(Option<Source>, Ocr)>,
    subs: Subs,
}

impl Judges {
    /// 入っていない言語は飛ばして知らせる。サブの OCR が 1 つも無ければ None
    pub fn new(main: Source, subs: Subs) -> Option<Self> {
        let mut engines = Vec::new();
        for s in subs.into_iter().flatten() {
            match Ocr::for_source(s) {
                Ok(e) => engines.push((Some(s), e)),
                Err(e) => eprintln!("サブの言語（{}）を読めません: {e}", s.label()),
            }
        }
        if engines.is_empty() {
            return None;
        }
        if matches!(main.writing(), Writing::Hangul | Writing::Han) {
            engines.extend(Ocr::for_source(main).ok().map(|e| (Some(main), e)));
        }
        engines.extend(Ocr::for_tags(&["ja-JP", "ja"], Source::En).ok().map(|e| (None, e)));
        Some(Self { engines, subs })
    }

    /// 全部の OCR で同時に読んで決める。`sure` は、メインの言語の読みで確かな行（`sure_lines`。絵の中の座標）。（順に読むときの半分ほどの時間。CPU の仕事の量は同じ）
    pub fn read(&self, bgra: &[u8], w: u32, h: u32, sure: &[Rect]) -> Vec<Found> {
        let reads: Vec<Read> = std::thread::scope(|s| {
            let jobs: Vec<_> = self
                .engines
                .iter()
                .map(|(source, e)| s.spawn(move || e.read_words(bgra, w, h).ok().map(|(l, w)| (*source, l, w))))
                .collect();
            jobs.into_iter().filter_map(|j| j.join().ok().flatten()).collect()
        });
        decide(&reads, self.subs, sure)
    }
}

/// 読みを場所ごとに比べて、サブの言語と日本語の所だけを返す（ほかの所は、メインの言語の読みを使う）。`sure`（`sure_lines`）と
/// 重なる所は返さない
pub fn decide(reads: &[Read], subs: Subs, sure: &[Rect]) -> Vec<Found> {
    // 違う OCR が同じ所に見つけた行を、1 つの場所にまとめる
    let all: Vec<(usize, usize)> =
        reads.iter().enumerate().flat_map(|(r, (_, lines, _))| (0..lines.len()).map(move |i| (r, i))).collect();
    let rect = |k: usize| reads[all[k].0].1[all[k].1].rect;
    let mut place: Vec<usize> = (0..all.len()).collect();
    for i in 0..all.len() {
        for j in 0..i {
            if all[i].0 != all[j].0 && same_row(rect(i), rect(j)) {
                let (a, b) = (place[i], place[j]);
                place.iter_mut().filter(|p| **p == a).for_each(|p| *p = b);
            }
        }
    }
    let mut ids = place.clone();
    ids.sort_unstable();
    ids.dedup();
    let han = |r: usize| reads[r].0.is_some_and(|s| s.writing() == Writing::Han);
    // 2 つ目は、どの言語とも決まらなかった、漢字に読んだ所か
    let mut found: Vec<(Found, bool)> = ids
        .into_iter()
        .filter_map(|id| {
            let mut mine: Vec<(usize, usize)> =
                all.iter().zip(&place).filter(|(_, p)| **p == id).map(|(k, _)| *k).collect();
            mine.sort_by_key(|&(r, i)| (r, reads[r].1[i].rect.x));
            let text = |source: Option<Source>| -> String {
                mine.iter().filter(|(r, _)| reads[*r].0 == source).map(|&(r, i)| reads[r].1[i].text.as_str()).collect()
            };
            let picked = pick(&text);
            let source = picked.flatten();
            // メインの言語と決まった所・選んでいない言語の所は返さない
            if source.is_some_and(|s| !subs.contains(&Some(s))) {
                return None;
            }
            let (mut lines, mut words) = (Vec::new(), Vec::new());
            for &(r, i) in mine.iter().filter(|(r, _)| if picked.is_some() { reads[*r].0 == source } else { han(*r) }) {
                lines.push(reads[r].1[i].clone());
                words.push(reads[r].2.get(i).cloned().unwrap_or_default());
            }
            let area = lines.iter().map(|l| l.rect).reduce(around)?;
            if sure.iter().any(|s| same_row(*s, area)) {
                return None;
            }
            Some((Found { source, lines, words, area }, picked.is_none()))
        })
        .collect();
    // 韓国語のすぐ続きを漢字に読んだ所は、韓国語の OCR が落とした語の読み違い。訳さずに残す
    let korean: Vec<Rect> = found.iter().filter(|(f, _)| f.source == Some(Source::Ko)).map(|(f, _)| f.area).collect();
    found.retain_mut(|(f, unsure)| {
        let goes_on = f.source != Some(Source::Ko) && korean.iter().any(|k| goes_on(*k, f.area));
        if goes_on {
            f.source = None;
        }
        goes_on || !*unsure
    });
    found.into_iter().map(|(f, _)| f).collect()
}

/// 同じ行で、間が字 1 つ分も空いていないか
fn goes_on(a: Rect, b: Rect) -> bool {
    level(a, b) && a.x.max(b.x) - (a.x + a.w).min(b.x + b.w) <= a.h.max(b.h)
}

/// サブの言語ごとに、見つけた行を上から順に並べた物（段落にまとめるのは、言語ごとに別々にする）
pub fn by_source(found: &[Found]) -> Vec<Read> {
    let mut out: Vec<Read> = Vec::new();
    let mut order: Vec<&Found> = found.iter().filter(|f| f.source.is_some()).collect();
    order.sort_by_key(|f| (f.area.y, f.area.x));
    for f in order {
        let at = out.iter().position(|r| r.0 == f.source).unwrap_or_else(|| {
            out.push((f.source, Vec::new(), Vec::new()));
            out.len() - 1
        });
        out[at].1.extend(f.lines.iter().cloned());
        out[at].2.extend(f.words.iter().cloned());
    }
    out
}

/// メインの言語の読みのうち、確かにその言語の行の箱: 英語は、辞書にある 4 字以上の語のある行。ほかの言語は辞書が無いので空
pub fn sure_lines(lines: &[Line], main: Source) -> Vec<Rect> {
    if main != Source::En {
        return Vec::new();
    }
    let word = |w: &str| w.len() >= 4 && crate::spell::known(&w.to_lowercase()) == Some(true);
    let sure = |l: &&Line| l.text.split(|c: char| !c.is_ascii_alphabetic()).any(word);
    lines.iter().filter(sure).map(|l| l.rect).collect()
}

/// 1 つの場所の言語: 自分の文字をいちばんはっきり読めた OCR の言語（Some(None) は日本語）。どれも文らしくなければ決めない
fn pick(text: &dyn Fn(Option<Source>) -> String) -> Option<Option<Source>> {
    let count = |s: &str, f: fn(char) -> bool| s.chars().filter(|&c| f(c)).count();
    let ascii = |s: &str| count(s, |c| c.is_ascii_alphabetic());
    let (ko, ja) = (text(Some(Source::Ko)), text(None));
    let (zh_source, zh) = [Source::ZhHans, Source::ZhHant]
        .into_iter()
        .map(|s| (s, text(Some(s))))
        .find(|(_, t)| !t.is_empty())
        .unwrap_or((Source::ZhHans, String::new()));
    let (hangul, kana) = (count(&ko, lang::is_hangul), count(&ja, lang::is_kana));
    let (ja_han, zh_han) = (count(&ja, lang::is_han), count(&zh, lang::is_han));
    // 日本語の OCR は、ハングルの 1 字を 2〜3 字のカタカナに読む（「나가기」が「ト フ ト フ」）。かなのほうが多くても、
    // 韓国語の OCR の読みがほとんどハングルなら韓国語（日本語の行は、ハングル 1〜2 字と記号に読まれる）
    let letters = count(&ko, |c| !c.is_whitespace() && !".,:!?·'\"".contains(c));
    let clear = hangul >= kana || (hangul * 2 >= kana && hangul * 5 >= letters * 4);
    if clear && hangul * 2 >= zh_han && plausible(&ko, Some(Source::Ko)) {
        return Some(Some(Source::Ko));
    }
    let japanese = kana + ja_han >= 2 && kana + ja_han > ascii(&ja);
    // 横線の「一」とにんべんも、「ー」「イ」に読まれる（「你」が「イ 尓」）。この 2 字だけでは日本語とみなさない
    let own_kana = count(&ja, |c| lang::is_kana(c) && !"ーイ".contains(c));
    if japanese && own_kana >= 1 && kana * 5 >= kana + ja_han {
        return Some(None);
    }
    // かなの少ない日本語（「晴天時の充電」）: 中国語の OCR がかなを落としただけなら、漢字の数は同じくらい
    let hiragana = count(&ja, |c| ('ぁ'..='ん').contains(&c));
    if japanese && hiragana >= 1 && hiragana * 8 >= kana + ja_han && ja_han * 5 >= zh_han * 4 {
        return Some(None);
    }
    if plausible(&zh, Some(zh_source)) {
        // 日本語の OCR も同じに読んだ短い札（「設定」「音量」）は、どちらの言語とも決められず、そのまま読めるので訳さない
        let bare = |s: &str| s.chars().filter(|&c| lang::is_han(c)).collect::<String>();
        let same = zh_han <= SHARED_LABEL && bare(&zh) == bare(&ja);
        return Some((!same).then_some(zh_source));
    }
    // 簡体字に無い字（製・時・開）が混じるなら、中国語ではなく日本語の漢字
    (japanese && zh_han >= 2 && plausible(&ja, None)).then_some(None)
}

/// その言語の文らしいか。模様・アイコン・英字をハングル・漢字に読んだ物は、めったに使わない字、ほかの字や記号との混ざり、
/// 同じ字の繰り返しが多い
fn plausible(text: &str, source: Option<Source>) -> bool {
    let own = |c: char| {
        if source == Some(Source::Ko) {
            lang::is_hangul(c)
        } else {
            lang::is_han(c) || source.is_none() && lang::is_kana(c)
        }
    };
    let mine: Vec<char> = text.chars().filter(|&c| own(c)).collect();
    let n = mine.len();
    let rare = mine.iter().filter(|&&c| !lang::is_kana(c) && !lang::everyday(c, source)).count();
    let plain =
        |c: char| c.is_whitespace() || c.is_ascii_digit() || ".,:!?%()/-'\"…·~。，、．：！？（）「」".contains(c);
    let odd = text.chars().filter(|&c| !own(c) && !plain(c)).count();
    let digits = text.chars().filter(|c| c.is_ascii_digit()).count();
    let mut kinds = mine.clone();
    kinds.sort_unstable();
    kinds.dedup();
    let varied = kinds.len() * 2 > n || (n < 4 && odd + digits == 0);
    n >= 2 && (if n < 5 { rare == 0 } else { rare * 5 <= n }) && 10 * n >= 7 * (n + odd) && varied
}

/// 日本語と中国語で同じに読める札とみなす、漢字の数の上限
const SHARED_LABEL: usize = 4;

/// 同じ行の同じ所か: 横に少しでも重なる
fn same_row(a: Rect, b: Rect) -> bool {
    level(a, b) && (a.x + a.w).min(b.x + b.w) > a.x.max(b.x)
}

/// 同じ高さの行か: 縦に低い方の半分より多く重なる。絵を大きな 1 行に読んだ箱（高さが 2 倍を超える）は、中の行と同じ行ではない
fn level(a: Rect, b: Rect) -> bool {
    let (low, high) = (a.h.min(b.h), a.h.max(b.h));
    high <= 2 * low && 2 * ((a.y + a.h).min(b.y + b.h) - a.y.max(b.y)) > low
}

fn around(a: Rect, b: Rect) -> Rect {
    let (x, y) = (a.x.min(b.x), a.y.min(b.y));
    Rect { x, y, w: (a.x + a.w).max(b.x + b.w) - x, h: (a.y + a.h).max(b.y + b.h) - y }
}

/// メインの言語の読みが、サブの文字の読み違いかもしれないか（サブの読みが届くまで訳を待つ）: 英語は、辞書にある
/// 3 字以上の語が無い。韓国語は、漢字だけでハングルが無い。ほかの言語は辞書が無いので待たない
pub fn doubtful(text: &str, main: Source) -> bool {
    match main {
        Source::En => !text
            .split(|c: char| !c.is_ascii_alphabetic())
            .any(|w| w.len() >= 3 && crate::spell::known(&w.to_lowercase()) != Some(false)),
        Source::Ko => text.chars().any(lang::is_han) && !text.chars().any(lang::is_hangul),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SUBS: Subs = [Some(Source::Ko), Some(Source::ZhHans)];

    fn read(source: Option<Source>, rows: &[(i32, i32, i32, &str)]) -> Read {
        let lines: Vec<Line> =
            rows.iter().map(|&(x, y, w, t)| Line { text: t.into(), rect: Rect { x, y, w, h: 20 } }).collect();
        let words = lines.iter().map(|l| vec![Word { text: l.text.clone(), rect: l.rect, sure: false }]).collect();
        (source, lines, words)
    }

    fn found(reads: &[Read]) -> Vec<(Option<Source>, String)> {
        let mut v = decide(reads, SUBS, &[]);
        v.sort_by_key(|f| (f.area.y, f.area.x));
        v.iter().map(|f| (f.source, f.lines.iter().map(|l| l.text.as_str()).collect::<Vec<_>>().join(" / "))).collect()
    }

    #[test]
    fn each_place_goes_to_the_language_that_reads_its_own_letters() {
        // 実際の読み（2026-12-31、自作の混在画面）: 英語・韓国語・中国語・日本語の行
        let reads = [
            read(
                Some(Source::Ko),
                &[
                    (40, 30, 90, "Start game"),
                    (40, 90, 90, "게임 시작"),
                    (40, 150, 90, "丌始游"),
                    (40, 210, 160, "설 을 保存"),
                ],
            ),
            read(
                Some(Source::ZhHans),
                &[
                    (40, 30, 90, "Start game"),
                    (40, 90, 90, "刈 召"),
                    (40, 150, 90, "开始游戏"),
                    (40, 210, 160, "変更を保存しますか"),
                ],
            ),
            read(
                None,
                &[
                    (40, 30, 90, "Start game"),
                    (40, 90, 90, "口"),
                    (40, 150, 90, "井始游"),
                    (40, 210, 160, "変更を保存しますか？"),
                ],
            ),
        ];
        assert_eq!(
            found(&reads),
            [
                (Some(Source::Ko), "게임 시작".to_string()),
                (Some(Source::ZhHans), "开始游戏".to_string()),
                (None, "変更を保存しますか？".to_string()),
            ],
            "英語の所は返さない"
        );
    }

    /// 1 行を、韓国語・日本語・中国語の OCR が読んだ文字から決めた言語（どれでもなければ None）
    fn one(ko: &str, ja: &str, zh: &str) -> Option<Option<Source>> {
        let row = |t: &'static str| if t.is_empty() { vec![] } else { vec![(50, 100, 200, t)] };
        let leak = |t: &str| -> &'static str { Box::leak(t.to_string().into_boxed_str()) };
        let reads = [(Some(Source::Ko), ko), (None, ja), (Some(Source::ZhHans), zh)];
        let reads: Vec<Read> = reads.into_iter().map(|(s, t)| read(s, &row(leak(t)))).collect();
        found(&reads).first().map(|f| f.0)
    }

    #[test]
    fn korean_that_the_japanese_reader_breaks_into_katakana_is_korean() {
        let korean = Some(Some(Source::Ko));
        assert_eq!(one("나가기", "L - ト フ ト フ", ""), korean);
        assert_eq!(one("비가 온다", "切 フ ト 芒 匚 ト", "d17h -&-Ch"), korean);
        assert_eq!(one("사자가 나타났다", "人 ト 人 ト フ ト L - ト E ト 匚 ト", ""), korean);
        // 日本語の行を、韓国語の OCR がハングルの混じった記号に読んだ物
        assert_eq!(one("코7흐가~", "ナ イ フ と フ →", ""), Some(None));
        assert_eq!(one("그云 卜", "コ ス ト", "」 只 卜"), Some(None));
    }

    #[test]
    fn a_radical_read_as_katakana_does_not_make_chinese_japanese() {
        let chinese = Some(Some(Source::ZhHans));
        assert_eq!(one("伽是i雀", "イ 尓 是 i 隹", "你 是 谁"), chinese);
        assert_eq!(one("他不兜了", "イ 也 不 見 了", "亻 也 不 见 了"), chinese);
        assert_eq!(one("云 卜", "ト イ レ", "卜 亻 匕"), Some(None));
    }

    #[test]
    fn a_short_label_that_reads_the_same_in_japanese_is_left_alone() {
        let same = [read(Some(Source::ZhHans), &[(0, 0, 40, "音量")]), read(None, &[(0, 0, 40, "音 量")])];
        assert_eq!(found(&same), [(None, "音 量".to_string())]);
        let simplified = [read(Some(Source::ZhHans), &[(0, 0, 40, "设置")]), read(None, &[(0, 0, 40, "没置")])];
        assert_eq!(found(&simplified), [(Some(Source::ZhHans), "设置".to_string())]);
    }

    #[test]
    fn english_with_a_stray_wide_letter_stays_with_the_main_language() {
        // 英語の画面のアイコンを、漢字・ハングル 1 字に読んだ物
        let reads = [
            read(Some(Source::Ko), &[(0, 0, 200, "口 Engineer 이")]),
            read(Some(Source::ZhHans), &[(0, 0, 200, "口 冫 Engineer")]),
            read(None, &[(0, 0, 200, "メ Engineer")]),
        ];
        assert_eq!(found(&reads), []);
    }

    #[test]
    fn a_part_the_korean_reader_missed_does_not_become_chinese() {
        // 実際の読み（2027-01-01）: 「게임 시작」の後ろの語を韓国語の OCR が落とし、中国語の OCR が「人《人」と読んだ
        let reads = [
            read(Some(Source::Ko), &[(40, 0, 40, "게임")]),
            read(Some(Source::ZhHans), &[(90, 0, 40, "人《人"), (400, 0, 80, "开始游戏")]),
        ];
        assert_eq!(
            found(&reads),
            [
                (Some(Source::Ko), "게임".to_string()),
                (None, "人《人".to_string()),
                (Some(Source::ZhHans), "开始游戏".to_string())
            ],
            "続きの語は訳さずに残し、離れた中国語は訳す"
        );
    }

    /// 1 か所を 3 つの OCR で読んだときの、決まった言語（返さなければ「main」）
    fn place(ko: &str, zh: &str, ja: &str) -> &'static str {
        let one = |s, t: &str| read(s, if t.is_empty() { &[] } else { &[(0, 0, 200, "")] }).into_text(t);
        let reads = [one(Some(Source::Ko), ko), one(Some(Source::ZhHans), zh), one(None, ja)];
        match decide(&reads, SUBS, &[]).first() {
            None => "main",
            Some(f) => f.source.map_or("ja", Source::code),
        }
    }

    trait IntoText {
        fn into_text(self, t: &str) -> Self;
    }
    impl IntoText for Read {
        fn into_text(mut self, t: &str) -> Self {
            self.1.iter_mut().for_each(|l| l.text = t.into());
            self
        }
    }

    #[test]
    fn textures_and_icons_read_as_letters_are_not_a_language() {
        // 英語の実画面 60 枚で、模様・アイコン・英字をハングル・漢字に読んだ物（2027-01-01）
        for ko in [
            "출수 출수 출수 출수* 수출 수출수출수출수출•十+十",
            "年1흏t월~으다",
            "수주릫",
            "서뼌색긌1“.-",
            "를특4회矍부들鞏S",
            "(6+20.§) +11 (v.결희결새부이@호흐吐삐(加/2편)1 , 1",
            "*넣를협§;돈류",
            "활크- 卜",
        ] {
            assert_eq!(place(ko, "", ""), "main", "{ko}");
        }
        for zh in ["戰黹", "》0欷辶0丿0", "G 刨旧 r 引", "到 n 囗喜 n 巳」", "到到0000", "到到000000"]
        {
            assert_eq!(place("", zh, ""), "main", "{zh}");
        }
        for ko in [
            "설정",
            "레벨 12",
            "제3장: 먼 길로들 卜가기",
            "어天겟밤 폭풍으로 다리가 무너졌百니 다",
            "변경 내용을 저징할까요?",
        ] {
            assert_eq!(place(ko, "", ""), "ko", "{ko}");
        }
        for zh in ["设置", "第三章．绕远路", "昨晚的暴风雨把桥冲垮了。", "等级 12", "要保存更改吗？"]
        {
            assert_eq!(place("", zh, ""), "zh-Hans", "{zh}");
        }
    }

    #[test]
    fn japanese_with_few_kana_is_not_chinese() {
        // 実画面の日本語の行（中国語の OCR はかなを落とし、新字体を旧字体に読む）
        for (zh, ja) in [
            ("晴天時．滴充電", "晴天時の1滴充電"),
            ("太陽光8時間．充電", "太陽光8時間の充電"),
            ("Ka 大規模改修．準備", "Ka 大規模改修の準備"),
            ("公式製品仕樣（2021", "公式製品仕様（2021"),
            ("履歷", "履歴"),
            ("一時非公開仞設定", "一時非公開の設定"),
        ] {
            assert_eq!(place("", zh, ja), "ja", "{ja}");
        }
    }

    #[test]
    fn a_place_the_main_language_reads_for_sure_stays_with_it() {
        let reads = [read(Some(Source::Ko), &[(0, 0, 200, "로나 기다"), (0, 100, 200, "게임 시작")])];
        let sure = sure_lines(
            &[
                Line { text: "Preparing to generate".into(), rect: Rect { x: 0, y: 0, w: 210, h: 20 } },
                Line { text: "7119J A124".into(), rect: Rect { x: 0, y: 100, w: 210, h: 20 } },
            ],
            Source::En,
        );
        assert_eq!(sure.len(), 1);
        let f = decide(&reads, SUBS, &sure);
        assert_eq!(f.iter().map(|f| f.lines[0].text.as_str()).collect::<Vec<_>>(), ["게임 시작"]);
        assert!(sure_lines(
            &[Line { text: "Einstellungen".into(), rect: Rect { x: 0, y: 0, w: 9, h: 9 } }],
            Source::De
        )
        .is_empty());
    }

    #[test]
    fn a_tall_misread_box_does_not_join_the_rows_inside_it() {
        // 大きな絵を 1 行に読んだ箱が、中の行をつないで 1 つの場所にしない
        let reads = [
            read(Some(Source::Ko), &[(0, 40, 90, "게임 시작"), (0, 120, 90, "변경 내용을")]),
            (
                Some(Source::ZhHans),
                vec![Line { text: "人".into(), rect: Rect { x: 0, y: 0, w: 300, h: 200 } }],
                vec![Vec::new()],
            ),
        ];
        assert_eq!(decide(&reads, SUBS, &[]).len(), 2);
    }

    #[test]
    fn columns_side_by_side_are_decided_apart() {
        let reads = [
            read(Some(Source::Ko), &[(0, 0, 90, "변경 내용을"), (300, 0, 120, "Save changes")]),
            read(Some(Source::ZhHans), &[(0, 0, 90, "刈"), (300, 0, 120, "Save changes")]),
        ];
        let f = decide(&reads, SUBS, &[]);
        assert_eq!(f.len(), 1);
        assert_eq!((f[0].source, f[0].area), (Some(Source::Ko), Rect { x: 0, y: 0, w: 90, h: 20 }));
    }

    #[test]
    fn a_line_without_a_real_word_waits_for_the_sub_languages() {
        for t in ["7119J A124", "01 21", "R 71", "AHO"] {
            assert!(doubtful(t, Source::En), "{t}");
        }
        for t in ["Start game", "Save changes?", "Settings", "Chapter 3: The Long Way"] {
            assert!(!doubtful(t, Source::En), "{t}");
        }
        assert!(doubtful("设 直", Source::Ko) && !doubtful("게임 시작", Source::Ko));
    }
}
