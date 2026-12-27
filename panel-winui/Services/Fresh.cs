using Kasane.Panel.Controls;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media;

namespace Kasane.Panel.Services;

/// <summary>
/// 新しい項目の新芽（Controls/RowMark.cs）を、どの項目に付けるか。何版前に増えた項目かは、組み立てのときに marks/Marks.cs が
/// 記録（marks/items.txt）と比べて表（FreshTable）に書くので、ここは引くだけ。期限の過ぎた項目は、表に無い。
/// </summary>
public static class Fresh
{
    /// <summary>何版前に増えた項目か（0 = 今の版）。新芽を出さない項目は null。</summary>
    public static int? Age(string id) => FreshTable.Ages.TryGetValue(id, out var age) ? age : null;

    /// <summary>設定の行。表には、中の操作の x:Name（無ければ行の名前、それも無ければ見出し）で載っている。</summary>
    public static int? Age(SettingRow row)
    {
        var page = Page(row);
        return Names(row.Content).Append(row.Name).Append(row.Header).Select(name => Age(page + "." + name)).FirstOrDefault(age => age is not null);
    }

    /// <summary>部品と、その中に並ぶ部品の x:Name。</summary>
    static IEnumerable<string> Names(object? part) => (part switch
    {
        // Panel だけでは名前空間 Kasane.Panel を指してしまうので、種類は全部書く
        global::Microsoft.UI.Xaml.Controls.Panel panel => panel.Children.SelectMany(Names),
        Border border => Names(border.Child),
        Viewbox box => Names(box.Child),
        ContentControl holder => Names(holder.Content),
        _ => [],
    }).Prepend((part as FrameworkElement)?.Name ?? "");

    /// <summary>部品のある頁の名前（窓の左の列など、頁の外なら MainWindow）。</summary>
    public static string Page(FrameworkElement part)
    {
        for (DependencyObject? at = part; at is not null; at = VisualTreeHelper.GetParent(at) ?? (at as FrameworkElement)?.Parent)
            if (at is UserControl && at.GetType().Namespace == "Kasane.Panel.Pages") return at.GetType().Name;
        return "MainWindow";
    }

    /// <summary>
    /// コードで並べる一覧の、字の右に新芽を添える（新しくなければ、字のまま）。押す行の中に置くので、Tab では止まらない。
    /// 読み上げには、字の名前に Told を足して伝える。
    /// </summary>
    public static (FrameworkElement Shown, string Name) Beside(TextBlock text, string id)
    {
        if (Age(id) is not { } age) return (text, text.Text);
        var mark = new RowMark { Age = age, IsTabStop = false };
        return (new StackPanel { Orientation = Orientation.Horizontal, Spacing = 10, VerticalAlignment = VerticalAlignment.Center, Children = { text, mark } }, $"{text.Text}（{mark.Told}）");
    }
}
