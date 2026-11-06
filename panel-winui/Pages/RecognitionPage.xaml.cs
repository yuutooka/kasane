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
    }
}
