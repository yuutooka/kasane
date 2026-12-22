//! 既に読んだ語と原寸の画素だけを使う。字形を次の画面に持ち越さない。
use crate::{
    geom::{clip, Rect},
    k2::Reading,
    ocr::Word,
};

fn bounds(px: &[u8], w: usize) -> Rect {
    Rect { x: 0, y: 0, w: w as i32, h: (px.len() / 4 / w.max(1)) as i32 }
}

// 数字保護の狭い例外。大文字の文で R1 が同じ位置に単独の I を読み、
// OCR が別の語の中で読めた I と画素まで一致する場合に限る。
pub(in crate::pipeline) fn capital_i<'a>(
    px: &[u8],
    w: usize,
    word: &Word,
    r: &Reading,
    mut references: impl Iterator<Item = (&'a Word, &'a Reading)>,
) -> bool {
    let a = word.rect;
    if word.text != "1"
        || !(12..=64).contains(&a.h)
        || a.w < 4
        || a.w * 3 > a.h * 2
        || clip(a, bounds(px, w)) != a
        || r.text.split_whitespace().count() < 4
        || !r.text.ends_with(['.', '!', '?'])
        || r.text.chars().any(|c| c.is_lowercase() || c.is_numeric())
    {
        return false;
    }
    // R1 の位置は CTC が字を出した列。別の語中の I を借りない。
    let agrees = r.text.char_indices().enumerate().any(|(i, (j, c))| {
        c == 'I'
            && (j == 0 || r.text[..j].ends_with(' '))
            && r.text[j + 1..].starts_with(' ')
            && r.conf.get(i).is_some_and(|&p| p >= 0.98)
            && r.xs.get(i).is_some_and(|&x| x >= a.x as f32 && x < (a.x + a.w) as f32)
    });
    if !agrees {
        return false;
    }
    let luma = |x: i32, y: i32| {
        let p = &px[(y as usize * w + x as usize) * 4..];
        (p[0] as i32 + 2 * p[1] as i32 + p[2] as i32) / 4
    };
    // 両端の飾りが横に張り出した縦棒。素の棒だけでは数字と区別できない。
    let mid = a.w / 2;
    let core = luma(a.x + mid, a.y + a.h / 2);
    let edge = luma(a.x, a.y + a.h / 2);
    if (core - edge).abs() < 100 {
        return false;
    }
    let bar = |y| (0..a.w).filter(|dx| (luma(a.x + dx, y) - core).abs() < (core - edge).abs() / 2).count() as i32;
    let serif = |y| (y..y + a.h / 5).any(|k| bar(k) * 4 >= a.w * 3);
    if !serif(a.y) || !serif(a.y + a.h - a.h / 5) || bar(a.y + a.h / 2) * 3 > a.w * 2 {
        return false;
    }
    // 語内の別の縦棒を見本にしない。見本側も OCR と R1 の両方で大文字に
    // 挟まれた I があり、その列を含む切り出しだけを照合する。
    references.any(|(v, reference)| {
        let b = v.rect;
        if (b.h - a.h).abs() > 1
            || b.w > 24 * a.h
            || b.w < a.w * 3
            || (a.y - b.y).abs() > 4 * a.h
            || clip(b, bounds(px, w)) != b
            || !v.text.as_bytes().windows(3).any(|s| s[1] == b'I' && s.iter().all(u8::is_ascii_uppercase))
        {
            return false;
        }
        reference.text.char_indices().enumerate().any(|(i, (j, c))| {
            if c != 'I'
                || j == 0
                || !reference.text.as_bytes()[j - 1].is_ascii_uppercase()
                || !reference.text.as_bytes().get(j + 1).is_some_and(u8::is_ascii_uppercase)
                || !reference.conf.get(i).is_some_and(|&p| p >= 0.98)
            {
                return false;
            }
            let Some(&col) = reference.xs.get(i) else { return false };
            // 高さが丸めで 1 画素違うときは上端・下端のどちらかを合わせる。
            let bottom = b.y + b.h - a.h;
            (b.y.min(bottom)..=b.y.max(bottom)).any(|y| {
                if y < 0 || y + a.h > bounds(px, w).h {
                    return false;
                }
                (b.x + a.w..=b.x + b.w - 2 * a.w).any(|x| {
                    if !(x as f32..(x + a.w) as f32).contains(&col) {
                        return false;
                    }
                    let mut error = 0;
                    for dy in 0..a.h {
                        for dx in 0..a.w {
                            error += (luma(a.x + dx, a.y + dy) - luma(x + dx, y + dy)).abs();
                        }
                        if error > 8 * a.w * a.h {
                            return false;
                        }
                    }
                    true
                })
            })
        })
    })
}

// 単色の地の上で、中央の塗りつぶした点の両側に、外向きの対称な山があるか。
// 文字列の長さや繰り返しだけでは短い語を落とさない。
pub(in crate::pipeline) fn ornament(px: &[u8], w: usize, r: Rect) -> bool {
    if !(12..=72).contains(&r.h) || r.w < r.h || r.w > 4 * r.h {
        return false;
    }
    let pad = r.h / 2;
    let area = Rect { x: r.x - pad, y: r.y - pad, w: r.w + 2 * pad, h: r.h + 2 * pad };
    if clip(area, bounds(px, w)) != area {
        return false;
    }
    let at = |x: i32, y: i32| &px[((area.y + y) as usize * w + (area.x + x) as usize) * 4..];
    let bg = at(0, 0);
    let hit = |x, y| {
        let p = at(x, y);
        (0..3).any(|c| p[c].abs_diff(bg[c]) >= 96)
    };
    let cy = area.h / 2;
    let mut spans = [(0, 0); 3];
    let mut count = 0;
    let mut active = false;
    for x in 0..area.w {
        if hit(x, cy) {
            if !active {
                if count == 3 {
                    return false;
                }
                spans[count].0 = x;
                count += 1;
            }
            spans[count - 1].1 = x + 1;
            active = true;
        } else {
            active = false;
        }
    }
    let [(l, a), (b, c), (d, u)] = spans;
    let size = c - b;
    if count != 3
        || l == 0
        || u == area.w
        || size < 5
        || size * 5 < r.h
        || size * 4 > 3 * r.h
        || (l + u - b - c).abs() > size / 4
        || (a - l + d - u).abs() > size / 4
        || !(size / 3..=size).contains(&(a - l))
        || !(size / 3..=2 * size).contains(&(b - a))
    {
        return false;
    }
    let cx = (b + c) / 2;
    for dir in [-1, 1] {
        // 点の中に穴がない。上下で両端が内側へ引っ込み、点が先に途切れる。
        if !(0..=size / 3).all(|dy| hit(cx, cy + dir * dy)) {
            return false;
        }
        let y = cy + dir * (size * 2 / 3);
        if hit(cx, y)
            || !(0..area.w).filter(|&x| hit(x, y)).all(|x| x >= a - 1 && x <= d + 1)
            || !(a..b).any(|x| hit(x, y))
            || !(c..d).any(|x| hit(x, y))
        {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_number_labels_and_missing_evidence_keep_digits() {
        let px = vec![0; 200 * 100 * 4];
        let word = Word { text: "1".into(), rect: Rect { x: 50, y: 20, w: 8, h: 20 }, sure: false };
        for text in ["LEVEL I", "I ITEM", "I HAVE ONE LEFT!", "I STILL NEED 2!"] {
            let n = text.len();
            let r = Reading { text: text.into(), conf: vec![1.0; n], xs: vec![54.0; n], ..Default::default() };
            assert!(!capital_i(&px, 200, &word, &r, std::iter::empty()));
        }
    }

    #[test]
    fn a_short_box_is_not_evidence_of_an_ornament() {
        let px = vec![0; 160 * 100 * 4];
        let r = Rect { x: 40, y: 35, w: 56, h: 30 };
        assert!(!ornament(&px, 160, r));
        assert!(!ornament(&px, 160, Rect { x: 0, ..r }));
        assert!(!ornament(&px, 160, Rect { y: 91, ..r }));
    }
}
