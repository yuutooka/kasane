using Kasane.Panel.Services;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;

namespace Kasane.Panel.Controls;

/// <summary>ローカルのモデルを落とす前・消す前に、中身を見せて確かめる窓。Enter では進まない（何 GB も落とす・消すので）。</summary>
public static class ModelDialogs
{
    // ContentDialogButton.None だけでは、ボタン自体にフォーカスがあると Enter で押せる。
    internal static void BlockEnter(object sender, Microsoft.UI.Xaml.Input.KeyRoutedEventArgs args)
    {
        if (args.Key == Windows.System.VirtualKey.Enter) args.Handled = true;
    }

    /// <summary>落とす物を見せる。落とすなら、その物（やめたら null）。</summary>
    public static async Task<ModelPart[]?> Download(XamlRoot root, Engine engine, ModelPart[] needs, ModelPart[] extras, bool resume)
    {
        if (needs.Length == 0) return null;
        var stack = new StackPanel { Spacing = 12 };
        foreach (var part in needs) stack.Children.Add(Item(part));
        foreach (var part in extras)
        {
            stack.Children.Add(Rule());
            stack.Children.Add(Text("下訳を先に表示する場合のみ", 13, "Text2Brush"));
            stack.Children.Add(Item(part));
        }
        stack.Children.Add(Rule());
        var home = LocalEngines.Places.Home;
        var free = await Task.Run(() => ModelFetch.Free(home));
        if (free is { } left) stack.Children.Add(Text($"空き {LocalModels.Bytes(left)}", 13, "Text2Brush"));
        stack.Children.Add(Text($"保存先  {home}", 13, "Text2Brush"));
        stack.Children.Add(Text("今のエンジンで翻訳を続け、完了後に切り替わります。\n途中でほかを選ぶと切り替わりません。", 13, "Text2Brush"));

        // スクロールの外。高速は LFM2 だけ導入済みの場合も必ず条件を表示する。
        var footer = new StackPanel { Spacing = 12 };
        if (engine.Id == "local")
            footer.Children.Add(Text($"LFM2 の利用条件　{LocalModels.Prose.Limit}", 13, "Text2Brush"));
        var all = needs.Concat(extras).ToArray();
        var two = extras.Length > 0;
        var label = resume ? "再開" : "ダウンロード";
        string Size(ModelPart[] parts)
        {
            var remaining = parts.Sum(p => p.Size - LocalEngines.Begun(p));
            return remaining > 0 ? LocalModels.Bytes(remaining) : "0 MB";
        }
        if (two)
        {
            // 下のボタンと同じ順
            footer.Children.Add(Line(Text("下訳付き"), Text(Size(all))));
            footer.Children.Add(Line(Text("下訳なし"), Text(Size(needs))));
        }
        else if (needs.Length > 1 || needs.Any(p => LocalEngines.Begun(p) > 0))
            footer.Children.Add(Line(Text(resume ? "残り" : "合計"), Text(Size(needs))));
        // 狭い窓にボタンが 3 つ並ぶと、長い字は切れる
        var start = BodyWidth(root) < 400 ? "" : "で開始";
        var result = await Show(root, $"{engine.Name}のダウンロード", stack, two ? $"下訳付き{start}" : label,
            footer, two ? $"下訳なし{start}" : null);
        return result switch
        {
            ContentDialogResult.Primary => all,
            ContentDialogResult.Secondary => needs,
            _ => null,
        };
    }

    internal static async Task<ModelAction> Manage(XamlRoot root, Engine engine, string? details, bool installed, bool partial)
    {
        var body = Text(details ?? "削除するファイルの種類を選んでください。次の画面で内容を確認できます。");
        var answer = await Show(root, engine.Name, body, installed ? "導入済み…" : "途中の分…",
            other: installed && partial ? "途中の分…" : null);
        return answer switch
        {
            ContentDialogResult.Primary => installed ? ModelAction.Remove : ModelAction.Forget,
            ContentDialogResult.Secondary => ModelAction.Forget,
            _ => ModelAction.None,
        };
    }

    public static async Task<ModelPart[]?> Remove(XamlRoot root, Engine engine, ModelPart[] parts, bool partial)
    {
        if (parts.Length == 0) return null;
        var stack = new StackPanel { Spacing = 12 };
        var boxes = new List<(ModelPart Part, CheckBox Box)>();
        foreach (var part in parts)
        {
            var box = new CheckBox
            {
                Content = Text(part.Name), IsChecked = true, IsEnabled = !partial,
                MinWidth = 0, MinHeight = 0, HorizontalContentAlignment = HorizontalAlignment.Stretch,
                Padding = new Thickness(8, 0, 0, 0), VerticalContentAlignment = VerticalAlignment.Center,
            };
            boxes.Add((part, box));
            var size = partial ? LocalEngines.Begun(part) : part.Size;
            stack.Children.Add(Line(box, Text(size == 0 ? "0 MB" : LocalModels.Bytes(size))));
        }
        ModelPart[] Taken() => [.. boxes.Where(b => b.Box.IsChecked == true).Select(b => b.Part)];
        var effects = Text("", 13, "CautionBrush");
        var switching = Text("", 13, "Text2Brush");
        stack.Children.Add(effects);
        stack.Children.Add(switching);
        void Review()
        {
            if (partial)
            {
                switching.Text = "途中までダウンロードした分を削除します。続きから再開できなくなります。";
                return;
            }
            var selected = Taken();
            var users = selected.SelectMany(p => LocalEngines.Users(p, engine.Id)).Distinct().ToArray();
            effects.Text = users.Length > 0 ? $"「{string.Join("」「", users)}」も使えなくなります。" : "";
            switching.Text = LocalEngines.InUse(selected) ? "先に「最軽量・CPU」に切り替えます。" : "";
        }
        foreach (var (_, box) in boxes) box.Click += (_, _) => Review();
        Review();
        var name = partial ? "途中のファイル" : "モデル";
        if (await Show(root, $"{engine.Name}の{name}を削除", stack, "削除") != ContentDialogResult.Primary) return null;
        return Taken() is { Length: > 0 } taken ? taken : null;
    }

    public static Task Info(XamlRoot root, string title, string message) => Show(root, title, Text(message), "");

    static double BodyWidth(XamlRoot root) => Math.Min(460, Math.Max(200, root.Size.Width - 104));

    /// <summary>Windows の OCR の言語パックを入れてよいか聞く。<paramref name="why"/> は入れる理由、<paramref name="keep"/> はやめたときにどうなるか。</summary>
    public static async Task<bool> InstallPack(XamlRoot root, string name, string why, string keep)
    {
        var stack = new StackPanel { Spacing = 12 };
        stack.Children.Add(Text(why));
        stack.Children.Add(Text("「インストール」を押すと、Windows の管理者の確認が出ます。言語パックは Windows Update から取得します。"));
        stack.Children.Add(Text(keep, 13, "Text2Brush"));
        return await Show(root, $"{name}の言語パックをインストールしますか", stack, "インストール") == ContentDialogResult.Primary;
    }

    static async Task<ContentDialogResult> Show(XamlRoot root, string title, UIElement body, string yes,
        FrameworkElement? footer = null, string? other = null)
    {
        var grid = new Grid { RowSpacing = 12, Width = BodyWidth(root) };
        grid.RowDefinitions.Add(new RowDefinition { Height = new GridLength(1, GridUnitType.Star) });
        grid.RowDefinitions.Add(new RowDefinition { Height = GridLength.Auto });
        grid.Children.Add(new ScrollViewer
        {
            // スクロールの棒は窓の余白に出す（容量の右端を、下の合計とボタンにそろえる）
            Content = body, Padding = new Thickness(0, 0, 12, 0), Margin = new Thickness(0, 0, -12, 0),
            HorizontalScrollMode = ScrollMode.Disabled, HorizontalScrollBarVisibility = ScrollBarVisibility.Disabled,
        });
        if (footer != null)
        {
            Grid.SetRow(footer, 1);
            grid.Children.Add(footer);
        }
        var dialog = new ContentDialog
        {
            XamlRoot = root,
            RequestedTheme = Look.Theme,
            Title = title,
            Content = grid,
            PrimaryButtonText = yes,
            SecondaryButtonText = other ?? "",
            CloseButtonText = yes.Length == 0 ? "閉じる" : "キャンセル",
            DefaultButton = ContentDialogButton.None,
        };
        if (yes.Length != 0 && yes != "削除")
            dialog.PrimaryButtonStyle = (Style)Application.Current.Resources["AccentButtonStyle"];
        dialog.PreviewKeyDown += BlockEnter;
        dialog.PreviewKeyUp += BlockEnter;
        void Fit(XamlRoot sender, XamlRootChangedEventArgs args) => grid.Width = BodyWidth(sender);
        root.Changed += Fit; // 出したまま窓を狭めても、文が右で切れないように
        try
        {
            return await dialog.ShowAsync();
        }
        finally
        {
            root.Changed -= Fit;
        }
    }

    static UIElement Item(ModelPart part)
    {
        var stack = new StackPanel { Spacing = 4 };
        var begun = LocalEngines.Begun(part);
        var left = part.Size > begun ? LocalModels.Bytes(part.Size - begun) : "0 MB";
        stack.Children.Add(Line(Text(part.Name), Text(begun == 0 ? left : $"残り {left}")));
        for (var i = 0; i < part.From.Length; i++)
            stack.Children.Add(Line(Link(part.From[i], "配布元"), Link(part.Licenses[i], "ライセンス")));
        return stack;
    }

    static HyperlinkButton Link(ModelLink link, string what)
    {
        var button = new HyperlinkButton
        {
            Content = link.Name, NavigateUri = new Uri(link.Url), FontSize = 12, Padding = new Thickness(0),
            MinWidth = 0, MinHeight = 0, BorderThickness = new Thickness(0),
        };
        Tint(button);
        AutomationProperties.SetName(button, $"{what}: {link.Name}");
        return button;
    }

    /// <summary>リンクを、パネルの差し色にする（そのままだと、Windows で選んだ色になる）。</summary>
    internal static void Tint(HyperlinkButton link)
    {
        foreach (var state in new[] { "", "PointerOver", "Pressed" })
            link.Resources[$"HyperlinkButtonForeground{state}"] = Look.Brush("AccentBrush");
        link.Foreground = Look.Brush("AccentBrush");
    }

    static Grid Line(UIElement left, UIElement right)
    {
        var line = new Grid { ColumnSpacing = 8 };
        line.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
        line.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
        Grid.SetColumn((FrameworkElement)right, 1);
        line.Children.Add(left);
        line.Children.Add(right);
        return line;
    }

    static TextBlock Text(string text, double size = 14, string brush = "Text1Brush") =>
        new() { Text = text, FontSize = size, Foreground = Look.Brush(brush), TextWrapping = TextWrapping.Wrap, VerticalAlignment = VerticalAlignment.Center };

    static Border Rule() => new() { Height = 1, Background = Look.Brush("RowRestBrush") };
}
