using Microsoft.UI.Xaml.Controls;

namespace Kasane.Panel.Pages;

/// <summary>左の並びで「開発者向け」の下に置く、表現の試しの頁（中身は ExpressionLab）。</summary>
public sealed partial class LabPage : UserControl
{
    public LabPage()
    {
        InitializeComponent();
        OpenNeo.Click += (_, _) => ((App)Microsoft.UI.Xaml.Application.Current).OpenNeo();
    }
}
