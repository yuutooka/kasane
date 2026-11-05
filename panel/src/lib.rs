//! kasane の操作パネル（Godot + gdext）。kasane 本体とは `%USERPROFILE%\.kasane` のファイルでやり取りする
//! （本体の src/panel.rs）:
//! - `settings.json` に翻訳エンジンと表示の設定を書く（本体が見つけて当てはめる。ほかの項目は残して書き換える）
//! - `command.json` に頼みごとを書く（やり直し・翻訳メモリを消す・終了）
//! - `status.json` を 0.5 秒ごとに読む（本体は動いていれば 1 秒ごとに書く。古ければ止まっているとみなす）
//!
//! パネルを閉じても本体は動き続ける。本体が動いていなければ、パネルから起動できる。

use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use godot::classes::control::LayoutPreset;
use godot::classes::image::Format;
use godot::classes::scroll_container::ScrollMode;
use godot::classes::text_server::AutowrapMode;
use godot::classes::{
    Button, ButtonGroup, CheckBox, Control, DisplayServer, HBoxContainer, HSeparator, HSlider, IControl, Image,
    ImageTexture, Label, MarginContainer, PanelContainer, ScrollContainer, StyleBoxFlat, SystemFont, Theme,
    VBoxContainer,
};
use godot::global::{HorizontalAlignment, VerticalAlignment};
use godot::prelude::*;
use serde_json::{json, Value};

struct KasanePanelExtension;

#[gdextension]
unsafe impl ExtensionLibrary for KasanePanelExtension {}

/// 選べる翻訳エンジン: (本体での名前, 見出し, 説明)
const ENGINES: [(&str, &str, &str); 7] = [
    ("deepl", "おまかせ（DeepL）", "速くて質も高い（1 画面 約 1 秒）。画面の文をネットに送ります。"),
    ("claude", "Claude Haiku", "質がいちばん高い。Claude の利用枠を使います（最初の訳まで約 1 秒）。"),
    (
        "sarashina",
        "Sarashina（無料ベータ）",
        "速くて自然（1 画面 0.5〜1.5 秒）。画面の文をネットに送り、無料版では送った文が学習に使われます。個人の情報が映る画面では使わないでください。",
    ),
    (
        "azure",
        "Azure Translator（無料 F0）",
        "とても速い（1 画面 0.2〜0.5 秒）。文章は自然ですが、短いボタンや項目は取り違えやすい。画面の文をネットに送ります（保存はされません）。月 200 万字まで。",
    ),
    ("local", "ローカル・速い（NPU＋GPU）", "ネットに送りません。札は NPU、文章は GPU で同時に訳します（札 0.2 秒、段落 0.6 秒）。"),
    ("local-npu", "ローカル・NPU", "ネットに送らず、GPU も使いません（ゲーム中向け）。札 0.2 秒、段落 1.5〜3 秒。"),
    ("local-quality", "ローカル・質", "ネットに送りません。NPU の下訳をすぐ出し、GPU の 7B の訳（DeepL に近い質）で差し替えます。"),
];

/// 見せ方（本体の panel::Mode と同じ名前）: (名前, 説明)
const MODES: [(&str, &str); 4] = [
    ("replace", "訳を重ねる（マウスを乗せると原文）"),
    ("always", "訳を重ねる（いつも訳）"),
    ("hover", "マウスを乗せたときだけ訳"),
    ("off", "訳を隠す（原文だけ）"),
];

/// 枠に入らない訳に使う手（本体の panel::Fit と同じ項目名。標準はどれも入）: (settings.json の項目, 見出し, 説明)。
/// 本体はこれらを同時に使い、いちばん自然な組み合わせで描く
const FIT_FLAGS: [(&str, &str, &str); 3] = [
    ("shrink", "縮める", "元の文字の 0.7 倍まで。切ると、設定の大きさのまま描きます。"),
    ("extend", "右の空いている所へ伸ばす", "隣の文字や線の手前まで。"),
    ("wrap", "下の空いている所へ行を増やす", "下の文字の手前まで。"),
];

/// どの手でも入らないとき（settings.json の fallback）: (値, 見出し)
const FALLBACKS: [(&str, &str); 4] = [
    ("normal", "通常（収まるように調整）"),
    ("note", "吹き出しで出す（英語に印を付け、マウスを乗せると和訳）"),
    ("english", "英語のまま"),
    ("here", "その場に描く（もっと縮め、はみ出してでも描く）"),
];

/// 1 つだけ選ぶ表示の項目: (settings.json の項目, 標準の値, 見出し, [(値, 見出し, 説明)])。本体の panel::Options と同じ名前
type Choice = (&'static str, &'static str, &'static str, &'static [(&'static str, &'static str, &'static str)]);
const CHOICES: [Choice; 3] = [
    (
        "style",
        "inplace",
        "描き方の基本（吹き出しが好きな人は、吹き出しを基本にできます）",
        &[
            ("inplace", "その場に重ねる", "元の英語を消して、同じ所に和訳を描きます。"),
            ("note", "吹き出しを基本にする", "元の英語は残し、文の右上の印にマウスを乗せると和訳が出ます。"),
        ],
    ),
    (
        "shape",
        "soft",
        "訳の地（元の英語を隠す所）の形",
        &[
            ("soft", "柔らかい縁", "元の字の形に沿って塗り、縁を周りになじませます。"),
            ("rect", "四角", "和訳の行の四角まで塗ります（前の見た目）。"),
            ("brush", "刷毛", "字の並びに沿って、刷毛で塗ったような帯にします。"),
        ],
    ),
    (
        "motion",
        "smooth",
        "字が動いたとき（スクロールなど）の付いていき方",
        &[
            ("smooth", "なめらか", "次の位置まで、なめらかにつなぎます。"),
            ("predict", "先読みする", "速さから少し先を読みます。遅れにくく、止まるときに少し行き過ぎて戻ります。"),
            ("jump", "すぐ跳ぶ", "見つけた位置へすぐ動かします（前の動き）。"),
        ],
    ),
];

/// 文字の大きさの見本（英語と、その比率の和文）。
const SAMPLE_EN: &str = "Save changes before closing?";
const SAMPLE_JA: &str = "閉じる前に変更を保存しますか?";
const SAMPLE_PX: f64 = 18.0;

/// これより古い status.json は、本体が止まっているとみなす（秒）。
const STALE_SECS: u64 = 4;

#[derive(GodotClass)]
#[class(base=Control)]
struct KasanePanel {
    base: Base<Control>,
    state: Option<Gd<Label>>,
    engines: Vec<Gd<CheckBox>>,
    engine_note: Option<Gd<Label>>,
    windows: Option<Gd<Label>>,
    clear_tm: Option<Gd<Button>>,
    start_stop: Option<Gd<Button>>,
    refresh: Option<Gd<Button>>,
    /// 最後に読んだ状態（本体が動いていなければ None）
    status: Option<Value>,
    /// パネルで選んだが、本体がまだ切り替えていないエンジン
    chosen: Option<String>,
    /// 表示: 見せ方の選択と、Ctrl+Alt+M で使うか
    modes: Vec<Gd<CheckBox>>,
    includes: Vec<Gd<CheckBox>>,
    fit_flags: Vec<Gd<CheckBox>>,
    fallbacks: Vec<Gd<CheckBox>>,
    /// CHOICES の項目ごとの選択肢
    choices: Vec<Vec<Gd<CheckBox>>>,
    pending: Option<Gd<CheckBox>>,
    capture: Option<Gd<CheckBox>>,
    prefetch: Option<Gd<CheckBox>>,
    fade_out: Option<Gd<CheckBox>>,
    k2: Option<Gd<CheckBox>>,
    tilted_text: Option<Gd<CheckBox>>,
    match_original_size: Option<Gd<CheckBox>>,
    slider: Option<Gd<HSlider>>,
    size_label: Option<Gd<Label>>,
    sample_ja: Option<Gd<Label>>,
    /// スライダーを動かして、まだ書いていない大きさ（書きすぎないように少し間を空ける）
    unsaved_scale: Option<f64>,
    since_write: f64,
    /// 最後に自分で書いた大きさ（ほかから変わったときだけスライダーを動かす）
    scale_written: Option<f64>,
    since_poll: f64,
    scroll: Option<Gd<ScrollContainer>>,
    /// 窓を画面の拡大率に合わせた
    sized: bool,
}

#[godot_api]
impl IControl for KasanePanel {
    fn init(base: Base<Control>) -> Self {
        Self {
            base,
            state: None,
            engines: Vec::new(),
            engine_note: None,
            windows: None,
            clear_tm: None,
            start_stop: None,
            refresh: None,
            status: None,
            chosen: None,
            modes: Vec::new(),
            includes: Vec::new(),
            fit_flags: Vec::new(),
            fallbacks: Vec::new(),
            choices: Vec::new(),
            pending: None,
            capture: None,
            prefetch: None,
            fade_out: None,
            k2: None,
            tilted_text: None,
            match_original_size: None,
            slider: None,
            size_label: None,
            sample_ja: None,
            unsaved_scale: None,
            since_write: 1.0,
            scale_written: None,
            since_poll: 1.0,
            scroll: None,
            sized: false,
        }
    }

    fn ready(&mut self) {
        self.build();
        self.poll();
    }

    fn process(&mut self, delta: f64) {
        if !self.sized {
            self.sized = true;
            let scale = (DisplayServer::singleton().screen_get_dpi() as f32 / 96.0).max(1.0);
            let mut window = self.base().get_window().expect("the panel lives in a window");
            window.set_min_size(Vector2i::new((420.0 * scale) as i32, (540.0 * scale) as i32));
            window.set_size(Vector2i::new((600.0 * scale) as i32, (740.0 * scale) as i32));
            window.move_to_center();
            // 確かめる用: KASANE_PANEL_SCROLL=px で、開いたときに下までスクロールしておく
            if let Some(px) = std::env::var("KASANE_PANEL_SCROLL").ok().and_then(|v| v.parse::<i32>().ok()) {
                if let Some(mut sc) = self.scroll.clone() {
                    sc.set_v_scroll(px);
                }
            }
        }
        // スライダーの大きさは 0.12 秒おきに書く（本体は書かれるたびに訳を描き直す）
        self.since_write += delta;
        if self.since_write >= 0.12 {
            if let Some(v) = self.unsaved_scale.take() {
                self.since_write = 0.0;
                self.scale_written = Some(v);
                update_settings(|s| s["scale"] = json!((v * 100.0).round() / 100.0));
            }
        }
        self.since_poll += delta;
        if self.since_poll >= 0.5 {
            self.since_poll = 0.0;
            self.poll();
        }
    }
}

impl KasanePanel {
    /// 画面を組み立てる。
    fn build(&mut self) {
        // 画面の拡大率に合わせて窓を大きくする（中身は project.godot の canvas_items で一緒に拡大される。
        // Windows では Godot は拡大率を自動では使わない）
        // （ready の中で大きさを変えると、描かれない帯が下に残るので、最初の process で変える）
        let mut window = self.base().get_window().expect("the panel lives in a window");
        window.set_title("kasane");

        let mut font = SystemFont::new_gd();
        let names: PackedStringArray =
            ["Yu Gothic UI", "Meiryo UI", "Segoe UI"].iter().map(|s| GString::from(*s)).collect();
        font.set_font_names(&names);
        let mut theme = Theme::new_gd();
        theme.set_default_font(&font);
        theme.set_default_font_size(15);
        // 既定の画像だと、チェックしていない四角・丸が暗い地に溶けて見えない
        let edge = Color::from_rgb(0.62, 0.65, 0.72);
        theme.set_icon("unchecked", "CheckBox", &box_icon(16, edge));
        theme.set_icon("radio_unchecked", "CheckBox", &ring_icon(16, edge));
        theme.set_color("checkbox_checked_color", "CheckBox", Color::from_rgb(0.45, 0.85, 0.6));
        self.base_mut().set_theme(&theme);
        self.base_mut().set_anchors_and_offsets_preset(LayoutPreset::FULL_RECT);

        let mut margin = MarginContainer::new_alloc();
        margin.set_anchors_and_offsets_preset(LayoutPreset::FULL_RECT);
        for side in ["margin_left", "margin_right", "margin_top", "margin_bottom"] {
            margin.add_theme_constant_override(side, 20);
        }
        // 縦に長いので、窓が小さければスクロールする
        let mut scroll = ScrollContainer::new_alloc();
        scroll.set_horizontal_scroll_mode(ScrollMode::DISABLED);
        self.scroll = Some(scroll.clone());
        let mut col = VBoxContainer::new_alloc();
        col.add_theme_constant_override("separation", 10);
        col.set_h_size_flags(godot::classes::control::SizeFlags::EXPAND_FILL);
        scroll.add_child(&col);
        margin.add_child(&scroll);
        self.base_mut().add_child(&margin);

        // 見出しと状態
        let mut head = HBoxContainer::new_alloc();
        let mut title = Label::new_alloc();
        title.set_text("kasane");
        title.add_theme_font_size_override("font_size", 26);
        head.add_child(&title);
        let mut state = Label::new_alloc();
        state.set_h_size_flags(godot::classes::control::SizeFlags::EXPAND_FILL);
        state.set_horizontal_alignment(HorizontalAlignment::RIGHT);
        state.set_vertical_alignment(VerticalAlignment::CENTER);
        head.add_child(&state);
        col.add_child(&head);
        self.state = Some(state);

        let mut start_stop = Button::new_alloc();
        start_stop.set_text("kasane を起動");
        start_stop.signals().pressed().connect_other(&*self, |this: &mut Self| this.start_or_stop());
        col.add_child(&start_stop);
        self.start_stop = Some(start_stop);

        col.add_child(&HSeparator::new_alloc());
        col.add_child(&section("翻訳のエンジン"));
        let group = ButtonGroup::new_gd();
        let ring = ring_icon(16, Color::from_rgb(0.62, 0.65, 0.72));
        for (i, (_, label, note)) in ENGINES.iter().enumerate() {
            let mut cb = CheckBox::new_alloc();
            cb.set_text(*label);
            cb.set_button_group(&group);
            // 既定の画像だと、選んでいない丸が暗い地に溶けて見えない
            cb.add_theme_icon_override("radio_unchecked", &ring);
            cb.add_theme_color_override("checkbox_checked_color", Color::from_rgb(0.45, 0.85, 0.6));
            cb.signals().pressed().connect_other(&*self, move |this: &mut Self| this.choose(i));
            col.add_child(&cb);
            let mut n = dim_label(note);
            n.add_theme_constant_override("margin_left", 28);
            let mut indent = MarginContainer::new_alloc();
            indent.add_theme_constant_override("margin_left", 30);
            indent.add_child(&n);
            col.add_child(&indent);
            self.engines.push(cb);
        }
        let engine_note = dim_label("");
        col.add_child(&engine_note);
        self.engine_note = Some(engine_note);

        // ---- 表示 ----
        col.add_child(&HSeparator::new_alloc());
        col.add_child(&section("表示"));
        col.add_child(&dim_label("見せ方（Ctrl+Alt+M で、右にチェックしたものを順に切り替えます）"));
        let mode_group = ButtonGroup::new_gd();
        for (i, (_, label)) in MODES.iter().enumerate() {
            let mut row = HBoxContainer::new_alloc();
            let mut cb = CheckBox::new_alloc();
            cb.set_text(*label);
            cb.set_button_group(&mode_group);
            cb.add_theme_icon_override("radio_unchecked", &ring);
            cb.add_theme_color_override("checkbox_checked_color", Color::from_rgb(0.45, 0.85, 0.6));
            cb.set_h_size_flags(godot::classes::control::SizeFlags::EXPAND_FILL);
            cb.signals().pressed().connect_other(&*self, move |this: &mut Self| this.choose_mode(i));
            row.add_child(&cb);
            let mut inc = CheckBox::new_alloc();
            inc.set_text("M で使う");
            inc.add_theme_font_size_override("font_size", 13);
            inc.signals().toggled().connect_other(&*self, move |this: &mut Self, _on: bool| this.save_includes());
            row.add_child(&inc);
            col.add_child(&row);
            self.modes.push(cb);
            self.includes.push(inc);
        }
        self.add_choice(&mut col, &ring, 0);
        col.add_child(&dim_label("枠に入らない訳（チェックした手を同時に使い、いちばん自然な形で描きます）"));
        for (i, (_, label, note)) in FIT_FLAGS.iter().enumerate() {
            let mut cb = CheckBox::new_alloc();
            cb.set_text(*label);
            cb.signals().toggled().connect_other(&*self, move |_this: &mut Self, on: bool| {
                update_settings(|s| {
                    migrate_fit(s);
                    s[FIT_FLAGS[i].0] = json!(on);
                })
            });
            col.add_child(&cb);
            let mut indent = MarginContainer::new_alloc();
            indent.add_theme_constant_override("margin_left", 30);
            indent.add_child(&dim_label(note));
            col.add_child(&indent);
            self.fit_flags.push(cb);
        }
        col.add_child(&dim_label("どの手でも入らないとき"));
        let fallback_group = ButtonGroup::new_gd();
        for (i, (_, label)) in FALLBACKS.iter().enumerate() {
            let mut cb = CheckBox::new_alloc();
            cb.set_text(*label);
            cb.set_button_group(&fallback_group);
            cb.signals().pressed().connect_other(&*self, move |_this: &mut Self| {
                update_settings(|s| {
                    migrate_fit(s);
                    s["fallback"] = json!(FALLBACKS[i].0);
                })
            });
            col.add_child(&cb);
            self.fallbacks.push(cb);
        }
        self.add_choice(&mut col, &ring, 1);
        self.add_choice(&mut col, &ring, 2);
        let mut pending = CheckBox::new_alloc();
        pending.set_text("翻訳を待っている文の下に線を出す");
        pending
            .signals()
            .toggled()
            .connect_other(&*self, |_this: &mut Self, on: bool| update_settings(|s| s["pending"] = json!(on)));
        col.add_child(&pending);
        self.pending = Some(pending);
        let mut capture = CheckBox::new_alloc();
        capture.set_text("録画・スクリーンショット・画面共有に訳を写す");
        capture
            .signals()
            .toggled()
            .connect_other(&*self, |_this: &mut Self, on: bool| update_settings(|s| s["capture"] = json!(on)));
        col.add_child(&capture);
        self.capture = Some(capture);
        let mut prefetch = CheckBox::new_alloc();
        prefetch.set_text("スクロールの先の段落を先に訳しておく");
        prefetch
            .signals()
            .toggled()
            .connect_other(&*self, |_this: &mut Self, on: bool| update_settings(|s| s["prefetch"] = json!(on)));
        col.add_child(&prefetch);
        let mut indent = MarginContainer::new_alloc();
        indent.add_theme_constant_override("margin_left", 30);
        indent.add_child(&dim_label("UI Automation で読める文書（ブラウザなど）だけ。翻訳する量が少し増えます。"));
        col.add_child(&indent);
        self.prefetch = Some(prefetch);
        let mut fade_out = CheckBox::new_alloc();
        fade_out.set_text("訳を消すときに短くフェードする（切るとすぐ消えます）");
        fade_out
            .signals()
            .toggled()
            .connect_other(&*self, |_this: &mut Self, on: bool| update_settings(|s| s["fade_out"] = json!(on)));
        col.add_child(&fade_out);
        self.fade_out = Some(fade_out);
        let mut k2 = CheckBox::new_alloc();
        k2.set_text("自作の検出器（K2・NPU）で、OCR の読み落としを拾う");
        k2.signals()
            .toggled()
            .connect_other(&*self, |_this: &mut Self, on: bool| update_settings(|s| s["k2"] = json!(on)));
        col.add_child(&k2);
        let mut indent = MarginContainer::new_alloc();
        indent.add_theme_constant_override("margin_left", 30);
        indent.add_child(&dim_label("模様の上の字・飾りの字など。NPU の無い PC では何もしません。"));
        col.add_child(&indent);
        self.k2 = Some(k2);
        let mut tilted_text = CheckBox::new_alloc();
        tilted_text.set_text("開発用：傾いた一行の翻訳を試す");
        tilted_text.signals().toggled().connect_other(&*self, |_this: &mut Self, on: bool| {
            update_settings(|s| s["tilted_text"] = json!(on));
        });
        col.add_child(&tilted_text);
        col.add_child(&dim_label("K2 と柔らかい背景の設定が必要です。平坦色・緩やかなグラデーションが対象です。"));
        self.tilted_text = Some(tilted_text);

        col.add_child(&dim_label("訳の文字の大きさ（元の文字に対して。動かすと出ている訳もすぐ描き直されます）"));
        let mut size_row = HBoxContainer::new_alloc();
        size_row.add_theme_constant_override("separation", 10);
        let mut slider = HSlider::new_alloc();
        slider.set_min(60.0);
        slider.set_max(150.0);
        slider.set_step(1.0);
        slider.set_value_no_signal(100.0);
        slider.set_h_size_flags(godot::classes::control::SizeFlags::EXPAND_FILL);
        slider.set_v_size_flags(godot::classes::control::SizeFlags::SHRINK_CENTER);
        slider.signals().value_changed().connect_other(&*self, |this: &mut Self, v: f64| this.on_scale(v));
        size_row.add_child(&slider);
        let mut size_label = Label::new_alloc();
        size_label.set_text("100%");
        size_label.set_custom_minimum_size(Vector2::new(52.0, 0.0));
        size_row.add_child(&size_label);
        let mut reset = Button::new_alloc();
        reset.set_text("標準に戻す");
        reset.signals().pressed().connect_other(&*self, |this: &mut Self| this.reset_scale());
        size_row.add_child(&reset);
        col.add_child(&size_row);
        self.slider = Some(slider);
        self.size_label = Some(size_label);

        let mut match_original_size = CheckBox::new_alloc();
        match_original_size.set_text("和文の見かけの高さを元の英字に近づける");
        match_original_size.signals().toggled().connect_other(&*self, |this: &mut Self, on: bool| {
            update_settings(|s| s["match_original_size"] = json!(on));
            let scale = this.slider.as_ref().map_or(100.0, |slider| slider.get_value());
            this.show_scale(scale);
        });
        col.add_child(&match_original_size);
        let mut indent = MarginContainer::new_alloc();
        indent.add_theme_constant_override("margin_left", 30);
        indent.add_child(&dim_label(
            "和文字は同じ em でも英字より大きく見えるため、約 72% に調整します。切ると従来の大きく見せる表示へ戻せます。",
        ));
        col.add_child(&indent);
        self.match_original_size = Some(match_original_size);

        // 見本: 英語（元の文字）と、その比率の和文
        let mut sample_bg = StyleBoxFlat::new_gd();
        sample_bg.set_bg_color(Color::from_rgb(0.96, 0.96, 0.97));
        sample_bg.set_content_margin_all(10.0);
        sample_bg.set_corner_radius_all(4);
        let mut sample = PanelContainer::new_alloc();
        sample.add_theme_stylebox_override("panel", &sample_bg);
        let mut sample_col = VBoxContainer::new_alloc();
        let mut en_font = SystemFont::new_gd();
        en_font.set_font_names(&["Segoe UI"].iter().map(|s| GString::from(*s)).collect::<PackedStringArray>());
        let mut en = Label::new_alloc();
        en.set_text(SAMPLE_EN);
        en.add_theme_font_override("font", &en_font);
        en.add_theme_font_size_override("font_size", SAMPLE_PX as i32);
        en.add_theme_color_override("font_color", Color::from_rgb(0.12, 0.12, 0.14));
        sample_col.add_child(&en);
        let mut ja = Label::new_alloc();
        ja.set_text(SAMPLE_JA);
        ja.add_theme_font_size_override("font_size", SAMPLE_PX as i32);
        ja.add_theme_color_override("font_color", Color::from_rgb(0.12, 0.12, 0.14));
        sample_col.add_child(&ja);
        sample.add_child(&sample_col);
        col.add_child(&sample);
        self.sample_ja = Some(ja);

        col.add_child(&HSeparator::new_alloc());
        col.add_child(&section("訳している窓"));
        let windows = dim_label("");
        col.add_child(&windows);
        self.windows = Some(windows);

        col.add_child(&HSeparator::new_alloc());
        let mut row = HBoxContainer::new_alloc();
        row.add_theme_constant_override("separation", 10);
        let mut refresh = Button::new_alloc();
        refresh.set_text("すべてやり直す");
        refresh.signals().pressed().connect_other(&*self, |this: &mut Self| this.send("refresh"));
        row.add_child(&refresh);
        let mut clear_tm = Button::new_alloc();
        clear_tm.set_text("翻訳メモリを消す");
        clear_tm.signals().pressed().connect_other(&*self, |this: &mut Self| this.send("clear_tm"));
        row.add_child(&clear_tm);
        col.add_child(&row);
        self.refresh = Some(refresh);
        self.clear_tm = Some(clear_tm);

        // 残りの高さを空けて、使い方を下に
        let mut spacer = Control::new_alloc();
        spacer.set_v_size_flags(godot::classes::control::SizeFlags::EXPAND_FILL);
        col.add_child(&spacer);
        col.add_child(&dim_label(
            "Ctrl+Alt+T: カーソルの下の窓を訳す・やめる　Ctrl+Alt+R: やり直し　Ctrl+Alt+M: 見せ方を切り替え",
        ));

        // 地の色
        let mut bg = StyleBoxFlat::new_gd();
        bg.set_bg_color(Color::from_rgb(0.07, 0.075, 0.09));
        let mut back = PanelContainer::new_alloc();
        back.add_theme_stylebox_override("panel", &bg);
        back.set_anchors_and_offsets_preset(LayoutPreset::FULL_RECT);
        self.base_mut().add_child(&back);
        self.base_mut().move_child(&back, 0);
    }

    /// 本体の状態を読んで表示を合わせる。
    fn poll(&mut self) {
        let status = read_json("status.json").filter(|s| {
            s["running"].as_bool() == Some(true)
                && now().saturating_sub(s["updated"].as_u64().unwrap_or(0)) <= STALE_SECS
        });
        let running = status.is_some();
        let engine = status
            .as_ref()
            .and_then(|s| s["engine"].as_str().map(str::to_string))
            .or_else(|| read_json("settings.json").and_then(|s| s["engine"].as_str().map(str::to_string)))
            .unwrap_or_else(|| "deepl".into());
        // 選んだエンジンに本体が切り替え終わったら（または失敗したら）、表示を本体に合わせる
        let loading = status.as_ref().and_then(|s| s["loading"].as_str().map(str::to_string));
        if self
            .chosen
            .as_deref()
            .is_some_and(|c| c == engine || (running && loading.is_none() && status_state(&status) == "error"))
        {
            self.chosen = None;
        }
        let shown = self.chosen.clone().unwrap_or(engine.clone());
        for (cb, (name, _, _)) in self.engines.iter_mut().zip(ENGINES.iter()) {
            if cb.is_pressed() != (*name == shown) {
                cb.set_pressed_no_signal(*name == shown);
            }
        }
        let label = |name: &str| ENGINES.iter().find(|e| e.0 == name).map_or(name.to_string(), |e| e.1.to_string());
        if let Some(state) = self.state.as_mut() {
            state.set_text(&if running {
                format!("● 動いています（{}）", label(&engine))
            } else {
                "○ 止まっています".to_string()
            });
            let c = if running { Color::from_rgb(0.45, 0.85, 0.6) } else { Color::from_rgb(0.6, 0.6, 0.65) };
            state.add_theme_color_override("font_color", c);
        }
        let note = match (&status, &loading) {
            (Some(_), Some(l)) => format!("{} を読み込んでいます…（その間はいまのエンジンで訳します）", label(l)),
            (Some(s), None) if status_state(&status) == "error" => {
                format!("切り替えられませんでした: {}", s["message"].as_str().unwrap_or(""))
            }
            (None, _) => "選んだエンジンは、次に kasane を起動したときに使います。".to_string(),
            _ => String::new(),
        };
        if let Some(n) = self.engine_note.as_mut() {
            n.set_text(&note);
        }
        let windows = status
            .as_ref()
            .and_then(|s| s["windows"].as_array().cloned())
            .unwrap_or_default()
            .iter()
            .filter_map(|w| w.as_str().map(str::to_string))
            .collect::<Vec<_>>();
        if let Some(w) = self.windows.as_mut() {
            w.set_text(&if !running {
                "（kasane が止まっています）".to_string()
            } else if windows.is_empty() {
                "まだありません。訳したい窓にカーソルを置いて Ctrl+Alt+T を押してください。".to_string()
            } else {
                windows.join("\n")
            });
        }
        if let Some(b) = self.clear_tm.as_mut() {
            let n = status.as_ref().and_then(|s| s["tm"].as_u64()).unwrap_or(0);
            b.set_text(&if running {
                format!("翻訳メモリを消す（{n} 件）")
            } else {
                "翻訳メモリを消す".to_string()
            });
            b.set_disabled(!running);
        }
        if let Some(b) = self.refresh.as_mut() {
            b.set_disabled(!running);
        }
        if let Some(b) = self.start_stop.as_mut() {
            b.set_text(if running { "kasane を終了" } else { "kasane を起動" });
        }
        self.status = status;
        self.sync_display();
    }

    /// 表示の設定を settings.json から読んで、チェックやスライダーに合わせる（Ctrl+Alt+M で変わった見せ方も）。
    fn sync_display(&mut self) {
        let s = read_json("settings.json").unwrap_or_else(|| json!({}));
        let mode = s["mode"].as_str().unwrap_or("replace").to_string();
        let included: Vec<String> = s["modes"]
            .as_array()
            .map(|a| a.iter().filter_map(|m| m.as_str().map(str::to_string)).collect())
            .unwrap_or_else(|| vec!["replace".into(), "off".into()]);
        for ((cb, inc), (name, _)) in self.modes.iter_mut().zip(self.includes.iter_mut()).zip(MODES.iter()) {
            if cb.is_pressed() != (mode == *name) {
                cb.set_pressed_no_signal(mode == *name);
            }
            let on = included.iter().any(|m| m == name);
            if inc.is_pressed() != on {
                inc.set_pressed_no_signal(on);
            }
        }
        // 前の設定（fit / notes）が残っていれば、読み替えた値で見せる（書き換えるのはパネルで変えたとき）
        let mut fit = s.clone();
        migrate_fit(&mut fit);
        for (cb, (key, _, _)) in self.fit_flags.iter_mut().zip(FIT_FLAGS.iter()) {
            let on = fit[*key].as_bool().unwrap_or(true);
            if cb.is_pressed() != on {
                cb.set_pressed_no_signal(on);
            }
        }
        let fallback = fit["fallback"].as_str().unwrap_or("normal").to_string();
        for (cb, (name, _)) in self.fallbacks.iter_mut().zip(FALLBACKS.iter()) {
            if cb.is_pressed() != (fallback == *name) {
                cb.set_pressed_no_signal(fallback == *name);
            }
        }
        for (boxes, (key, default, _, items)) in self.choices.iter_mut().zip(CHOICES.iter()) {
            let value = s[*key].as_str().unwrap_or(default);
            for (cb, (name, _, _)) in boxes.iter_mut().zip(items.iter()) {
                if cb.is_pressed() != (value == *name) {
                    cb.set_pressed_no_signal(value == *name);
                }
            }
        }
        for (cb, key, default) in [
            (self.pending.as_mut(), "pending", true),
            (self.capture.as_mut(), "capture", false),
            (self.prefetch.as_mut(), "prefetch", true),
            (self.fade_out.as_mut(), "fade_out", true),
            (self.k2.as_mut(), "k2", true),
            (self.tilted_text.as_mut(), "tilted_text", std::env::var("KASANE_TILTED_TEXT").as_deref() == Ok("rotate")),
            (self.match_original_size.as_mut(), "match_original_size", false),
        ] {
            if let Some(cb) = cb {
                let on = s[key].as_bool().unwrap_or(default);
                if cb.is_pressed() != on {
                    cb.set_pressed_no_signal(on);
                }
            }
        }
        // 大きさは、ほかから変わったときだけ合わせる（動かしている最中に戻さない）
        let scale = s["scale"].as_f64().unwrap_or(1.0);
        if self.unsaved_scale.is_none() && self.scale_written.is_none_or(|w| (w - scale).abs() > 0.004) {
            self.scale_written = Some(scale);
            if let Some(sl) = self.slider.as_mut() {
                sl.set_value_no_signal(scale * 100.0);
            }
            self.show_scale(scale * 100.0);
        }
    }

    /// CHOICES の `k` 番目を、見出しと、説明つきの選択肢（1 つだけ選ぶ）で並べる。選ぶと settings.json に書く。
    fn add_choice(&mut self, col: &mut Gd<VBoxContainer>, ring: &Gd<ImageTexture>, k: usize) {
        let (key, _, title, items) = CHOICES[k];
        col.add_child(&dim_label(title));
        let group = ButtonGroup::new_gd();
        let mut boxes = Vec::new();
        for (i, (_, label, note)) in items.iter().enumerate() {
            let mut cb = CheckBox::new_alloc();
            cb.set_text(*label);
            cb.set_button_group(&group);
            cb.add_theme_icon_override("radio_unchecked", ring);
            cb.add_theme_color_override("checkbox_checked_color", Color::from_rgb(0.45, 0.85, 0.6));
            cb.signals()
                .pressed()
                .connect_other(&*self, move |_this: &mut Self| update_settings(|s| s[key] = json!(items[i].0)));
            col.add_child(&cb);
            let mut indent = MarginContainer::new_alloc();
            indent.add_theme_constant_override("margin_left", 30);
            indent.add_child(&dim_label(note));
            col.add_child(&indent);
            boxes.push(cb);
        }
        self.choices.push(boxes);
    }

    fn choose_mode(&mut self, i: usize) {
        update_settings(|s| s["mode"] = json!(MODES[i].0));
    }

    /// Ctrl+Alt+M で使う見せ方を書く（1 つも無ければ、選んでいるものだけ）。
    fn save_includes(&mut self) {
        let mut names: Vec<&str> =
            self.includes.iter().zip(MODES.iter()).filter(|(c, _)| c.is_pressed()).map(|(_, m)| m.0).collect();
        if names.is_empty() {
            let current =
                self.modes.iter().zip(MODES.iter()).find(|(c, _)| c.is_pressed()).map_or("replace", |(_, m)| m.0);
            names.push(current);
        }
        update_settings(|s| s["modes"] = json!(names));
    }

    fn on_scale(&mut self, v: f64) {
        self.show_scale(v);
        self.unsaved_scale = Some(v / 100.0);
    }

    fn reset_scale(&mut self) {
        if let Some(sl) = self.slider.as_mut() {
            sl.set_value_no_signal(100.0);
        }
        self.on_scale(100.0);
    }

    /// 割合の表示と見本の和文の大きさ。
    fn show_scale(&mut self, percent: f64) {
        if let Some(l) = self.size_label.as_mut() {
            l.set_text(&format!("{percent:.0}%"));
        }
        if let Some(ja) = self.sample_ja.as_mut() {
            let visual = if self.match_original_size.as_ref().is_some_and(|cb| cb.is_pressed()) { 0.72 } else { 1.0 };
            ja.add_theme_font_size_override("font_size", (SAMPLE_PX * percent * visual / 100.0).round() as i32);
        }
    }

    /// エンジンを選んだ。設定に書けば、動いている本体が切り替える。
    fn choose(&mut self, i: usize) {
        let name = ENGINES[i].0;
        update_settings(|s| s["engine"] = json!(name));
        self.chosen = Some(name.to_string());
        self.poll();
    }

    /// 本体に頼みごとを送る（番号は時刻。本体は前と違う番号のときだけ実行する）。
    fn send(&mut self, cmd: &str) {
        let id = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
        write_json("command.json", &json!({ "id": id, "cmd": cmd }));
    }

    fn start_or_stop(&mut self) {
        if self.status.is_some() {
            self.send("quit");
            return;
        }
        // 前に動いていた本体（status.json に残っている場所）、無ければお試し用の置き場所
        let exe = read_json("status.json")
            .and_then(|s| s["exe"].as_str().map(PathBuf::from))
            .filter(|p| p.exists())
            .unwrap_or_else(|| dir().join("kasane.exe"));
        let log = std::fs::File::create(dir().join("kasane.log"));
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let mut cmd = std::process::Command::new(&exe);
        cmd.creation_flags(CREATE_NO_WINDOW);
        if let Ok(log) = log {
            if let Ok(err) = log.try_clone() {
                cmd.stdout(log).stderr(err);
            }
        }
        match cmd.spawn() {
            Ok(_) => {
                if let Some(n) = self.engine_note.as_mut() {
                    n.set_text("起動しています…");
                }
            }
            Err(e) => {
                if let Some(n) = self.engine_note.as_mut() {
                    n.set_text(&format!("起動できません（{}）: {e}", exe.display()));
                }
            }
        }
    }
}

/// 四角い枠の画像（チェックボックスのチェックしていない印）。
fn box_icon(size: i32, color: Color) -> Gd<ImageTexture> {
    let mut img = Image::create_empty(size, size, false, Format::RGBA8).expect("image");
    let (a, b) = (1, size - 2);
    for y in 0..size {
        for x in 0..size {
            let edge = (x == a || x == b) && (a..=b).contains(&y) || (y == a || y == b) && (a..=b).contains(&x);
            img.set_pixel(x, y, Color::from_rgba(color.r, color.g, color.b, if edge { 1.0 } else { 0.0 }));
        }
    }
    ImageTexture::create_from_image(&img).expect("texture")
}

/// 丸い輪の画像（ラジオボタンの選んでいない印）。縁はなめらかに。
fn ring_icon(size: i32, color: Color) -> Gd<ImageTexture> {
    let mut img = Image::create_empty(size, size, false, Format::RGBA8).expect("image");
    let c = (size as f32 - 1.0) / 2.0;
    let (outer, width) = (size as f32 / 2.0 - 1.5, 1.6);
    for y in 0..size {
        for x in 0..size {
            let d = ((x as f32 - c).powi(2) + (y as f32 - c).powi(2)).sqrt();
            let a = (0.5 - (d - (outer - width / 2.0)).abs() + width / 2.0).clamp(0.0, 1.0);
            img.set_pixel(x, y, Color::from_rgba(color.r, color.g, color.b, a));
        }
    }
    ImageTexture::create_from_image(&img).expect("texture")
}

fn status_state(status: &Option<Value>) -> &str {
    status.as_ref().and_then(|s| s["state"].as_str()).unwrap_or("")
}

fn section(text: &str) -> Gd<Label> {
    let mut l = Label::new_alloc();
    l.set_text(text);
    l.add_theme_font_size_override("font_size", 17);
    l
}

fn dim_label(text: &str) -> Gd<Label> {
    let mut l = Label::new_alloc();
    l.set_text(text);
    l.set_autowrap_mode(AutowrapMode::WORD_SMART);
    l.add_theme_color_override("font_color", Color::from_rgb(0.68, 0.7, 0.75));
    l.add_theme_font_size_override("font_size", 13);
    l
}

/// やり取りのファイルを置くフォルダ（本体と同じ）。
fn dir() -> PathBuf {
    // 本体の panel::dir と同じ（%LOCALAPPDATA% は Claude アプリから起動すると振り替えられるので使わない）
    if let Ok(h) = std::env::var("KASANE_HOME") {
        return PathBuf::from(h);
    }
    PathBuf::from(std::env::var("USERPROFILE").unwrap_or_default()).join(".kasane")
}

fn read_json(name: &str) -> Option<Value> {
    serde_json::from_str(&std::fs::read_to_string(dir().join(name)).ok()?).ok()
}

/// 前の「枠に入らない訳」の設定（1 つだけ選ぶ `fit`、さらに前の吹き出しのオン・オフ `notes`）を、新しい項目に移して
/// 消す。読み替えは本体の panel::Fit::from_settings と同じ: shrink → 下限 0.5 / english・notes=false → 英語のまま /
/// note・wrap・extend → 標準（全部入）。新しい項目がすでにあれば、そちらを残す。
fn migrate_fit(s: &mut Value) {
    let Some(obj) = s.as_object_mut() else { return };
    let fit = obj.remove("fit");
    let notes = obj.remove("notes");
    match fit.as_ref().and_then(Value::as_str) {
        Some("shrink") => {
            obj.entry("min_scale").or_insert(json!(0.5));
        }
        Some("english") => {
            obj.entry("fallback").or_insert(json!("english"));
        }
        None if notes.as_ref().and_then(Value::as_bool) == Some(false) => {
            obj.entry("fallback").or_insert(json!("english"));
        }
        _ => {}
    }
}

/// settings.json の一部だけ書き換える（ほかの項目は残す。本体も Ctrl+Alt+M で見せ方を書く）。
fn update_settings(f: impl FnOnce(&mut Value)) {
    let mut v = read_json("settings.json").filter(Value::is_object).unwrap_or_else(|| json!({}));
    f(&mut v);
    write_json("settings.json", &v);
}

/// 一時ファイルに書いてから置き換える（本体が書きかけを読まないように）。
fn write_json(name: &str, v: &Value) {
    let _ = std::fs::create_dir_all(dir());
    let tmp = dir().join(format!("{name}.tmp"));
    if std::fs::write(&tmp, v.to_string()).is_ok() {
        let _ = std::fs::rename(&tmp, dir().join(name));
    }
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}
