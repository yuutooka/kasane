using Microsoft.UI.Xaml.Media;
using Color = Windows.UI.Color;

namespace Kasane.Panel.Controls;

/// <summary>試作の窓の色。青みを付けない黒と白だけで、差し色は使わない。白く塗るのは、いま効いている物と次に押す所だけ。</summary>
public static class Neo
{
    public static readonly Color InkColor = Color.FromArgb(255, 0xF5, 0xF5, 0xF3), SubColor = Color.FromArgb(255, 0xB4, 0xB4, 0xBA),
        BlackColor = Color.FromArgb(255, 0x0A, 0x0A, 0x0B), GroundColor = Color.FromArgb(255, 0x0F, 0x0F, 0x11);

    /// <summary>字・副の字・白い面に載る字。</summary>
    public static SolidColorBrush Ink { get; } = new(InkColor);
    public static SolidColorBrush Sub { get; } = new(SubColor);
    public static SolidColorBrush Black { get; } = new(BlackColor);
    /// <summary>名札の余白の面。下の紙の線が、名札の字に重ならない濃さ。</summary>
    public static SolidColorBrush Tab { get; } = new(Color.FromArgb(0xDC, 0x14, 0x14, 0x16));
    /// <summary>細い線。</summary>
    public static SolidColorBrush Thin { get; } = new(White(0x57));

    // 書体の見くらべ: 何も無ければ、アンチック体の見出しと小さなゴシック。mincho は游明朝と BIZ UDP明朝、gothic はどちらもゴシック。
    static readonly string? Face = Environment.GetEnvironmentVariable("KASANE_STAGE_FACE");
    public static FontFamily Word { get; } = new(Face switch
    {
        "gothic" => "BIZ UDGothic",
        "mincho" => "Yu Mincho, BIZ UDPMincho, MS PMincho",
        _ => "ms-appx:///Assets/fonts/ZenAntique.ttf#Zen Antique, Yu Mincho"
    });
    public static FontFamily Detail { get; } = new(Face == "mincho"
        ? "BIZ UDPMincho, BIZ UDPMincho Medium, Yu Mincho, MS PMincho"
        : "Noto Sans JP, BIZ UDPGothic, Yu Gothic UI");

    public static Color White(byte alpha) => Color.FromArgb(alpha, 255, 255, 255);
}
