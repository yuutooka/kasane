// Private replay input, never a training source. Do not log OCR strings.
use super::*;

fn frames() -> Vec<Frame> {
    let mut input = BufReader::new(std::fs::File::open("target/w2/night.bgra").unwrap());
    let frames = (1..=210)
        .map(|id| {
            let mut bgra = vec![0; 576 * 522 * 4];
            input.read_exact(&mut bgra).unwrap();
            Frame { w: 576, h: 522, origin: (0, 0), id, time: 0, dirty: None, bgra }
        })
        .collect();
    assert_eq!(input.read(&mut [0]).unwrap(), 0);
    frames
}

fn reference(img: &Frame, r: Rect) -> Placement {
    sample(img, r, 18)
}

fn sample(img: &Frame, r: Rect, left: i32) -> Placement {
    let region = clip(img.bounds(), Rect { x: r.x - left, y: r.y - 18, w: r.w + left + 18.max(2 * r.h), h: r.h + 36 });
    let old = img.crop(region).unwrap();
    let rgb = erase::Rgb::from_bgra(region.w as usize, region.h as usize, &old);
    let x = (r.x - region.x) as usize;
    let y = (r.y - region.y) as usize;
    let (mask, ..) = erase::residual_mask(&rgb, (x, y, x + r.w as usize, y + r.h as usize));
    let mut s = placed(old, keep_ink(mask));
    s.region = region;
    s.rel = r;
    s.footprint = r;
    s.block.lines = vec![r];
    s
}

#[test]
#[ignore = "needs local 212558 BGRA and KASANE_W2_MODEL"]
fn w2_night() {
    let frames = frames();
    let model = std::path::PathBuf::from(std::env::var_os("KASANE_W2_MODEL").unwrap());
    let mut source = None;
    let mut mixed = 0;
    let mut out = BufWriter::new(std::fs::File::create("target/w2/night.csv").unwrap());
    writeln!(out, "seed,line,t,branch,swap,same,cover,change").unwrap();
    // 4 and 5 include the ornament as in the trace. 7 and 8 are controls.
    for (line, (x, y, w, h)) in [
        (198, 54, 140, 33),
        (163, 126, 209, 33),
        (142, 198, 252, 33),
        (71, 270, 366, 32),
        (74, 339, 338, 60),
        (218, 414, 100, 33),
        (98, 270, 339, 33),
        (123, 342, 289, 33),
    ]
    .into_iter()
    .enumerate()
    {
        for seed in (0..210).step_by(30) {
            let s = reference(&frames[seed], Rect { x, y, w, h });
            for (t, img) in frames.iter().enumerate() {
                let v = img.bounds();
                let branch = decision(&s, img, false);
                let swap = branch == "zero" && edit::replacement(&s, &img.bgra, v, v).is_some();
                if matches!(line, 3 | 4) && edit::leading::crossing(&s, &img.bgra, v, v) {
                    // Overlay a new stroke at the leading end at the same time.
                    // Use the actual peak of a nearby letter, not a known colour.
                    let mut px = img.crop(s.region).unwrap();
                    let core = relative(s.rel, s.region);
                    let mut colors = HashMap::new();
                    for row in crate::stake_keep::bgra_rows(&s.sample, s.region, s.rel).unwrap() {
                        for p in row.chunks_exact(4).skip(w as usize / 3).filter(|p| p[..3].iter().all(|&v| v >= 128)) {
                            *colors.entry(<[u8; 3]>::try_from(&p[..3]).unwrap()).or_insert(0) += 1;
                        }
                    }
                    let color = colors.into_iter().max_by_key(|&(c, n)| (n, c)).unwrap().0;
                    for j in core.y..core.y + h {
                        let i = ((j * s.region.w + core.x) * 4) as usize;
                        px[i..i + 3].copy_from_slice(&color);
                    }
                    if edit::leading::crossing(&s, &px, s.region, v) {
                        panic!("new leading stroke lost on {seed}/{line}/{t}");
                    }
                    mixed += 1;
                }
                let p = if branch == "edit" || swap {
                    w2::predict(&mut source, &model, &w2::tile(&s, &img.bgra, v, v).unwrap()).unwrap()
                } else {
                    [0.; 6]
                };
                writeln!(out, "{seed},{},{t},{branch},{swap},{},{},{}", line + 1, p[0], p[5], p[3] + p[4]).unwrap();
            }
        }
    }
    out.flush().unwrap();
    println!("mixed {mixed}");
}

#[test]
#[ignore = "local 212558 BGRA, English Windows OCR and K2/R1"]
fn w2_night_reads() {
    use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
    let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    let ocr = Ocr::new().unwrap();
    crate::k2::start();
    let frames = frames();
    let start = Instant::now();
    while crate::k2::loading() && start.elapsed() < Duration::from_secs(90) {
        std::thread::sleep(Duration::from_millis(50));
    }
    let mut out = BufWriter::new(std::fs::File::create("target/w2/night_reads.csv").unwrap());
    writeln!(out, "t,id,x,y,w,h,chars,sure,words,lines").unwrap();
    let mut keys = HashMap::new();
    let mut memo = ReadMemo::default();
    let mut scans = Vec::new();
    for (t, img) in frames.iter().enumerate() {
        let v = img.bounds();
        let (lines, words) = ocr.read_words(&img.bgra, img.w, img.h).unwrap();
        let k2 = k2_reread(&ocr, &img.bgra, v, &lines, &words, &mut memo).expect("K2/R1 unavailable");
        let result = shape_read(lines, words, Some(k2), false, &img.bgra, v, v, "app", &[], &[], &[], &[]);
        for b in &result.blocks {
            let r = b.bounds();
            let count = keys.len();
            let key = keys.entry(b.text.clone()).or_insert(count);
            writeln!(
                out,
                "{t},{key},{},{},{},{},{},{},{},{}",
                r.x,
                r.y,
                r.w,
                r.h,
                b.text.chars().count(),
                b.sure_words(),
                b.words.len(),
                b.lines.len()
            )
            .unwrap();
        }
        scans.push(result.blocks);
    }
    out.flush().unwrap();
    for wide in [false, true] {
        for guard in [false, true] {
            for step in [4, 8, 16, 45] {
                for phase in 0..step {
                    let mut stats = [0; 7];
                    for row in 0..6 {
                        let at = Rect { x: 0, y: 54 + row * 72, w: 576, h: 32 };
                        let mut current: Option<Placement> = None;
                        for i in (phase..4 * frames.len()).step_by(step) {
                            let t = i % frames.len();
                            let img = &frames[t];
                            let last = &frames[(t + 1) % frames.len()];
                            let mut found =
                                scans[t].iter().filter(|b| b.lines.len() == 1 && clip(at, b.bounds()).h >= at.h / 2);
                            let Some(b) = found.next() else { continue };
                            if found.next().is_some() {
                                continue;
                            }
                            let r = b.bounds();
                            if let Some(s) = current.as_mut() {
                                let v = img.bounds();
                                let same = b.text == s.text;
                                if guard
                                    && overlaps(s.rel, r)
                                    && scans[t].iter().filter(|p| overlaps(s.rel, p.bounds())).count() == 1
                                    && edit::leading::reuse(s, b, &img.bgra, v)
                                    && edit::leading::reuse(s, b, &last.bgra, v)
                                {
                                    stats[if same { 3 } else { 4 }] += 1;
                                    if same && b.sure_words() > s.block.sure_words() {
                                        s.block.words.clone_from(&b.words);
                                    }
                                    s.resize_seen = None;
                                    continue;
                                }
                                if same {
                                    if !s.needs_retypeset(b, 1.) {
                                        s.resize_seen = None;
                                        if b.sure_words() > s.block.sure_words() {
                                            s.block.words.clone_from(&b.words);
                                        }
                                        continue;
                                    }
                                    if !s.confirm_retypeset(b, 1.) {
                                        continue;
                                    }
                                    stats[1] += 1;
                                } else {
                                    let same_px = compare(s, &last.bgra, v, v).is_some_and(|c| !c.text_changed());
                                    if keep_reading(&s.block, b, same_px, false)
                                        || (similar(&s.text, &b.text)
                                            && iou(s.rel, r) >= 0.6
                                            && b.sure_words() <= s.block.sure_words()
                                            && !s.needs_retypeset(b, 1.))
                                    {
                                        continue;
                                    }
                                    stats[2] += 1;
                                    stats[5] += usize::from(i >= frames.len());
                                    stats[6] += usize::from(b.sure_words() > s.block.sure_words());
                                }
                            } else {
                                stats[0] += 1;
                            }
                            let left = if wide {
                                let obstacles: Vec<_> = scans[t].iter().flat_map(|b| b.lines.iter().copied()).collect();
                                paint::room_left(b, img.bounds(), 1., &obstacles, &crate::panel::Options::default())
                            } else {
                                0
                            };
                            let mut s = sample(img, r, 18 + left);
                            s.text = b.text.clone();
                            s.block = b.clone();
                            current = Some(s);
                        }
                    }
                    println!("read {wide} {guard} {step} {phase} {stats:?}");
                }
            }
        }
    }
}
