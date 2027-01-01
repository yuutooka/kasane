namespace Kasane.Panel.Services;

/// <summary>settings.json の項目の型。</summary>
public enum Kind { Bool, Number, Integer, Text, Choice, List }

/// <summary>settings.json の 1 項目（本体の src/panel.rs が読むもの）。Default が null なら、本体の既定が状況しだい。</summary>
public sealed record Item(string Key, Kind Kind, object? Default, string Where, string[]? Values = null);

/// <summary>本体が読む項目の一覧（src/panel.rs・main.rs）。開発者向けの頁で、すべてを変えられるようにする。</summary>
public static class Schema
{
    public static readonly Item[] Known =
    [
        new("engine", Kind.Choice, "deepl", "翻訳エンジン", Engines.All.Select(e => e.Id).Append("mock").ToArray()),
        new("context", Kind.Bool, true, "翻訳エンジン"),
        new("mode", Kind.Choice, "always", "ホーム・表示", ["replace", "always", "hover", "off"]),
        new("private", Kind.Bool, false, "ホーム（オンの間は何も残さない）"),
        new("follow", Kind.Bool, false, "ホーム（上に開いた同じアプリの窓も訳す）"),
        new("modes", Kind.List, "always, off", "表示"),
        new("style", Kind.Choice, "inplace", "表示", ["inplace", "note"]),
        new("shape", Kind.Choice, "rect", "表示", ["soft", "rect", "brush", "slip"]),
        new("slip_tone", Kind.Choice, "auto", "表示（札の色: 字と逆・黒寄り・白寄り）", ["auto", "dark", "light"]),
        new("slip_opacity", Kind.Number, 0.6, "表示（札の濃さ 0.2〜0.95）"),
        new("motion", Kind.Choice, "leap", "表示", ["smooth", "jump", "leap", "predict", "predict_soft", "flow"]),
        new("fine_motion", Kind.Bool, true, "表示"),
        new("occlusion", Kind.Bool, true, "表示（手前の物に隠れた所を訳から切り抜く）"),
        new("auto_display_timing", Kind.Bool, false, "表示（訳を出すタイミングを自動調整）"),
        new("fade_out", Kind.Bool, true, "表示"),
        new("pending", Kind.Bool, true, "表示"),
        new("pending_style", Kind.Choice, "veil", "表示（翻訳待ちの印: 下線・薄い矩形・札）", ["bar", "veil", "slip"]),
        new("pending_tone", Kind.Choice, "system", "表示（薄い矩形の色: 黒寄り・白寄り・システムに従う・システムの逆・背景になじむ）", ["dark", "light", "system", "system_inverse", "blend"]),
        new("pending_tone_auto", Kind.Bool, false, "表示（薄い矩形の色を背景の明るさで選ぶ）"),
        new("peek", Kind.Bool, true, "表示（常に翻訳のとき）"),
        new("peek_after_ms", Kind.Integer, 600L, "表示（200〜2000 ミリ秒）"),
        new("scale", Kind.Number, 1.0, "表示（0.6〜1.5）"),
        new("match_original_size", Kind.Bool, false, "表示"),
        new("font", Kind.Text, "auto", "表示（auto か書体の名前）"),
        new("outline", Kind.Choice, "auto", "表示", ["auto", "none", "always"]),
        new("shrink", Kind.Bool, true, "表示"),
        new("min_scale", Kind.Number, 0.7, "表示（0.4〜1.0）"),
        new("extend", Kind.Bool, true, "表示"),
        new("wrap", Kind.Bool, true, "表示"),
        new("fallback", Kind.Choice, "normal", "表示", ["normal", "note", "english", "here"]),
        new("priority_shrink", Kind.Number, 0.0, "表示（収め方の優先度 −2〜+2）"),
        new("priority_wrap", Kind.Number, 0.0, "表示（収め方の優先度 −2〜+2）"),
        new("priority_widen", Kind.Number, 0.0, "表示（収め方の優先度 −2〜+2）"),
        new("priority_shift", Kind.Number, 0.0, "表示（収め方の優先度 −2〜+2）"),
        new("priority_overflow", Kind.Number, 0.0, "表示（収め方の優先度 −2〜+2）"),
        new("source_lang", Kind.Choice, "en", "文字認識（読む言語。英語のほかは試験的）", ["en", "ko", "zh-Hans", "zh-Hant", "de", "fr", "es", "it", "pt", "ru", "auto"]),
        new("uia", Kind.Bool, false, "文字認識（誤った答え・待ち時間が増えるアプリが多いので標準は切。書いていなければ、OCR が使えない窓では UIA で読む）"),
        new("protect_inputs", Kind.Bool, true, "文字認識（入力欄とパスワード欄を読まず、学習データでも塗りつぶす）"),
        new("k2", Kind.Bool, true, "文字認識"),
        new("choose_reading", Kind.Bool, false, "文字認識（読み取りの違いを見比べて選ぶ。試験的）"),
        new("read_while_moving", Kind.Bool, false, "文字認識（動いている間も読んで訳す）"),
        new("right_click_without_focus", Kind.Bool, false, "表示（別の窓が前面でも右ダブルクリックで再認識する）"),
        new("rub", Kind.Bool, false, "表示（なぞった所だけ訳す。試験的）"),
        new("inline_color", Kind.Bool, false, "表示（原文の強調色を訳文に反映する）"),
        new("prefetch", Kind.Bool, true, "文字認識"),
        new("capture", Kind.Bool, false, "文字認識"),
        new("all_out", Kind.Bool, false, "文字認識（処理の速さ: パフォーマンス優先）"),
        new("low_latency", Kind.Bool, false, "文字認識（処理の速さ: 低遅延。all_out も入る）"),
        new("w1_veto", Kind.Choice, "all", "文字認識", ["all", "major", "off"]),
        new("numbers", Kind.Choice, "whole", "文字認識（確かでない数を含む文）", ["whole", "split"]),
        new("changed_numbers", Kind.Choice, "show", "文字認識（訳し直しても数が合わない訳）", ["show", "source"]),
        new("pick_skip", Kind.List, "", "文字認識（Ctrl+Alt+T で飛ばすアプリ）"),
        new("screen_reader", Kind.Bool, false, "読み上げソフト（重ねた字を UIA で出す。プライベート・チャットでは出さない）"),
        new("screen_reader_text", Kind.Choice, "translation", "読み上げソフト（出す字）", ["translation", "original", "both"]),
        new("screen_reader_say", Kind.Choice, "lines", "読み上げソフト（新しい字を読ませる範囲）", ["lines", "all", "off"]),
        new("screen_reader_apps", Kind.List, "", "読み上げソフト（出すアプリ。空ならチャットのほか全部）"),
        new("screen_reader_auto", Kind.Bool, false, "読み上げソフト（重ねている窓に自動で出す。出すアプリは見ない）"),
        new("screen_reader_front_only", Kind.Bool, true, "開発者向け（自動のとき、前面の窓にだけ出す）"),
        new("learn", Kind.Bool, false, "学習データ"),
        new("learn_cap_mb", Kind.Integer, 2048L, "学習データ（64 以上）"),
        new("learn_exclude", Kind.List, "", "学習データ"),
        new("learn_chat", Kind.Bool, false, "学習データ"),
        new("w1_collect", Kind.Bool, false, "学習データ"),
        new("judge", Kind.Bool, false, "開発者向け（capture も必要）"),
        new("tilted_text", Kind.Bool, null, "開発者向け（既定は環境変数 KASANE_TILTED_TEXT）"),
        new("stake_keep", Kind.Bool, false, "開発者向け（原文の明暗が変わっても訳を保つ）"),
        new("clean_reading", Kind.Bool, false, "開発者向け（行頭にかかる物や飾りを字と読み違えない）"),
        new("tight_erase", Kind.Bool, false, "開発者向け（原文を消す範囲を文字の近くに限る）"),
        new("snapshot", Kind.Bool, false, "開発者向け（右ダブルクリックのとき、元の画面と状態を保存）"),
        new("snapshot_cap_mb", Kind.Integer, 512L, "開発者向け（保存する量の上限。16 以上）"),
        new("stake_shadow", Kind.Bool, false, "開発者向け（追跡の判定を記録。文と画面は残さない）"),
        new("temporal_ground", Kind.Bool, false, "表示（過去のフレームを使って背景を復元）"),
    ];

    public static Item? Find(string key) => Known.FirstOrDefault(i => i.Key == key);
}
