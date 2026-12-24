//! 判定器（`k2::choose`、設定 `choose_reading`）の決めを、突き合わせた語と箱に当てる。
use std::ops::Range;

use super::r1_words;
use crate::geom::Rect;
use crate::k2::{choose, Reading};
use crate::ocr;

/// 穴埋め: R1 にしか無い文と、その左右の x、R1 の字の範囲（`align_line`）
type Hole = (String, f32, f32, Range<usize>);

/// 覚えておいた読み（`ReadMemo`）を使い回せる形にする。判定器を使うのに logits の無い読み（設定を入れる前の物）は
/// 使わずに読み直し、使わないなら logits を手放す。
pub(in crate::pipeline) fn kept(r: &Reading, choose: bool) -> Option<Reading> {
    match choose {
        true => r.logits.is_some().then(|| r.clone()),
        false => Some(r.without_logits()),
    }
}

/// 判定器（`k2::choose`）の決めた区間を、語の並び `revised` と穴埋め `holes` に当てる。戻り値は替えた区間の数。
/// 語の数が同じなら箱はそのまま文だけ替える。違えば、箱は替える語の全体（1 語になるとき）か R1 の字の位置から作る。
pub(in crate::pipeline) fn choose_words(
    revised: &mut [Vec<ocr::Word>],
    holes: &mut Vec<Hole>,
    on: &[(usize, usize, &ocr::Word)],
    r: &Reading,
    xh: f32,
    base: [[f32; 2]; 2],
    core: &Rect,
) -> usize {
    #[derive(Clone, Copy, PartialEq)]
    enum At {
        Word(usize, usize),
        Hole(usize),
    }
    // 左からの語（語の中の空白でも切る）
    let mut ours: Vec<(f32, String, At)> = Vec::new();
    for &(i, j, _) in on {
        ours.push((revised[i][j].rect.x as f32, revised[i][j].text.clone(), At::Word(i, j)));
    }
    ours.extend(holes.iter().enumerate().map(|(k, h)| (h.1, h.0.clone(), At::Hole(k))));
    ours.retain(|o| !o.1.trim().is_empty());
    ours.sort_by(|a, b| a.0.total_cmp(&b.0));
    let ours: Vec<(String, At)> =
        ours.iter().flat_map(|(_, t, at)| t.split_whitespace().map(move |t| (t.to_string(), *at))).collect();
    let texts: Vec<&str> = ours.iter().map(|o| o.0.as_str()).collect();
    let swaps = choose::swaps(&texts, &r.text, &r.conf, r.logits.as_deref().map_or(&[], Vec::as_slice));
    if swaps.is_empty() {
        return 0;
    }
    let theirs = choose::tokens(&r.text);
    let xclip = (core.x as f32, (core.x + core.w) as f32);
    let (mut added, mut gone, mut done) = (Vec::new(), Vec::new(), 0);
    // その場所に、もう語があるか（この K2 の行の対象に入らなかった OCR の語。重ねて入れると二重に出る）
    let taken = |revised: &[Vec<ocr::Word>], b: Rect| {
        let cx = b.x + b.w / 2;
        revised.iter().flatten().filter(|v| !v.text.is_empty()).any(|v| {
            let high = (v.rect.y + v.rect.h).min(b.y + b.h) - v.rect.y.max(b.y);
            v.rect.x <= cx && cx < v.rect.x + v.rect.w && high * 10 >= v.rect.h.min(b.h) * 3
        })
    };
    // R1 の語 `k` を、穴埋めの 1 つにする
    let hole = |revised: &[Vec<ocr::Word>], k: usize| {
        let t = theirs.get(k)?;
        let w = r1_words(r, t.range.clone(), xh, base, xclip).pop()?;
        let blank = t.text.chars().all(|c| c == '\u{3013}');
        (!blank && !taken(revised, w.rect))
            .then(|| (t.text.clone(), w.rect.x as f32, (w.rect.x + w.rect.w) as f32, t.range.clone()))
    };
    for s in swaps {
        let at: Vec<At> = ours[s.ours.clone()].iter().map(|o| o.1).collect();
        // 語の一部だけは替えない（空白を含む語の片方）
        if ours.iter().enumerate().any(|(k, o)| !s.ours.contains(&k) && at.contains(&o.1)) {
            continue;
        }
        let words: Vec<(usize, usize)> =
            at.iter().filter_map(|a| if let At::Word(i, j) = a { Some((*i, *j)) } else { None }).collect();
        let chars = s
            .theirs
            .clone()
            .filter_map(|k| theirs.get(k))
            .fold(None, |a: Option<Range<usize>>, t| Some(a.map_or(t.range.clone(), |a| a.start..t.range.end)));
        done += 1;
        if at.is_empty() {
            // 挿入: 穴埋めと同じ道に載せる
            added.extend(s.theirs.clone().filter_map(|k| hole(revised, k)));
            continue;
        }
        if words.len() == at.len() && at.len() == s.words.len() && words.windows(2).all(|w| w[0] != w[1]) {
            let letters = |t: &str| t.chars().filter(|c| c.is_alphanumeric()).count();
            for ((&(i, j), t), k) in words.iter().zip(&s.words).zip(s.theirs.clone()) {
                let mut b = revised[i][j].rect;
                // OCR が語の端を落としていた（「ente」）: 箱も R1 の字の位置まで広げる。隣の語には掛けない
                if s.theirs.len() == s.words.len() && letters(t) > letters(&revised[i][j].text) {
                    if let Some(w) = theirs.get(k).and_then(|t| r1_words(r, t.range.clone(), xh, base, xclip).pop()) {
                        let wide = ocr::union(b, Rect { y: b.y, h: b.h, ..w.rect });
                        let clear = !on.iter().any(|&(x, y, _)| {
                            let v = &revised[x][y];
                            (x, y) != (i, j)
                                && !v.text.is_empty()
                                && v.rect.x < wide.x + wide.w
                                && wide.x < v.rect.x + v.rect.w
                        });
                        if clear {
                            b = wide;
                        }
                    }
                }
                revised[i][j] = ocr::Word { text: t.clone(), rect: b, sure: false };
            }
            continue;
        }
        gone.extend(at.iter().filter_map(|a| if let At::Hole(k) = a { Some(*k) } else { None }));
        let Some(&(i, j)) = words.first() else {
            added.extend(s.theirs.clone().filter_map(|k| hole(revised, k)));
            continue;
        };
        let whole = words.iter().map(|&(i, j)| revised[i][j].rect).reduce(ocr::union).expect("not empty");
        // まとめる穴埋めの語の幅も入れる（「ent」＋「er」→「enter」）
        let whole = at
            .iter()
            .filter_map(|a| if let At::Hole(k) = a { holes.get(*k) } else { None })
            .fold(whole, |b, h| ocr::union(b, Rect { x: h.1 as i32, w: ((h.2 - h.1) as i32).max(1), ..b }));
        for &(i, j) in &words {
            revised[i][j].text.clear();
        }
        if s.words.len() == 1 {
            revised[i][j] = ocr::Word { text: s.words[0].clone(), rect: whole, sure: false };
        } else if let Some(c) = chars {
            let made = r1_words(r, c, xh, base, xclip);
            let mut made: Vec<ocr::Word> = made
                .into_iter()
                .filter_map(|w| {
                    let text: String = w.text.chars().filter(char::is_ascii).collect();
                    let rect = Rect { y: whole.y, h: whole.h, ..w.rect };
                    (!text.is_empty() && !taken(revised, rect)).then_some(ocr::Word { text, rect, sure: false })
                })
                .collect();
            // 外側の端は元の語の箱のまま（R1 の字の位置とは数 px 違い、同じ文でも読み直すたびに箱が変わって描き直される）
            let right = whole.x + whole.w;
            if let Some(w) = made.first_mut().filter(|w| w.rect.x + w.rect.w > whole.x) {
                (w.rect.w, w.rect.x) = (w.rect.x + w.rect.w - whole.x, whole.x);
            }
            if let Some(w) = made.last_mut().filter(|w| w.rect.x < right) {
                w.rect.w = right - w.rect.x;
            }
            // 語の番号（`on`）をずらさないよう、終わりに足す。x の順に並べるのは全部の行を見た後
            revised[i].extend(made);
        }
    }
    gone.sort_unstable();
    gone.dedup();
    for k in gone.into_iter().rev() {
        holes.remove(k);
    }
    holes.extend(added);
    done
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn a_kept_reading_carries_logits_only_while_the_chooser_is_on() {
        let old = Reading { text: "Save".into(), xs: vec![1.0; 4], ..Default::default() };
        let new = Reading { logits: Some(Arc::new(vec![0.0; choose::CLASSES])), ..old.clone() };
        // 設定を入れた直後: 前の読みには logits が無いので、読み直す
        assert!(kept(&old, true).is_none());
        assert!(kept(&new, true).is_some_and(|r| r.logits.is_some()));
        // 切った後: 読みは使い回し、logits は手放す
        assert!(kept(&new, false).is_some_and(|r| r.logits.is_none() && r.text == "Save" && r.xs.len() == 4));
        assert!(kept(&old, false).is_some());
    }

    /// R1 が `text` をはっきり読んだ行（字ごとの x は 100 から 10 おき。ベースラインは y = 116、x 高さ 10）
    fn read(text: &str) -> Reading {
        let n = text.chars().count();
        Reading {
            text: text.into(),
            conf: vec![0.99; n],
            runs: 1,
            xs: (0..n).map(|i| 100.0 + 10.0 * i as f32).collect(),
            logits: Some(Arc::new(choose::peaks(text))),
        }
    }

    fn word(text: &str, x: i32, w: i32) -> ocr::Word {
        ocr::Word { text: text.into(), rect: Rect { x, y: 100, w, h: 20 }, sure: true }
    }

    /// OCR の 1 行 `words` に、R1 の読み `r` の行が 1 本乗るときの、直した語と穴埋め。`on` は R1 の行に乗る語の番号
    fn run(words: Vec<ocr::Word>, on: &[usize], mut holes: Vec<Hole>, r: &Reading) -> (Vec<ocr::Word>, Vec<Hole>) {
        let mut revised = vec![words.clone()];
        let on: Vec<(usize, usize, &ocr::Word)> = on.iter().map(|&j| (0, j, &words[j])).collect();
        let (base, core) = ([[90.0, 116.0], [400.0, 116.0]], Rect { x: 90, y: 100, w: 310, h: 20 });
        choose_words(&mut revised, &mut holes, &on, r, 10.0, base, &core);
        (revised.remove(0), holes)
    }

    #[test]
    fn a_chosen_word_stays_in_the_box_of_the_word_it_replaces() {
        // 字の数が同じ直しでは箱を動かさない（R1 の字の位置は数 px ずれ、同じ文でも描き直しになる）
        let (ws, holes) = run(
            vec![word("Opcn", 97, 38), word("the", 147, 28), word("door", 187, 38)],
            &[0, 1, 2],
            vec![],
            &read("Open the door"),
        );
        assert_eq!(
            (ws[0].text.as_str(), ws[0].rect, ws[0].sure),
            ("Open", Rect { x: 97, y: 100, w: 38, h: 20 }, false)
        );
        assert_eq!((ws[1].text.as_str(), ws[2].text.as_str(), holes.len()), ("the", "door", 0));
    }

    #[test]
    fn a_word_is_not_put_where_another_word_already_stands() {
        // R1 の行の対象から外れた OCR の語「the」がある所へは、R1 の「the」を入れない
        let words = vec![word("Open", 97, 38), word("the", 147, 28), word("door", 187, 38)];
        let (ws, holes) = run(words, &[0, 2], vec![], &read("Open the door"));
        assert_eq!((ws.len(), holes.len()), (3, 0), "{holes:?}");
        // 何も無い所なら、穴埋めの道に載せる
        let (_, holes) =
            run(vec![word("Open", 97, 38), word("door", 187, 38)], &[0, 1], vec![], &read("Open the door"));
        assert_eq!(holes.iter().map(|h| h.0.as_str()).collect::<Vec<_>>(), ["the"]);
    }

    #[test]
    fn pieces_of_a_word_are_joined_into_one_box() {
        let hole = ("er".to_string(), 125.0, 150.0, 3..5);
        let (ws, holes) =
            run(vec![word("Ent", 97, 28), word("here", 157, 38)], &[0, 1], vec![hole], &read("Enter here"));
        assert_eq!((ws[0].text.as_str(), ws[0].rect), ("Enter", Rect { x: 97, y: 100, w: 53, h: 20 }));
        assert!(holes.is_empty(), "{holes:?}");
    }
}
