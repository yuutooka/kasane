using System.Text.Json.Nodes;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;

namespace Kasane.Panel.Services;

/// <summary>
/// プロセス名の一覧の項目（learn_exclude・pick_skip。本体は小文字のプロセス名で比べる）: 名前を足す欄と、
/// 消すボタンの付いた一覧をつなぐ。
/// </summary>
public sealed class AppList
{
    readonly string _key;
    readonly TextBox _input;
    readonly StackPanel _list;
    readonly TextBlock _empty;
    string? _shown;

    public AppList(string key, TextBox input, Button add, StackPanel list, TextBlock empty)
    {
        (_key, _input, _list, _empty) = (key, input, list, empty);
        add.Click += (_, _) => Add();
        input.KeyDown += (_, e) =>
        {
            if (e.Key == Windows.System.VirtualKey.Enter) Add();
        };
        Live.Changed += Show;
    }

    List<string> Names() =>
        (Live.Settings[_key] as JsonArray)?
            .Select(x => x is JsonValue v && v.TryGetValue<string>(out var s) ? s.ToLowerInvariant() : "")
            .Where(s => s.Length > 0).Distinct().ToList() ?? [];

    void Show()
    {
        var names = Names();
        var key = string.Join("\n", names);
        if (key == _shown) return;
        _shown = key;
        _list.Children.Clear();
        foreach (var name in names)
        {
            var row = new Grid { Height = 40, Padding = new Thickness(16, 0, 8, 0) };
            row.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
            row.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
            row.Children.Add(new TextBlock
            {
                Text = name,
                VerticalAlignment = VerticalAlignment.Center,
                TextTrimming = TextTrimming.CharacterEllipsis,
            });
            var remove = new Button
            {
                Content = new FontIcon { Glyph = "", FontSize = 12 },
                HorizontalAlignment = HorizontalAlignment.Right,
                VerticalAlignment = VerticalAlignment.Center,
                Padding = new Thickness(8, 6, 8, 6),
                Background = new Microsoft.UI.Xaml.Media.SolidColorBrush(Microsoft.UI.Colors.Transparent),
                BorderThickness = new Thickness(0),
            };
            ToolTipService.SetToolTip(remove, "削除");
            AutomationProperties.SetName(remove, $"{name} を削除");
            Grid.SetColumn(remove, 1);
            remove.Click += (_, _) => Save(Names().Where(n => n != name));
            row.Children.Add(remove);
            _list.Children.Add(row);
        }
        _empty.Visibility = names.Count == 0 ? Visibility.Visible : Visibility.Collapsed;
    }

    void Add()
    {
        var name = Normalize(_input.Text);
        if (name.Length == 0) return;
        Save(Names().Append(name));
        _input.Text = "";
    }

    /// <summary>本体が比べる形（小文字のファイル名）にする。パスならファイル名だけ、拡張子が無ければ .exe を付ける。</summary>
    static string Normalize(string text)
    {
        var name = text.Trim().Trim('"').Trim();
        if (name.Length == 0) return "";
        name = Path.GetFileName(name).ToLowerInvariant();
        if (string.IsNullOrWhiteSpace(name)) return "";
        return name.Contains('.') ? name : name + ".exe";
    }

    void Save(IEnumerable<string> names) =>
        Live.Set(_key, new JsonArray(names.Distinct().Select(n => (JsonNode)n).ToArray()));
}
