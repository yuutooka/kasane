use super::*;

#[test]
fn inline_color_verified_words_to_translated_glyphs() {
    use crate::{inline_color, ocr, pipeline};
    let paint = Paint::new().unwrap();
    let (w, h) = (360u32, 80u32);
    let mut img =
        crate::wgc::Frame { w, h, bgra: vec![255; (w * h * 4) as usize], origin: (0, 0), id: 1, time: 0, dirty: None };
    let mut words = Vec::new();
    let mut x = 20;
    for (word, bgr) in [("Open", [30u8, 30, 30]), ("\"Settings\"", [145, 125, 0]), ("now", [30, 30, 30])] {
        let coverage = paint.painter().coverage(word, 22.0, 500, false, (w, h), (x as f32, 16.0)).unwrap();
        let (mut left, mut top, mut right, mut bottom) = (w, h, 0, 0);
        for (i, c) in coverage.iter().enumerate().filter(|(_, c)| c[0] > 0.0) {
            let (a, b) = (i as u32 % w, i as u32 / w);
            left = left.min(a);
            top = top.min(b);
            right = right.max(a + 1);
            bottom = bottom.max(b + 1);
            for k in 0..3 {
                img.bgra[i * 4 + k] = (255.0 - c[k] * (255.0 - f32::from(bgr[k]))) as u8;
            }
        }
        let rect = Rect { x: left as i32, y: top as i32, w: (right - left) as i32, h: (bottom - top) as i32 };
        words.push(ocr::Word { text: word.into(), rect, sure: true });
        x = right + 7;
    }
    let text = "Open \"Settings\" now";
    let area = img.bounds();
    let rect = words.iter().map(|w| w.rect).reduce(crate::geom::union).unwrap();
    let detected = inline_color::detect(text, words.iter(), &img.bgra, area).unwrap();
    let ja = "今すぐ「設定」を開く";
    let range = detected.translation(text, "text", ja).unwrap().spans[0].bytes.clone();
    assert_eq!(&ja[range], "設定");
    let mut times = Vec::new();
    for _ in 0..250 {
        let t = std::time::Instant::now();
        std::hint::black_box(inline_color::detect(text, words.iter(), std::hint::black_box(&img.bgra), area)).unwrap();
        times.push(t.elapsed());
    }
    times.sort();
    println!("3-word sampling n=250 p50={:?} p95={:?}", times[124], times[237]);
    // A box that cannot be read leaves the label uncoloured; OCR confidence alone does not.
    let mut unreadable = words.clone();
    unreadable[1].rect.w = 1;
    assert!(inline_color::detect(text, unreadable.iter(), &img.bgra, area).is_none());
    // Unquoted, the coloured word is still found, but it has no fixed place in this translation.
    let unquoted = [&words[0], &ocr::Word { text: "Settings".into(), ..words[1].clone() }, &words[2]];
    let found = inline_color::detect("Open Settings now", unquoted.into_iter(), &img.bgra, area).unwrap();
    assert!(found.translation("Open Settings now", "text", ja).is_none());
    let line = ocr::Line { text: text.into(), rect };
    let k2 = pipeline::K2Read {
        extra: vec![],
        seen: vec![],
        support: None,
        revised: Some((vec![line], vec![words])),
        numbers: vec![],
        detail: String::new(),
        r1_down: false,
        turned: false,
    };
    let mut shaped =
        pipeline::shape_read(vec![], vec![], Some(k2), false, &img.bgra, area, area, "game", &[], &[], &[], &[]);
    assert_eq!(shaped.blocks.len(), 1);
    let mut block = shaped.blocks.pop().unwrap();
    assert_eq!(block.inline_color, inline_color::enabled().then_some(detected));
    block.inline_color = Some(detected);
    let draw = |block: &UiaBlock, inline_color: bool| {
        paint
            .block(&Input {
                block,
                ja,
                frame: area,
                scale: 1.0,
                web: false,
                obstacles: &[],
                occupied: &[],
                previous: None,
                family: None,
                options: &Options { inline_color, ..Options::default() },
                tries: 0,
                grab: &|r| img.crop(r),
                visible: &|_| true,
            })
            .unwrap()
    };
    let colored = draw(&block, true);
    if !inline_color::enabled_for(false) {
        let disabled = draw(&block, false);
        let mut uncolored = block.clone();
        uncolored.inline_color = None;
        assert_eq!(disabled.painted.pixels, draw(&uncolored, false).painted.pixels);
    }
    // Control with the same body brush across the entire layout. Any changed
    // pixel now belongs to the accent, even when the old whole-line estimate was teal.
    block.inline_color = block.inline_color.map(|c| c.in_body_colour());
    let plain = draw(&block, true);
    let a = &colored.painted;
    assert_eq!(colored.region, plain.region);
    assert_eq!(a.ground, plain.painted.ground);
    let changes: Vec<_> = a
        .pixels
        .chunks_exact(4)
        .zip(plain.painted.pixels.chunks_exact(4))
        .enumerate()
        .filter(|(_, (a, b))| a != b)
        .map(|(i, (a, _))| {
            assert!(a[0] >= a[2]);
            i
        })
        .collect();
    assert!(changes.len() > 20);
    let left = changes.iter().map(|i| i % a.w as usize).min().unwrap();
    let right = changes.iter().map(|i| i % a.w as usize).max().unwrap();
    for (i, p) in a.pixels.chunks_exact(4).enumerate() {
        if !(left..=right).contains(&(i % a.w as usize)) {
            assert!(p[0].abs_diff(p[2]) <= 18, "unexpected colour outside translated label");
        }
    }
    for side in [0..left, right + 1..a.w as usize] {
        assert!(a.pixels.chunks_exact(4).enumerate().any(|(i, p)| side.contains(&(i % a.w as usize)) && p[3] > 100));
    }
    println!("changed glyph pixels={} horizontal bounds={}..{}; ground identical", changes.len(), left, right);
    if let Some(path) = std::env::var_os("KASANE_INLINE_PROOF") {
        // Two rows on white: source and the actual premultiplied translation layer.
        let mut rgb = vec![255; (w * h * 6) as usize];
        for (dst, src) in rgb.chunks_exact_mut(3).zip(img.bgra.chunks_exact(4)) {
            dst.copy_from_slice(&[src[2], src[1], src[0]]);
        }
        for (i, src) in a.pixels.chunks_exact(4).enumerate() {
            let x = colored.region.x as usize + i % a.w as usize;
            let y = h as usize + colored.region.y as usize + i / a.w as usize;
            let dst = (y * w as usize + x) * 3;
            for k in 0..3 {
                rgb[dst + k] = src[2 - k].saturating_add(255 - src[3]);
            }
        }
        let mut encoder = png::Encoder::new(std::fs::File::create(path).unwrap(), w, h * 2);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.write_header().unwrap().write_image_data(&rgb).unwrap();
    }
}
