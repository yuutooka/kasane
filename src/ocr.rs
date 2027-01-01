//! OCR（Windows.Media.Ocr）。UI Automation で読めない文字（ターミナル・ゲーム・画像・独自描画）を、
//! 窓の取り込み画像から読む。
//!
//! 英語のエンジン（en-US が無ければ en-GB）を使う。日本語のエンジンは英語で誤りが多く 5〜6 倍遅い
//! （2026-10-03 実測: en-GB は UI 文字で CER 0〜4.6%、全画面 190 ms）。読む言語（設定 `source_lang`、lang.rs。試験的）が
//! 韓国語・中国語なら、その言語のエンジン（言語パックが要る）。読んだ行は、同じ段落の行を
//! 幾何でまとめてから翻訳に回す（調査 B: DeepL は OCR 行を先に束ねると 79 → 93 点）。
//!
//! 行のまとめ方・訳さない行の決まりは英語から始まった（大文字・文の終わりの「.」・語の数・英字の数）。中国語・韓国語の
//! 字（ハングル・漢字）は `lang` の決まりで数える（1 字を英字 2 字に・空白の無い漢字の並びは 2 字で 1 語に・「。」も
//! 文の終わりに）。英語の OCR はハングル・漢字を出さないので、英語の画面では前と同じ。

use windows::core::{Result, HSTRING};
use windows::Globalization::Language;
use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::OcrEngine;
use windows::Security::Cryptography::CryptographicBuffer;

use crate::geom::Rect;
use crate::lang::{self, Source};

/// 読んだ 1 行。座標は渡した絵の中の px。
#[derive(Clone, Debug)]
pub struct Line {
    pub text: String,
    pub rect: Rect,
}

/// 読んだ 1 語（行の中の語。座標は渡した絵の中の px）。
#[derive(Clone, Debug, Default)]
pub struct Word {
    pub text: String,
    pub rect: Rect,
    /// R1 の読みと位置で突き合わせて、合った（設計 wave3 §1。突き合わせていなければ false）
    pub sure: bool,
}

pub struct Ocr {
    engine: OcrEngine,
    pub language: String,
    /// 読む言語
    pub source: Source,
}

impl Ocr {
    /// 英語の OCR エンジンを作る。英語が入っていなければエラー。
    pub fn new() -> Result<Self> {
        Self::for_source(Source::En)
    }

    /// 言語 `source` の OCR エンジンを作る（`lang::Source::ocr_tags` の、入っている物を前から）。入っていなければエラー。
    pub fn for_source(source: Source) -> Result<Self> {
        // 開発用: 英語のほかの言語を、別の入っている OCR で読む（`KASANE_OCR_TAG=ja`。言語パックを入れる前に、漢字の画面の
        // 流れを日本語の OCR で試す）
        if let Some(tag) = std::env::var("KASANE_OCR_TAG").ok().filter(|_| source != Source::En) {
            return Self::for_tags(&[tag.as_str()], source);
        }
        if let Ok(e) = Self::for_tags(source.ocr_tags(), source) {
            return Ok(e);
        }
        // ラテン文字の言語は、英語の OCR でも読める（2026-12-31、合成の画面の CER: 独 0.5%・仏 1.4%・西 3.0%。誤りの多くは
        // アクセント）。キリル文字・ハングル・漢字は読めない
        if source.latin() && !source.english() {
            if let Ok(e) = Self::for_tags(Source::En.ocr_tags(), source) {
                return Ok(e);
            }
        }
        let why = if source == Source::En {
            "英語の OCR が入っていません（設定 > 時刻と言語 > 言語 で英語を追加）".to_string()
        } else {
            format!(
                "{}の OCR が入っていません（管理者の PowerShell で Add-WindowsCapability -Online -Name {}）",
                source.label(),
                source.ocr_capability()
            )
        };
        Err(windows::core::Error::new(windows::core::HRESULT(0x80004005u32 as i32), why))
    }

    /// 言語の名前 `tags`（BCP 47）の、入っている物を前から使うエンジン（`source` は覚えておくだけ）
    pub fn for_tags(tags: &[&str], source: Source) -> Result<Self> {
        for tag in tags {
            let lang = Language::CreateLanguage(&HSTRING::from(*tag))?;
            if OcrEngine::IsLanguageSupported(&lang)? {
                if let Ok(engine) = OcrEngine::TryCreateFromLanguage(&lang) {
                    return Ok(Self { engine, language: tag.to_string(), source });
                }
            }
        }
        Err(windows::core::Error::new(windows::core::HRESULT(0x80004005u32 as i32), "OCR の言語が入っていません"))
    }

    /// その言語の OCR が無く、英語の OCR で代わりに読むか（ラテン文字の言語だけ）
    pub fn borrowed(&self) -> bool {
        !self.source.english() && Source::En.ocr_tags().contains(&self.language.as_str())
    }

    /// 言語 `source` の OCR が入っているか
    pub fn available(source: Source) -> bool {
        source.ocr_tags().iter().any(|tag| {
            Language::CreateLanguage(&HSTRING::from(*tag))
                .and_then(|l| OcrEngine::IsLanguageSupported(&l))
                .unwrap_or(false)
        })
    }

    /// BGRA（上から下）の絵を読む。
    pub fn read(&self, bgra: &[u8], w: u32, h: u32) -> Result<Vec<Line>> {
        Ok(self.read_words(bgra, w, h)?.0)
    }

    /// `read` と同じだが、行ごとの語（文と箱。行の終わりのアイコンを捨てたあとの物）も返す（行と同じ数・同じ順）。
    pub fn read_words(&self, bgra: &[u8], w: u32, h: u32) -> Result<(Vec<Line>, Vec<Vec<Word>>)> {
        let max = OcrEngine::MaxImageDimension()?;
        if w == 0 || h == 0 || w > max || h > max {
            return Ok((Vec::new(), Vec::new()));
        }
        let buffer = CryptographicBuffer::CreateFromByteArray(bgra)?;
        let bitmap = SoftwareBitmap::CreateCopyFromBuffer(&buffer, BitmapPixelFormat::Bgra8, w as i32, h as i32)?;
        let result = self.engine.RecognizeAsync(&bitmap)?.get()?;
        // 字が傾いていると見た絵では、OCR は絵全体を回して読み、語の箱を回したあとの座標で返す（設計 layered-screens §4.1）。
        // 字の少ない絵では、水平の字にも 3〜8 度と言うことがある。その角度だけ、絵の真ん中を中心に回し戻す
        let angle = result.TextAngle().and_then(|a| a.Value()).unwrap_or(0.0);
        let turn = unrotation(angle, w as f32, h as f32);
        if std::env::var_os("KASANE_OCR_ANGLE").is_some() {
            eprintln!("OCR の角度 {angle:+.2}° {w}x{h}{}", if turn.is_some() { "（箱を回し戻す）" } else { "" });
        }
        let (mut lines, mut all_words) = (Vec::new(), Vec::new());
        for line in result.Lines()? {
            let mut found: Vec<(String, [f32; 4])> = Vec::new();
            for word in line.Words()? {
                let r = word.BoundingRect()?;
                let mut b = [r.X, r.Y, r.X + r.Width, r.Y + r.Height];
                if let Some(t) = &turn {
                    b = t.apply(b);
                }
                found.push((word.Text()?.to_string(), b));
            }
            // 行の終わりの、字と濃さの違う 1〜2 字（字のすぐ右のアイコンを字として読んだ物）は捨てる
            let keep = trim_trailing_icons(bgra, w as usize, h as usize, &found);
            found.truncate(keep);
            // 割れた語は英語の辞書でつなぐので、英語のときだけ
            let found = if self.source.english() { rejoin_split_words(found) } else { found };
            let boxes: Vec<Word> = found
                .into_iter()
                .map(|(text, r)| Word {
                    sure: false,
                    text,
                    rect: Rect {
                        x: r[0].floor() as i32,
                        y: r[1].floor() as i32,
                        w: (r[2].ceil() - r[0].floor()) as i32,
                        h: (r[3].ceil() - r[1].floor()) as i32,
                    },
                })
                .collect();
            if std::env::var_os("KASANE_OCR_RAW").is_some() {
                let ws: Vec<String> =
                    boxes.iter().map(|b| format!("{}[{},{})", b.text, b.rect.x, b.rect.x + b.rect.w)).collect();
                eprintln!("[ocr] {}", ws.join(" "));
            }
            // 語と語の隙間に面の境目（色の違う面・区切りの線）があれば、そこで別の行にする（横に並んだタブ・ボタン）
            for part in split_at_faces(bgra, w as usize, boxes) {
                let rect = part.iter().skip(1).fold(part[0].rect, |a, w| union(a, w.rect));
                // 中国語の OCR は 1 字ずつを語として返す: 漢字どうしの間には空白を置かない（`lang::join_words`）
                lines.push(Line { text: lang::join_words(part.iter().map(|w| w.text.as_str())), rect });
                all_words.push(part);
            }
        }
        Ok((lines, all_words))
    }
}

/// OCR の角度（度）を回し戻す変換（`unrotation`）
pub struct Unrotation {
    cx: f32,
    cy: f32,
    cos: f32,
    sin: f32,
}

/// `w` x `h` の絵の箱を `angle_deg` 度だけ回し戻す変換。0 度（OCR が絵を回していない）なら None
pub fn unrotation(angle_deg: f64, w: f32, h: f32) -> Option<Unrotation> {
    if !angle_deg.is_finite() || angle_deg == 0.0 {
        return None;
    }
    let t = angle_deg.to_radians() as f32;
    Some(Unrotation { cx: w / 2.0, cy: h / 2.0, cos: t.cos(), sin: t.sin() })
}

impl Unrotation {
    /// 箱 [x0, y0, x1, y1]（回したあとの座標）の真ん中を回し戻す。大きさは変えない（四隅を回して囲むと横長の語の箱が縦に
    /// 太り、上下の行とつながった）
    pub fn apply(&self, b: [f32; 4]) -> [f32; 4] {
        let (dx, dy) = ((b[0] + b[2]) / 2.0 - self.cx, (b[1] + b[3]) / 2.0 - self.cy);
        let (x, y) = (self.cx + dx * self.cos - dy * self.sin, self.cy + dx * self.sin + dy * self.cos);
        let (w, h) = ((b[2] - b[0]) / 2.0, (b[3] - b[1]) / 2.0);
        [x - w, y - h, x + w, y + h]
    }
}

/// 面の境目とみなす、地の色の距離（RGB の距離）
const FACE_DIFF: i32 = 40;
/// 地の色の違いを面の境目と見る、隙間の広さの下限（em の倍）。これより狭い隙間はふつうの語の間
const WORD_GAP_EM: f32 = 0.8;
/// 同じく、字の送り（`advance_of`）の倍。等幅の書体は語の間が 1 字分（0.6 em を超える）あくので、em だけで決めると
/// ふつうの語の間でも地の違いで切る（Z.A.T.O. 2026-11-16: ぼかした絵の上の「… Those constitute」「for」）
const GAP_ADVANCES: f32 = 1.6;

/// 字の送り（空白も 1 字に数えた、1 字あたりの幅 px）。4 字に満たなければ 0（決めない）
pub fn advance_of(text: &str, w: i32) -> f32 {
    let n = text.chars().count();
    if n >= 4 {
        w.max(0) as f32 / n as f32
    } else {
        0.0
    }
}

/// 横並びの札や本文の段間を、1 行の途中の空白と取り違えない。
/// 等幅の台詞では語間が行高を超えるので、両側の字の送りとも比べる。
/// 短い大文字の札は字幅が広い。同じ K2 の箱でも別の項目になりうる。
pub(crate) fn separate_runs(a: &Line, b: &Line) -> bool {
    let gap = b.rect.x - (a.rect.x + a.rect.w);
    if gap < a.rect.h.max(b.rect.h) {
        return false;
    }
    // ハングル・漢字の混ざる行は、今までどおり英字だけを数える
    let letters = |l: &Line| {
        if l.text.chars().any(lang::is_wide_letter) {
            l.text.chars().filter(char::is_ascii_alphabetic).count()
        } else {
            lang::letter_weight(&l.text)
        }
    };
    if letters(a) < 2 || letters(b) < 2 {
        return false;
    }
    let pitch = |l: &Line| l.rect.w as f32 / l.text.chars().count() as f32;
    let label = |l: &Line| l.text.chars().all(char::is_uppercase);
    let (left, right) = (pitch(a), pitch(b));
    gap as f32 > 2.0 * left.max(right)
        || (label(a) && label(b) && gap as f32 >= 1.5 * left.min(right))
}

/// 1 行の語（左から）を、語と語の隙間に面の境目（`face_boundary`）がある所で切る。語が無ければ空。
pub fn split_at_faces(bgra: &[u8], w: usize, words: Vec<Word>) -> Vec<Vec<Word>> {
    if words.is_empty() {
        return Vec::new();
    }
    let rect = words.iter().skip(1).fold(words[0].rect, |a, w| union(a, w.rect));
    let text = words.iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" ");
    let em = em_of(&text, rect.h);
    let advance = advance_of(&text, rect.w);
    let wide = lang::mostly_wide(&text);
    let mut out: Vec<Vec<Word>> = Vec::new();
    for word in words {
        match out.last_mut() {
            Some(run)
                if !face_boundary_in(
                    bgra,
                    w,
                    run.last().expect("runs are never empty").rect,
                    word.rect,
                    em,
                    advance,
                    wide,
                ) =>
            {
                run.push(word)
            }
            _ => out.push(vec![word]),
        }
    }
    out
}

/// 同じ高さに並ぶ 2 つの字の箱 `a`（左）と `b`（右）の隙間に、面の境目があるか（設計 wave3 §1.1: 横に並んだ別の札
/// ——タブ・ボタン——を 1 つの文にしない）。`px` は幅 `pw` の BGRA、箱はその中の座標、`em` は字の大きさ（`em_of`）。
/// 1. 隙間が `WORD_GAP_EM` em 以上かつ字の送り `advance` の `GAP_ADVANCES` 倍以上で、隙間のすぐ左と、すぐ右の地の色の距離が `FACE_DIFF` を超える（色の違う面。選んだ
///    タブとほかのタブ）。地の色は、箱の端をはさむ 4 px の幅の、字の箱のすぐ上・すぐ下 3 行の画素の中央値
/// 2. 隙間の中に、行の高さ（1.2 em）の 8 割以上にわたって地でない画素が続く細い物がある（縦・斜めの区切り線、
///    タブの縁）。字の線は語の箱の中にあるので当たらない。いちばん背の高い字（l・I・括弧）も 1 em に届かない。
///    1 行あたりの太さが行の高さの 35% を超える物（アイコン）と、字の箱の上端・下端のどちらかに届かない物（読み落とした
///    字が帯の下の縁とつながった物）は区切りに数えない
///
/// 両側の地がまだら（絵・写真の上の字: 画素の 6 割が中央値から `FACE_DIFF` 以内に入らない）なら、地が決まらないので
/// どちらも見ない（境目なしとする）。隙間が無い（重なる・接する）箱も境目なし。
#[cfg(test)]
pub fn face_boundary(px: &[u8], pw: usize, a: Rect, b: Rect, em: f32, advance: f32) -> bool {
    face_boundary_in(px, pw, a, b, em, advance, false)
}

/// 区切りの線とみなす細い物の幅の上限（em の倍）: ハングル・漢字の行だけ（`face_boundary_in` の `wide_text`）
const WIDE_SEPARATOR_EM: f32 = 0.2;

/// `face_boundary` に、行がハングル・漢字の文か（`wide_text`）を足した形。OCR が読み落とした漢字が語の隙間に残ると、その字の
/// 背の高い部分（「統」の糸へん）が 2 の区切りの線に見え、行を切っていた（2026-11-27 合成の繁体字の画面: 「系統設定」を
/// 「… ” 定」と読み、「定」だけを訳して「系統設」が残った）。ハングル・漢字の行では、区切りの線を幅 `WIDE_SEPARATOR_EM` em
/// までの物に限る（英字の行は前と同じ）。`wide_text` は行がハングル・漢字の文か
pub fn face_boundary_in(px: &[u8], pw: usize, a: Rect, b: Rect, em: f32, advance: f32, wide_text: bool) -> bool {
    let ph = (px.len() / 4 / pw.max(1)) as i32;
    let (gx0, gx1) = ((a.x + a.w).max(0), b.x.min(pw as i32));
    let (y0, y1) = (a.y.min(b.y).max(0), (a.y + a.h).max(b.y + b.h).min(ph));
    if gx1 <= gx0 || y1 - y0 < 4 || em < 4.0 {
        return false;
    }
    let at = |x: i32, y: i32| {
        let i = (y as usize * pw + x as usize) * 4;
        [px[i + 2] as i32, px[i + 1] as i32, px[i] as i32]
    };
    let dist2 = |p: [i32; 3], q: [i32; 3]| (0..3).map(|k| (p[k] - q[k]).pow(2)).sum::<i32>();
    // 帯 [x0, x1) の地の色: 字の箱のすぐ上の 3 行とすぐ下の 3 行（この行の字が無い）の画素の中央値と、平らか（6 割が
    // 中央値から `FACE_DIFF` 以内。絵・写真の上ならまだら）。箱の上下が絵の外なら、箱の高さの中で
    let ground = |x0: i32, x1: i32| -> Option<([i32; 3], bool)> {
        let (x0, x1) = (x0.max(0), x1.min(pw as i32));
        let mut rows: Vec<i32> = ((y0 - 3).max(0)..y0).chain(y1..(y1 + 3).min(ph)).collect();
        if rows.is_empty() {
            rows = (y0..y1).collect();
        }
        let pts: Vec<[i32; 3]> = rows.iter().flat_map(|&y| (x0..x1).map(move |x| at(x, y))).collect();
        if pts.is_empty() {
            return None;
        }
        let mut med = [0; 3];
        for (k, m) in med.iter_mut().enumerate() {
            let mut v: Vec<i32> = pts.iter().map(|p| p[k]).collect();
            v.sort_unstable();
            *m = v[v.len() / 2];
        }
        let flat = pts.iter().filter(|p| dist2(**p, med) <= FACE_DIFF * FACE_DIFF).count();
        Some((med, flat * 10 >= pts.len() * 6))
    };
    // 隙間のすぐ左・すぐ右の地: 箱の端をはさむ 4 px の幅の、字の箱の上下の行。箱の高さの中の柱では、OCR が読み落とした
    // 字（「C[ontr]ols」の ols、「Multi[p]la」の p）にかかって、字の色を地と取り違える。幅を広げると、なだらかに色の
    // 変わる地（明るさの勾配のある帯の「Energy Recharge Rate」）を境目と見る
    let (Some((left, flat_l)), Some((right, flat_r))) = (ground(gx0 - 2, gx0 + 2), ground(gx1 - 2, gx1 + 2)) else {
        return false;
    };
    // 両側ともまだら（絵・写真の上の字）なら、地が決まらないので見ない。片側が平らな面なら比べる（面と絵の境目も境目）
    if !flat_l && !flat_r {
        return false;
    }
    // 地の色の違いで切るのは、隙間がふつうの語の間より広いときだけ（2026-11-15: 半透明の帯の台詞が人物の絵の上を
    // 横切ると、語の間でも地が変わる。flashback の 1 行が「…deliver」「Take me to a place that」「represents …」の
    // 3 つに割れて別々に訳された。テストの札の間は 1.1 em、台詞の語の間は 0.3〜0.6 em）。区切り線（下の 2）は隙間の広さに
    // よらず見る
    let wide = (WORD_GAP_EM * em).max(GAP_ADVANCES * advance);
    if (gx1 - gx0) as f32 >= wide && dist2(left, right) > FACE_DIFF * FACE_DIFF {
        return true;
    }
    // 2. 行の高さ（1.2 em。箱の真ん中に置く）の帯で、地でない画素のつながり（8 近傍）
    let line_h = 1.2 * em;
    let cy = (y0 + y1) as f32 / 2.0;
    let (by0, by1) = (((cy - line_h / 2.0).floor() as i32).max(0), ((cy + line_h / 2.0).ceil() as i32).min(ph));
    let (gw, bh) = ((gx1 - gx0) as usize, (by1 - by0).max(0) as usize);
    let mut mask: Vec<bool> = (0..gw * bh)
        .map(|i| {
            let p = at(gx0 + (i % gw) as i32, by0 + (i / gw) as i32);
            dist2(p, left) > FACE_DIFF * FACE_DIFF && dist2(p, right) > FACE_DIFF * FACE_DIFF
        })
        .collect();
    let mut stack = Vec::new();
    for start in 0..mask.len() {
        if !mask[start] {
            continue;
        }
        mask[start] = false;
        stack.push(start);
        let (mut top, mut bottom, mut count) = (usize::MAX, 0, 0usize);
        let (mut left, mut right) = (usize::MAX, 0);
        while let Some(i) = stack.pop() {
            let (x, y) = (i % gw, i / gw);
            top = top.min(y);
            bottom = bottom.max(y);
            left = left.min(x);
            right = right.max(x);
            count += 1;
            for (dx, dy) in [(-1i32, -1i32), (0, -1), (1, -1), (-1, 0), (1, 0), (-1, 1), (0, 1), (1, 1)] {
                let (nx, ny) = (x as i32 + dx, y as i32 + dy);
                if nx >= 0 && ny >= 0 && (nx as usize) < gw && (ny as usize) < bh {
                    let j = ny as usize * gw + nx as usize;
                    if mask[j] {
                        mask[j] = false;
                        stack.push(j);
                    }
                }
            }
        }
        // 字の箱の上端と下端の両方に届く物だけ（読み落とした「p」が下の縁とつながった物は、上端に届かない）
        let rows = (bottom + 1 - top) as f32;
        let reach = ((y1 - y0) as f32 * 0.15).ceil() as i32;
        let (top, bottom) = (by0 + top as i32, by0 + bottom as i32);
        let thin = !wide_text || (right + 1 - left) as f32 <= (WIDE_SEPARATOR_EM * em).max(3.0);
        if rows >= 0.8 * line_h
            && (count as f32 / rows) <= 0.35 * line_h
            && top <= y0 + reach
            && bottom >= y1 - 1 - reach
            && thin
        {
            return true;
        }
    }
    false
}

/// 行の語 `words`（文と箱 [x0, y0, x1, y1]）のうち、頭から何語を残すか。行の終わりの、1〜2 字か記号まじりの語で、
/// 次のどれかに当たる物は字ではない（一覧の項目の名前のすぐ右のアイコンを「C」「[E」「C] [f]」と読んで、訳の終わりに
/// 付けていた）: 字の濃さ（地から 40 を超えて離れた画素の明るさの中央値）が 3 字以上の語と違う（字と地の差の 35%、
/// 20 以上）・箱が 3 字以上の語より 1.25 倍以上高い・1 字あたりの幅が字の高さの 1.5 倍を超える。
/// 濃さも大きさも同じ短い語（OK・No・a）は残す。
fn trim_trailing_icons(bgra: &[u8], w: usize, h: usize, words: &[(String, [f32; 4])]) -> usize {
    if words.len() < 2 || bgra.len() < w * h * 4 {
        return words.len();
    }
    let luma = |x: usize, y: usize| {
        let p = &bgra[(y * w + x) * 4..];
        (p[0] as i32 * 114 + p[1] as i32 * 587 + p[2] as i32 * 299) / 1000
    };
    let bx = |r: &[f32; 4]| {
        let c = |v: f32, m: usize| (v.max(0.0) as usize).min(m);
        (c(r[0], w), c(r[1], h), c(r[2].ceil(), w), c(r[3].ceil(), h))
    };
    // 地: 行ぜんぶの箱の中で、いちばん多い明るさ（8 刻み）
    let mut hist = [0u32; 32];
    for (_, r) in words {
        let (x0, y0, x1, y1) = bx(r);
        for y in y0..y1 {
            (x0..x1).for_each(|x| hist[(luma(x, y) / 8) as usize] += 1);
        }
    }
    let ground = (0..32).max_by_key(|&k| hist[k]).map_or(0, |k| k as i32 * 8 + 4);
    let ink = |r: &[f32; 4]| -> Option<i32> {
        let (x0, y0, x1, y1) = bx(r);
        let mut v: Vec<i32> = (y0..y1)
            .flat_map(|y| (x0..x1).map(move |x| (x, y)))
            .map(|(x, y)| luma(x, y))
            .filter(|l| (l - ground).abs() > 40)
            .collect();
        v.sort_unstable();
        (v.len() >= 6).then(|| v[v.len() / 2])
    };
    let long = |t: &str| t.chars().count() >= 3 && t.chars().all(|c| c.is_alphanumeric() || "'’.,-".contains(c));
    let mut text: Vec<i32> = words.iter().filter(|(t, _)| long(t)).filter_map(|(_, r)| ink(r)).collect();
    text.sort_unstable();
    let Some(&reference) = text.get(text.len() / 2) else { return words.len() };
    let near = ((reference - ground).abs() * 35 / 100).max(20);
    let tall = words.iter().filter(|(t, _)| long(t)).map(|(_, r)| r[3] - r[1]).fold(0.0, f32::max);
    let mut keep = words.len();
    while keep > 1 {
        let (t, r) = &words[keep - 1];
        let n = t.chars().count().max(1);
        let small = n <= 2 || !t.chars().all(|c| c.is_alphanumeric());
        let odd = ink(r).is_none_or(|l| (l - reference).abs() > near)
            || r[3] - r[1] >= 1.25 * tall
            || (r[2] - r[0]) / n as f32 > 1.5 * tall;
        if !(small && odd) || long(t) {
            break;
        }
        keep -= 1;
    }
    keep
}

/// 字間の広い字（等幅の大文字の見出し）で、OCR が 1 語を途中で割って読んだ所をつなぐ（「TIT LE」→「TITLE」、
/// 「CONTROL S」→「CONTROLS」、「S IGNAL」→「SIGNAL」。前は切れ端のまま訳し、「テイル・テ」「S はなし IGNAL」と描いた）:
/// 隣り合う 2 つか 3 つの語をつなぐと英語の辞書の語（`spell`）になり、元の語のどれかが辞書の語でなく、語の間が字の高さ
/// より狭いとき。1 字の語は a と I のほかは辞書の語とみなさない。最後の語の終わりの句読点はそのまま残す。辞書が使えなければ
/// 何もしない。
pub fn rejoin_split_words(words: Vec<(String, [f32; 4])>) -> Vec<(String, [f32; 4])> {
    if words.len() < 2 || crate::spell::known("word").is_none() {
        return words;
    }
    let core = |t: &str| t.trim_end_matches(['.', ',', ':', ';', '!', '?']).to_string();
    let letters = |t: &str| !t.is_empty() && t.chars().all(|c| c.is_ascii_alphabetic());
    // 2 字までの語は、よく使う短い語だけを語とみなす（辞書は「LE」「TS」も語とすることがある）
    const SHORT: [&str; 28] = [
        "a", "i", "am", "an", "as", "at", "be", "by", "do", "go", "he", "if", "in", "is", "it", "me", "my", "no", "of",
        "ok", "on", "or", "so", "to", "up", "us", "we", "hi",
    ];
    let word_ok = |t: &str| {
        let c = core(t);
        if c.chars().count() <= 2 {
            return SHORT.contains(&c.to_ascii_lowercase().as_str());
        }
        crate::spell::known(&c) == Some(true)
    };
    let joins = |parts: &[(String, [f32; 4])]| -> bool {
        // 最後の語のほかは英字だけ、最後の語は句読点を除いて英字だけ。語の間は字の高さより狭い
        let n = parts.len();
        let ok_text = parts[..n - 1].iter().all(|p| letters(&p.0)) && letters(&core(&parts[n - 1].0));
        let close =
            parts.windows(2).all(|w| w[1].1[0] - w[0].1[2] < (w[0].1[3] - w[0].1[1]).max(w[1].1[3] - w[1].1[1]));
        let joined: String = parts.iter().map(|p| core(&p.0)).collect();
        ok_text
            && close
            && joined.chars().count() >= 3
            && !parts.iter().all(|p| word_ok(&p.0))
            && crate::spell::known(&joined) == Some(true)
    };
    let mut out: Vec<(String, [f32; 4])> = Vec::with_capacity(words.len());
    let mut i = 0;
    while i < words.len() {
        let take = [3usize, 2].into_iter().find(|&k| i + k <= words.len() && joins(&words[i..i + k])).unwrap_or(1);
        let part = &words[i..i + take];
        let text: String = part.iter().map(|p| p.0.as_str()).collect();
        let r = part
            .iter()
            .skip(1)
            .fold(part[0].1, |a, p| [a[0].min(p.1[0]), a[1].min(p.1[1]), a[2].max(p.1[2]), a[3].max(p.1[3])]);
        out.push((text, r));
        i += take;
    }
    out
}

/// 数だけ・数と単位だけ・英字が 1 字までの行か（それだけでは訳さない。前の行の続きなら文に入れる）。ハングル・漢字は
/// 1 字を英字 2 字に数える（`lang::letter_weight`: 1 字の札「攻」も訳す）。
pub fn value_only(text: &str) -> bool {
    lang::letter_weight(text) < 2 || looks_like_value(text)
}

/// キーの名前（設定の画面のキーの割り当ての欄。訳さない）
const KEY_NAMES: [&str; 23] = [
    "NUM", "ENTER", "CTRL", "SHIFT", "ALT", "TAB", "ESC", "SPACE", "DEL", "INS", "HOME", "END", "PGUP", "PGDN", "UP",
    "DOWN", "LEFT", "RIGHT", "DOUBLE", "MOUSE1", "MOUSE2", "MOUSE3", "MOUSE4",
];

/// キーの名前だけの札か（設計 wave3 §1.1。訳さない: 「NUM ENTER」を「番号入力」と訳していた）。全部大文字で、キーの語
/// （`KEY_NAMES`・MOUSE5・F1〜F12・英数字 1 字）と `+` `-` 空白だけの文。「ENTER THE CODE」「SPACE STATION」は
/// キーでない語を含むので当たらない。
pub fn key_names(text: &str) -> bool {
    let t = text.trim();
    if t.is_empty() || !t.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || " +-".contains(c)) {
        return false;
    }
    let key = |w: &str| {
        KEY_NAMES.contains(&w)
            || w == "MOUSE5"
            || w.len() == 1
            || w.strip_prefix('F').and_then(|n| n.parse::<u8>().ok()).is_some_and(|n| (1..=12).contains(&n))
    };
    let words: Vec<&str> = t.split([' ', '+', '-']).filter(|w| !w.is_empty()).collect();
    !words.is_empty() && words.iter().all(|w| key(w)) && words.iter().any(|w| w.len() > 1 || t.contains(['+', '-']))
}

/// 数と単位だけの行か（訳さずに残す: ゲームの数値の欄「45/min」「x2」「12.5 s」「+15 HP」）。数字があり、字は単位らしい
/// 短い語（4 字以下）が 1 つだけ。「45/min」を訳して「451分」と描いていた。
/// 数より前にある 2 字以上の語は単位でなく項目の名前（「Drag: 2」「Leg 6」、読み違えた「Thru* 165」）: 訳す。前は
/// これも数値の欄とみなして英語のまま残し、ステータスの欄で訳された行と英語の行が混ざった（ユーザー 2026-11-27:
/// 数だけの物だけを外し、語の入った物はふつうに訳す）
pub fn looks_like_value(text: &str) -> bool {
    let t = text.trim();
    let Some(first_digit) = t.find(|c: char| c.is_ascii_digit()) else {
        return false;
    };
    let words: Vec<&str> = t.split(|c: char| !c.is_ascii_alphabetic()).filter(|w| !w.is_empty()).collect();
    let label = t[..first_digit].chars().filter(|c| c.is_ascii_alphabetic()).count() >= 2;
    !label
        && words.len() <= 1
        && words.iter().all(|w| w.len() <= 4)
        && t.chars().all(|c| c.is_ascii_alphanumeric() || " .,:/%+-*()~".contains(c) || c == '×')
}

/// 「;」で終わる行が、折り返した英語の文か（「got 90k downloads in just the first month;」）。語のほとんどが綴りの辞書にあり、
/// 冠詞・前置詞などのつなぎの語を含み、コードの記号が無く、プログラムの文の頭の語（`return`・`SELECT`）で始まらない物だけ。
/// どちらとも言えない行はコードと見る（コードを訳すほうが、文を 1 行残すより悪い）
fn sentence_with_semicolon(t: &str) -> bool {
    const LINKS: [&str; 24] = [
        "the", "a", "an", "of", "to", "and", "or", "is", "are", "was", "were", "for", "in", "on", "at", "by", "from", "with",
        "that", "this", "it", "you", "your", "not",
    ];
    // 英語の文の頭にも来る語（for・if・while・do・use・this・new）も入れる: 迷ったらコード
    const STARTS: [&str; 44] = [
        "return", "import", "export", "from", "package", "using", "use", "include", "public", "private", "protected", "static",
        "final", "const", "let", "var", "val", "mut", "int", "void", "char", "bool", "float", "double", "long", "short",
        "string", "auto", "unsigned", "typedef", "struct", "class", "enum", "new", "delete", "throw", "yield", "await",
        "goto", "case", "for", "if", "while", "do",
    ];
    if !t.ends_with(';') || t.contains(['=', '{', '}', '[', ']', '<', '>', '\\', '_', '|', '$', '#']) || t.contains("::") {
        return false;
    }
    let words: Vec<&str> =
        t.split_whitespace().map(|w| w.trim_matches(|c: char| !c.is_ascii_alphanumeric())).filter(|w| !w.is_empty()).collect();
    let Some(first) = words.first() else { return false };
    let shouted = first.len() >= 2 && first.chars().all(|c| c.is_ascii_uppercase());
    !shouted
        && !STARTS.contains(first)
        && words.iter().any(|w| LINKS.contains(&w.to_ascii_lowercase().as_str()))
        && crate::pipeline::clearly_english(t)
}

/// コマンド・パス・コードだけの行か（訳さずに残す。ターミナルでよく出る）。
pub fn looks_like_code(text: &str) -> bool {
    let t = text.trim();
    // シェルのプロンプト
    let prompt = t.starts_with("PS ") && t.contains(":\\")
        || t.starts_with("$ ")
        || t.starts_with("> ")
        || t.starts_with("C:\\")
        || t.starts_with("~/")
        || t.starts_with("./");
    // コンパイラの診断の左の溝（「   | ^^^^^ help: …」「42 | let x = …」）
    let gutter = t.starts_with('|')
        || t.split_once('|').is_some_and(|(n, _)| !n.is_empty() && n.trim().chars().all(|c| c.is_ascii_digit()));
    if prompt || gutter {
        return true;
    }
    // コードらしい形: 行末が ; { }、または () :: => -> == != を含む（「;」で終わる英語の文は別）
    if t.ends_with([';', '{', '}']) && !sentence_with_semicolon(t) || ["()", "::", "=>", "->", "==", "!="].iter().any(|p| t.contains(p)) {
        return true;
    }
    let total = t.chars().filter(|c| !c.is_whitespace()).count().max(1);
    let symbols = t.chars().filter(|c| "{}[]=<>|&*#$\\/_`~^%@".contains(*c)).count();
    let words = t.split_whitespace().count();
    // コードの記号が多いか、空白の無い長い塊（パス・URL・識別子）だけ
    // 塊の中の「. / \ _ =」だけを見る（文の終わりの「.」は数えない: 「point-and-click adventure.」は文の終わりの行）。
    // ハングル・漢字のある塊は文（空白の無い中国語の文の「版本1.2」）
    let inner = t.split_whitespace().any(|w| {
        !w.chars().any(lang::is_wide_letter)
            && w.trim_end_matches(['.', ',', ';', ':', '!', '?', ')', '"', '\'']).contains(['/', '\\', '_', '.', '='])
    });
    symbols * 100 >= total * 15 || (words <= 2 && total >= 16 && inner)
}

/// 字の間をあけた題（「F l a s h B a c k」）の切れ端か: 空白で切った語が 2 つ以上あり、みな英字 1 字。字をつないだ
/// 語を返す（2026-11-16: 切れ端「s h」を訳す側が「はぁ」と訳した）
pub fn letter_spaced(text: &str) -> Option<String> {
    let toks: Vec<&str> = text.split_whitespace().collect();
    // ハングル・漢字の 1 字の語（「나 너」・1 字ずつの中国語）は字の間をあけた題ではない
    (toks.len() >= 2
        && toks
            .iter()
            .all(|t| t.chars().count() == 1 && t.chars().all(|c| c.is_alphabetic() && !lang::is_wide_letter(c))))
    .then(|| toks.concat())
}

/// 「キー: 値」の形の行か（YAML・設定の行: 「name: Login to Azure」「with:」「acrName: myregistry」）。キーは空白の無い
/// 識別子で、小文字か「_」で始まる（札の「Note:」「Status:」は当たらない）。頭に一覧の「-」があってもよい
fn key_value_line(text: &str) -> bool {
    let t = text.trim().trim_start_matches(['-', ' ']);
    let Some((key, _)) = t.split_once(':') else { return false };
    let key = key.trim_end();
    !key.is_empty()
        && key.chars().next().is_some_and(|c| c.is_ascii_lowercase() || c == '_')
        && key.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

/// 行ごとに、コードの枠の中の行か（2026-11-16: 画面のコードの枠の YAML の「steps:」「- name: Login to Azure」
/// 「with:」が訳された。1 行ずつ見ると文にも見える）。上下に続く行（間が行の高さの 2.5 倍まで、左右が重なる）の
/// まとまりが 3 行以上で、その 6 割以上がコード（`looks_like_code`）か「キー: 値」の行で、6 字以上の行の 7 割以上の
/// 字の送りが中央値から 5% 以内（等幅の字）なら、まとまりの行はみなコード。コードの行が 8 割以上なら、等幅でなくても
/// 外す。`words` は行ごとの語（`lines` と同じ順。無ければ空）: 語の位置が 1 字ずつの升にそろうまとまりは、OCR が記号を
/// 落としても分かる形（`code_cue`）まで数え、升にそろわない行（上の普通の文）を外して見る
pub fn code_blocks(lines: &[Line], words: &[Vec<Word>]) -> Vec<bool> {
    let n = lines.len();
    let mut group: Vec<usize> = (0..n).collect();
    fn root(g: &mut [usize], i: usize) -> usize {
        let mut i = i;
        while g[i] != i {
            g[i] = g[g[i]];
            i = g[i];
        }
        i
    }
    let ems: Vec<f32> = lines.iter().map(|l| em_of(&l.text, l.rect.h)).collect();
    for i in 0..n {
        for j in i + 1..n {
            let (a, b) = (lines[i].rect, lines[j].rect);
            let em = ems[i].max(ems[j]);
            let gap = (b.y - (a.y + a.h)).max(a.y - (b.y + b.h)) as f32;
            // 左右は 4 em ずつ広げて重なるか（同じ行の切れ端「name:」と「Login to Azure」、字下げの違う行）
            let reach = (4.0 * em) as i32;
            let side = a.x - reach < b.x + b.w && b.x - reach < a.x + a.w;
            if gap <= 3.0 * em && side {
                let (ri, rj) = (root(&mut group, i), root(&mut group, j));
                group[ri] = rj;
            }
        }
    }
    let roots: Vec<usize> = (0..n).map(|i| root(&mut group, i)).collect();
    let mut out = vec![false; n];
    for r in 0..n {
        let members: Vec<usize> = (0..n).filter(|&i| roots[i] == r).collect();
        if std::env::var_os("KASANE_CODE_DEBUG").is_some() && !members.is_empty() && members.len() < 3 {
            let t: Vec<String> = members.iter().map(|&i| format!("{}@{:?}", lines[i].text, lines[i].rect)).collect();
            eprintln!("[code] small {t:?}");
        }
        if members.len() < 3 {
            continue;
        }
        if words.len() == n {
            if let Some(on) = on_one_grid(&members, words) {
                // 同じ高さの切れ端（「const total」と「items.length;」、「def」と「read(path):」）は、左からつないで 1 行と見る
                let mut order = on.clone();
                order.sort_by_key(|&i| lines[i].rect.x);
                let mut rows: Vec<(Rect, Vec<usize>)> = Vec::new();
                for i in order {
                    match rows.iter_mut().find(|(r, _)| same_row(r, &lines[i].rect)) {
                        Some(row) => row.1.push(i),
                        None => rows.push((lines[i].rect, vec![i])),
                    }
                }
                let is_code = |row: &[usize]| {
                    let whole = row.iter().map(|&i| lines[i].text.as_str()).collect::<Vec<_>>().join(" ");
                    code_cue(&whole)
                        || row.iter().any(|&i| looks_like_code(&lines[i].text) || key_value_line(&lines[i].text))
                };
                if rows.len() >= 3 && rows.iter().filter(|r| is_code(&r.1)).count() * 10 >= rows.len() * 6 {
                    // コードの行のすぐ隣（行の高さの 1.5 倍まで）の切れ端も、升から外れて読まれただけの続き
                    let mut found = on;
                    let mut k = 0;
                    while k < found.len() {
                        let a = lines[found[k]].rect;
                        out[found[k]] = true;
                        for (i, l) in lines.iter().enumerate() {
                            let gap = (l.rect.x - (a.x + a.w)).max(a.x - (l.rect.x + l.rect.w));
                            if !found.contains(&i) && same_row(&a, &l.rect) && gap * 2 <= a.h * 3 {
                                found.push(i);
                            }
                        }
                        k += 1;
                    }
                    continue;
                }
            }
        }
        let code = members.iter().filter(|&&i| looks_like_code(&lines[i].text) || key_value_line(&lines[i].text)).count();
        let mut adv: Vec<f32> = members
            .iter()
            .filter(|&&i| lines[i].text.chars().count() >= 6)
            .map(|&i| advance_of(&lines[i].text, lines[i].rect.w))
            .filter(|a| *a > 0.0)
            .collect();
        adv.sort_by(f32::total_cmp);
        let med = adv.get(adv.len() / 2).copied().unwrap_or(0.0);
        let even = |i: usize| (advance_of(&lines[i].text, lines[i].rect.w) / med - 1.0).abs() <= 0.05;
        let mono = adv.len() >= 3 && adv.iter().filter(|a| (*a / med - 1.0).abs() <= 0.05).count() * 10 >= adv.len() * 7;
        if std::env::var_os("KASANE_CODE_DEBUG").is_some() {
            let texts: Vec<&str> = members.iter().map(|&i| lines[i].text.as_str()).collect();
            eprintln!("[code] {} lines, code {code}, mono {mono} adv {adv:?}: {texts:?}", members.len());
        }
        if (code * 10 >= members.len() * 6 && mono) || code * 10 >= members.len() * 8 {
            // まとまりの中でも、比例の字の普通の文（コードの前置きの 1 行など）は外さない
            for i in members {
                let t = &lines[i].text;
                out[i] = looks_like_code(t) || key_value_line(t) || t.chars().count() < 6 || (mono && even(i));
            }
        }
    }
    out
}

/// 真ん中の高さがそろう（1 つの行の切れ端）
fn same_row(a: &Rect, b: &Rect) -> bool {
    ((a.y * 2 + a.h) - (b.y * 2 + b.h)).abs() <= a.h.min(b.h)
}

/// 等幅のまとまりの中だけで使う、コードらしい形: OCR が「=」「{」を落としても残る所を見る。1 行だけでは文と区別が
/// つかないので、`looks_like_code` には入れない。
fn code_cue(text: &str) -> bool {
    let t = text.trim();
    let name = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.'));
    let mut toks = t.split_whitespace();
    let (first, second, third) = (toks.next().unwrap_or(""), toks.next().unwrap_or(""), toks.next());
    // 注釈・「const total」・「if (total」・「lines = file」・「for line in lines:」（文の「…:」は、頭が大文字）
    if ["//", "/*", "*/", "<!--", "#include", "#!", "# "].iter().any(|p| t.starts_with(p))
        || (name(first) && second == "=")
        || (matches!(first, "def" | "class" | "if" | "elif" | "else:" | "for" | "while" | "with" | "try:" | "except")
            && t.ends_with(':'))
        || (matches!(first, "const" | "let" | "var") && name(second) && third.is_none())
        || (matches!(first, "if" | "for" | "while" | "switch" | "catch") && second.starts_with('('))
    {
        return true;
    }
    // 呼び出し「showMessage("There」「list.push(」。「item(s)」「text(old」は文にもある
    t.split_once('(').is_some_and(|(head, rest)| {
        let f = head.rsplit(char::is_whitespace).next().unwrap_or("");
        let inner_capital = f.chars().skip(1).any(|c| c.is_ascii_uppercase()) && f.chars().any(|c| c.is_ascii_lowercase());
        name(f) && (rest.starts_with(['"', '\'', ')']) || inner_capital || f.contains(['_', '.']))
    })
}

/// 等幅の字の升: 1 字の幅と、その行でいちばん外れた語のずれ（1 字の幅の倍）。語の真ん中は、等幅なら「行の頭からの
/// 字数」に比例する（2026-12-22 の実測: 等幅 0.05 まで、比例の書体は 5 語で 0.14 から）。
fn char_grid(words: &[Word]) -> Option<(f32, f32)> {
    let mut at = 0.0f32;
    let points: Vec<(f32, f32)> = words
        .iter()
        .map(|w| {
            let n = w.text.chars().count() as f32;
            let p = (at + n / 2.0, w.rect.x as f32 + w.rect.w as f32 / 2.0);
            at += n + 1.0;
            p
        })
        .collect();
    let n = points.len() as f32;
    let (mx, my) = (points.iter().map(|p| p.0).sum::<f32>() / n, points.iter().map(|p| p.1).sum::<f32>() / n);
    let spread: f32 = points.iter().map(|p| (p.0 - mx).powi(2)).sum();
    let pitch = points.iter().map(|p| (p.0 - mx) * (p.1 - my)).sum::<f32>() / spread;
    if points.len() < 2 || !(pitch > 2.0) {
        return None;
    }
    let worst = points.iter().map(|p| (p.1 - my - pitch * (p.0 - mx)).abs()).fold(0.0, f32::max) / pitch;
    Some((pitch, worst))
}

/// `members` のうち、同じ 1 つの升（等幅の字の桁）に語がそろう行。語が 8 つに満たなければ None（たまたまそろう）。
fn on_one_grid(members: &[usize], words: &[Vec<Word>]) -> Option<Vec<usize>> {
    // 升は、語がいちばん多い等幅の行から決める
    let (base, pitch) = members
        .iter()
        .filter_map(|&i| char_grid(&words[i]).filter(|g| g.1 <= 0.1 && words[i].len() >= 4).map(|g| (i, g.0)))
        .max_by_key(|&(i, _)| words[i].len())?;
    let left = |w: &Word| w.rect.x as f32 + w.rect.w as f32 / 2.0 - w.text.chars().count() as f32 / 2.0 * pitch;
    let origin = left(&words[base][0]);
    let fits = |w: &Word| {
        let col = (left(w) - origin) / pitch;
        (col - col.round()).abs() <= 0.2
    };
    let on: Vec<usize> = members.iter().copied().filter(|&i| !words[i].is_empty() && words[i].iter().all(fits)).collect();
    (on.iter().map(|&i| words[i].len()).sum::<usize>() >= 8).then_some(on)
}

/// Windows の OCR が 1 行を 2 つに分けた所をつなぐ（引用符・省略記号のあとの広めの空白で分けることがある:
/// 「I can't...」と「remember a thing.」）。同じ行の高さで、右の切れ端が小文字で始まるか、左が「,」「...」で
/// 終わり、隙間が行の高さの 2 倍以内のとき。右が大文字で始まる切れ端（同じ行に並んだ札・メニュー）と、間に面の
/// 境目がある切れ端（`apart(左, 右)`。`face_boundary`）はつながない。戻り値はつないだ行と、つないだ数。
pub fn join_row_continuations(lines: Vec<Line>, apart: &dyn Fn(&Line, &Line) -> bool) -> (Vec<Line>, usize) {
    // 左から並べる（上から並べると、左の行より数 px 上にある短い続き「for」が先に来て、つなげなかった。Z.A.T.O. 2026-11-16）。
    // 続きは、左にある行のうち、隙間のいちばん狭い物につなぐ
    let mut sorted = lines;
    sorted.sort_by_key(|l| (l.rect.x, l.rect.y));
    let mut out: Vec<Line> = Vec::new();
    let mut joined = 0;
    for l in sorted {
        let next = out.iter_mut().filter(|a| {
            let overlap = (a.rect.y + a.rect.h).min(l.rect.y + l.rect.h) - a.rect.y.max(l.rect.y);
            let h = a.rect.h.min(l.rect.h).max(1);
            let gap = l.rect.x - (a.rect.x + a.rect.w);
            let first = l.text.trim_start_matches(['"', '\'', '\u{201c}', '\u{2018}', '(']).chars().next();
            let prev = a.text.trim_end();
            let cont = first.is_some_and(char::is_lowercase)
                || prev.ends_with(',')
                || prev.ends_with("...")
                || prev.ends_with('\u{2026}')
                || prev.ends_with(lang::WIDE_CONTINUES);
            overlap * 10 >= h * 6 && gap >= 0 && gap <= 2 * a.rect.h.max(l.rect.h) && cont && !apart(a, &l)
        });
        match next.min_by_key(|a| l.rect.x - (a.rect.x + a.rect.w)) {
            Some(a) => {
                a.text = lang::join_words([a.text.trim_end(), l.text.trim_start()]);
                a.rect = union(a.rect, l.rect);
                joined += 1;
            }
            None => out.push(l),
        }
    }
    out.sort_by_key(|l| (l.rect.y + l.rect.h / 2, l.rect.x));
    (out, joined)
}

/// 2 つの矩形を囲む矩形。
pub fn union(a: Rect, b: Rect) -> Rect {
    let (x0, y0) = (a.x.min(b.x), a.y.min(b.y));
    let (x1, y1) = ((a.x + a.w).max(b.x + b.w), (a.y + a.h).max(b.y + b.h));
    Rect { x: x0, y: y0, w: x1 - x0, h: y1 - y0 }
}

/// 同じ段落の行をまとめる（調査 B の ocrgroup.py と同じ規則に、揃え方を足した）:
/// 同じ列（左端・中心・右端のどれかの差が 0.6 行高以内）、次の行が 1.45 行高以内に始まる、前の行が文で終わって
/// いない（終わっていても、次が小文字で始まるか、前がハイフン・カンマで終わるなら続き）。
/// 中央・右揃え（ゲームの対話・字幕・選択肢）は左端がそろわないので、左端だけで見ると 1 行ずつ別の文になり、
/// 行ごとに訳して大きさも地もばらばらになっていた（architecture-next §17・M6）。ただし中央揃えで並んだメニューの
/// 項目をつながないよう、中央・右だけでそろうときは、続きの印があるか、前の行が 5 語以上で文で終わっていないこと。
pub fn group(lines: &[Line]) -> Vec<Vec<Line>> {
    group_with(lines, &|_, _| false, &|_, _| false, &|_| false)
}

/// `group` に、画素の手がかり `same_item(上の行, 下の行)`（2 つの行が同じ 1 つの札・帯・ボタンの中にあるか）を
/// 足した形。文面では別の文に見える短い 2 行（「Recovered Text / Message」: 縦に並んだメニューの項目と区別が
/// つかない）も、同じ札の中にあれば 1 つの文にする。どちらの行も 4 語まで、上の行が文で終わっていないときだけ
/// （札の中の名前と本文・見出しと説明はつながない）。
///
/// `differ(上の行, 下の行)` は、2 つの行の字の色がはっきり違うか（White Night Dream 2026-11-16: 薄い色の題「White Night
/// Dream」と濃い色の項目「Continue」が 1 つの文になり、字の色も 2 行まとめて濃い方になった）。違えば、文の続きの印
/// （小文字で始まる・ハイフンか読点で終わる）が無いかぎり、別の文にする。
///
/// `starts(行)` は、箇条書きの印のあった行か（`split_bullet`）。いつも新しい段落を始める。
pub fn group_with(
    lines: &[Line],
    same_item: &dyn Fn(&Line, &Line) -> bool,
    differ: &dyn Fn(&Line, &Line) -> bool,
    starts: &dyn Fn(&Line) -> bool,
) -> Vec<Vec<Line>> {
    let mut sorted: Vec<&Line> = lines.iter().collect();
    sorted.sort_by_key(|l| (l.rect.y, l.rect.x));
    let mut groups: Vec<Vec<Line>> = Vec::new();
    // 札の中の行として（画素の手がかりで）つないだ段落（一覧として分け直さない）
    let mut on_item: Vec<bool> = Vec::new();
    for l in sorted {
        let mut placed = false;
        let open = if starts(l) { 0 } else { groups.len() };
        for (g, by_item) in groups.iter_mut().zip(on_item.iter_mut()).take(open) {
            let last = g.last().expect("groups are never empty");
            let (a, b) = (last.rect, l.rect);
            // 数だけの行・キーの名前だけの行から文は始まらない
            if g.len() == 1 && (value_only(&last.text) || key_names(&last.text)) {
                continue;
            }
            let dy = (b.y - a.y) as f32;
            let lh = a.h.max(b.h) as f32;
            let near = |p: i32, q: i32| ((p - q).abs() as f32) <= 0.6 * lh;
            let left = near(a.x, b.x);
            // 中心の差（2 倍の座標で比べる）
            let centre = ((2 * a.x + a.w - 2 * b.x - b.w).abs() as f32) <= 1.2 * lh;
            let right = near(a.x + a.w, b.x + b.w);
            let prev = last.text.trim_end();
            // 中国語の「。！？：」も文の終わり、「，、」も続きの印（大文字・小文字の無い字は、ほかの手がかりで）
            let ends = (prev.ends_with(['.', '!', '?', ':']) || prev.ends_with(lang::WIDE_ENDS))
                && !prev.ends_with("...")
                && !hangs(prev);
            let cont = l.text.chars().next().is_some_and(|c| c.is_lowercase())
                || prev.ends_with(['-', ','])
                || prev.ends_with(lang::WIDE_CONTINUES)
                || hangs(prev);
            // 1〜2 語の行（名前・見出し・ラベル）のあとに大文字で始まる行が来たら別の文（チャットの名前と本文）。語の数は
            // 空白の無い漢字の並びを 2 字で 1 語に（`lang::word_count`）
            let label = lang::word_count(prev) <= 2 && !cont;
            let column = left || ((centre || right) && (cont || lang::word_count(prev) >= 5));
            // 字の大きさが同じくらいか: 箱の高さそのものではなく、行の字から見込む字の大きさで比べる（小文字だけの行
            // 「once more.」は箱が半分ほどの高さになり、前は別の文になって、訳も小さな字になっていた）
            let (ea, eb) = (em_of(&last.text, a.h), em_of(&l.text, b.h));
            let em = ea.max(eb);
            let step = baseline_of(&l.text, b, eb) - baseline_of(&last.text, a, ea);
            // 中国語・韓国語の文は行の間が広い（行の送りが 1.5〜1.8 em。英語は 1.2〜1.35 em）
            let pitch =
                if lang::mostly_wide(&last.text) && lang::mostly_wide(&l.text) { WIDE_LINE_PITCH } else { 1.35 };
            // 字の大きさが違っても、文の続きの印（次の行が小文字で始まる・前の行がハイフンか読点で終わる）があれば
            // 同じ文（大きな色付きの見出しから本文の小さな字へ続く文: 「3 billion people in 190+ counties」→「to the
            // Manuals content.」。前は大きさの違いで切れて、本文の切れ端だけを訳し、意味が変わった。2026-12-07 の
            // Web ページ）
            let lower_next = l.text.chars().next().is_some_and(|c| c.is_lowercase());
            let sized = (ea - eb).abs() <= 0.35 * em || lower_next || prev.ends_with(['-', ',']);
            let near_below = dy > 0.0 && step > 0.0 && step <= pitch * em + 4.0 && sized;
            let words = lang::word_count;
            let item = near_below
                && g.len() == 1
                && (left || centre || right)
                && !ends
                && words(prev) <= 4
                && words(&l.text) <= 4
                && same_item(last, l);
            // 数だけの行（「29th」「1,200 G」）が続きになるのは、前の行が続く形のときだけ（「Appointment on the /
            // 29th」。札の名前の下の数値「Gold / 1,200 G」は別のまま: 数値は訳さずに残す）
            // キーの名前だけの行（「NUM ENTER」）は、続きとしても文に入れない（訳さずに残す）
            let value = value_only(&l.text);
            if key_names(&l.text) {
                continue;
            }
            // 大きい字の短い行（見出し）の下に、小さな字の大文字で始まる行が来たら別の文（見出しと本文）。前は見出しが
            // 文で終わっていないので本文につながり、「「世界医療知識啓発デー」「世界医療知識啓発デー」は毎年…」と題が
            // 2 回入った（2026-12-07 の Web ページ: 見出しの大文字は本文より 17% 高い）。小文字で始まる行は続きのまま
            let heading = ea >= 1.12 * eb && words(prev) <= 12 && !lower_next && !cont;
            let joins =
                (column && !label && near_below && (!ends || cont) && (!value || cont) && !heading) || (item && !value);
            let marked = l.text.chars().next().is_some_and(|c| c.is_lowercase())
                || prev.ends_with(['-', ','])
                || prev.ends_with(lang::WIDE_CONTINUES);
            if joins && (marked || !differ(last, l)) {
                *by_item |= item && !(column && !label && near_below && (!ends || cont) && (!value || cont));
                g.push(l.clone());
                placed = true;
                break;
            }
        }
        if !placed {
            groups.push(vec![l.clone()]);
            on_item.push(false);
        }
    }
    // 一覧（メニューの項目・やることの並び）は 1 行ずつ: 2 行以上で、どの行も 5 語まで・大文字か数字で始まり、文の
    // 終わり（.!?）も続きの印（読点・ハイフン・冠詞や前置詞で終わる）も無い段落（OpenTTD のグラフのメニュー
    // 「Operating profit graph / Income graph / …」が 1 つの文として訳されていた。2026-11-16）
    let mut out: Vec<Vec<Line>> = Vec::new();
    for (g, by_item) in groups.into_iter().zip(on_item) {
        if !by_item && g.len() >= 2 && g.iter().all(|l| list_item(&l.text)) {
            out.extend(g.into_iter().map(|l| vec![l]));
        } else {
            out.push(g);
        }
    }
    out.sort_by_key(|g| (g[0].rect.y / 40, g[0].rect.x));
    out
}

/// ハングル・漢字の行どうしの、同じ段落とみなす行の送りの上限（em の倍。`group_with`）
const WIDE_LINE_PITCH: f32 = 1.8;

/// 箇条書きの印（`split_bullet`）。「-」「*」は、文の頭の記号・掛け算・符号のこともあるので入れない
const BULLETS: [char; 13] = ['•', '◦', '▪', '▫', '‣', '⁃', '●', '○', '■', '□', '∙', '·', '・'];

pub fn split_bullet(line: &mut Line, words: &[Word]) -> bool {
    let is_mark = |t: &str| !t.is_empty() && t.chars().all(|c| BULLETS.contains(&c));
    let text = line.text.trim_start();
    let rest = text.trim_start_matches(BULLETS);
    if rest.len() == text.len() || !rest.starts_with(char::is_whitespace) || !rest.chars().any(char::is_alphanumeric) {
        return false;
    }
    let mut row: Vec<&Word> = words.iter().collect();
    row.sort_by_key(|w| w.rect.x);
    let Some(k) = row.iter().position(|w| !is_mark(w.text.trim())).filter(|k| *k > 0) else { return false };
    let right = line.rect.x + line.rect.w;
    let x = row[k].rect.x;
    if x <= line.rect.x || x >= right {
        return false;
    }
    line.text = rest.trim_start().to_string();
    line.rect = Rect { x, w: right - x, ..line.rect };
    true
}

/// 一覧の 1 行らしいか（`group_with`）: 5 語まで、頭の印（- • * ·）を除いて大文字か数字（大文字の無いハングル・漢字は
/// その字）で始まり、文の終わり・読点・ハイフン・続く語（`hangs`）で終わらない
fn list_item(text: &str) -> bool {
    let t = text.trim().trim_start_matches(['-', '\u{2022}', '*', '\u{00b7}', ' ']);
    let words: usize =
        t.split_whitespace().filter(|w| w.chars().any(char::is_alphanumeric)).map(lang::word_count).sum();
    (1..=5).contains(&words)
        && t.chars().next().is_some_and(|c| c.is_uppercase() || c.is_ascii_digit() || lang::is_wide_letter(c))
        && !t.ends_with(['.', '!', '?', ',', ';', ':', '-'])
        && !t.ends_with(lang::WIDE_ENDS)
        && !t.ends_with(lang::WIDE_CONTINUES)
        && !hangs(t)
}

/// 行の箱の高さ `h` から見込む字の大きさ（em）。箱は字にぴったりなので、行に背の高い字（大文字・数字・b d f h k l t）
/// と下に出る字（g j p q y）があるかで、em に対する高さが変わる（両方 0.93・上だけ 0.72・下だけ 0.71・どちらも無い 0.50）。
/// ハングル・漢字・かなは em の箱のほぼ全部の高さ（両方と同じ）。
pub fn em_of(text: &str, h: i32) -> f32 {
    let wide = text.chars().any(lang::is_wide_letter);
    let up = wide
        || text.chars().any(|c| {
            c.is_uppercase()
                || c.is_ascii_digit()
                || lang::is_accented(c) && !"çøæœ".contains(c)
                || "bdfhklt()[]{}/|!?\"'бйёф".contains(c)
        });
    let down = wide || text.chars().any(|c| "gjpqy()[]{}/|,;çруцщдф".contains(c));
    let ratio = match (up, down) {
        (true, true) => 0.93,
        (true, false) => 0.72,
        (false, true) => 0.71,
        (false, false) => 0.50,
    };
    h as f32 / ratio
}

fn baseline_of(text: &str, r: Rect, em: f32) -> f32 {
    let down = text.chars().any(|c| "gjpqy()[]{}/|,;çруцщдф".contains(c) || lang::is_wide_letter(c));
    (r.y + r.h) as f32 - if down { 0.21 * em } else { 0.0 }
}

/// 行の終わりが、次の行へ続く形か: 所有の 's、冠詞・前置詞・接続詞、敬称の略（Dr. Mr.）。大文字で始まる語を
/// 並べた見出し・項目の名前（「The Victim's / Belongings」「Assistance from Dr. / Byron」）が幅で折れたとき、
/// 次の行が大文字で始まっても同じ文（前は別の文に分かれ、「被害者の」「所持品」と別々に訳していた）。
fn hangs(prev: &str) -> bool {
    const WORDS: [&str; 38] = [
        "a", "an", "the", "of", "to", "from", "for", "and", "or", "in", "on", "at", "by", "with", "into", "your", "my",
        "his", "her", "their", "our", "its", "is", "are", "was", "be", "not", "no", "as", "than", "dr.", "mr.", "mrs.",
        "ms.", "st.", "vs.", "no.", "&",
    ];
    let Some(last) = prev.split_whitespace().last() else { return false };
    let w = last.trim_matches(['"', '\u{201c}', '\u{201d}', '(', ')']).to_lowercase();
    WORDS.contains(&w.as_str()) || w.ends_with("'s") || w.ends_with("\u{2019}s")
}

/// Web ページの OCR では、リンク色などの書式境界で同じ見た目の行が複数の枠に分かれることがある。
/// 近接して同じ高さにある枠を先に一行へまとめ、その後に折り返し行を段落化する。
pub fn group_web(lines: &[Line], starts: &dyn Fn(&Line) -> bool) -> Vec<Vec<Line>> {
    let mut sorted: Vec<&Line> = lines.iter().collect();
    sorted.sort_by_key(|l| (l.rect.y, l.rect.x));
    let mut rows: Vec<Line> = Vec::new();
    for line in sorted {
        let row = rows.iter_mut().rev().find(|row| {
            let overlap = (row.rect.y + row.rect.h).min(line.rect.y + line.rect.h) - row.rect.y.max(line.rect.y);
            let min_h = row.rect.h.min(line.rect.h).max(1);
            let gap = line.rect.x - (row.rect.x + row.rect.w);
            overlap * 2 >= min_h && gap >= 0 && gap <= row.rect.h.max(line.rect.h) * 2
                && !separate_runs(row, line) && !starts(line)
        });
        if let Some(row) = row {
            append_inline(&mut row.text, &line.text);
            let x0 = row.rect.x.min(line.rect.x);
            let y0 = row.rect.y.min(line.rect.y);
            let x1 = (row.rect.x + row.rect.w).max(line.rect.x + line.rect.w);
            let y1 = (row.rect.y + row.rect.h).max(line.rect.y + line.rect.h);
            row.rect = Rect { x: x0, y: y0, w: x1 - x0, h: y1 - y0 };
        } else {
            rows.push(line.clone());
        }
    }
    group_with(&rows, &|_, _| false, &|_, _| false, starts)
}

fn append_inline(out: &mut String, text: &str) {
    let text = text.trim();
    if text.is_empty() {
        return;
    }
    let attaches_left = text.starts_with(['.', ',', ';', ':', '!', '?', '%', ')', ']', '}', '\'', '’', '”']);
    if !out.is_empty() && !attaches_left && !out.ends_with(['-', '‐', '‑']) {
        out.push(' ');
    }
    out.push_str(text);
}

/// ターミナルの行をまとめる。ターミナルの出力は 1 行 1 件のログが多いので、折り返された行だけをつなぐ:
/// 同じ列で次の行がすぐ下にあり、前の行が見えている中でいちばん長い行の 6 割以上あって文で終わっていないか、
/// 次の行が小文字で始まるか、前の行がハイフン・カンマで終わるとき。
pub fn group_wrapped(lines: &[Line]) -> Vec<Vec<Line>> {
    let widest = lines.iter().map(|l| l.rect.w).max().unwrap_or(0) as f32;
    let mut groups: Vec<Vec<Line>> = Vec::new();
    let mut sorted: Vec<&Line> = lines.iter().collect();
    sorted.sort_by_key(|l| (l.rect.y, l.rect.x));
    for l in sorted {
        if let Some(g) = groups.last_mut() {
            let last = g.last().expect("groups are never empty");
            let lh = last.rect.h.max(l.rect.h) as f32;
            let dy = (l.rect.y - last.rect.y) as f32;
            let same_column = ((last.rect.x - l.rect.x).abs() as f32) <= 0.6 * lh;
            let prev = last.text.trim_end();
            let ends = prev.ends_with(['.', '!', '?', ':']) && !prev.ends_with("...") && !hangs(prev);
            let wrapped = last.rect.w as f32 >= 0.6 * widest && !ends;
            let cont =
                l.text.chars().next().is_some_and(|c| c.is_lowercase()) || prev.ends_with(['-', ',']) || hangs(prev);
            if same_column && dy > 0.0 && dy <= 1.45 * lh + 4.0 && (wrapped || cont) {
                g.push(l.clone());
                continue;
            }
        }
        groups.push(vec![l.clone()]);
    }
    groups
}

/// まとめた行をつなげた文。行末のハイフンで切れた単語はつなぐ（Whisper- / ing → Whispering）。中国語の行どうしは
/// 空白を置かずにつなぐ（`lang::space_between`）。
pub fn join(group: &[Line]) -> String {
    let mut out = String::new();
    for l in group {
        let t = l.text.trim();
        if out.ends_with('-') && t.chars().next().is_some_and(|c| c.is_lowercase()) {
            out.pop();
            out.push_str(t);
        } else {
            if !out.is_empty() && lang::space_between(&out, t) {
                out.push(' ');
            }
            out.push_str(t);
        }
    }
    // 別の切れ端として読まれ、あとでつないだ語の切れ端（「CONTROL」と「S」）も、辞書でつなぎ直す
    rejoin_split_text(&out)
}

/// 文の中の、割れた語をつなぎ直す（`rejoin_split_words` の文だけの形。語の間の広さは見ない）。
pub fn rejoin_split_text(text: &str) -> String {
    let words: Vec<(String, [f32; 4])> =
        text.split(' ').filter(|w| !w.is_empty()).map(|w| (w.to_string(), [0.0, 0.0, 0.0, 1.0])).collect();
    if words.len() < 2 {
        return text.to_string();
    }
    rejoin_split_words(words).into_iter().map(|w| w.0).collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
pub(crate) mod tests {
    /// `text` だけを `at` に、Segoe UI の `px` で描いた `w` x `h` の絵（BGRA）と、字の画素を囲む箱。
    fn drawn(text: &str, at: (i32, i32), px: i32, w: i32, h: i32) -> (Vec<u8>, Rect) {
        use windows::core::w;
        use windows::Win32::Foundation::{COLORREF, RECT};
        use windows::Win32::Graphics::Gdi::*;
        const BG: u32 = 0x0028_241e;
        let bgra = unsafe {
            let dc = CreateCompatibleDC(None);
            let mut info = BITMAPINFO::default();
            info.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
            (info.bmiHeader.biWidth, info.bmiHeader.biHeight) = (w, -h);
            (info.bmiHeader.biPlanes, info.bmiHeader.biBitCount) = (1, 32);
            let mut bits = std::ptr::null_mut();
            let bmp = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0).unwrap();
            let old = SelectObject(dc, bmp.into());
            let brush = CreateSolidBrush(COLORREF(BG));
            FillRect(dc, &RECT { left: 0, top: 0, right: w, bottom: h }, brush);
            let font = CreateFontW(
                -px, 0, 0, 0, FW_NORMAL.0 as i32, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS,
                ANTIALIASED_QUALITY, 0, w!("Segoe UI"),
            );
            let old_font = SelectObject(dc, font.into());
            SetBkMode(dc, TRANSPARENT);
            SetTextColor(dc, COLORREF(0x00e4_ecec));
            let mut line: Vec<u16> = text.encode_utf16().collect();
            let mut r = RECT { left: at.0, top: at.1, right: w, bottom: h };
            DrawTextW(dc, &mut line, &mut r, DT_LEFT | DT_SINGLELINE);
            let _ = GdiFlush();
            let bgra = std::slice::from_raw_parts(bits as *const u8, (w * h * 4) as usize).to_vec();
            SelectObject(dc, old_font);
            SelectObject(dc, old);
            let _ = DeleteObject(font.into());
            let _ = DeleteObject(brush.into());
            let _ = DeleteObject(bmp.into());
            let _ = DeleteDC(dc);
            bgra
        };
        let ink = |i: usize| bgra[i * 4 + 1] > 0x90;
        let (mut x0, mut y0, mut x1, mut y1) = (w, h, 0, 0);
        for i in (0..(w * h) as usize).filter(|&i| ink(i)) {
            let (x, y) = (i as i32 % w, i as i32 / w);
            (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x + 1), y1.max(y + 1));
        }
        (bgra, Rect { x: x0, y: y0, w: x1 - x0, h: y1 - y0 })
    }

    /// 字の少ない絵では、OCR が水平の字を「3〜8 度傾いている」と見て、絵を回した座標の箱を返す（「Keep」だけの 960x540 の
    /// 絵で 34〜50 px 下）。箱は、絵の字の所で返す
    #[test]
    fn boxes_are_where_the_letters_are_even_when_the_ocr_takes_few_letters_for_tilted_ones() {
        let ocr = super::Ocr::new().unwrap();
        for (text, at, px, w, h) in [
            ("Keep", (88, 394), 26, 960, 540),
            ("Keep y", (88, 394), 26, 960, 540),
            ("Keep your", (88, 394), 26, 960, 540),
            ("Options", (1620, 60), 26, 1920, 1080),
            ("Continue", (150, 820), 34, 1920, 1080),
            ("Keep your", (40, 14), 26, 360, 60),
        ] {
            let (bgra, ink) = drawn(text, at, px, w, h);
            let (lines, words) = ocr.read_words(&bgra, w as u32, h as u32).unwrap();
            assert_eq!(lines.len(), 1, "{text}: {lines:?}");
            let middle = |r: Rect| (r.y * 2 + r.h) / 2;
            for r in [lines[0].rect, words[0].iter().map(|w| w.rect).reduce(union).unwrap()] {
                let (dx, dy) = (r.x - ink.x, middle(r) - middle(ink));
                assert!(dx.abs() <= 4 && dy.abs() <= 4, "{text}（{w}x{h}）: 字 {ink:?}、箱 {r:?}");
                assert!(r.h <= ink.h + 8, "{text}: 箱が縦に太らない（字 {}、箱 {}）", ink.h, r.h);
            }
        }
    }

    #[test]
    fn latin_languages_are_read_by_the_english_ocr_when_their_own_is_missing() {
        for source in [lang::Source::De, lang::Source::Fr, lang::Source::Es] {
            let ocr = super::Ocr::for_source(source).unwrap();
            assert_eq!(ocr.source, source, "読んだ文は、その言語として訳す");
            assert_eq!(ocr.borrowed(), !super::Ocr::available(source));
        }
        if !super::Ocr::available(lang::Source::Ru) {
            assert!(super::Ocr::for_source(lang::Source::Ru).is_err(), "キリル文字は英語の OCR では読めない");
        }
    }

    #[test]
    fn cyrillic_and_accents_use_the_same_height_rules() {
        // 「р у ц щ д ф」は下に、「б ф й ё」は上に出る
        assert_eq!(super::em_of("всё", 72), super::em_of("hall", 72));
        assert_eq!(super::em_of("рука", 71), super::em_of("pas", 71));
        assert_eq!(super::em_of("für", 72), super::em_of("hall", 72));
        let l = |t: &str, x: i32, w: i32| super::Line { text: t.into(), rect: super::Rect { x, y: 0, w, h: 20 } };
        assert!(super::separate_runs(&l("Файл", 0, 40), &l("Правка", 120, 60)));
        // 「œ ø ç」は x の高さ。数の「0」を「ø」と読んだ所は、字の並びとみなさない（実画面の状態の行）
        assert_eq!(super::em_of("cœur", 50), super::em_of("cur", 50));
        assert!(!super::separate_runs(&l("ø.99.", 0, 50), &l("1:1.oø", 120, 60)));
    }

    #[test]
    fn a_title_that_wraps_after_a_hanging_word_is_one_sentence() {
        let line = |t: &str, x, y, w| Line { text: t.into(), rect: Rect { x, y, w, h: 24 } };
        let joined = |a: &str, b: &str| {
            let g = group(&[line(a, 100, 100, 200), line(b, 100, 134, 120)]);
            g.len() == 1
        };
        assert!(joined("The Victim's", "Belongings"));
        assert!(joined("Assistance from Dr.", "Byron"));
        assert!(joined("Investigate the", "Gang History"));
        // 同じ札の中にあると画素で分かれば、文面では決められない 2 行もつなぐ（長い行・文で終わる行はつながない）
        let on_card = |a: &str, b: &str| {
            group_with(&[line(a, 100, 100, 200), line(b, 100, 134, 120)], &|_, _| true, &|_, _| false, &|_| false).len() == 1
        };
        assert!(!joined("Recovered Text", "Message"));
        assert!(on_card("Recovered Text", "Message"));
        assert!(!on_card("Nancy", "Hello there, how are you today?"));
        assert!(!on_card("All done.", "Next chapter"));
        // 小文字だけの行（箱が低い）も、前の行の続き
        let low = group(&[
            line("lowers his head", 100, 100, 300),
            Line { text: "once more.".into(), rect: Rect { x: 100, y: 140, w: 120, h: 13 } },
        ]);
        assert_eq!(low.len(), 1);
        // 数だけの行は、前の行が続く形のときだけ文に入る
        assert!(joined("Appointment on the", "29th"));
        assert!(!joined("Gold earned today", "1,200 G"));
        assert!(!joined("29th", "Investigate the gang"));
        // 名前の行と本文・縦に並んだメニューの項目は、これまでどおり別
        assert!(!joined("Nancy", "Hello there, how are you today?"));
        assert!(!joined("New Game", "Options"));
        assert!(!joined("All done.", "Next chapter"));
    }

    #[test]
    fn a_bullet_is_split_from_its_line() {
        let word = |t: &str, x, w| Word { text: t.into(), rect: Rect { x, y: 10, w, h: 14 }, sure: false };
        let split = |text: &str, words: &[Word]| {
            let mut l = Line { text: text.into(), rect: Rect { x: 71, y: 8, w: 300, h: 18 } };
            split_bullet(&mut l, words).then_some((l.text, l.rect.x, l.rect.x + l.rect.w))
        };
        let row = [word("•", 71, 6), word("Mods:", 91, 51), word("work", 147, 60)];
        assert_eq!(split("• Mods: work", &row), Some(("Mods: work".into(), 91, 371)));
        let row = [word("○", 71, 6), word("Old", 91, 51), word("PCs", 147, 60)];
        assert_eq!(split("○ Old PCs", &row), Some(("Old PCs".into(), 91, 371)));
        // 印だけの行・印と本文が 1 語の行・文の中の印・符号は、そのまま
        assert_eq!(split("•", &[word("•", 71, 6)]), None);
        assert_eq!(split("•Mods: work", &[word("•Mods:", 71, 71), word("work", 147, 60)]), None);
        assert_eq!(split("Home • News", &[word("Home", 71, 40), word("•", 120, 6), word("News", 140, 50)]), None);
        assert_eq!(split("- 5 gold", &[word("-", 71, 6), word("5", 91, 10), word("gold", 110, 60)]), None);
    }

    #[test]
    fn a_word_split_by_wide_letter_spacing_is_joined_again() {
        if crate::spell::known("word").is_none() {
            return;
        }
        let w = |t: &str, x0: f32, x1: f32| (t.to_string(), [x0, 0.0, x1, 16.0]);
        let texts = |ws: Vec<(String, [f32; 4])>| ws.into_iter().map(|w| w.0).collect::<Vec<_>>();
        assert_eq!(texts(super::rejoin_split_words(vec![w("TIT", 0.0, 40.0), w("LE", 50.0, 75.0)])), ["TITLE"]);
        assert_eq!(
            texts(super::rejoin_split_words(vec![w("CONTROL", 0.0, 100.0), w("S", 110.0, 120.0)])),
            ["CONTROLS"]
        );
        assert_eq!(
            texts(super::rejoin_split_words(vec![w("NO", 0.0, 30.0), w("S", 45.0, 55.0), w("IGNAL", 65.0, 130.0)])),
            ["NO", "SIGNAL"]
        );
        assert_eq!(texts(super::rejoin_split_words(vec![w("CREDI", 0.0, 70.0), w("TS.", 80.0, 110.0)])), ["CREDITS."]);
        // 2 つとも辞書の語・間が広い・数字まじりは、つながない
        assert_eq!(texts(super::rejoin_split_words(vec![w("in", 0.0, 20.0), w("to", 30.0, 50.0)])), ["in", "to"]);
        assert_eq!(
            texts(super::rejoin_split_words(vec![w("CONTROL", 0.0, 100.0), w("S", 140.0, 150.0)])),
            ["CONTROL", "S"]
        );
        assert_eq!(texts(super::rejoin_split_words(vec![w("a", 0.0, 10.0), w("dwarf", 20.0, 70.0)])), ["a", "dwarf"]);
        assert_eq!(super::rejoin_split_text("CONTROL S"), "CONTROLS");
        assert_eq!(
            super::rejoin_split_text("To start with, it's a yellow dwarf."),
            "To start with, it's a yellow dwarf."
        );
    }

    #[test]
    fn an_icon_read_as_a_letter_after_the_text_is_dropped() {
        // 明るい地に黒い字の語 2 つと、すぐ右に茶色のアイコン（「C」と読まれた）
        let (w, h) = (200usize, 30usize);
        let mut px = vec![220u8; w * h * 4];
        let mut fill = |x0: usize, x1: usize, c: [u8; 3]| {
            for y in 8..22 {
                for x in (x0..x1).filter(|x| x % 3 < 2) {
                    px[(y * w + x) * 4..(y * w + x) * 4 + 3].copy_from_slice(&c);
                }
            }
        };
        fill(10, 70, [30, 30, 30]);
        fill(78, 130, [30, 30, 30]);
        fill(136, 160, [70, 110, 150]);
        fill(170, 186, [30, 30, 30]);
        let word = |t: &str, x0: f32, x1: f32| (t.to_string(), [x0, 6.0, x1, 24.0]);
        let words = [word("Lucifero's", 10.0, 70.0), word("Notebook", 78.0, 130.0), word("C", 136.0, 160.0)];
        assert_eq!(super::trim_trailing_icons(&px, w, h, &words), 2);
        // 字と同じ濃さの短い語は残す
        let words = [word("Press", 10.0, 70.0), word("button", 78.0, 130.0), word("OK", 170.0, 186.0)];
        assert_eq!(super::trim_trailing_icons(&px, w, h, &words), 3);
        // 字と同じ濃さでも、字より背が高い・1 字にしては幅が広い物（線で描いたアイコン）は捨てる
        let tall = |t: &str, x0: f32, x1: f32| (t.to_string(), [x0, 2.0, x1, 28.0]);
        let words = [
            word("Press", 10.0, 70.0),
            word("button", 78.0, 130.0),
            tall("C]", 170.0, 186.0),
            tall("[f]", 170.0, 186.0),
        ];
        assert_eq!(super::trim_trailing_icons(&px, w, h, &words), 2);
        let words = [word("Press", 10.0, 70.0), word("button", 78.0, 130.0), word("C", 136.0, 186.0)];
        assert_eq!(super::trim_trailing_icons(&px, w, h, &words), 2);
    }

    #[test]
    fn key_name_labels_are_not_translated() {
        for t in ["NUM ENTER", "DOUBLE + K", "CTRL+SHIFT+P", "NUM -", "F12", "MOUSE4", "ALT + TAB", "PGUP"] {
            assert!(key_names(t), "{t}");
        }
        for t in ["ENTER THE CODE", "SPACE STATION", "Enter", "OK", "HOME SWEET HOME", "Next Unit", "A"] {
            assert!(!key_names(t), "{t}");
        }
        // 続きの行としても文に入らない（上の札の名前と、下のキーの欄）
        let l = |text: &str, x: i32, y: i32| Line { text: text.into(), rect: Rect { x, y, w: 90, h: 13 } };
        let groups = group(&[l("Draw/holster", 200, 446), l("NUM ENTER", 200, 462)]);
        assert_eq!(groups.len(), 2);
    }

    #[test]
    fn numbers_with_a_unit_are_not_translated() {
        for t in ["45/min", "x2", "12.5 s", "+15 HP", "100%", "3 / 10", "1,200 G"] {
            assert!(looks_like_value(t), "{t}");
        }
        for t in ["Level 5 boss", "Max Energy", "Save 2 files", "Wave 3 of 10"] {
            assert!(!looks_like_value(t), "{t}");
        }
        // 数より前の語は項目の名前（ステータスの欄）: 訳す
        for t in ["Drag: 2", "Leg 6", "Thru* 165", "HP: 50"] {
            assert!(!looks_like_value(t) && !value_only(t), "{t}");
        }
        assert!(value_only("2") && value_only("0.65") && value_only("1,500"));
    }

    use super::*;

    fn line(text: &str, x: i32, y: i32) -> Line {
        Line { text: text.into(), rect: Rect { x, y, w: 300, h: 18 } }
    }

    #[test]
    fn code_lines_are_left_alone() {
        assert!(looks_like_code(r"PS C:\Profiles\example> cargo build --release"));
        assert!(looks_like_code("$ git status"));
        assert!(looks_like_code(r"C:\Profiles\example\dev\kasane\target\release\kasane.exe"));
        assert!(looks_like_code("fn main() { println!(\"{}\", x); }"));
        assert!(!looks_like_code("Compiling kasane v0.1.0 finished in 3.2 s"));
        assert!(looks_like_code("| ^^^^^ help: if this is intentional, prefix it with an underscore: `_count`"));
        assert!(looks_like_code("42 | let count = items.len()"));
        assert!(!looks_like_code("Sizes: small | medium | large"));
        assert!(!looks_like_code("Save changes to Untitled?"));
        assert!(!looks_like_code("Don't show this again"));
    }

    #[test]
    fn a_sentence_that_ends_with_a_semicolon_is_not_code() {
        if crate::spell::known("hello").is_none() {
            return; // 英語の綴りの辞書が無い PC では、前と同じくコードと見る
        }
        for text in [
            "got 90k downloads in just the first month;",
            "your address or username and signature;",
            "Step 1 is for the first 2 teams. We may add up to 10 teams in total;",
            "The advantages of the new engine are;",
        ] {
            assert!(!looks_like_code(text), "{text}");
        }
        for text in [
            "return a or b from the list;",
            "import name from the module;",
            "SELECT name FROM users WHERE name IS NOT NULL;",
            "public static final string name;",
            "let total = the sum of all items;",
            "sort the list by_key(line, word);",
            "Start-Sleep -Seconds 4;",
            "continue;",
            "if the list is empty {",
        ] {
            assert!(looks_like_code(text), "{text}");
        }
    }

    #[test]
    fn terminal_lines_join_only_when_wrapped() {
        let l = |text: &str, x, y, w| Line { text: text.into(), rect: Rect { x, y, w, h: 24 } };
        let lines = vec![
            l("Compiling serde v1.0.210", 120, 0, 288),
            l("Compiling project v0.1.0 (C:\\dev\\project)", 120, 24, 564),
            l("The variable count is never used, so the compiler suggests renaming it", 87, 100, 840),
            l("to _count or removing it. Nothing else needs your attention right now.", 87, 124, 840),
            l("On branch main", 87, 200, 168),
            l("Your branch is ahead of 'origin/main' by 2 commits.", 87, 224, 612),
        ];
        let texts: Vec<String> = group_wrapped(&lines).iter().map(|g| join(g)).collect();
        assert_eq!(texts.len(), 5, "{texts:?}");
        assert!(texts[2].starts_with("The variable count") && texts[2].ends_with("right now."));
        assert_eq!(texts[3], "On branch main");
    }

    #[test]
    fn mixed_sizes_join_on_a_continuation_but_a_heading_stays_apart() {
        let sized = |text: &str, y: i32, h: i32| Line { text: text.into(), rect: Rect { x: 20, y, w: 300, h } };
        // 大きな色付きの書き出しから、小さな本文へ続く文
        let lead = vec![
            sized("350 medical experts", 100, 30),
            sized("continually update The Manuals'", 136, 18),
            sized("content to reflect the most current.", 160, 18),
        ];
        let texts: Vec<String> = group(&lead).iter().map(|g| join(g)).collect();
        assert_eq!(texts, ["350 medical experts continually update The Manuals' content to reflect the most current."]);
        // 太い見出しと、大文字で始まる本文
        let titled = vec![
            sized("Global Medical Knowledge Awareness Day", 100, 22),
            sized("Global Medical Knowledge Awareness Day takes place", 128, 19),
            sized("annually on October 15th.", 150, 19),
        ];
        let texts: Vec<String> = group(&titled).iter().map(|g| join(g)).collect();
        assert_eq!(
            texts,
            ["Global Medical Knowledge Awareness Day", "Global Medical Knowledge Awareness Day takes place annually on October 15th."]
        );
    }

    #[test]
    fn groups_paragraph_lines_and_keeps_columns_apart() {
        let lines = vec![
            line("The export couldn't be finished because the", 20, 100),
            line("destination folder is read-only.", 20, 122),
            line("Gold: 40", 600, 100),
            line("Choose another folder.", 20, 150),
            line("Toby", 20, 200),
            line("I still need two more potions before we go.", 20, 222),
            line("Whisper-", 20, 300),
            line("ing Woods", 20, 322),
        ];
        let g = group(&lines);
        let texts: Vec<String> = g.iter().map(|g| join(g)).collect();
        assert!(
            texts.contains(&"The export couldn't be finished because the destination folder is read-only.".to_string())
        );
        assert!(texts.contains(&"Gold: 40".to_string()));
        assert!(
            texts.contains(&"Choose another folder.".to_string()),
            "a new sentence after a full stop starts a new unit"
        );
        assert!(texts.contains(&"Whispering Woods".to_string()));
        assert!(texts.contains(&"Toby".to_string()), "a name line stays apart from the message: {texts:?}");
    }

    #[test]
    fn a_line_ocr_split_after_an_ellipsis_is_joined_again() {
        let at = |text: &str, x: i32, w: i32| Line { text: text.into(), rect: Rect { x, y: 100, w, h: 20 } };
        // 「I can't...」と「remember a thing.」: 右が小文字で始まる
        let (lines, n) =
            join_row_continuations(vec![at("remember a thing.", 160, 150), at("I can't...", 40, 100)], &|_, _| false);
        assert_eq!(n, 1);
        assert_eq!(lines[0].text, "I can't... remember a thing.");
        assert_eq!(lines[0].rect, Rect { x: 40, y: 100, w: 270, h: 20 });
        // 同じ行に並んだ札（大文字で始まる）・離れすぎた切れ端はつながない
        assert_eq!(join_row_continuations(vec![at("File", 0, 30), at("Edit", 50, 30)], &|_, _| false).1, 0);
        assert_eq!(join_row_continuations(vec![at("Money,", 0, 50), at("and more", 200, 60)], &|_, _| false).1, 0);
        // 別の行（高さが重ならない）はつながない
        let below = Line { text: "and so on".into(), rect: Rect { x: 150, y: 130, w: 80, h: 20 } };
        assert_eq!(join_row_continuations(vec![at("Wait,", 40, 100), below], &|_, _| false).1, 0);
    }

    #[test]
    fn a_wide_spaced_typewriter_line_split_at_word_gaps_is_one_line_again() {
        // Z.A.T.O. の字の間の広い等幅の書体: 語の間が 1 字半ほどあき、OCR が 3 つに分けた
        // 画素も見る: 地は一様で、語の間に区切りは無い（面の境目で分けない）
        let at = |text: &str, x: i32, w: i32| Line { text: text.into(), rect: Rect { x, y: 120, w, h: 22 } };
        let pieces =
            vec![at("very unusual star?", 685, 285), at("Did you know that our Sun", 188, 400), at("is a", 620, 52)];
        let (pw, ph) = (1000usize, 200usize);
        let mut px = page(pw, ph, [40, 40, 40]);
        for l in &pieces {
            strokes(&mut px, pw, l.rect, [230, 230, 230]);
        }
        let apart = |a: &Line, b: &Line| {
            face_boundary(&px, pw, a.rect, b.rect, em_of(&a.text, a.rect.h).max(em_of(&b.text, b.rect.h)), 0.0)
        };
        let (lines, n) = join_row_continuations(pieces, &apart);
        assert_eq!(n, 2);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].text, "Did you know that our Sun is a very unusual star?");
    }

    /// 一色の絵（BGRA、色は RGB）
    pub(crate) fn page(w: usize, h: usize, rgb: [u8; 3]) -> Vec<u8> {
        (0..w * h).flat_map(|_| [rgb[2], rgb[1], rgb[0], 255]).collect()
    }

    pub(crate) fn fill(px: &mut [u8], w: usize, r: Rect, rgb: [u8; 3]) {
        for y in r.y.max(0)..r.y + r.h {
            for x in r.x.max(0)..(r.x + r.w).min(w as i32) {
                let i = (y as usize * w + x as usize) * 4;
                if i + 4 <= px.len() {
                    px[i..i + 3].copy_from_slice(&[rgb[2], rgb[1], rgb[0]]);
                }
            }
        }
    }

    /// 字の箱の中に、字らしい縦の線（6 px おき、幅 2 px、高さは箱の 6〜10 割）を描く
    pub(crate) fn strokes(px: &mut [u8], w: usize, r: Rect, rgb: [u8; 3]) {
        for (k, x) in (r.x + 1..r.x + r.w - 1).step_by(6).enumerate() {
            let h = r.h * [10, 6, 8, 6][k % 4] / 10;
            fill(px, w, Rect { x, y: r.y + r.h - h, w: 2, h }, rgb);
        }
    }

    /// 横に並んだタブ 5 つ（Video・Audio・Game・Controls・Multiplayer）の絵と、語の箱。4 つめのタブだけ面の色が
    /// 違い（選んだタブ）、タブの間には上から下まで斜めの暗い線がある
    pub(crate) fn tab_strip() -> (Vec<u8>, usize, Vec<Word>) {
        let (w, h) = (640usize, 60usize);
        let mut px = page(w, h, [70, 66, 60]);
        let names = ["Video", "Audio", "Game", "Controls", "Multiplayer"];
        let mut words = Vec::new();
        for (i, name) in names.iter().enumerate() {
            let x0 = 8 + i as i32 * 125;
            let face = if i == 3 { [222, 205, 170] } else { [150, 146, 138] };
            fill(&mut px, w, Rect { x: x0, y: 6, w: 120, h: 50 }, face);
            // 左の縁: 上から下へ 6 px 右へ寄る、太さ 3 px の斜めの線
            for y in 6..56 {
                fill(&mut px, w, Rect { x: x0 + (y - 6) * 6 / 50, y, w: 3, h: 1 }, [30, 28, 26]);
            }
            let rect = Rect { x: x0 + 16, y: 20, w: 92, h: 21 };
            strokes(&mut px, w, rect, if i == 3 { [250, 250, 250] } else { [10, 10, 10] });
            words.push(Word { text: name.to_string(), rect, sure: false });
        }
        (px, w, words)
    }

    #[test]
    fn menus_and_lists_stay_one_item_per_line() {
        let at = |text: &str, y: i32, w: i32| Line { text: text.into(), rect: Rect { x: 100, y, w, h: 16 } };
        // OpenTTD のグラフのメニュー: 1 行ずつ
        let menu = [
            at("Operating profit graph", 100, 230),
            at("Income graph", 120, 120),
            at("Delivered cargo graph", 140, 210),
            at("Performance history graph", 160, 250),
        ];
        assert_eq!(group(&menu).len(), 4);
        // 折り返した文は 1 つのまま（大文字で始まる行があっても、文の終わりがある）
        let prose = [
            at("General Patton's Third Army counter-offensive on the", 100, 520),
            at("Southern shoulder has gone well for the Americans. They", 120, 520),
            at("have bypassed the German units.", 140, 300),
        ];
        assert_eq!(group(&prose).len(), 1);
        // 2 行の題（冠詞で終わる）はつなぐ
        assert_eq!(group(&[at("Investigate the", 100, 150), at("Gang History", 120, 120)]).len(), 1);
    }

    #[test]
    fn letter_spaced_titles_and_code_blocks() {
        assert_eq!(letter_spaced("F l a s h B a c k").as_deref(), Some("FlashBack"));
        assert_eq!(letter_spaced("s h").as_deref(), Some("sh"));
        assert_eq!(letter_spaced("I am here"), None);
        // 等幅の字の YAML: キーだけの行も、文に見える値の行もコード。前置きの普通の文（比例の字）は外さない
        let mono = |text: &str, x: i32, y: i32| Line {
            text: text.into(),
            rect: Rect { x, y, w: (text.chars().count() as f32 * 9.9) as i32, h: 17 },
        };
        let lines = [
            Line { text: "Here is the workflow file for the deploy job:".into(), rect: Rect { x: 20, y: 20, w: 330, h: 17 } },
            mono("steps:", 20, 73),
            mono("- name: Login to Azure", 41, 137),
            mono("uses: azure/login@v1", 61, 168),
            mono("with:", 61, 200),
            mono("acrName: myregistry", 81, 232),
            mono("resourceGroup: my-rg", 81, 264),
        ];
        let code = code_blocks(&lines, &[]);
        assert_eq!(code, [false, true, true, true, true, true, true]);
        // 比例の字の、「キー: 値」の形の行が 2 行あるだけの札（「Note: …」「Status: Running」）はコードにしない
        let ui = [
            Line { text: "Note: changes apply after restart".into(), rect: Rect { x: 20, y: 20, w: 250, h: 17 } },
            Line { text: "Status: Running".into(), rect: Rect { x: 20, y: 45, w: 110, h: 17 } },
            Line { text: "Your game was saved a minute ago".into(), rect: Rect { x: 20, y: 70, w: 230, h: 17 } },
        ];
        assert!(code_blocks(&ui, &[]).iter().all(|c| !c));
    }

    /// 1 行を「語[左,右)」の並びから作る（`kasane render` の記録 `[ocr]` の形）
    fn read_line(y: i32, words: &[(&str, i32, i32)]) -> (Line, Vec<Word>) {
        let words: Vec<Word> = words
            .iter()
            .map(|&(t, l, r)| Word { text: t.into(), rect: Rect { x: l, y, w: r - l, h: 17 }, sure: false })
            .collect();
        let text = words.iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" ");
        let (first, last) = (words[0].rect, words[words.len() - 1].rect);
        (Line { text, rect: Rect { x: first.x, y, w: last.x + last.w - first.x, h: 17 } }, words)
    }

    /// 2026-12-22 の試しの頁: OCR が「=」「===」「{」を落とし、コードの枠が上の文とつながって、枠の一部だけが訳された
    #[test]
    fn a_code_block_is_found_when_ocr_loses_its_symbols() {
        let (lines, words): (Vec<_>, Vec<_>) = [
            read_line(292, &[
                ("Run", 26, 58), ("npm", 71, 100), ("install", 111, 178), ("before", 192, 247), ("you", 254, 285),
                ("start", 293, 331), ("the", 337, 364), ("server", 371, 424),
            ]),
            read_line(333, &[("Set", 25, 52), ("RUST", 64, 103), ("LOG", 115, 142), ("to", 154, 172), ("debug", 185, 233), ("if", 246, 257), ("you", 262, 293)]),
            read_line(387, &[("const", 37, 84), ("total", 96, 144)]),
            read_line(387, &[("items", 176, 223), (".", 227, 231)]),
            read_line(409, &[
                ("//", 37, 55), ("Show", 67, 105), ("a", 116, 124), ("message", 136, 203), ("when", 214, 253), ("the", 264, 293),
                ("list", 305, 342), ("is", 354, 371), ("empty", 383, 431),
            ]),
            read_line(431, &[("if", 37, 55), ("(total", 68, 124)]),
            read_line(453, &[
                ("showMessage(\"There", 57, 233), ("are", 245, 273), ("no", 285, 303), ("items", 314, 362), ("in", 374, 391), ("your", 403, 441),
            ]),
        ]
        .into_iter()
        .unzip();
        assert_eq!(code_blocks(&lines, &words), [false, false, true, true, true, true, true]);
    }

    /// 等幅の字の行の切れ端（1 字 9.9 px）: `col` 桁めから `text`
    fn mono(y: i32, col: i32, text: &str) -> (Line, Vec<Word>) {
        let mut at = col as f32;
        let words: Vec<(&str, i32, i32)> = text
            .split(' ')
            .map(|w| {
                let (l, n) = (at, w.chars().count() as f32);
                at += n + 1.0;
                (w, (40.0 + l * 9.9) as i32, (39.0 + (l + n) * 9.9) as i32)
            })
            .collect();
        read_line(y, &words)
    }

    /// 2026-12-22 の試しの頁: Python は行の終わりに「;」「{」が無く、注釈は「#」。1 行は切れ端に分かれて読まれる
    #[test]
    fn a_python_block_is_code_even_when_its_lines_are_split() {
        let (lines, words): (Vec<_>, Vec<_>) = [
            mono(100, 0, "def"),
            mono(100, 4, "read_config(path):"),
            mono(123, 4, "# Open the file and read every line"),
            mono(146, 4, "with open(path) as file:"),
            mono(169, 8, "lines = file"),
            mono(192, 4, "for line in lines:"),
            mono(215, 8, "print(\"The line is\","),
            mono(215, 28, "line)"),
            mono(238, 4, "return lines"),
        ]
        .into_iter()
        .unzip();
        assert_eq!(code_blocks(&lines, &words), [true; 9]);
    }

    /// コードの行の切れ端は、升から少し外れて読まれても、すぐ隣ならコード。離れた所（隣の欄）の文は訳す
    #[test]
    fn a_fragment_right_beside_a_code_line_is_code_too() {
        let (mut lines, mut words): (Vec<_>, Vec<_>) = [
            mono(100, 0, "const load = async (id) => {"),
            mono(123, 2, "const user = await"),
            mono(146, 2, "// Return early when the user is missing"),
            mono(169, 2, "return showMessage(\"The user was not found\");"),
        ]
        .into_iter()
        .unzip();
        // 「fetchUser(id),」: 21 桁めから 9 px 右（升の半分ほど外れる）。隣の欄の文: 60 桁め
        for (x, text) in [(40 + 208 + 9, "fetchUser(id),"), (40 + 594, "Settings are saved")] {
            let r = Rect { x, y: 123, w: text.len() as i32 * 9, h: 17 };
            lines.push(Line { text: text.into(), rect: r });
            words.push(vec![Word { text: text.into(), rect: r, sure: false }]);
        }
        assert_eq!(code_blocks(&lines, &words), [true, true, true, true, true, false]);
    }

    #[test]
    fn dialogue_in_a_monospaced_font_is_not_code() {
        let (lines, words): (Vec<_>, Vec<_>) = [
            mono(100, 0, "I return to the station every night"),
            mono(125, 0, "If you see the light, let me know:"),
            mono(150, 0, "The guard (an old man) never answers"),
            mono(175, 0, "and I import nothing but silence"),
        ]
        .into_iter()
        .unzip();
        assert_eq!(code_blocks(&lines, &words), [false; 4]);
    }

    #[test]
    fn tabs_side_by_side_are_separate_labels() {
        let (px, w, words) = tab_strip();
        let parts = split_at_faces(&px, w, words);
        let texts: Vec<String> =
            parts.iter().map(|p| p.iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" ")).collect();
        assert_eq!(texts, ["Video", "Audio", "Game", "Controls", "Multiplayer"]);
    }

    #[test]
    fn a_sentence_crossing_a_picture_is_not_split_at_word_gaps() {
        // 半透明の帯の台詞が、人物の絵の上を横切る（flashback 2026-11-15）: 語の間で地が暗い面から明るい面に変わるが、
        // 隙間はふつうの語の間（0.4 em）。区切り線も無い
        let (w, h) = (400usize, 40usize);
        let mut px = page(w, h, [40, 38, 36]);
        fill(&mut px, w, Rect { x: 200, y: 0, w: 200, h: 40 }, [150, 160, 175]);
        let a = Rect { x: 120, y: 10, w: 72, h: 20 };
        let b = Rect { x: 202, y: 10, w: 80, h: 20 };
        strokes(&mut px, w, a, [235, 235, 235]);
        strokes(&mut px, w, b, [235, 235, 235]);
        let em = em_of("place that", 20);
        assert!((b.x - a.x - a.w) as f32 / em < WORD_GAP_EM);
        assert!(!face_boundary(&px, w, a, b, em, 0.0));
        // 同じ地の違いでも、隙間が札の間ほど広ければ境目
        let b2 = Rect { x: 230, y: 10, w: 80, h: 20 };
        strokes(&mut px, w, b2, [235, 235, 235]);
        assert!(face_boundary(&px, w, a, b2, em, 0.0));
    }

    #[test]
    fn an_unread_han_letter_between_two_words_is_not_a_separator() {
        // 中国語のメニューの項目（字 28 px）: OCR が「系」「定」だけを読み、間の「統設」を読み落とした。間に残った字の
        // 背の高い部分（糸へんの幅 0.4 em ほどの塊）は、区切りの線ではない。幅 2 px の縦の線は区切り
        let (w, h) = (300usize, 50usize);
        let mut px = page(w, h, [30, 22, 40]);
        let a = Rect { x: 20, y: 10, w: 28, h: 29 };
        let b = Rect { x: 112, y: 10, w: 28, h: 29 };
        strokes(&mut px, w, a, [240, 240, 240]);
        strokes(&mut px, w, b, [240, 240, 240]);
        let em = em_of("系定", 29);
        // 読み落とした字: 縦の線 2 本を横の線でつないだ、幅 12 px・箱より少し背の高い塊
        fill(&mut px, w, Rect { x: 62, y: 8, w: 2, h: 33 }, [240, 240, 240]);
        fill(&mut px, w, Rect { x: 72, y: 8, w: 2, h: 33 }, [240, 240, 240]);
        fill(&mut px, w, Rect { x: 62, y: 20, w: 12, h: 2 }, [240, 240, 240]);
        assert!(face_boundary(&px, w, a, b, em, 0.0), "英字の行では区切りに見える（前のまま）");
        assert!(!face_boundary_in(&px, w, a, b, em, 0.0, true));
        let mut line = page(w, h, [30, 22, 40]);
        strokes(&mut line, w, a, [240, 240, 240]);
        strokes(&mut line, w, b, [240, 240, 240]);
        fill(&mut line, w, Rect { x: 80, y: 8, w: 2, h: 33 }, [240, 240, 240]);
        assert!(face_boundary_in(&line, w, a, b, em, 0.0, true));
    }

    #[test]
    fn words_of_an_ordinary_sentence_are_not_split() {
        // 一様な地の、ふつうの文の語の間（区切りも面の違いも無い）
        let sentence = |px: &mut Vec<u8>, w: usize, ink: [u8; 3]| {
            let mut words = Vec::new();
            let mut x = 10;
            for t in ["Press", "any", "key", "to", "continue."] {
                let r = Rect { x, y: 10, w: 9 * t.len() as i32, h: 18 };
                strokes(px, w, r, ink);
                words.push(Word { text: t.into(), rect: r, sure: false });
                x += r.w + 7;
            }
            words
        };
        let (w, h) = (400usize, 40usize);
        let mut px = page(w, h, [245, 245, 245]);
        let words = sentence(&mut px, w, [20, 20, 20]);
        assert_eq!(split_at_faces(&px, w, words).len(), 1);
        // 地が帯の中で少しずつ変わる（グラデーション）だけでも分けない
        let mut px = page(w, h, [0, 0, 0]);
        for x in 0..w as i32 {
            let v = (60 + x / 4) as u8;
            fill(&mut px, w, Rect { x, y: 0, w: 1, h: h as i32 }, [v, v, v]);
        }
        let words = sentence(&mut px, w, [255, 255, 255]);
        assert_eq!(split_at_faces(&px, w, words).len(), 1);
    }

    #[test]
    fn web_ocr_merges_inline_runs_before_grouping_paragraphs() {
        let l = |text: &str, x, y, w| Line { text: text.into(), rect: Rect { x, y, w, h: 24 } };
        let lines = vec![
            l("The first known habitation", 100, 100, 250),
            l("of the", 355, 100, 58),
            l("archipelago,", 420, 100, 95),
            l("dates to the", 522, 100, 100),
            l("Upper Paleolithic, with the", 100, 128, 270),
            l("beginning of the", 378, 128, 155),
            l("Japanese Paleolithic.", 542, 128, 210),
        ];
        let groups = group_web(&lines, &|_| false);
        assert_eq!(groups.len(), 1);
        assert_eq!(
            join(&groups[0]),
            "The first known habitation of the archipelago, dates to the Upper Paleolithic, with the beginning of the Japanese Paleolithic."
        );
        assert_eq!(groups[0].len(), 2, "one OCR box per visual line");
    }

    #[test]
    fn a_column_gap_survives_inline_and_lowercase_joins() {
        let line = |text: &str, x, w| Line { text: text.into(), rect: Rect { x, y: 10, w, h: 20 } };
        let a = line("Some text in the left column", 10, 250);
        let b = line("next column continues", 290, 200);
        assert!(separate_runs(&a, &b));
        assert_eq!(group_web(&[a.clone(), b.clone()], &|_| false).len(), 2);
        assert_eq!(join_row_continuations(vec![a, b], &separate_runs).1, 0);
        assert!(separate_runs(&line("ABC", 10, 42), &line("DEF", 76, 42)));
        assert!(!separate_runs(&line("Wide text", 10, 162), &line("continues", 200, 162)));
        assert!(!separate_runs(&line("An", 10, 20), &line("example", 38, 70)));
    }

    #[test]
    fn web_ocr_does_not_merge_distant_columns() {
        let l = |text: &str, x| Line { text: text.into(), rect: Rect { x, y: 100, w: 100, h: 24 } };
        let groups = group_web(&[l("Left column text", 100), l("Right column text", 500)], &|_| false);
        assert_eq!(groups.len(), 2);
    }

    #[test]
    fn chinese_and_korean_dialogue_wraps_into_one_sentence_but_menus_stay_apart() {
        // 2 行の台詞（行の送り 46 px・字 30 px）: 1 つの文。中国語は空白を置かずにつなぐ
        let at = |text: &str, x: i32, y: i32, w: i32| Line { text: text.into(), rect: Rect { x, y, w, h: 29 } };
        let dialogue = [
            at("欢迎你，年轻的冒险者。听说北边的森林里", 150, 568, 570),
            at("出现了怪物，大家都很害怕。", 151, 614, 375),
        ];
        let g = group(&dialogue);
        assert_eq!(g.len(), 1, "{g:?}");
        assert_eq!(join(&g[0]), "欢迎你，年轻的冒险者。听说北边的森林里出现了怪物，大家都很害怕。");
        let korean = [
            at("어서 오게, 젊은 모험가여. 북쪽 숲에서", 150, 568, 520),
            at("괴물이 나타났다는 소문을 들었네.", 150, 614, 450),
        ];
        let g = group(&korean);
        assert_eq!(g.len(), 1, "{g:?}");
        assert_eq!(join(&g[0]), "어서 오게, 젊은 모험가여. 북쪽 숲에서 괴물이 나타났다는 소문을 들었네.");
        // 中央揃えのメニューの項目（1 行ずつ）
        let menu: Vec<Line> = ["开始游戏", "读取存档", "系统设置", "退出游戏"]
            .iter()
            .enumerate()
            .map(|(i, t)| Line { text: t.to_string(), rect: Rect { x: 1024, y: 148 + 62 * i as i32, w: 112, h: 28 } })
            .collect();
        assert_eq!(group(&menu).len(), 4);
        let menu: Vec<Line> = ["게임 시작", "불러오기", "환경 설정", "게임 종료"]
            .iter()
            .enumerate()
            .map(|(i, t)| Line { text: t.to_string(), rect: Rect { x: 1024, y: 148 + 62 * i as i32, w: 112, h: 28 } })
            .collect();
        assert_eq!(group(&menu).len(), 4);
        // 1 字の札・ハングルの札は訳す（数だけの行は訳さない）
        assert!(!value_only("攻") && !value_only("체력") && value_only("120 / 150"));
        assert!(!looks_like_code("版本1.2.3已经发布，请更新到最新版本"));
        assert_eq!(letter_spaced("나 너"), None);
    }

    #[test]
    fn centred_dialogue_is_one_paragraph_but_centred_menus_are_not() {
        // ゲームの対話（中央揃え、行送り 1.1 行高）。2 行目は小文字で始まる続き、最後の短い行は別の文
        let c = |text: &str, w: i32, y: i32| Line { text: text.into(), rect: Rect { x: 960 - w / 2, y, w, h: 36 } };
        let lines = vec![
            c("You quicken your pace and try to bypass him. As you pass him, he suddenly pushes you away", 1500, 800),
            c("and sprints out of the alley. You got slightly hurt when you were pushed against the wall.", 1460, 840),
            c("Health-20", 150, 880),
            // 中央揃えのメニュー（項目ごとに別）
            c("Return to main menu", 330, 980),
            c("Quit to desktop", 260, 1020),
            c("Load the last saved game", 400, 1060),
        ];
        let texts: Vec<String> = group(&lines).iter().map(|g| join(g)).collect();
        assert!(texts.iter().any(|t| t.starts_with("You quicken") && t.ends_with("against the wall.")), "{texts:?}");
        assert!(texts.contains(&"Health-20".to_string()));
        for item in ["Return to main menu", "Quit to desktop", "Load the last saved game"] {
            assert!(texts.contains(&item.to_string()), "{item}: {texts:?}");
        }
        // 2 つ並んだ選択肢のボタン（どちらも 2 行、中央揃え）: ボタンごとに 1 つ
        let b =
            |text: &str, cx: i32, w: i32, y: i32| Line { text: text.into(), rect: Rect { x: cx - w / 2, y, w, h: 50 } };
        let lines = vec![
            b("Maintaining health is the most", 590, 680, 1010),
            b("important thing.", 590, 360, 1060),
            b("Maintaining health is the most", 1570, 680, 1010),
            b("important thing.", 1570, 360, 1060),
        ];
        let g = group(&lines);
        assert_eq!(g.len(), 2, "{:?}", g.iter().map(|g| join(g)).collect::<Vec<_>>());
        assert!(g.iter().all(|g| join(g) == "Maintaining health is the most important thing."));
    }
}
