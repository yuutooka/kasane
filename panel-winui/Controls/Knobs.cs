using Kasane.Panel.Services;
using Microsoft.UI.Input;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Markup;

namespace Kasane.Panel.Controls;

/// <summary>
/// 作っている間だけ、題名の帯の右に並べる、見た目を切り替える印。キーで押して見くらべる物（M・T・L など）と同じ働きで、指すと、いまの見た目の名前が出る。
/// 「neo の設定」の「開発用のアイコンを表示」を入れたときか、環境変数 KASANE_STAGE_TOOLS=1 のときだけ作る（標準では出ない）。
/// </summary>
public sealed partial class Knobs : StackPanel
{
    /// <summary>印 1 つの幅。名札の付く幅と、字だけの幅。</summary>
    const double Wide = 24, Slim = 18;

    static readonly Dictionary<char, string[]> Letters = new()
    {
        ['M'] = ["#...#", "##.##", "#.#.#", "#...#", "#...#"], ['T'] = ["#####", "..#..", "..#..", "..#..", "..#.."], ['L'] = ["#....", "#....", "#....", "#....", "#####"],
        ['F'] = ["#####", "#....", "####.", "#....", "#...."], ['D'] = ["####.", "#...#", "#...#", "#...#", "####."], ['K'] = ["#...#", "#..#.", "###..", "#..#.", "#...#"],
        ['N'] = ["#...#", "##..#", "#.#.#", "#..##", "#...#"], ['O'] = [".###.", "#...#", "#...#", "#...#", ".###."], ['S'] = [".####", "#....", ".###.", "....#", "####."], ['H'] = ["#...#", "#...#", "#####", "#...#", "#...#"],
        ['G'] = [".####", "#....", "#..##", "#...#", ".####"], ['R'] = ["####.", "#...#", "####.", "#..#.", "#...#"], ['W'] = ["#...#", "#...#", "#.#.#", "##.##", "#...#"],
    };

    /// <summary>環境変数で出しているか（まだ何も開かない設定の印は、このときだけ出す）。</summary>
    public static bool Given { get; } = Environment.GetEnvironmentVariable("KASANE_STAGE_TOOLS") == "1";
    public static bool Shown => Given || Prefs.NeoTools;

    /// <summary>押した。</summary>
    public event Action<char>? Turned;
    /// <summary>指した（null は、離れた）。</summary>
    public event Action<char?>? Near;

    readonly List<(Button Knob, TextBlock Name)> _all = [];

    public Knobs(IEnumerable<(char Key, string Name, string Told)> what)
    {
        (Orientation, HorizontalAlignment) = (Orientation.Horizontal, HorizontalAlignment.Right);
        foreach (var (key, name, told) in what)
        {
            var letter = Sign.Dotted([.. Letters[key].Select(row => row.Replace('.', ' '))], 2, Neo.Ink);
            var tag = new TextBlock { Text = name, FontFamily = Plate.Face, FontSize = 9, Foreground = Neo.Ink, Opacity = 0.7, HorizontalAlignment = HorizontalAlignment.Center, Margin = new Thickness(0, 2, 0, 0) };
            var knob = new Pushed
            {
                MinWidth = 0, MinHeight = 0, Padding = new Thickness(0), BorderThickness = new Thickness(0), Height = NeoWindow.BarHeight, Opacity = 0.6, IsTabStop = false,
                Template = (ControlTemplate)XamlReader.Load("<ControlTemplate xmlns='http://schemas.microsoft.com/winfx/2006/xaml/presentation' TargetType='Button'><Grid Background='#01000000'><ContentPresenter HorizontalAlignment='Center' VerticalAlignment='Center' /></Grid></ControlTemplate>"),
                Content = new StackPanel { Children = { new Canvas { Width = letter.Wide, Height = letter.Tall, HorizontalAlignment = HorizontalAlignment.Center, Children = { letter.Picture } }, tag } },
            };
            AutomationProperties.SetName(knob, $"{told}（{key}）");
            knob.Click += (_, _) => Turned?.Invoke(key);
            knob.PointerEntered += (_, _) => { knob.Opacity = 1; Near?.Invoke(key); };
            knob.PointerExited += (_, _) => { knob.Opacity = 0.6; Near?.Invoke(null); };
            _all.Add((knob, tag));
            Children.Add(knob);
        }
    }

    /// <summary>使える幅に合わせる: 名札つき → 字だけ → 出さない（キーは、どの幅でも効く）。</summary>
    public void Fit(double room)
    {
        var tagged = room >= Wide * _all.Count;
        Visibility = room >= Slim * _all.Count ? Visibility.Visible : Visibility.Collapsed;
        foreach (var (knob, name) in _all) (knob.Width, name.Visibility) = (tagged ? Wide : Slim, tagged ? Visibility.Visible : Visibility.Collapsed);
    }

    sealed partial class Pushed : Button
    {
        public Pushed() => ProtectedCursor = InputSystemCursor.Create(InputSystemCursorShape.Hand);
    }
}
