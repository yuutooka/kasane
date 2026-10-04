//! kasane の操作パネル（Godot + gdext）。kasane 本体とは `%LOCALAPPDATA%\kasane` のファイルでやり取りする
//! （本体の src/panel.rs）:
//! - `settings.json` に翻訳エンジンを書く（本体が見つけて切り替える）
//! - `command.json` に頼みごとを書く（やり直し・翻訳メモリを消す・終了）
//! - `status.json` を 0.5 秒ごとに読む（本体は動いていれば 1 秒ごとに書く。古ければ止まっているとみなす）
//!
//! パネルを閉じても本体は動き続ける。本体が動いていなければ、パネルから起動できる。

use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use godot::classes::control::LayoutPreset;
use godot::classes::text_server::AutowrapMode;
use godot::classes::{
    Button, ButtonGroup, CheckBox, Control, DisplayServer, HBoxContainer, HSeparator, IControl, Image, ImageTexture,
    Label, MarginContainer, PanelContainer, StyleBoxFlat, SystemFont, Theme, VBoxContainer,
};
use godot::classes::image::Format;
use godot::global::{HorizontalAlignment, VerticalAlignment};
use godot::prelude::*;
use serde_json::{json, Value};

struct KasanePanelExtension;

#[gdextension]
unsafe impl ExtensionLibrary for KasanePanelExtension {}

/// 選べる翻訳エンジン: (本体での名前, 見出し, 説明)
const ENGINES: [(&str, &str, &str); 4] = [
    ("deepl", "おまかせ（DeepL）", "速くて質も高い（1 画面 約 1 秒）。画面の文をネットに送ります。"),
    ("claude", "Claude Haiku", "質がいちばん高い。Claude の利用枠を使います（最初の訳まで約 1 秒）。"),
    ("local", "ローカル・速い", "ネットに送りません。ボタンなどは正確、長い文は意味が通る程度（0.2〜1 秒）。"),
    ("local-quality", "ローカル・質", "ネットに送りません。DeepL に近い質ですが遅い（1 画面 8 秒前後）。"),
];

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
    since_poll: f64,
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
            since_poll: 1.0,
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
            window.set_size(Vector2i::new((560.0 * scale) as i32, (720.0 * scale) as i32));
            window.move_to_center();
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
        let names: PackedStringArray = ["Yu Gothic UI", "Meiryo UI", "Segoe UI"].iter().map(|s| GString::from(*s)).collect();
        font.set_font_names(&names);
        let mut theme = Theme::new_gd();
        theme.set_default_font(&font);
        theme.set_default_font_size(15);
        self.base_mut().set_theme(&theme);
        self.base_mut().set_anchors_and_offsets_preset(LayoutPreset::FULL_RECT);

        let mut margin = MarginContainer::new_alloc();
        margin.set_anchors_and_offsets_preset(LayoutPreset::FULL_RECT);
        for side in ["margin_left", "margin_right", "margin_top", "margin_bottom"] {
            margin.add_theme_constant_override(side, 20);
        }
        let mut col = VBoxContainer::new_alloc();
        col.add_theme_constant_override("separation", 10);
        margin.add_child(&col);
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
            "Ctrl+Alt+T: カーソルの下の窓を訳す・やめる　Ctrl+Alt+R: やり直し\n訳の上にマウスを乗せると原文が見えます。",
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
            s["running"].as_bool() == Some(true) && now().saturating_sub(s["updated"].as_u64().unwrap_or(0)) <= STALE_SECS
        });
        let running = status.is_some();
        let engine = status
            .as_ref()
            .and_then(|s| s["engine"].as_str().map(str::to_string))
            .or_else(|| read_json("settings.json").and_then(|s| s["engine"].as_str().map(str::to_string)))
            .unwrap_or_else(|| "deepl".into());
        // 選んだエンジンに本体が切り替え終わったら（または失敗したら）、表示を本体に合わせる
        let loading = status.as_ref().and_then(|s| s["loading"].as_str().map(str::to_string));
        if self.chosen.as_deref().is_some_and(|c| c == engine || (running && loading.is_none() && status_state(&status) == "error")) {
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
            state.set_text(&if running { format!("● 動いています（{}）", label(&engine)) } else { "○ 止まっています".to_string() });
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
            b.set_text(&if running { format!("翻訳メモリを消す（{n} 件）") } else { "翻訳メモリを消す".to_string() });
            b.set_disabled(!running);
        }
        if let Some(b) = self.refresh.as_mut() {
            b.set_disabled(!running);
        }
        if let Some(b) = self.start_stop.as_mut() {
            b.set_text(if running { "kasane を終了" } else { "kasane を起動" });
        }
        self.status = status;
    }

    /// エンジンを選んだ。設定に書けば、動いている本体が切り替える。
    fn choose(&mut self, i: usize) {
        let name = ENGINES[i].0;
        write_json("settings.json", &json!({ "engine": name }));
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
    PathBuf::from(std::env::var("LOCALAPPDATA").unwrap_or_default()).join("kasane")
}

fn read_json(name: &str) -> Option<Value> {
    serde_json::from_str(&std::fs::read_to_string(dir().join(name)).ok()?).ok()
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
