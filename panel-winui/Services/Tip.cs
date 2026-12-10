using System.Runtime.CompilerServices;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;

namespace Kasane.Panel.Services;

/// <summary>
/// ツールチップを、文字が変わったときだけ付け直す。kasane が訳すたびに状態が変わって画面を合わせ直すので、
/// そのたびに同じ文字で作り直さない（2026-11-20、入力の処理中に Microsoft.UI.Xaml.dll の中で null を読んで
/// パネルが 3 回落ちた。作り直しが重なったのが最も疑わしい）。
/// </summary>
public static class Tip
{
    /// <summary>部品ごとに、最後に付けた文字（部品が消えれば一緒に消える）。</summary>
    static readonly ConditionalWeakTable<DependencyObject, string> Shown = new();

    public static void Set(DependencyObject element, string text)
    {
        if (Shown.TryGetValue(element, out var current) && current == text) return;
        Shown.AddOrUpdate(element, text);
        ToolTipService.SetToolTip(element, text);
    }
}
