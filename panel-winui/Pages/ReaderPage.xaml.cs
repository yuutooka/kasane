using Kasane.Panel.Services;
using Microsoft.UI.Xaml.Controls;

namespace Kasane.Panel.Pages;

/// <summary>
/// 読み上げ: 重ねた字を読み上げソフト（ナレーター・NVDA）へ出す設定。もとは「表示」の下にあった欄を独立させた。
/// 本体の screen_reader.rs。既定は切る。プライベート・チャット・パスワードの欄では出さない。
/// </summary>
public sealed partial class ReaderPage : UserControl
{
    public ReaderPage()
    {
        InitializeComponent();

        Bind.Toggle(ScreenReader, "screen_reader", false);
        Bind.Choice(ScreenReaderText, "screen_reader_text", ["translation", "original", "both"], "translation");
        Bind.Choice(ScreenReaderSay, "screen_reader_say", ["lines", "all", "off"], "lines");
        Bind.Toggle(ScreenReaderAuto, "screen_reader_auto", false);
        _ = new AppList("screen_reader_apps", SrNewApp, SrAddApp, SrApps, SrAppsEmpty);
        // 下の行は、読み上げソフトに出すを入れているときだけ変えられる。
        // 自動で出すときは本体が出すアプリの一覧を見ないので、一覧も変えられなくする
        void ShowScreenReader()
        {
            var on = ScreenReader.IsOn;
            var apps = on && !ScreenReaderAuto.IsOn;
            ScreenReaderTextRow.IsEnabled = on;
            ScreenReaderSayRow.IsEnabled = on;
            ScreenReaderAutoRow.IsEnabled = on;
            ScreenReaderAppRow.IsEnabled = apps;
            ScreenReaderAppArea.IsEnabled = apps;
        }
        ScreenReader.Toggled += (_, _) => ShowScreenReader();
        ScreenReaderAuto.Toggled += (_, _) => ShowScreenReader();
        Live.Changed += ShowScreenReader;
        ShowScreenReader();
    }
}
