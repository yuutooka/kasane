using Kasane.Panel.Services;
using Microsoft.UI.Xaml.Controls;

namespace Kasane.Panel.Pages;

public sealed partial class RecognitionPage : UserControl
{
    public RecognitionPage()
    {
        InitializeComponent();
        // 読む言語（本体の `source_lang`。src/lang.rs。韓国語・中国語は試験的）
        Bind.Choice(SourceLang, "source_lang", ["en", "ko", "zh-Hans", "zh-Hant", "auto"], "en");
        Bind.Toggle(Uia, "uia", false);
        // 入力欄とパスワード欄の場所だけを調べて、読まない・学習データでも塗る（本体の `protect_inputs`。pipeline/inputs.rs）
        Bind.Toggle(ProtectInputs, "protect_inputs", true);
        Bind.Toggle(K2, "k2", true);
        Bind.Toggle(ReadWhileMoving, "read_while_moving", false);
        Bind.Toggle(Prefetch, "prefetch", true);
        Bind.Toggle(Capture, "capture", false);
        // 処理の速さ: 標準 / パフォーマンス優先（本体の `all_out`）/ 低遅延（`low_latency`。全力も入る。src/lag.rs）
        Speed.SelectionChanged += (_, _) =>
        {
            if (Live.Syncing || Speed.SelectedIndex < 0) return;
            Live.SetMany(("all_out", Speed.SelectedIndex >= 1), ("low_latency", Speed.SelectedIndex == 2));
        };
        Live.Changed += () =>
        {
            var i = Live.Bool(Live.Settings, "low_latency", false) ? 2 : Live.Bool(Live.Settings, "all_out", false) ? 1 : 0;
            if (Speed.SelectedIndex != i) Speed.SelectedIndex = i;
        };
        // 見張りのモデル W1 が「背景だけの変化」と見たとき、訳文を隠さずに確かめる範囲（host の依頼。main 1998ff8）
        Bind.Choice(W1Veto, "w1_veto", ["all", "major", "off"], "all");
        // 確かでない数を含む文の扱い（本体の `numbers`。pipeline::keep_numbers / guard_numbers）
        Bind.Choice(Numbers, "numbers", ["whole", "split"], "whole");
        // 訳し直しても数が原文と合わない訳の扱い（本体の `changed_numbers`。pipeline::withheld）
        Bind.Choice(ChangedNumbers, "changed_numbers", ["show", "source"], "show");
        // Ctrl+Alt+T で選ぶとき、カーソルの下にあっても飛ばすアプリ（本体の picker.rs。設定 pick_skip）
        _ = new AppList("pick_skip", NewSkip, AddSkip, Skipped, SkippedEmpty);
    }
}
