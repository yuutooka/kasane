using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Automation.Peers;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Controls.Primitives;
using Microsoft.UI.Xaml.Media;

namespace Kasane.Panel.Services;

/// <summary>
/// 読み上げ用の名前の付け忘れを探す（kasane-panel --a11y-check 出力フォルダー）。頁を順に開き、Tab で止まる操作の
/// UI オートメーションの名前（読み上げソフトが読む名前）を a11y.txt に書く。名前の無い操作は「名前なし」と書き、
/// 最後の行に数を書く（0 なら付け忘れなし）。読み上げソフトそのものは使わない（実機の読み上げは別に確かめる）。
/// 本物の設定を変えないよう、KASANE_HOME を一時フォルダーにして起動すること（README）。
/// </summary>
public static class A11yCheck
{
    public static async void Run(MainWindow window, string outDir)
    {
        Directory.CreateDirectory(outDir);
        var report = new List<string>();
        var missing = 0;
        try
        {
            await Task.Delay(1500);
            foreach (var page in window.PageElements.ToList())
            {
                var tag = (string)page.Tag;
                window.Go(tag);
                await Task.Delay(900);
                missing += Walk(page, tag, report);
                // 開発者向けの頁はいくつかに分かれていて、選んでいない方は隠れている（隠れた方は木に無い）
                if (page.FindName("Part") is SelectorBar part && page.FindName("PanelPartItem") is SelectorBarItem panelItem)
                {
                    part.SelectedItem = panelItem;
                    await Task.Delay(900);
                    missing += Walk(page, tag + "（パネルの見た目）", report);
                    if (page.FindName("NeoPartItem") is SelectorBarItem { Visibility: Visibility.Visible } neoItem)
                    {
                        part.SelectedItem = neoItem;
                        await Task.Delay(900);
                        missing += Walk(page, tag + "（neo の設定）", report);
                    }
                    if (page.FindName("KasanePartItem") is SelectorBarItem kasaneItem) part.SelectedItem = kasaneItem;
                }
            }
            report.Add($"名前なし: {missing} 個");
        }
        catch (Exception e)
        {
            report.Add("失敗: " + e);
        }
        File.WriteAllLines(Path.Combine(outDir, "a11y.txt"), report);
        Application.Current.Exit();
    }

    /// <summary>頁の中の、Tab で止まる操作の名前を書く。名前の無い数を返す。</summary>
    static int Walk(FrameworkElement page, string tag, List<string> report)
    {
        var missing = 0;
        foreach (var control in Descendants(page).OfType<Control>())
        {
            if (!control.IsTabStop || !Shown(control, page)) continue;
            if (AutomationProperties.GetAccessibilityView(control) == AccessibilityView.Raw) continue;
            if (FrameworkElementAutomationPeer.CreatePeerForElement(control) is not { } peer || !peer.IsControlElement()) continue;
            var name = peer.GetName();
            var kind = peer.GetLocalizedControlType();
            var id = string.IsNullOrEmpty(control.Name) ? control.GetType().Name : $"{control.GetType().Name}#{control.Name}";
            if (string.IsNullOrWhiteSpace(name)) missing++;
            report.Add($"{tag}\t{id}\t{kind}\t{(string.IsNullOrWhiteSpace(name) ? "名前なし" : name)}"
                + (control.IsEnabled ? "" : "\t（今は使えない）"));
        }
        return missing;
    }

    /// <summary>自分と、頁までの親がどれも隠れていないか（吹き出しの中は数えない）。</summary>
    static bool Shown(FrameworkElement e, FrameworkElement page)
    {
        for (DependencyObject? node = e; node is not null && node != page; node = VisualTreeHelper.GetParent(node))
        {
            if (node is Popup) return false;
            if (node is UIElement { Visibility: Visibility.Collapsed }) return false;
        }
        return true;
    }

    static IEnumerable<DependencyObject> Descendants(DependencyObject root)
    {
        var count = VisualTreeHelper.GetChildrenCount(root);
        for (var i = 0; i < count; i++)
        {
            var child = VisualTreeHelper.GetChild(root, i);
            yield return child;
            foreach (var d in Descendants(child)) yield return d;
        }
    }
}
