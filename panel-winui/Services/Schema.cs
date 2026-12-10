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
        new("mode", Kind.Choice, "replace", "ホーム・表示", ["replace", "always", "hover", "off"]),
        new("private", Kind.Bool, false, "ホーム（オンの間は何も残さない）"),
        new("follow", Kind.Bool, false, "ホーム（上に開いた同じアプリの窓も訳す）"),
        new("modes", Kind.List, "replace, off", "表示"),
        new("style", Kind.Choice, "inplace", "表示", ["inplace", "note"]),
        new("shape", Kind.Choice, "soft", "表示", ["soft", "rect", "brush"]),
        new("motion", Kind.Choice, "smooth", "表示", ["smooth", "predict", "predict_soft", "predict_old", "flow", "jump"]),
        new("fine_motion", Kind.Bool, true, "表示"),
        new("occlusion", Kind.Bool, true, "表示（手前の物に隠れた所を訳から切り抜く）"),
        new("auto_display_timing", Kind.Bool, false, "表示（訳を出すタイミングを自動調整）"),
        new("fade_out", Kind.Bool, true, "表示"),
        new("pending", Kind.Bool, true, "表示"),
        new("peek", Kind.Bool, false, "表示（常に翻訳のとき）"),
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
        new("source_lang", Kind.Choice, "en", "文字認識（読む言語。韓国語・中国語は試験的）", ["en", "ko", "zh-Hans", "zh-Hant", "auto"]),
        new("uia", Kind.Bool, true, "文字認識"),
        new("k2", Kind.Bool, true, "文字認識"),
        new("read_while_moving", Kind.Bool, false, "文字認識（動いている間も読んで訳す）"),
        new("right_click_without_focus", Kind.Bool, false, "表示（別の窓が前面でも右ダブルクリックで訳し直す）"),
        new("inline_color", Kind.Bool, false, "表示（原文の強調色を訳文に反映する）"),
        new("prefetch", Kind.Bool, true, "文字認識"),
        new("capture", Kind.Bool, false, "文字認識"),
        new("all_out", Kind.Bool, false, "文字認識（処理の速さ: パフォーマンス優先）"),
        new("low_latency", Kind.Bool, false, "文字認識（処理の速さ: 低遅延。all_out も入る）"),
        new("w1_veto", Kind.Choice, "all", "文字認識", ["all", "major", "off"]),
        new("numbers", Kind.Choice, "whole", "文字認識（確かでない数を含む文）", ["whole", "split"]),
        new("pick_skip", Kind.List, "", "文字認識（Ctrl+Alt+T で飛ばすアプリ）"),
        new("learn", Kind.Bool, false, "学習データ"),
        new("learn_cap_mb", Kind.Integer, 2048L, "学習データ（64 以上）"),
        new("learn_exclude", Kind.List, "", "学習データ"),
        new("learn_chat", Kind.Bool, false, "学習データ"),
        new("w1_collect", Kind.Bool, false, "学習データ"),
        new("judge", Kind.Bool, false, "開発者向け（capture も必要）"),
        new("tilted_text", Kind.Bool, null, "開発者向け（既定は環境変数 KASANE_TILTED_TEXT）"),
        new("stake_keep", Kind.Bool, false, "開発者向け（原文の明暗が変わっても訳を保つ）"),
        new("temporal_ground", Kind.Bool, false, "表示（過去のフレームを使って背景を復元）"),
    ];

    public static Item? Find(string key) => Known.FirstOrDefault(i => i.Key == key);
}
