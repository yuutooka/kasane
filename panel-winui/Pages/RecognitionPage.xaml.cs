using Kasane.Panel.Services;
using Microsoft.UI.Xaml.Controls;

namespace Kasane.Panel.Pages;

public sealed partial class RecognitionPage : UserControl
{
    public RecognitionPage()
    {
        InitializeComponent();
        Bind.Toggle(Uia, "uia", true);
        Bind.Toggle(K2, "k2", true);
        Bind.Toggle(Prefetch, "prefetch", true);
        Bind.Toggle(Capture, "capture", false);
        Bind.Toggle(AllOut, "all_out", false);
        // 見張りのモデル W1 が「背景だけの変化」と見たとき、訳文を隠さずに確かめる範囲（host の依頼。main 1998ff8）
        Bind.Choice(W1Veto, "w1_veto", ["all", "major", "off"], "all");
    }
}
