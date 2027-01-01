//! 画像・動画の画素に、通常の OCR・翻訳・描画で和文を重ねる。

mod video;

use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{BufReader, BufWriter};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::Value;
use windows::core::PCWSTR;
use windows::Media::Ocr::OcrEngine;
use windows::Win32::Storage::FileSystem::MoveFileW;
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};

use crate::engine::{ReqBlock, Request};
use crate::geom::Rect;
use crate::lang::Source;
use crate::map::{Map, Piece};
use crate::ocr::{Line, Ocr, Word};
use crate::paint::{self, Paint, Rendered};
use crate::panel::{self, Options};
use crate::pipeline::{self, Look, ReadMemo, Translator};
use crate::tl::jastyle;
use crate::wgc::Frame;

const USAGE: &str = "使い方: kasane render <入力> <出力> [--engine 名前] [--settings JSON]\n\
    [--scale 倍率] [--kind desktop|web|game] [--read-every ミリ秒] [--layers all|ground]\n\
    --layers ground は画像だけ: 和文を描かず、元の字を消した地だけを重ねる（消し方の確かめ用）。\n\
    画像: PNG・BMP → PNG。動画: FFmpeg で読める動画 → MP4。";

struct Args {
    input: PathBuf,
    output: PathBuf,
    engine: Option<String>,
    settings: Option<PathBuf>,
    scale: f32,
    kind: &'static str,
    read_every: u32,
    /// 和文を重ねず、元の字を消した地だけを書き出す（消し方の確かめ用。画像だけ）
    ground_only: bool,
}

impl Args {
    fn parse(args: &[String]) -> Result<Self, String> {
        let [input, output, rest @ ..] = args else { return Err("入力と出力を指定してください".into()) };
        let mut parsed = Self {
            input: PathBuf::from(input),
            output: PathBuf::from(output),
            engine: None,
            settings: None,
            scale: 1.0,
            kind: "desktop",
            read_every: 0,
            ground_only: false,
        };
        let mut pairs = rest.chunks_exact(2);
        for pair in &mut pairs {
            let (flag, value) = (pair[0].as_str(), pair[1].as_str());
            match flag {
                "--engine" => parsed.engine = Some(value.into()),
                "--settings" => parsed.settings = Some(value.into()),
                "--scale" => {
                    parsed.scale = value.parse().map_err(|_| "--scale には正の倍率を指定してください")?;
                    if !parsed.scale.is_finite() || parsed.scale <= 0.0 {
                        return Err("--scale には正の倍率を指定してください".into());
                    }
                }
                "--kind" => {
                    parsed.kind = match value {
                        "desktop" => "desktop",
                        "web" => "web",
                        "game" => "game",
                        _ => return Err("--kind は desktop / web / game です".into()),
                    };
                }
                "--read-every" => {
                    parsed.read_every =
                        value.parse().map_err(|_| "--read-every には 0 以上のミリ秒を指定してください")?;
                }
                "--layers" => {
                    parsed.ground_only = match value {
                        "all" => false,
                        "ground" => true,
                        _ => return Err("--layers は all / ground です".into()),
                    };
                }
                _ => return Err(format!("知らないオプションです: {flag}")),
            }
        }
        if let [flag] = pairs.remainder() {
            return Err(format!("オプションの値がありません: {flag}"));
        }
        Ok(parsed)
    }
}

pub fn run(args: &[String]) -> i32 {
    if matches!(args, [help] if help == "--help" || help == "-h") {
        println!("{USAGE}");
        return 0;
    }
    let args = match Args::parse(args) {
        Ok(args) => args,
        Err(e) => {
            eprintln!("{e}\n{USAGE}");
            return 2;
        }
    };
    match render(args) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("kasane render: {e}");
            1
        }
    }
}

fn extension(path: &Path) -> String {
    path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase()
}

fn render(args: Args) -> Result<(), String> {
    if !args.input.is_file() {
        return Err(format!("入力ファイルを開けません: {}", args.input.display()));
    }
    let input_kind = extension(&args.input);
    let image = matches!(input_kind.as_str(), "png" | "bmp");
    if image && extension(&args.output) != "png" || !image && extension(&args.output) != "mp4" {
        return Err("出力の拡張子は画像なら .png、動画なら .mp4 にしてください".into());
    }
    if image && args.read_every != 0 {
        return Err("--read-every は動画に指定してください".into());
    }
    if !image && args.ground_only {
        return Err("--layers ground は画像に指定してください".into());
    }
    let settings = match &args.settings {
        Some(path) => {
            let data = fs::read(path).map_err(|e| format!("設定 {}: {e}", path.display()))?;
            let json = data.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&data);
            let value = serde_json::from_slice::<Value>(json).map_err(|e| format!("設定 {}: {e}", path.display()))?;
            if !value.is_object() {
                return Err(format!("設定 {}: JSON オブジェクトを指定してください", path.display()));
            }
            Some(value)
        }
        None => panel::read("settings.json"),
    };
    let engine =
        args.engine.as_deref().or_else(|| settings.as_ref().and_then(|v| v["engine"].as_str())).unwrap_or("deepl");
    let output = Output::new(&args.output)?;
    unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok().map_err(|e| format!("COM の準備: {e}"))?;
    let mut renderer = Renderer::new(engine, panel::options_from(settings.as_ref()), args.scale, args.kind)?;
    if image {
        let mut frame = if input_kind == "png" {
            let file = File::open(&args.input).map_err(|e| e.to_string())?;
            read_png(BufReader::new(file))?
        } else {
            let (bgra, w, h) =
                crate::read_bmp(&args.input).ok_or("BMP を読めません。24・32 ビットの非圧縮 BMP を指定してください")?;
            make_frame(w as u32, h as u32, bgra)?
        };
        let mut layers = renderer.read(&frame)?;
        if args.ground_only {
            layers.iter_mut().for_each(|l| l.image.painted.pixels.clear());
        }
        eprintln!("{} ブロックを描画", layers.len());
        composite(&mut frame, &layers);
        write_png(BufWriter::new(File::create(&output.temp).map_err(|e| e.to_string())?), frame)?;
    } else {
        video::render(&args.input, &output.temp, args.read_every, &mut renderer)?;
    }
    output.finish()?;
    println!("{}", args.output.display());
    Ok(())
}

/// 書き出しが成功してから同じフォルダー内で移す。MoveFileW は既存の同名ファイルを置き換えない。
struct Output {
    path: PathBuf,
    temp: PathBuf,
}

impl Output {
    fn new(path: &Path) -> Result<Self, String> {
        let path = std::path::absolute(path).map_err(|e| e.to_string())?;
        if path.exists() {
            return Err(format!("出力は既にあります: {}", path.display()));
        }
        let nonce = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |t| t.as_nanos());
        let temp = path.with_file_name(format!(".kasane-{}-{nonce}.{}", std::process::id(), extension(&path)));
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)
            .map_err(|e| format!("出力 {}: {e}", path.display()))?;
        Ok(Self { path, temp })
    }

    fn finish(&self) -> Result<(), String> {
        let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
        let (temp, dest) = (wide(&self.temp), wide(&self.path));
        unsafe { MoveFileW(PCWSTR(temp.as_ptr()), PCWSTR(dest.as_ptr())) }
            .map_err(|e| format!("出力 {}: {e}", self.path.display()))
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.temp);
    }
}

fn frame_bytes(w: u32, h: u32) -> Result<usize, String> {
    // 4 バイトの画素を複数枚持てる範囲に収める。8K UHD は約 127 MiB。
    w.checked_mul(h)
        .and_then(|n| n.checked_mul(4))
        .filter(|&n| (1..=256 * 1024 * 1024).contains(&n))
        .map(|n| n as usize)
        .ok_or_else(|| format!("扱えない画像サイズです: {w}x{h}"))
}

fn make_frame(w: u32, h: u32, bgra: Vec<u8>) -> Result<Frame, String> {
    if bgra.len() != frame_bytes(w, h)? {
        return Err("画素の長さが画像サイズと一致しません".into());
    }
    Ok(Frame { w, h, bgra, origin: (0, 0), id: 0, time: 0, dirty: None })
}

fn read_png(input: impl std::io::BufRead + std::io::Seek) -> Result<Frame, String> {
    let mut decoder = png::Decoder::new(input);
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().map_err(|e| format!("PNG: {e}"))?;
    if reader.info().animation_control.is_some_and(|a| a.num_frames > 1) {
        return Err("複数コマの PNG は動画ファイルに変換してから指定してください".into());
    }
    let bytes = frame_bytes(reader.info().width, reader.info().height)?;
    let mut data = vec![0; reader.output_buffer_size().ok_or("PNG が大きすぎます")?];
    let info = reader.next_frame(&mut data).map_err(|e| format!("PNG: {e}"))?;
    let mut bgra = Vec::with_capacity(bytes);
    let data = &data[..info.buffer_size()];
    match info.color_type {
        png::ColorType::Grayscale => bgra.extend(data.iter().flat_map(|&v| [v, v, v, 255])),
        png::ColorType::GrayscaleAlpha => bgra.extend(data.chunks_exact(2).flat_map(|p| [p[0], p[0], p[0], p[1]])),
        png::ColorType::Rgb => bgra.extend(data.chunks_exact(3).flat_map(|p| [p[2], p[1], p[0], 255])),
        png::ColorType::Rgba => bgra.extend(data.chunks_exact(4).flat_map(|p| [p[2], p[1], p[0], p[3]])),
        png::ColorType::Indexed => return Err("PNG のパレットを展開できません".into()),
    }
    make_frame(info.width, info.height, bgra)
}

fn write_png(mut output: impl std::io::Write, mut frame: Frame) -> Result<(), String> {
    for p in frame.bgra.chunks_exact_mut(4) {
        p.swap(0, 2);
    }
    let mut encoder = png::Encoder::new(&mut output, frame.w, frame.h);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let result = (|| {
        let mut writer = encoder.write_header()?;
        writer.write_image_data(&frame.bgra)?;
        writer.finish()
    })();
    result.map_err(|e| format!("PNG: {e}"))?;
    output.flush().map_err(|e| format!("PNG: {e}"))
}

struct Layer {
    core: Rect,
    image: Rendered,
    visible: bool,
}

/// ファイルを読む言語: 設定 `source_lang` で決めた言語。`auto` は窓ごとに選ぶ仕組みなので、ファイルでは英語
fn file_source(lang: crate::lang::SourceLang) -> crate::lang::Source {
    match lang {
        crate::lang::SourceLang::Fixed(source) | crate::lang::SourceLang::Mixed(source, _) => source,
        crate::lang::SourceLang::Auto => crate::lang::Source::En,
    }
}

struct Renderer {
    ocr: Ocr,
    /// サブの言語の OCR（設定 `source_lang` の 2 つ目から）
    judges: Option<crate::mixed::Judges>,
    max_ocr_side: u32,
    read_memo: ReadMemo,
    translator: Translator,
    translations: HashMap<(&'static str, String), String>,
    paint: Paint,
    options: Options,
    scale: f32,
    kind: &'static str,
}

impl Renderer {
    fn new(engine: &str, mut options: Options, scale: f32, kind: &'static str) -> Result<Self, String> {
        let source = file_source(options.source_lang);
        options.k2 &= source.english(); // 窓の読み取りと同じく、K2・R1 は英語だけ
        panel::set_options(options.clone()); // 読み取りの数の扱いと、描画の書体の設定も共通。
        let ocr = Ocr::for_source(source).map_err(|e| e.to_string())?;
        let subs = options.source_lang.subs();
        let judges = subs[0].and_then(|_| crate::mixed::Judges::new(source, subs));
        if options.k2 {
            crate::k2::start();
        }
        let translator = Translator::start(engine)?;
        let paint = Paint::new()?;
        let max_ocr_side = OcrEngine::MaxImageDimension().map_err(|e| e.to_string())?;
        Ok(Self {
            ocr,
            judges,
            max_ocr_side,
            read_memo: ReadMemo::default(),
            translator,
            translations: HashMap::new(),
            paint,
            options,
            scale,
            kind,
        })
    }

    /// 行・行ごとの語（`Ocr::read_words`）
    fn ocr(&self, frame: &Frame) -> Result<(Vec<Line>, Vec<Vec<Word>>), String> {
        let read = |bgra, w, h| self.ocr.read_words(bgra, w, h).map_err(|e| format!("Windows OCR: {e}"));
        let longest = frame.w.max(frame.h);
        if longest <= self.max_ocr_side {
            return read(&frame.bgra, frame.w, frame.h);
        }
        // OCR の上限を超える絵は、読むときだけ縮め、箱を元の座標に戻す。
        let shrink = |n: u32| (u64::from(n) * u64::from(self.max_ocr_side) / u64::from(longest)).max(1) as u32;
        let (w, h) = (shrink(frame.w), shrink(frame.h));
        let scale = |n: u32, from: u32, to: u32| (u64::from(n) * u64::from(to) / u64::from(from)) as usize;
        let mut smaller = Vec::with_capacity(frame_bytes(w, h)?);
        for y in 0..h {
            for x in 0..w {
                let at = (scale(y, h, frame.h) * frame.w as usize + scale(x, w, frame.w)) * 4;
                smaller.extend_from_slice(&frame.bgra[at..at + 4]);
            }
        }
        let (mut lines, mut words) = read(&smaller, w, h)?;
        for r in lines.iter_mut().map(|l| &mut l.rect).chain(words.iter_mut().flatten().map(|w| &mut w.rect)) {
            let x = f64::from(frame.w) / f64::from(w);
            let y = f64::from(frame.h) / f64::from(h);
            let right = (f64::from(r.x + r.w) * x).ceil() as i32;
            let bottom = (f64::from(r.y + r.h) * y).ceil() as i32;
            r.x = (f64::from(r.x) * x).floor() as i32;
            r.y = (f64::from(r.y) * y).floor() as i32;
            r.w = right - r.x;
            r.h = bottom - r.y;
        }
        Ok((lines, words))
    }

    fn read(&mut self, frame: &Frame) -> Result<Vec<Layer>, String> {
        let (lines, words) = self.ocr(frame)?;
        let mut obstacles: Vec<_> = lines.iter().map(|l| l.rect).collect();
        let bounds = frame.bounds();
        let k2 = if self.options.k2 {
            while crate::k2::loading() {
                std::thread::sleep(Duration::from_millis(20));
            }
            pipeline::k2_reread(&self.ocr, &frame.bgra, bounds, &lines, &words, &mut self.read_memo)
        } else {
            None
        };
        // サブの言語と日本語の所は、メインの言語としては読まない
        let found = self.judges.as_ref().map(|j| j.read(&frame.bgra, frame.w, frame.h, &crate::mixed::sure_lines(&lines, self.ocr.source)))
            .unwrap_or_default();
        let places: Vec<Rect> =
            found.iter().map(|f| Rect { x: f.area.x + bounds.x, y: f.area.y + bounds.y, ..f.area }).collect();
        let mut shaped =
            pipeline::shape_read(lines, words, k2, false, &frame.bgra, bounds, bounds, self.kind, &[], &[], &places, &[]);
        for (_, lines, words) in crate::mixed::by_source(&found) {
            let sub =
                pipeline::shape_read(lines, words, None, false, &frame.bgra, bounds, bounds, self.kind, &[], &[], &[], &[]);
            shaped.blocks.extend(sub.blocks);
        }
        pipeline::english_digits(&mut shaped.blocks, self.ocr.source, self.options.source_lang.subs());
        // split で外した数は、元の行全体を障害物に戻すと訳の配置を塞ぐ。残す部分は guard で守る。
        obstacles.retain(|r| {
            !shaped.blocks.iter().any(|b| {
                b.lines.iter().any(|&line| {
                    let shared = crate::geom::clip(line, *r);
                    shared.w > 0 && shared.h > 0
                })
            })
        });
        obstacles.extend(shaped.blocks.iter().flat_map(|b| b.lines.iter().chain(&b.guard).copied()));
        let mut map = Map::new();
        map.read(shaped.blocks, bounds, self.scale);
        self.translate(&map.pieces)?;
        if crate::inline_color::enabled_for(self.options.inline_color) {
            self.translate_hints(&map.pieces)?;
        }

        let mut looks = Vec::new();
        let mut layers: Vec<Option<Layer>> = (0..map.pieces.len()).map(|_| None).collect();
        for (i, piece) in map.pieces.iter().enumerate() {
            layers[i] = self.draw(piece, frame, &obstacles, &layers, i, &mut looks, None)?;
        }
        for id in pipeline::out_of_family(&looks) {
            if let Some((i, piece)) = map.pieces.iter().enumerate().find(|(_, p)| p.id == id) {
                let previous = layers[i].as_ref().map(|l| l.image.footprint);
                if let Some(new) = self.draw(piece, frame, &obstacles, &layers, i, &mut looks, previous)? {
                    layers[i] = Some(new);
                }
            }
        }
        Ok(layers.into_iter().flatten().collect())
    }

    fn translate(&mut self, pieces: &[Piece]) -> Result<(), String> {
        let mut seen = HashSet::new();
        let mut blocks = Vec::new();
        let mut context = Vec::new();
        for Piece { block: b, .. } in pieces {
            let key = (b.role, b.text.clone());
            if !seen.insert((b.role, b.text.as_str())) {
                continue;
            }
            match pipeline::fixed_label(&b.text, self.source_for(&b.text)) {
                Some(ja) if ja == b.text => continue, // 名前: 原文のまま
                Some(ja) => {
                    self.translations.insert(key.clone(), ja);
                }
                None => {}
            }
            if let Some(ja) = self.translations.get(&key) {
                if self.options.context && context.len() < 40 {
                    context.push(ReqBlock {
                        id: 0,
                        role: b.role,
                        text: b.text.clone(),
                        max: None,
                        ctx: true,
                        ja: Some(ja.clone()),
                    });
                }
            } else {
                blocks.push(ReqBlock {
                    id: blocks.len() as u32 + 1,
                    role: b.role,
                    text: b.text.clone(),
                    max: Some(paint::width_budget(b, self.scale)),
                    ctx: false,
                    ja: None,
                });
            }
        }
        // サブの言語があれば、言語ごとに分けて頼む（翻訳器には 1 回に 1 つの言語を伝える）
        let mut sources: Vec<Source> = blocks.iter().map(|b| self.source_for(&b.text)).collect();
        sources.sort_by_key(|s| s.code());
        sources.dedup();
        for source in sources {
            let of = |v: &[ReqBlock]| v.iter().filter(|b| self.source_for(&b.text) == source).cloned().collect();
            let (blocks, context) = (of(&blocks), of(&context));
            self.translate_in(source, blocks, context)?;
        }
        Ok(())
    }

    /// 文の言語（サブの言語があれば、文の字から選ぶ）
    fn source_for(&self, text: &str) -> Source {
        crate::lang::of_mixed(text, self.ocr.source, self.options.source_lang.subs())
    }

    /// 言語 `source` の文を、1 つの依頼で訳す
    fn translate_in(&mut self, source: Source, mut blocks: Vec<ReqBlock>, context: Vec<ReqBlock>) -> Result<(), String> {
        for (i, b) in blocks.iter_mut().enumerate() {
            b.id = i as u32 + 1;
        }
        let keys: Vec<_> = blocks.iter().map(|b| (b.role, b.text.clone())).collect();
        for mut b in context {
            b.id = blocks.len() as u32 + 1;
            blocks.push(b);
        }
        let entries = self.translator.translate_wait(Request {
            process: "kasane.exe".into(),
            title: "kasane render".into(),
            kind: self.kind,
            context: self.options.context,
            blocks,
            source,
            terms: Vec::new(),
            again: 0,
        })?;
        let mut translated: HashMap<u32, (String, bool)> = HashMap::new();
        for (ids, ja, draft) in entries {
            for id in ids {
                let Some((role, text)) = id.checked_sub(1).and_then(|i| keys.get(i as usize)) else { continue };
                let ja = jastyle::normalize(&ja, text, role, jastyle::house_for(self.kind));
                if std::env::var_os("KASANE_DEBUG").is_some() && !ja.is_empty() && !jastyle::numbers_kept(text, &ja) {
                    eprintln!("    （数が合わない: {text} → {ja}）");
                }
                let current = translated.get(&id);
                if !ja.is_empty()
                    && (!draft || !current.is_some_and(|(_, was_draft)| !was_draft))
                    && pipeline::allow_numbers(text, current.map(|(old, _)| old.as_str()), &ja, self.options.changed_numbers)
                {
                    translated.insert(id, (ja, draft));
                }
            }
        }
        for (i, key) in keys.into_iter().enumerate() {
            if let Some((ja, _)) = translated.remove(&(i as u32 + 1)) {
                self.translations.insert(key, ja);
            }
        }
        Ok(())
    }

    /// 色の付いた語句の手がかり（その色の語句を引用符で囲んだ文の訳）を、窓の読み取りと同じに頼んでおく
    fn translate_hints(&mut self, pieces: &[Piece]) -> Result<(), String> {
        for Piece { block: b, .. } in pieces {
            if let (Some(c), Some(ja)) = (b.inline_color, self.translations.get(&(b.role, b.text.clone()))) {
                let _ = c.translation(&b.text, b.role, ja);
            }
        }
        let mut by_source: HashMap<&str, (Source, Vec<_>)> = HashMap::new();
        for (role, text) in crate::inline_color::take_wanted() {
            let source = self.source_for(&text);
            by_source.entry(source.code()).or_insert_with(|| (source, Vec::new())).1.push((role, text));
        }
        for (source, wanted) in by_source.into_values() {
            self.translate_wanted(source, &wanted)?;
        }
        Ok(())
    }

    fn translate_wanted(&mut self, source: Source, wanted: &[(&'static str, String)]) -> Result<(), String> {
        let blocks = wanted
            .iter()
            .enumerate()
            .map(|(i, (role, text))| ReqBlock { id: i as u32 + 1, role, text: text.clone(), max: None, ctx: false, ja: None })
            .collect();
        let entries = self.translator.translate_wait(Request {
            process: "kasane.exe".into(),
            title: "kasane render".into(),
            kind: self.kind,
            context: false,
            blocks,
            source,
            terms: Vec::new(),
            again: 0,
        })?;
        for (ids, ja, draft) in entries {
            for id in ids.into_iter().filter(|_| !draft) {
                if let Some((role, text)) = id.checked_sub(1).and_then(|i| wanted.get(i as usize)) {
                    crate::inline_color::hint_arrived(text, &jastyle::normalize(&ja, text, role, jastyle::house_for(self.kind)));
                }
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn draw(
        &self,
        piece: &Piece,
        frame: &Frame,
        obstacles: &[Rect],
        layers: &[Option<Layer>],
        index: usize,
        looks: &mut Vec<Look>,
        previous: Option<Rect>,
    ) -> Result<Option<Layer>, String> {
        let b = &piece.block;
        if std::env::var_os("KASANE_COLOR_REPORT").is_some() {
            color_report(b, self.translations.get(&(b.role, b.text.clone())), frame);
        }
        let Some(ja) = self.translations.get(&(b.role, b.text.clone())) else { return Ok(None) };
        if pipeline::same_as_source(&b.text, ja) {
            return Ok(None);
        }
        let bounds = frame.bounds();
        let occupied: Vec<_> = layers
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != index)
            .filter_map(|(_, l)| l.as_ref().map(|l| l.image.footprint))
            .collect();
        let family = pipeline::family_among(looks, piece.id, piece.container, b, bounds);
        let input = paint::Input {
            block: b,
            ja,
            frame: bounds,
            scale: self.scale,
            web: self.kind == "web",
            obstacles,
            occupied: &occupied,
            previous,
            family,
            options: &self.options,
            tries: 0,
            grab: &|r| frame.crop(r),
            visible: &|_| true,
        };
        match self.paint.block(&input) {
            Ok(image) => {
                if let Some(look) = pipeline::look_of(piece.id, b, bounds, piece.container, image.painted.look, family)
                {
                    pipeline::put_look(looks, look);
                }
                Ok(Some(Layer { core: b.bounds(), image, visible: true }))
            }
            Err(miss) if miss.code == "paint_error" => Err(format!("描画: {}", miss.detail)),
            Err(miss) => {
                if std::env::var_os("KASANE_DEBUG").is_some() {
                    eprintln!("描画を省略: {} {}", miss.code, miss.detail);
                }
                Ok(None)
            }
        }
    }
}

/// One JSON line per block on stderr, prefixed `COLOR\t`, for `tools/inline-color-bench.py`.
/// Words pair with the sentence's whitespace tokens the same way `inline_color::detect` pairs them.
fn color_report(b: &crate::uia::UiaBlock, ja: Option<&String>, frame: &Frame) {
    let area = frame.bounds();
    let rect = |r: Rect| serde_json::json!([r.x, r.y, r.w, r.h]);
    let words: Vec<_> = b
        .words
        .iter()
        .zip(b.text.split_whitespace().map(Some).chain(std::iter::repeat(None)))
        .map(|(&(r, sure), token)| {
            serde_json::json!({"rect": rect(r), "sure": sure, "text": token,
                "ink": crate::inline_color::ink(&frame.bgra, area, r)})
        })
        .collect();
    let source: Vec<_> = b.inline_color.iter().flat_map(|c| c.spans().iter().copied()).map(|s| {
        let r = s.range();
        serde_json::json!({"start": r.start, "end": r.end, "text": b.text.get(r), "bgr": s.bgr})
    }).collect();
    let shown: Vec<_> = b.inline_color.zip(ja).and_then(|(c, ja)| c.translation(&b.text, b.role, ja)).map_or(Vec::new(), |a| {
        a.spans.iter().map(|d| serde_json::json!({"text": ja.and_then(|j| j.get(d.bytes.clone())), "source": d.source})).collect()
    });
    let line = serde_json::json!({"text": b.text, "ja": ja, "lines": b.lines.iter().map(|&r| rect(r)).collect::<Vec<_>>(),
        "words": words, "source": source, "shown": shown});
    eprintln!("COLOR\t{line}");
}

fn composite(frame: &mut Frame, layers: &[Layer]) {
    // 通常の地、通常の訳、手前の地、手前の訳の順（オーバーレイと同じ）。
    for (top, text) in [(false, false), (false, true), (true, false), (true, true)] {
        for l in layers.iter().filter(|l| l.visible && l.image.top == top) {
            let img = &l.image;
            let data = if text { &img.painted.pixels } else { &img.painted.ground };
            if data.is_empty() {
                continue;
            }
            let region = img.region;
            let cut = crate::geom::clip(frame.bounds(), region);
            if cut.w == 0 || cut.h == 0 {
                continue;
            }
            for y in cut.y..cut.y + cut.h {
                let dst = (y as usize * frame.w as usize + cut.x as usize) * 4;
                let src = ((y - region.y) as usize * img.painted.w as usize + (cut.x - region.x) as usize) * 4;
                let bytes = cut.w as usize * 4;
                for (d, s) in
                    frame.bgra[dst..dst + bytes].chunks_exact_mut(4).zip(data[src..src + bytes].chunks_exact(4))
                {
                    blend(d, s);
                }
            }
        }
    }
}

/// Porter–Duff source-over。絵の画素は straight、描画の層は premultiplied BGRA。
fn blend(dst: &mut [u8], src: &[u8]) {
    let a = u32::from(src[3]);
    if a == 0 {
        return;
    }
    if a == 255 {
        dst.copy_from_slice(src);
        return;
    }
    let remaining = u32::from(dst[3]) * (255 - a);
    let coverage = a * 255 + remaining;
    for c in 0..3 {
        let color = 65025 * u32::from(src[c]) + remaining * u32::from(dst[c]);
        dst[c] = ((color + coverage / 2) / coverage).min(255) as u8;
    }
    dst[3] = ((coverage + 127) / 255) as u8;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn files_are_read_in_the_chosen_language() {
        use crate::lang::{Source, SourceLang};
        assert_eq!(file_source(SourceLang::Fixed(Source::De)), Source::De);
        assert_eq!(file_source(SourceLang::default()), Source::En);
        assert_eq!(file_source(SourceLang::Auto), Source::En, "窓ごとの選び直しは、ファイルには無い");
    }

    #[test]
    fn png_preserves_straight_alpha_and_channel_order() {
        let bgra = vec![19, 80, 240, 64, 255, 71, 12, 0];
        let frame = make_frame(2, 1, bgra.clone()).unwrap();
        let mut png = Vec::new();
        write_png(&mut png, frame).unwrap();
        let read = read_png(Cursor::new(png)).unwrap();
        assert_eq!((read.w, read.h, read.bgra), (2, 1, bgra));
    }

    #[test]
    fn separate_ground_and_text_layers_keep_their_stacking_order() {
        let mut frame = make_frame(1, 1, vec![0; 4]).unwrap();
        let rect = frame.bounds();
        let layer = |top, ground, text| Layer {
            core: rect,
            visible: true,
            image: Rendered {
                painted: crate::look::render::Painted {
                    w: 1,
                    h: 1,
                    pixels: text,
                    ground,
                    recipe: None,
                    spilled: top,
                    fit: String::new(),
                    look: None,
                    ink: Vec::new(),
                },
                region: rect,
                footprint: rect,
                pixels: Vec::new(),
                ink: Vec::new(),
                recipe: None,
                top,
            },
        };
        let layers = [
            layer(true, vec![15, 0, 0, 128], vec![24, 0, 0, 128]),
            layer(false, vec![6, 0, 0, 255], vec![19, 0, 0, 255]),
            layer(false, vec![42, 0, 0, 255], vec![0; 4]),
        ];
        composite(&mut frame, &layers);
        assert_eq!(frame.bgra, [36, 0, 0, 255]);

        let mut transparent = [90, 10, 50, 64];
        blend(&mut transparent, &[10, 0, 12, 32]);
        assert_eq!(transparent, [86, 6, 67, 88]);
    }
}
