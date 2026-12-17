//! 翻訳待ちの薄い矩形（設定 `pending_style = "veil"`。IDEAS-MEMO §17）。
//!
//! 待ちの文に、角を少し丸めた矩形を薄く重ねる。絵は 1 回だけ描き（ここ）、出し入れの動きは DirectComposition の
//! アニメ（overlay.rs `veil`）に任せる: 毎コマ描き直さない。重なった所も 1 枚分の濃さにするため、矩形そのものは
//! 不透明に描き、薄さは層（色ごとの親の visual）にまとめてかける。
//!
//! 色は黒寄り（`dark`）か白寄り（`light`）。真っ黒・真っ白にはしない。黒寄りのときだけ 1 px の白い縁を付ける:
//! 1 px 広げた白の矩形（`rim`）を下の層に、黒寄りの矩形を上の層に置くので、縁は外周にだけ残る（重なった矩形の
//! 内側には出ない）。どちらも物理 px の整数の位置に置くので、表示倍率が 125% などでも縁は画素の境にそろう。
//!
//! 設定（`pending_tone`、`ToneSetting`）は、黒寄り・白寄りのほかに、Windows のアプリのモードに従う（`system`: ダークなら
//! 黒寄り）・その逆（`system_inverse`）・地になじむ（`blend`: 暗い地には黒寄り、明るい地には白寄り。目立たせない）を
//! 選べる。どれも出す瞬間に色を決め、出ている矩形の色は変えない。なじむは矩形ごとに、出す瞬間にその下の地の明るさを
//! 1 回だけ測る（取り込み済みの窓の絵から。取り込み直さない）。
//!
//! 自動（`pending_tone_auto`）: 地の明るさで目立つ色を選ぶ。ちらつかないように、出ている矩形の色は変えない（出す瞬間に
//! 決める）・窓ごとに決める・中くらいの明るさは設定どおり・逆の明るさが `SWITCH_AFTER` 続いたら次の矩形から変える。
//! なじむを選んでいるときは働かない（なじむがそれ自体、地で色を選ぶため）。
//!
//! ここは画素と決まりだけ（Direct2D も Windows も使わない）。

use std::time::{Duration, Instant};

/// 矩形の色。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    /// 黒寄り（1 px の白い縁つき）
    Dark,
    /// 白寄り
    Light,
}

impl Tone {
    pub fn from_name(s: &str) -> Option<Tone> {
        match s {
            "dark" => Some(Tone::Dark),
            "light" => Some(Tone::Light),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Tone::Dark => "dark",
            Tone::Light => "light",
        }
    }

    /// 矩形の色（RGB）。真っ黒・真っ白にはしない。
    pub fn rgb(self) -> [u8; 3] {
        match self {
            Tone::Dark => [22, 24, 30],
            Tone::Light => [236, 239, 244],
        }
    }

    /// 層にまとめてかける不透明度（0.1〜0.2 の間）。
    pub fn opacity(self) -> f32 {
        match self {
            Tone::Dark => 0.18,
            Tone::Light => 0.16,
        }
    }

    /// 白い縁を付けるか（黒寄りだけ）。
    pub fn rimmed(self) -> bool {
        self == Tone::Dark
    }
}

/// 色の設定（`pending_tone`）。実際に塗る色（`Tone`）は、出す瞬間に決める。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToneSetting {
    /// 黒寄り（1 px の白い縁つき）
    Dark,
    /// 白寄り
    Light,
    /// Windows のアプリのモードに従う（ダークなら黒寄り、ライトなら白寄り）
    System,
    /// Windows のアプリのモードの逆（ダークなら白寄り、ライトなら黒寄り）
    SystemInverse,
    /// 地になじむ（暗い地には黒寄り、明るい地には白寄り。矩形ごとに出す瞬間の地で決める）
    Blend,
}

impl ToneSetting {
    pub const ALL: [ToneSetting; 5] =
        [ToneSetting::Dark, ToneSetting::Light, ToneSetting::System, ToneSetting::SystemInverse, ToneSetting::Blend];

    pub fn from_name(s: &str) -> Option<ToneSetting> {
        ToneSetting::ALL.into_iter().find(|t| t.name() == s)
    }

    pub fn name(self) -> &'static str {
        match self {
            ToneSetting::Dark => "dark",
            ToneSetting::Light => "light",
            ToneSetting::System => "system",
            ToneSetting::SystemInverse => "system_inverse",
            ToneSetting::Blend => "blend",
        }
    }

    /// Windows のモードを見る設定か（見ない設定では、レジストリを読まない）。
    pub fn follows_system(self) -> bool {
        matches!(self, ToneSetting::System | ToneSetting::SystemInverse)
    }

    /// 地を見ずに決まる色（`dark_mode` は Windows のアプリのモードがダークか）。なじむは、地が見えないときの色（黒寄り）。
    pub fn base(self, dark_mode: bool) -> Tone {
        match self {
            ToneSetting::Dark | ToneSetting::Blend => Tone::Dark,
            ToneSetting::Light => Tone::Light,
            ToneSetting::System if dark_mode => Tone::Dark,
            ToneSetting::System => Tone::Light,
            ToneSetting::SystemInverse if dark_mode => Tone::Light,
            ToneSetting::SystemInverse => Tone::Dark,
        }
    }
}

/// 地になじむ色の分かれ目（地の明るさ 0〜1）。これより暗ければ黒寄り、明るければ白寄り。
pub const BLEND_SPLIT: f32 = 0.5;

/// 地になじむ色（暗い地には黒寄り、明るい地には白寄り）。地が見えなければ `fallback`。
pub fn blended(luma: Option<f32>, fallback: Tone) -> Tone {
    match luma {
        Some(l) if l < BLEND_SPLIT => Tone::Dark,
        Some(_) => Tone::Light,
        None => fallback,
    }
}

/// 縁の色（本当の白）。
pub const RIM_RGB: [u8; 3] = [255, 255, 255];
/// 待ちになってから矩形が現れきるまで（ふわっと: 終わりほどゆっくり）
pub const FADE_IN_S: f64 = 0.28;
/// 訳が届いて片付けるとき（パネルの「フェードアウト」が入りのとき）
pub const FADE_OUT_S: f64 = 0.18;
/// 自動の色: 逆の明るさがこれだけ続いたら、次に出す矩形から色を変える
pub const SWITCH_AFTER: Duration = Duration::from_millis(1000);
/// 地の明るさ（0〜1）がこれより暗ければ白寄り、`BRIGHT` より明るければ黒寄り。間は設定どおり
pub const DARK_BELOW: f32 = 0.38;
pub const BRIGHT_ABOVE: f32 = 0.62;

/// 文の箱からの余白（px）と角の丸み（px）。
pub fn geometry(scale: f32) -> (i32, f32) {
    let s = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let pad = (2.0 * s).round().max(1.0) as i32;
    let radius = (4.0 * s).max(2.0);
    (pad, radius)
}

/// 描いた矩形。`fill` は `w` x `h` で文の箱の `pad` px 左上に、`rim` は（縁を付けるなら）`w + 2` x `h + 2` で
/// `fill` の 1 px 左上に置く。どちらも premultiplied BGRA（上から下）。
pub struct VeilArt {
    pub tone: Tone,
    pub pad: i32,
    pub w: u32,
    pub h: u32,
    pub fill: Vec<u8>,
    pub rim: Vec<u8>,
}

/// 文の箱（`w` x `h`、物理 px）に重ねる矩形を描く。大きさは余白ぶん広げてある（置く位置は `geometry` の余白だけ
/// 左上へずらす）。
pub fn art(w: u32, h: u32, scale: f32, tone: Tone) -> VeilArt {
    let (pad, radius) = geometry(scale);
    let (fw, fh) = (w.max(1) + 2 * pad as u32, h.max(1) + 2 * pad as u32);
    let fill = rounded_rect(fw, fh, radius, tone.rgb());
    let rim = if tone.rimmed() { rounded_rect(fw + 2, fh + 2, radius + 1.0, RIM_RGB) } else { Vec::new() };
    VeilArt { tone, pad, w: fw, h: fh, fill, rim }
}

/// 札（設定 `pending_style = "slip"`）の文の箱からの余白（px）。文字の幅ぴったりに近づけるので、薄い矩形より小さい。
pub fn slip_pad(scale: f32) -> i32 {
    let s = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    s.round().max(1.0) as i32
}

/// 文の箱（`w` x `h`、物理 px）に重ねる札を描く: 角は丸めず、縁も付けない（黒寄りでも）。色・薄さ・出し入れの
/// 動きは薄い矩形と同じ（同じ層に置く）。
pub fn slip_art(w: u32, h: u32, scale: f32, tone: Tone) -> VeilArt {
    let pad = slip_pad(scale);
    let (fw, fh) = (w.max(1) + 2 * pad as u32, h.max(1) + 2 * pad as u32);
    let fill = rounded_rect(fw, fh, 0.0, tone.rgb());
    VeilArt { tone, pad, w: fw, h: fh, fill, rim: Vec::new() }
}

/// 角を丸めた不透明な矩形（premultiplied BGRA）。角だけ 4x4 の点で覆う割合を数えて縁をなめらかにする。
pub fn rounded_rect(w: u32, h: u32, radius: f32, rgb: [u8; 3]) -> Vec<u8> {
    let (w, h) = (w as usize, h as usize);
    let r = radius.clamp(0.0, (w.min(h) as f32) / 2.0);
    let corner = r.ceil() as usize;
    let mut out = vec![0u8; w * h * 4];
    let put = |out: &mut [u8], i: usize, a: f32| {
        let a = a.clamp(0.0, 1.0);
        let p = |c: u8| (c as f32 * a).round() as u8;
        out[i] = p(rgb[2]);
        out[i + 1] = p(rgb[1]);
        out[i + 2] = p(rgb[0]);
        out[i + 3] = (255.0 * a).round() as u8;
    };
    for y in 0..h {
        let in_band_y = y >= corner && y + corner < h;
        for x in 0..w {
            let i = (y * w + x) * 4;
            if in_band_y || (x >= corner && x + corner < w) {
                put(&mut out, i, 1.0);
                continue;
            }
            const N: usize = 4;
            let mut hit = 0;
            for sy in 0..N {
                for sx in 0..N {
                    let px = x as f32 + (sx as f32 + 0.5) / N as f32;
                    let py = y as f32 + (sy as f32 + 0.5) / N as f32;
                    let dx = (r - px).max(px - (w as f32 - r)).max(0.0);
                    let dy = (r - py).max(py - (h as f32 - r)).max(0.0);
                    if dx * dx + dy * dy <= r * r {
                        hit += 1;
                    }
                }
            }
            put(&mut out, i, hit as f32 / (N * N) as f32);
        }
    }
    out
}

/// 地の明るさ（0〜1。BGRA の画素 `bgra`、幅 `w`・高さ `h` の中の矩形 `(x, y, rw, rh)`）。1 画素おきに見る。
/// 矩形が絵からはみ出す所は見ない。見る画素が無ければ None。
pub fn mean_luma(bgra: &[u8], w: usize, h: usize, x: i32, y: i32, rw: i32, rh: i32) -> Option<f32> {
    if bgra.len() < w * h * 4 {
        return None;
    }
    let x0 = x.max(0) as usize;
    let y0 = y.max(0) as usize;
    let x1 = (x.saturating_add(rw.max(0)).max(0) as usize).min(w);
    let y1 = (y.saturating_add(rh.max(0)).max(0) as usize).min(h);
    let (mut sum, mut n) = (0f64, 0u32);
    for yy in (y0..y1).step_by(2) {
        for xx in (x0..x1).step_by(2) {
            let i = (yy * w + xx) * 4;
            let (b, g, r) = (bgra[i] as f64, bgra[i + 1] as f64, bgra[i + 2] as f64);
            sum += (0.2126 * r + 0.7152 * g + 0.0722 * b) / 255.0;
            n += 1;
        }
    }
    (n > 0).then(|| (sum / n as f64) as f32)
}

/// 地の明るさから見た、目立つ色（暗い地には白寄り、明るい地には黒寄り、中くらいは `base`）。
pub fn wanted(luma: Option<f32>, base: Tone) -> Tone {
    match luma {
        Some(l) if l < DARK_BELOW => Tone::Light,
        Some(l) if l > BRIGHT_ABOVE => Tone::Dark,
        _ => base,
    }
}

/// 自動の色を窓ごとに決める。逆の明るさが `SWITCH_AFTER` 続くまでは、いまの色のまま。
#[derive(Default, Debug)]
pub struct ToneChooser {
    current: Option<Tone>,
    against_since: Option<Instant>,
}

impl ToneChooser {
    /// 地を見た（`want` は `wanted` の答え）。最初の 1 回は、そのまま決める。
    pub fn observe(&mut self, want: Tone, now: Instant) {
        match self.current {
            None => self.current = Some(want),
            Some(c) if c == want => self.against_since = None,
            Some(_) => {
                let since = *self.against_since.get_or_insert(now);
                if now.saturating_duration_since(since) >= SWITCH_AFTER {
                    self.current = Some(want);
                    self.against_since = None;
                }
            }
        }
    }

    /// 次に出す矩形の色（まだ地を見ていなければ `base`）。
    pub fn tone(&self, base: Tone) -> Tone {
        self.current.unwrap_or(base)
    }

    /// 窓が変わった・設定が変わった: 決め直す。
    pub fn reset(&mut self) {
        *self = ToneChooser::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn alpha(px: &[u8], w: u32, x: u32, y: u32) -> u8 {
        px[((y * w + x) * 4 + 3) as usize]
    }

    #[test]
    fn the_rectangle_is_opaque_inside_with_soft_round_corners() {
        let (w, h) = (40, 16);
        let px = rounded_rect(w, h, 4.0, [10, 20, 30]);
        assert_eq!(px.len(), (w * h * 4) as usize);
        // 真ん中と辺の中ほどは不透明（重なった所が 1 枚分の濃さになるため）
        for (x, y) in [(20, 8), (0, 8), (39, 8), (20, 0), (20, 15)] {
            assert_eq!(alpha(&px, w, x, y), 255, "({x}, {y})");
        }
        // 角は欠け、角の内側へ向かって濃くなる
        assert_eq!(alpha(&px, w, 0, 0), 0);
        assert!(alpha(&px, w, 1, 1) > 0 && alpha(&px, w, 1, 1) < 255);
        assert_eq!(alpha(&px, w, 3, 3), 255);
        // premultiplied: 色は不透明度を掛けてある（BGRA の順）
        let i = ((8 * w + 20) * 4) as usize;
        assert_eq!(&px[i..i + 4], &[30, 20, 10, 255]);
        let i = ((1 * w + 1) * 4) as usize;
        assert!(px[i] <= px[i + 3] && px[i + 2] <= px[i + 3]);
    }

    #[test]
    fn the_corners_are_symmetric() {
        let (w, h) = (23, 11);
        let px = rounded_rect(w, h, 5.0, [255, 255, 255]);
        for y in 0..h {
            for x in 0..w {
                let a = alpha(&px, w, x, y);
                assert_eq!(a, alpha(&px, w, w - 1 - x, y));
                assert_eq!(a, alpha(&px, w, x, h - 1 - y));
            }
        }
    }

    #[test]
    fn a_tiny_box_still_gets_a_rectangle() {
        let px = rounded_rect(1, 1, 4.0, [0, 0, 0]);
        assert_eq!(px.len(), 4);
        assert!(px[3] > 0);
        let a = art(0, 0, 1.0, Tone::Light);
        assert!(a.w >= 1 && a.h >= 1 && a.fill.len() == (a.w * a.h * 4) as usize);
    }

    #[test]
    fn dark_gets_a_one_pixel_white_rim_only_around_the_outside() {
        let a = art(100, 20, 1.25, Tone::Dark);
        let (pad, _) = geometry(1.25);
        assert_eq!(a.pad, pad);
        assert_eq!(a.w, 100 + 2 * pad as u32);
        assert_eq!(a.rim.len(), ((a.w + 2) * (a.h + 2) * 4) as usize);
        // 縁は 1 px 広いだけ: 辺の中ほどで、縁の絵の 0 列目が白、1 列目からは上に黒寄りが重なる
        let rw = a.w + 2;
        let mid = (a.h + 2) / 2;
        assert_eq!(alpha(&a.rim, rw, 0, mid), 255);
        assert_eq!(&a.rim[((mid * rw) * 4) as usize..((mid * rw) * 4 + 3) as usize], &[255, 255, 255]);
        assert_eq!(alpha(&a.fill, a.w, 0, mid - 1), 255);
        // 白寄りには縁が無い
        assert!(art(100, 20, 1.0, Tone::Light).rim.is_empty());
        // 真っ黒・真っ白ではない、薄さは 0.1〜0.2
        for t in [Tone::Dark, Tone::Light] {
            assert!(t.rgb() != [0, 0, 0] && t.rgb() != [255, 255, 255]);
            assert!((0.1..=0.2).contains(&t.opacity()));
        }
    }

    #[test]
    fn the_slip_is_a_sharp_rectangle_without_a_rim() {
        for tone in [Tone::Dark, Tone::Light] {
            let a = slip_art(100, 20, 1.25, tone);
            assert_eq!(a.pad, 1);
            assert_eq!((a.w, a.h), (102, 22));
            // 角まで不透明（丸めない）、縁は無い
            assert!(a.fill.chunks(4).all(|p| p[3] == 255));
            assert!(a.rim.is_empty());
        }
        assert_eq!(slip_pad(2.0), 2);
        assert_eq!(slip_pad(f32::NAN), 1);
    }

    #[test]
    fn padding_and_radius_follow_the_display_scale() {
        assert_eq!(geometry(1.0), (2, 4.0));
        assert_eq!(geometry(1.5), (3, 6.0));
        assert_eq!(geometry(0.0), (2, 4.0));
        assert_eq!(geometry(f32::NAN), (2, 4.0));
    }

    #[test]
    fn luma_reads_only_inside_the_image() {
        let (w, h) = (8usize, 4usize);
        let mut px = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 4..w {
                let i = (y * w + x) * 4;
                px[i..i + 4].copy_from_slice(&[255, 255, 255, 255]);
            }
        }
        assert!(mean_luma(&px, w, h, 0, 0, 4, 4).unwrap() < 0.01);
        assert!(mean_luma(&px, w, h, 4, 0, 100, 100).unwrap() > 0.99);
        assert!(mean_luma(&px, w, h, 20, 20, 4, 4).is_none());
        assert!(mean_luma(&px[..10], w, h, 0, 0, 4, 4).is_none());
    }

    #[test]
    fn middle_brightness_keeps_the_setting() {
        assert_eq!(wanted(Some(0.1), Tone::Dark), Tone::Light);
        assert_eq!(wanted(Some(0.9), Tone::Light), Tone::Dark);
        assert_eq!(wanted(Some(0.5), Tone::Light), Tone::Light);
        assert_eq!(wanted(Some(0.5), Tone::Dark), Tone::Dark);
        assert_eq!(wanted(None, Tone::Light), Tone::Light);
    }

    #[test]
    fn the_automatic_tone_waits_a_second_of_opposite_ground() {
        let t0 = Instant::now();
        let ms = |n| t0 + Duration::from_millis(n);
        let mut c = ToneChooser::default();
        assert_eq!(c.tone(Tone::Dark), Tone::Dark);
        c.observe(Tone::Light, ms(0));
        assert_eq!(c.tone(Tone::Dark), Tone::Light, "the first look decides at once");
        // 一瞬だけ明るい地が見えても変えない
        c.observe(Tone::Dark, ms(100));
        c.observe(Tone::Light, ms(300));
        c.observe(Tone::Dark, ms(1200));
        assert_eq!(c.tone(Tone::Dark), Tone::Light);
        // 続けば変える
        c.observe(Tone::Dark, ms(1500));
        c.observe(Tone::Dark, ms(2199));
        assert_eq!(c.tone(Tone::Dark), Tone::Light);
        c.observe(Tone::Dark, ms(2200));
        assert_eq!(c.tone(Tone::Light), Tone::Dark);
        c.reset();
        assert_eq!(c.tone(Tone::Light), Tone::Light);
    }

    #[test]
    fn tone_settings_round_trip_and_resolve() {
        for t in ToneSetting::ALL {
            assert_eq!(ToneSetting::from_name(t.name()), Some(t));
        }
        assert_eq!(ToneSetting::from_name("auto"), None);
        // 黒寄り・白寄りは Windows のモードに関係なく
        for dark_mode in [false, true] {
            assert_eq!(ToneSetting::Dark.base(dark_mode), Tone::Dark);
            assert_eq!(ToneSetting::Light.base(dark_mode), Tone::Light);
            assert_eq!(ToneSetting::Blend.base(dark_mode), Tone::Dark);
        }
        // 従う: ダークなら黒寄り、ライトなら白寄り。逆はその反対
        assert_eq!(ToneSetting::System.base(true), Tone::Dark);
        assert_eq!(ToneSetting::System.base(false), Tone::Light);
        assert_eq!(ToneSetting::SystemInverse.base(true), Tone::Light);
        assert_eq!(ToneSetting::SystemInverse.base(false), Tone::Dark);
        assert!(ToneSetting::System.follows_system() && ToneSetting::SystemInverse.follows_system());
        assert!(!ToneSetting::Dark.follows_system() && !ToneSetting::Blend.follows_system());
    }

    #[test]
    fn the_blended_tone_matches_the_ground() {
        // 暗い地には黒寄り、明るい地には白寄り（目立つ色の `wanted` とは逆）
        assert_eq!(blended(Some(0.1), Tone::Light), Tone::Dark);
        assert_eq!(blended(Some(0.49), Tone::Light), Tone::Dark);
        assert_eq!(blended(Some(0.5), Tone::Dark), Tone::Light);
        assert_eq!(blended(Some(0.9), Tone::Dark), Tone::Light);
        assert_eq!(blended(None, Tone::Dark), Tone::Dark);
        assert_eq!(blended(Some(0.1), Tone::Dark), wanted(Some(0.9), Tone::Light));
    }

    #[test]
    fn tone_names_round_trip() {
        for t in [Tone::Dark, Tone::Light] {
            assert_eq!(Tone::from_name(t.name()), Some(t));
        }
        assert_eq!(Tone::from_name("auto"), None);
    }
}
