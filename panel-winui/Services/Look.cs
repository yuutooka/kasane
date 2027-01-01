using System.Text.Json.Nodes;
using Microsoft.UI;
using Microsoft.UI.Composition;
using Microsoft.UI.Composition.SystemBackdrops;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Media;
using Windows.UI;
using Windows.UI.ViewManagement;

namespace Kasane.Panel.Services;

/// <summary>このウィンドウのスタイル（design/directions の方向）。ライトとダークは <see cref="LookMode"/> で別に選ぶ。</summary>
public enum LookStyle
{
    /// <summary>A: Windows の標準の部品と Mica</summary>
    Standard,
    /// <summary>C: 紙の地（ライトは明るい紙、ダークは墨色の紙）</summary>
    Paper,
    /// <summary>D: 後ろの画面がぼけて透けるアクリル</summary>
    Acrylic,
    Deep,
}

/// <summary>ライトかダーク。標準は Windows の設定に従う。</summary>
public enum LookMode { System, Light, Dark }

/// <summary>
/// 外観を当てはめる: 窓の地（Mica・アクリル・単色・深い水の絵）、ブラシの色、題名の帯のボタンの色、面の角と間。
/// 選んだスタイルとモードは panel-winui.json に残し、次に開いたときもそのまま（本体の settings.json には書かない）。
/// </summary>
public static class Look
{
    public static LookStyle Style { get; private set; } = LookStyle.Standard;
    public static LookMode Mode { get; private set; } = LookMode.System;
    /// <summary>いまダークか（モードがシステム設定に従うなら、Windows の設定から）。</summary>
    public static bool Dark { get; private set; } = true;
    /// <summary>別の面に出る窓（ContentDialog）に渡す明るさ。渡さないと Windows の設定の明るさになり、字の色と地の色が食い違う。</summary>
    public static ElementTheme Theme => Dark ? ElementTheme.Dark : ElementTheme.Light;

    /// <summary>外観が変わった（面の角や間を合わせる部品が聞く）。</summary>
    public static event Action? Applied;

    /// <summary>面の角の丸み。</summary>
    public static double Radius => Style == LookStyle.Deep ? 0 : 4;
    /// <summary>一覧の行どうしの間（標準とアクリルは Windows の設定のように少し空ける）。</summary>
    public static double RowGap => Style is LookStyle.Standard or LookStyle.Acrylic ? 2 : 0;
    /// <summary>行に縁を付けるか（標準だけ）。</summary>
    public static bool RowEdge => Style == LookStyle.Standard;
    /// <summary>一覧のまわりに黒い細い枠（深い青だけ）。</summary>
    public static bool GroupFrame => Style == LookStyle.Deep;

    /// <summary>確かめる用（--flat）: Mica・アクリルの代わりに、その単色の代わりの色で塗る（窓の画像に地を写すため）。</summary>
    public static bool Flat { get; set; }

    static Window? _window;
    static FrameworkElement? _root;
    static readonly UISettings _ui = new();

    public static readonly (LookStyle Style, string Label)[] Styles =
    [
        (LookStyle.Standard, "標準"),
        (LookStyle.Paper, "紙"),
        (LookStyle.Acrylic, "アクリル"),
    ];

    public static readonly (LookMode Mode, string Label)[] Modes =
    [
        (LookMode.System, "システム設定に従う"),
        (LookMode.Light, "ライト"),
        (LookMode.Dark, "ダーク"),
    ];

    public static void Init(Window window, FrameworkElement root)
    {
        _window = window;
        _root = root;
        (Style, Mode) = (Prefs.Style, Prefs.Mode);
        _ui.ColorValuesChanged += (_, _) => window.DispatcherQueue.TryEnqueue(() =>
        {
            if (Mode == LookMode.System) Apply();
        });
        Prefs.Changed += ApplyPane;
        Apply();
    }

    public static void Set(LookStyle style)
    {
        Style = style;
        Prefs.Style = style;
        Apply();
    }

    public static void Set(LookMode mode)
    {
        Mode = mode;
        Prefs.Mode = mode;
        Apply();
    }

    static bool SystemIsDark()
    {
        var bg = _ui.GetColorValue(UIColorType.Background);
        return bg.R + bg.G + bg.B < 384;
    }

    static void Apply()
    {
        if (_window is null || _root is null) return;
        Dark = Style == LookStyle.Deep || Mode switch
        {
            LookMode.Light => false,
            LookMode.Dark => true,
            _ => SystemIsDark(),
        };
        _root.RequestedTheme = Dark ? ElementTheme.Dark : ElementTheme.Light;

        var palette = new Dictionary<string, Color>(Palettes[(Style, Dark)]);
        if (Flat && Style is LookStyle.Standard or LookStyle.Acrylic)
            palette["PageBrush"] = Dark ? Color.FromArgb(255, 0x20, 0x20, 0x20) : Color.FromArgb(255, 0xF3, 0xF3, 0xF3);
        if (_clear) palette["NavigationViewContentBackground"] = Colors.Transparent;
        foreach (var theme in new[] { "Dark", "Light" })
        {
            if (Application.Current.Resources.MergedDictionaries.Count < 2) break;
            var dict = Application.Current.Resources.MergedDictionaries[1].ThemeDictionaries[theme] as ResourceDictionary;
            if (dict is null) continue;
            foreach (var (key, color) in palette)
            {
                if (Find(dict, key) is SolidColorBrush brush) brush.Color = color;
            }
        }
        ApplyPane();

        _window.SystemBackdrop = Flat ? null : Style switch
        {
            // Mica は窓の明るさ（RequestedTheme）に合わせて、ライト・ダークの色になる
            LookStyle.Standard => new MicaBackdrop { Kind = MicaKind.Base },
            LookStyle.Acrylic => Dark
                ? new TintedAcrylic(Color.FromArgb(255, 0x1C, 0x1E, 0x22), 0.62f, 0.80f, true)
                : new TintedAcrylic(Color.FromArgb(255, 0xF3, 0xF3, 0xF3), 0.55f, 0.85f, false),
            _ => null,
        };

        var bar = _window.AppWindow.TitleBar;
        var fg = palette["Text1Brush"];
        bar.ButtonForegroundColor = Color.FromArgb(255, fg.R, fg.G, fg.B);
        bar.ButtonHoverForegroundColor = bar.ButtonForegroundColor;
        bar.ButtonPressedForegroundColor = bar.ButtonForegroundColor;
        bar.ButtonInactiveForegroundColor = palette["Text3Brush"];
        bar.ButtonBackgroundColor = Colors.Transparent;
        bar.ButtonInactiveBackgroundColor = Colors.Transparent;
        bar.ButtonHoverBackgroundColor = Dark ? Color.FromArgb(0x18, 255, 255, 255) : Color.FromArgb(0x10, 0, 0, 0);
        bar.ButtonPressedBackgroundColor = Dark ? Color.FromArgb(0x10, 255, 255, 255) : Color.FromArgb(0x0A, 0, 0, 0);

        Applied?.Invoke();
    }

    static bool _clear;

    /// <summary>
    /// 中身の面を敷かず、窓の地（Mica・アクリル）をそのまま見せる。頁の側が、要る所だけ PageLayerBrush で面を敷く
    /// （表示の頁の小さな窓の後ろだけを透かすため）。
    /// </summary>
    public static void ClearContent(bool on)
    {
        if (_clear == on) return;
        _clear = on;
        Apply();
    }

    /// <summary>中身の面が見た目にどの色か（窓の地の代わりの色に、中身の層を重ねた色。画像を撮るとき用）。</summary>
    public static Color ContentColor()
    {
        var palette = Palettes[(Style, Dark)];
        var page = palette["PageBrush"];
        if (page.A == 0) page = Dark ? Color.FromArgb(255, 0x20, 0x20, 0x20) : Color.FromArgb(255, 0xF3, 0xF3, 0xF3);
        var layer = palette["NavigationViewContentBackground"];
        var t = layer.A / 255.0;
        byte Mix(byte a, byte b) => (byte)Math.Round(a * (1 - t) + b * t);
        return Color.FromArgb(255, Mix(page.R, layer.R), Mix(page.G, layer.G), Mix(page.B, layer.B));
    }

    /// <summary>
    /// 狭い窓で本文の上に重ねて開いた左の列の地。色は本文の面と同じで、浮いて見えるのは WinUI が付ける影による。
    /// 開発者向けの頁で選ぶ（<see cref="Prefs.PaneOverlay"/>）: 単色でほんの少し透ける（標準。後ろは字として読めず、気配だけ）、
    /// 単色でもう少し透ける、薄いすりガラス。2026-12-10 にユーザーが、濃いぼかしより単色の半透明を選び、どれも選べる形にした。
    /// </summary>
    static void ApplyPane()
    {
        if (Application.Current.Resources.MergedDictionaries.Count < 2) return;
        var c = ContentColor();
        var kind = Prefs.PaneOverlay;
        foreach (var theme in new[] { "Dark", "Light" })
        {
            var dict = Application.Current.Resources.MergedDictionaries[1].ThemeDictionaries[theme] as ResourceDictionary;
            if (dict is null || Find(dict, "NavDrawerBrush") is not AcrylicBrush pane) continue;
            pane.FallbackColor = Color.FromArgb(kind == "clear" ? (byte)0xD8 : (byte)0xF0, c.R, c.G, c.B);
            pane.TintColor = c;
            pane.AlwaysUseFallback = kind != "frost";
        }
    }

    /// <summary>辞書とその中の辞書から、項目を探す。</summary>
    static object? Find(ResourceDictionary dict, string key)
    {
        if (dict.TryGetValue(key, out var value)) return value;
        foreach (var merged in dict.MergedDictionaries)
        {
            if (Find(merged, key) is { } found) return found;
        }
        return null;
    }

    /// <summary>今の外観での色（コードで部品に塗るとき。ダーク・ライトの両方の辞書が同じ色なので、どちらから引いてもよい）。</summary>
    public static Brush Brush(string key)
    {
        var dict = Application.Current.Resources.MergedDictionaries[1].ThemeDictionaries["Dark"] as ResourceDictionary;
        return dict is not null && Find(dict, key) is Brush b ? b : new SolidColorBrush(Colors.Transparent);
    }

    static Color C(uint argb) =>
        Color.FromArgb((byte)(argb >> 24), (byte)(argb >> 16), (byte)(argb >> 8), (byte)argb);

    static Dictionary<string, Color> Palette(
        uint text1, uint text2, uint text3, uint accent, uint ink, uint page, uint titleBar, uint navPane,
        uint list, uint rowHover, uint rowSelected, uint rowBorder, uint detail, uint frame, uint ring,
        uint navSelected, uint navHover, uint navText, uint caution, uint sampleSurface,
        uint content = 0, uint contentBorder = 0, uint band = 0)
    {
        var accentColor = C(accent);
        Color Alpha(Color c, byte a) => Color.FromArgb(a, c.R, c.G, c.B);
        var palette = new Dictionary<string, Color>
        {
            ["Text1Brush"] = C(text1),
            ["Text2Brush"] = C(text2),
            ["Text3Brush"] = C(text3),
            ["AccentBrush"] = accentColor,
            ["AccentInkBrush"] = C(ink),
            ["PageBrush"] = C(page),
            ["TitleBarBrush"] = C(titleBar),
            ["NavPaneBrush"] = C(navPane),
            ["ListBrush"] = C(list),
            ["RowHoverBrush"] = C(rowHover),
            ["RowSelectedBrush"] = C(rowSelected),
            ["RowBorderBrush"] = C(rowBorder),
            ["DetailBrush"] = C(detail),
            ["FrameLineBrush"] = C(frame),
            ["RingBrush"] = C(ring),
            ["CautionBrush"] = C(caution),
            // 見出しの右の目印（RowMark）: 新芽の緑と、⇋ の黄色。明るい地では、読める濃さに
            ["MarkNewBrush"] = C(text1).R > 0x80 ? C(0xFF93D66C) : C(0xFF2F7D1C),
            // 枯れていく新芽: ひとつ前の版は黄緑、二つ前は枯れ葉の色
            ["MarkNew1Brush"] = C(text1).R > 0x80 ? C(0xFFB9BE72) : C(0xFF77792A),
            ["MarkNew2Brush"] = C(text1).R > 0x80 ? C(0xFFB59D7E) : C(0xFF80684A),
            ["MarkMoveBrush"] = C(text1).R > 0x80 ? C(0xFFF0C541) : C(0xFF8F6400),
            // 行に乗せたとき、字から離れた操作へ伸びる線: ほんのり暖かい色（ダークは淡い琥珀、ライトは明るい橙）
            ["RowLinkBrush"] = C(text1).R > 0x80 ? Color.FromArgb(0x8C, 0xE8, 0xB0, 0x70) : Color.FromArgb(0x99, 0xE0, 0x8A, 0x2E),
            // 普段も線を出しておく形の、ごく薄い灰色
            ["RowRestBrush"] = Color.FromArgb(0x24, C(text1).R, C(text1).G, C(text1).B),
            ["RowGlowBrush"] = C(text1).R > 0x80 ? Color.FromArgb(0x16, 0xE8, 0xB0, 0x70) : Color.FromArgb(0x1C, 0xF0, 0x9A, 0x3C),
            // 頁の上の帯（その頁を代表する物を置く所）: 色は付けず、地より沈める（2026-12-22。前は差し色の青をうっすら）。紙は紙の色で決める
            ["BandBrush"] = band != 0 ? C(band) : C(text1).R > 0x80 ? Color.FromArgb(0x30, 0, 0, 0) : Color.FromArgb(0x0C, 0, 0, 0),
            // 表示の頁の小さな窓: 後ろの帯が透けない地と、細い縁
            ["MiniWindowBrush"] = C(text1).R > 0x80 ? Color.FromArgb(255, 0x17, 0x17, 0x1A) : Color.FromArgb(255, 0xFB, 0xFB, 0xFA),
            ["MiniWindowLineBrush"] = Alpha(C(text1), 0x38),
            // 見本の横の一言を載せる、ごく薄い面とその縁
            ["NoteCardBrush"] = C(text1).R > 0x80 ? Alpha(C(text1), 0x0B) : Color.FromArgb(0x75, 0xFF, 0xFF, 0xFF),
            ["NoteCardLineBrush"] = Alpha(C(text1), C(text1).R > 0x80 ? (byte)0x16 : (byte)0x26),
            ["SampleSurfaceBrush"] = C(sampleSurface),
            ["AccentFillColorDefaultBrush"] = accentColor,
            ["AccentFillColorSecondaryBrush"] = Alpha(accentColor, 0xE6),
            ["AccentFillColorTertiaryBrush"] = Alpha(accentColor, 0xCC),
            ["AccentTextFillColorPrimaryBrush"] = accentColor,
            ["AccentTextFillColorSecondaryBrush"] = accentColor,
            ["AccentTextFillColorTertiaryBrush"] = Alpha(accentColor, 0xCC),
            ["TextOnAccentFillColorPrimaryBrush"] = C(ink),
            ["TextOnAccentFillColorSecondaryBrush"] = Alpha(C(ink), 0xB3),
            ["TextFillColorPrimaryBrush"] = C(text1),
            ["TextFillColorSecondaryBrush"] = C(text2),
            ["TextFillColorTertiaryBrush"] = C(text3),
            ["NavigationViewExpandedPaneBackground"] = C(navPane),
            ["NavigationViewItemBackgroundSelected"] = C(navSelected),
            ["NavigationViewItemBackgroundSelectedPointerOver"] = C(navSelected),
            ["NavigationViewItemBackgroundSelectedPressed"] = C(navHover),
            ["NavigationViewItemBackgroundPointerOver"] = C(navHover),
            ["NavigationViewSelectionIndicatorForeground"] = accentColor,
            ["NavigationViewItemForeground"] = C(navText),
            ["NavigationViewItemForegroundSelected"] = C(text1),
            ["NavigationViewItemForegroundPointerOver"] = C(text1),
            ["CardBackgroundFillColorDefaultBrush"] = C(list),
            ["CardStrokeColorDefaultBrush"] = C(rowBorder),
            // 中身の面（左の列より少し明るい層。左上だけ丸い）と、その縁
            ["NavigationViewContentBackground"] = C(content),
            ["PageLayerBrush"] = C(content),
            ["NavigationViewContentGridBorderBrush"] = C(contentBorder),
        };
        foreach (var key in AccentKeys)
            palette[key] = key.EndsWith("Pressed") ? Alpha(accentColor, 0xCC) : key.EndsWith("PointerOver") ? Alpha(accentColor, 0xE6) : accentColor;
        foreach (var key in InkKeys) palette[key] = C(ink);
        return palette;
    }

    /// <summary>部品ごとの差し色の名前（WinUI の部品は、共通の差し色ではなく部品ごとの名前で色を引く）。</summary>
    static readonly string[] AccentKeys =
    [
        "ToggleSwitchFillOn",
        "ToggleSwitchFillOnPointerOver",
        "ToggleSwitchFillOnPressed",
        "ToggleSwitchStrokeOn",
        "ToggleSwitchStrokeOnPointerOver",
        "ToggleSwitchStrokeOnPressed",
        "CheckBoxCheckBackgroundFillChecked",
        "CheckBoxCheckBackgroundFillCheckedPointerOver",
        "CheckBoxCheckBackgroundFillCheckedPressed",
        "CheckBoxCheckBackgroundStrokeChecked",
        "CheckBoxCheckBackgroundStrokeCheckedPointerOver",
        "CheckBoxCheckBackgroundStrokeCheckedPressed",
        "SliderTrackValueFill",
        "SliderTrackValueFillPointerOver",
        "SliderTrackValueFillPressed",
        "SliderThumbBackground",
        "SliderThumbBackgroundPointerOver",
        "SliderThumbBackgroundPressed",
        "AccentButtonBackground",
        "AccentButtonBackgroundPointerOver",
        "AccentButtonBackgroundPressed",
        "ComboBoxItemPillFillBrush",
        "RadioButtonOuterEllipseCheckedStroke",
        "RadioButtonOuterEllipseCheckedStrokePointerOver",
        "RadioButtonOuterEllipseCheckedStrokePressed",
        "RadioButtonOuterEllipseCheckedFill",
        "RadioButtonOuterEllipseCheckedFillPointerOver",
        "RadioButtonOuterEllipseCheckedFillPressed",
        "ToggleButtonBackgroundChecked",
        "ToggleButtonBackgroundCheckedPointerOver",
        "ToggleButtonBackgroundCheckedPressed",
    ];

    static readonly string[] InkKeys =
    [
        "ToggleSwitchKnobFillOn",
        "ToggleSwitchKnobFillOnPointerOver",
        "ToggleSwitchKnobFillOnPressed",
        "CheckBoxCheckGlyphForegroundChecked",
        "CheckBoxCheckGlyphForegroundCheckedPointerOver",
        "CheckBoxCheckGlyphForegroundCheckedPressed",
        "AccentButtonForeground",
        "AccentButtonForegroundPointerOver",
        "AccentButtonForegroundPressed",
        "RadioButtonCheckGlyphFill",
        "RadioButtonCheckGlyphFillPointerOver",
        "RadioButtonCheckGlyphFillPressed",
        "ToggleButtonForegroundChecked",
        "ToggleButtonForegroundCheckedPointerOver",
        "ToggleButtonForegroundCheckedPressed",
    ];

    // 色は design/directions/engine.html の A〜D と同じ。そこに無かった組（標準のライト・紙のダーク・アクリルのライト）は
    // 同じ考え方で足した（標準のライトは Windows の設定アプリのライト、紙のダークは墨色の紙に淡い青墨）
    static readonly Dictionary<(LookStyle, bool), Dictionary<string, Color>> Palettes = new()
    {
        [(LookStyle.Standard, true)] = Palette(
            text1: 0xEBFFFFFF, text2: 0xADFFFFFF, text3: 0x8CFFFFFF, accent: 0xFF6AB0E8, ink: 0xFF111111,
            page: 0x00000000, titleBar: 0x00000000, navPane: 0x00000000,
            list: 0x0DFFFFFF, rowHover: 0x08FFFFFF, rowSelected: 0x0DFFFFFF, rowBorder: 0x1F000000,
            detail: 0x0DFFFFFF, frame: 0x00000000, ring: 0x99FFFFFF,
            navSelected: 0x0FFFFFFF, navHover: 0x0AFFFFFF, navText: 0xDBFFFFFF, caution: 0xFFE3B27A,
            sampleSurface: 0xFFF4F3EF,
            content: 0x4C3A3A3A, contentBorder: 0x19000000),
        [(LookStyle.Standard, false)] = Palette(
            text1: 0xE4000000, text2: 0x9E000000, text3: 0x80000000, accent: 0xFF1F5FA8, ink: 0xFFFFFFFF,
            page: 0x00000000, titleBar: 0x00000000, navPane: 0x00000000,
            list: 0xB3FFFFFF, rowHover: 0x06000000, rowSelected: 0xB3FFFFFF, rowBorder: 0x0F000000,
            detail: 0xB3FFFFFF, frame: 0x00000000, ring: 0x8A000000,
            navSelected: 0x0A000000, navHover: 0x06000000, navText: 0xE4000000, caution: 0xFF9A5B00,
            sampleSurface: 0xFFFFFFFF,
            content: 0x80FFFFFF, contentBorder: 0x0F000000),
        [(LookStyle.Paper, false)] = Palette(
            text1: 0xFF2A2722, text2: 0xFF6E675C, text3: 0xFF8A8274, accent: 0xFF2B4C70, ink: 0xFFF3EFE6,
            page: 0xFFE9E4D7, titleBar: 0x00000000, navPane: 0x00000000,
            list: 0x00000000, rowHover: 0x0A3C321E, rowSelected: 0x1A8A6A3C, rowBorder: 0x00000000,
            detail: 0xFFFAF8F2, frame: 0x00000000, ring: 0xFF8A8274,
            navSelected: 0x1F8A6A3C, navHover: 0x0D3C321E, navText: 0xFF3D3933, caution: 0xFF9A6A2E,
            sampleSurface: 0xFFFFFFFF,
            content: 0xFFF6F3EC, contentBorder: 0x14000000, band: 0x2E8A6A3C),
        [(LookStyle.Paper, true)] = Palette(
            text1: 0xFFECE6DA, text2: 0xFFB4AC9E, text3: 0xFF8E8678, accent: 0xFF9DB8D8, ink: 0xFF1B1A17,
            page: 0xFF1A1916, titleBar: 0x00000000, navPane: 0x00000000,
            list: 0x00000000, rowHover: 0x0AFFF8E8, rowSelected: 0x1FE8D8BC, rowBorder: 0x00000000,
            detail: 0xFF2A2824, frame: 0x00000000, ring: 0xFF8E8678,
            navSelected: 0x1CE8D8BC, navHover: 0x0AFFF8E8, navText: 0xFFD8D1C4, caution: 0xFFD9A55A,
            sampleSurface: 0xFFF4F1EA,
            content: 0xFF25231F, contentBorder: 0x40000000, band: 0x24E8D8BC),
        [(LookStyle.Acrylic, true)] = Palette(
            text1: 0xEBFFFFFF, text2: 0xB3FFFFFF, text3: 0x8CFFFFFF, accent: 0xFF6AB0E8, ink: 0xFF111111,
            page: 0x00000000, titleBar: 0x00000000, navPane: 0x00000000,
            list: 0x0EFFFFFF, rowHover: 0x0AFFFFFF, rowSelected: 0x0EFFFFFF, rowBorder: 0x00000000,
            detail: 0x0EFFFFFF, frame: 0x00000000, ring: 0x99FFFFFF,
            navSelected: 0x12FFFFFF, navHover: 0x0AFFFFFF, navText: 0xDBFFFFFF, caution: 0xFFE3B27A,
            sampleSurface: 0xFFF4F3EF,
            content: 0x14FFFFFF, contentBorder: 0x19000000),
        [(LookStyle.Acrylic, false)] = Palette(
            text1: 0xE4000000, text2: 0xA3000000, text3: 0x80000000, accent: 0xFF1F5FA8, ink: 0xFFFFFFFF,
            page: 0x00000000, titleBar: 0x00000000, navPane: 0x00000000,
            list: 0x80FFFFFF, rowHover: 0x08000000, rowSelected: 0x80FFFFFF, rowBorder: 0x00000000,
            detail: 0x80FFFFFF, frame: 0x00000000, ring: 0x8A000000,
            navSelected: 0x0F000000, navHover: 0x08000000, navText: 0xE4000000, caution: 0xFF9A5B00,
            sampleSurface: 0xFFFFFFFF,
            content: 0x59FFFFFF, contentBorder: 0x0F000000),
        [(LookStyle.Deep, true)] = Palette(
            text1: 0xFFDCEBF5, text2: 0xFF93B2C6, text3: 0xFF7D9BB2, accent: 0xFF8FD6EC, ink: 0xFF0B2135,
            page: 0xFF03101A, titleBar: 0xFF030E17, navPane: 0xFF030E17,
            list: 0x401E5A80, rowHover: 0x1A5AA0C8, rowSelected: 0x9E1A5A82, rowBorder: 0x00000000,
            detail: 0x00000000, frame: 0xC7000000, ring: 0xFF6E8FA6,
            navSelected: 0xFF0C2A40, navHover: 0xFF071B2A, navText: 0xFFA3BCCD, caution: 0xFFE0B784,
            sampleSurface: 0xFFF4F3EF,
            content: 0x00000000, contentBorder: 0x00000000),
    };
}

/// <summary>色を付けたアクリル。ほかの窓を触っている間も、アクリルのまま（標準では単色に落ちる）。</summary>
public sealed partial class TintedAcrylic(Color tint, float tintOpacity, float luminosityOpacity, bool dark) : SystemBackdrop
{
    DesktopAcrylicController? _controller;
    SystemBackdropConfiguration? _config;

    protected override void OnTargetConnected(ICompositionSupportsSystemBackdrop target, XamlRoot xamlRoot)
    {
        base.OnTargetConnected(target, xamlRoot);
        _config = new SystemBackdropConfiguration
        {
            IsInputActive = true,
            Theme = dark ? SystemBackdropTheme.Dark : SystemBackdropTheme.Light,
        };
        _controller = new DesktopAcrylicController
        {
            Kind = DesktopAcrylicKind.Base,
            TintColor = tint,
            TintOpacity = tintOpacity,
            LuminosityOpacity = luminosityOpacity,
            FallbackColor = dark ? Color.FromArgb(255, 0x20, 0x22, 0x26) : Color.FromArgb(255, 0xEE, 0xEE, 0xEE),
        };
        _controller.AddSystemBackdropTarget(target);
        _controller.SetSystemBackdropConfiguration(_config);
    }

    /// <summary>窓の明るさが変わった知らせ。明るさは上の設定で決めているので、何もしない（標準の処理は、窓ができる前に変えたとき例外になる）。</summary>
    protected override void OnDefaultSystemBackdropConfigurationChanged(ICompositionSupportsSystemBackdrop target, XamlRoot xamlRoot) { }

    protected override void OnTargetDisconnected(ICompositionSupportsSystemBackdrop target)
    {
        _controller?.RemoveSystemBackdropTarget(target);
        _controller?.Dispose();
        _controller = null;
        base.OnTargetDisconnected(target);
    }
}

/// <summary>パネルだけの設定（スタイル・モード・窓の位置と大きさ）。panel-winui.json（本体は読まない）。</summary>
public static class Prefs
{
    const string Name = "panel-winui.json";

    static JsonObject Read() => KasaneFiles.ReadObject(Name) ?? new JsonObject();

    static void Change(Action<JsonObject> change)
    {
        var p = Read();
        change(p);
        try
        {
            KasaneFiles.Write(Name, p);
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            // 残せなくても、パネルは続ける
        }
    }

    /// <summary>スタイル（標準は「標準」）。前の版の "look"（dark / light / acrylic）も読み替える。</summary>
    public static LookStyle Style
    {
        get
        {
            var p = Read();
            if (Enum.TryParse<LookStyle>(Live.Str(p, "style", ""), true, out var s) && s != LookStyle.Deep) return s;
            return Live.Str(p, "look", "") switch
            {
                "light" => LookStyle.Paper,
                "acrylic" => LookStyle.Acrylic,
                _ => LookStyle.Standard,
            };
        }
        set => Change(p =>
        {
            p["style"] = value.ToString().ToLowerInvariant();
            p.Remove("look");
        });
    }

    /// <summary>ライトかダーク（標準はシステム設定に従う）。</summary>
    public static LookMode Mode
    {
        get
        {
            var p = Read();
            if (Enum.TryParse<LookMode>(Live.Str(p, "mode", ""), true, out var m)) return m;
            return Live.Str(p, "look", "") switch
            {
                "light" => LookMode.Light,
                "dark" => LookMode.Dark,
                _ => LookMode.System,
            };
        }
        set => Change(p =>
        {
            p["mode"] = value.ToString().ToLowerInvariant();
            p.Remove("look");
        });
    }

    /// <summary>パネルだけの設定が変わった。</summary>
    public static event Action? Changed;

    /// <summary>
    /// 背景の形の見本にポイントしたとき: "highlight"（標準。訳した後のまま、塗った範囲を薄く強調）か、
    /// "zebra"（訳す前の上に、塗った範囲を縞で。前の見せ方）。
    /// </summary>
    public static string SampleHover
    {
        get => Live.Str(Read(), "sample_hover", "highlight") == "zebra" ? "zebra" : "highlight";
        set
        {
            Change(p => p["sample_hover"] = value);
            Changed?.Invoke();
        }
    }

    /// <summary>表示の頁の小さな窓の後ろ: "thin"（地より少しだけ沈める。標準）、"none"（何も敷かない）、"clear"（窓の地まで透かす）。</summary>
    public static string Stage
    {
        get => Live.Str(Read(), "stage", "thin") switch
        {
            "none" => "none",
            "clear" => "clear",
            _ => "thin",
        };
        set
        {
            Change(p => p["stage"] = value);
            Changed?.Invoke();
        }
    }

    /// <summary>設定の説明を、いつも行の中に出すか（標準は出さず、ポイントしたときに一言で出す）。入り切りは開発者向けの頁。</summary>
    public static bool NotesAlways
    {
        get => Live.Bool(Read(), "notes_always", false);
        set
        {
            Change(p => p["notes_always"] = value);
            Changed?.Invoke();
        }
    }

    /// <summary>
    /// 試作中の物（neo とその設定、表示の頁の「英文で試す」）を出すか。標準は出さない。入り切りは開発者向けの頁。
    /// </summary>
    public static bool Trials
    {
        get => Live.Bool(Read(), "trials", false);
        set
        {
            Change(p => p["trials"] = value);
            Changed?.Invoke();
        }
    }

    /// <summary>見本に、敷いた背景の広さの点線と、作り直した所を出すか（「範囲」のボタンか、見本の右クリックで入り切り。標準は出さない）。</summary>
    public static bool SampleRange
    {
        get => Live.Bool(Read(), "sample_range", false);
        set => Change(p => p["sample_range"] = value);
    }

    /// <summary>表示の頁の見本に、自分の画面から作った絵を使うか（標準は使わず、パネルに入っている絵）。次に開いたときから効く。</summary>
    public static bool OwnSample
    {
        get => Live.Bool(Read(), "own_sample", false);
        set => Change(p => p["own_sample"] = value);
    }

    /// <summary>作り直した所の強調の色: "light"（水色。標準）か "blue"（青）。</summary>
    public static string SampleColor
    {
        get => Live.Str(Read(), "sample_color", "light") == "blue" ? "blue" : "light";
        set
        {
            Change(p => p["sample_color"] = value);
            Changed?.Invoke();
        }
    }

    /// <summary>
    /// 狭い窓で本文の上に重ねて開いた左の列の地: "solid"（単色でほんの少し透ける。標準）、"clear"（単色でもう少し透ける）、
    /// "frost"（薄いすりガラス）。
    /// </summary>
    public static string PaneOverlay
    {
        get => Live.Str(Read(), "pane_overlay", "solid") switch { "clear" => "clear", "frost" => "frost", _ => "solid" };
        set
        {
            Change(p => p["pane_overlay"] = value);
            Changed?.Invoke();
        }
    }

    /// <summary>
    /// 狭い窓で本文の上に重ねて開いた左の列の形: "rail"（アイコンの列は窓の地のまま、本文に重なる所だけを、
    /// 本文の面と同じ角と縁の板にする。標準）か "full"（列全体を塗る）。
    /// </summary>
    public static string PaneShape
    {
        get => Live.Str(Read(), "pane_shape", "rail") == "full" ? "full" : "rail";
        set
        {
            Change(p => p["pane_shape"] = value);
            Changed?.Invoke();
        }
    }

    /// <summary>板の形（"rail"）で開いた左の列の字: "inset"（板の縁から少し離す。標準）か "center"（板の真ん中）。</summary>
    public static string PaneLabels
    {
        get => Live.Str(Read(), "pane_labels", "inset") == "center" ? "center" : "inset";
        set
        {
            Change(p => p["pane_labels"] = value);
            Changed?.Invoke();
        }
    }

    /// <summary>
    /// 設定の行にマウスを乗せたとき: "line"（字から離れた操作へ線を引く。標準）、"rest"（線に加えて、普段も全部の行に
    /// 灰色の線をうっすら）、"glow"（行全体をうっすら照らす）、"both"（線と照らす）、"off"。
    /// </summary>
    public static string RowHover
    {
        get => Live.Str(Read(), "row_hover", "line") switch
        {
            "rest" => "rest",
            "glow" => "glow",
            "both" => "both",
            "off" => "off",
            _ => "line",
        };
        set
        {
            Change(p => p["row_hover"] = value);
            Changed?.Invoke();
        }
    }

    /// <summary>
    /// 行に乗せたときの線の伸び方: "near"（マウスに近い端から遠い端へ。標準）、"both"（両端から同時に）、
    /// "text"（項目の字の側から操作へ）、"fade"（引かずに、線全体がうっすら浮かぶ）。
    /// </summary>
    public static string RowLineFrom
    {
        get => Live.Str(Read(), "row_line_from", "near") switch
        {
            "both" => "both",
            "text" => "text",
            "fade" => "fade",
            _ => "near",
        };
        set
        {
            Change(p => p["row_line_from"] = value);
            Changed?.Invoke();
        }
    }

    /// <summary>行にマウスを乗せてから、線（や照らす光）が出始めるまでの待ち（ミリ秒。標準は 0）。</summary>
    public static int RowLineDelay
    {
        get => int.TryParse(Live.Str(Read(), "row_line_delay", "0"), out var ms) ? Math.Clamp(ms, 0, 3000) : 0;
        set
        {
            Change(p => p["row_line_delay"] = value.ToString());
            Changed?.Invoke();
        }
    }

    /// <summary>開発者向けの頁で、どちらを見ているか: "kasane"（kasane の動き）・"panel"（このパネルの見た目・配置）・"neo"（黒い窓）。</summary>
    public static string DevPart
    {
        get => Live.Str(Read(), "dev_part", "kasane") switch { "panel" => "panel", "neo" => "neo", _ => "kasane" };
        set => Change(p => p["dev_part"] = value);
    }

    /// <summary>表示の頁の見本をしまっているか（題の帯だけを残す）。</summary>
    public static bool SampleFolded
    {
        get => Live.Bool(Read(), "sample_folded", false);
        set => Change(p => p["sample_folded"] = value);
    }

    /// <summary>縦長の見本をしまっているか（左の見本とは別に選べる）。</summary>
    public static bool TallFolded
    {
        get => Live.Bool(Read(), "tall_folded", false);
        set => Change(p => p["tall_folded"] = value);
    }

    /// <summary>
    /// 見本の帯（題・説明・3 つの印の載る所）の濃さ（%。60〜100、標準は 80）。薄いほど後ろの絵が透け、100 で透かさない。
    /// ユーザーは 70・80・85・100 のどれも好きと言い、開発者向けの頁で変えられる形にした。標準は説明の字も載るので 80（2026-12-26）。
    /// </summary>
    public static int SampleBand
    {
        get => int.TryParse(Live.Str(Read(), "sample_band", "80"), out var percent) ? Math.Clamp(percent, 60, 100) : 80;
        set
        {
            Change(p => p["sample_band"] = value.ToString());
            Changed?.Invoke();
        }
    }

    /// <summary>「英文で試す」の窓の出る所: "side"（パネルの横。標準）・"center"（マウスのある画面の真ん中）・"mouse"（押したマウスのそば）。</summary>
    public static string EnglishPlace
    {
        get => Live.Str(Read(), "english_place", "side") switch { "center" => "center", "mouse" => "mouse", _ => "side" };
        set => Change(p => p["english_place"] = value);
    }

    /// <summary>「英文で試す」の窓を、つかんで変えた大きさ（DIP。変えていなければ null で、置き場所に合わせる）。</summary>
    public static Windows.Graphics.SizeInt32? EnglishSize
    {
        get
        {
            if (Read()["english_size"] is not JsonArray { Count: 2 } a) return null;
            var (w, h) = ((int)(Live.Num(a[0]) ?? 0), (int)(Live.Num(a[1]) ?? 0));
            return w > 0 && h > 0 ? new(w, h) : null;
        }
        set => Change(p =>
        {
            if (value is { } s) p["english_size"] = new JsonArray(s.Width, s.Height);
            else p.Remove("english_size");
        });
    }

    public static string SamplePlace
    {
        get => Live.Str(Read(), "sample_place", "mouse") == "side" ? "side" : "mouse";
        set => Change(p => p["sample_place"] = value);
    }

    /// <summary>見本を帯から引き離すとき・戻すときのアニメーション: "film"（小。垂れた縁が戻るだけ。標準）・"water"（大。帯の縁が波立つ）。</summary>
    public static string SampleMotion
    {
        get => Live.Str(Read(), "sample_motion", "film") == "water" ? "water" : "film";
        set => Change(p => p["sample_motion"] = value);
    }

    /// <summary>表示の頁で、どのタブを見ているか: "how"（表示のしかた）・"look"（訳文の見た目）・"fit"（収まらないとき）。</summary>
    public static string DisplayPart
    {
        get => Live.Str(Read(), "display_part", "how") switch
        {
            "look" => "look",
            "fit" => "fit",
            _ => "how",
        };
        set => Change(p => p["display_part"] = value);
    }

    /// <summary>
    /// 帯（スライダー）へ引く線の終わり: "bracket"（帯の手前で「[」の形に止める。標準）、"tick"（「|」で止める）、
    /// "gap"（帯の手前で少し空ける）、
    /// "touch"（帯の端まで）。帯の線とつなぐ線が同じ高さなので、続いて見えて、どこからが帯か分からなくならないように。
    /// </summary>
    public static string RowLineBar
    {
        get => Live.Str(Read(), "row_line_bar", "bracket") switch
        {
            "tick" => "tick",
            "gap" => "gap",
            "touch" => "touch",
            _ => "bracket",
        };
        set
        {
            Change(p => p["row_line_bar"] = value);
            Changed?.Invoke();
        }
    }

    /// <summary>
    /// 帯（スライダー）と、手前の「[」の腕の先との間（DIP。0〜12、標準は 2: 腕（3）より短いと、「[」が帯の端をつかんで
    /// 見え、どれへの線か分かる。6 以上だと離れた印に見える。0 だと腕が帯の丸い端に付きそうで窮屈）。空けるだけの
    /// 形では、線の先と帯の間がこれ + 4。
    /// </summary>
    public static int RowLineBarGap
    {
        get => int.TryParse(Live.Str(Read(), "row_line_bar_gap", "2"), out var gap) ? Math.Clamp(gap, 0, 12) : 2;
        set
        {
            Change(p => p["row_line_bar_gap"] = value.ToString());
            Changed?.Invoke();
        }
    }

    /// <summary>行に乗せたときの線の両端に、小さな四角い印を付けるか（標準は付ける）。</summary>
    public static bool RowLineMarks
    {
        get => Live.Bool(Read(), "row_line_marks", true);
        set
        {
            Change(p => p["row_line_marks"] = value);
            Changed?.Invoke();
        }
    }

    /// <summary>
    /// 操作が一つだけの行にも線を引くか（標準は引かない: 行が一つの面に分かれていて、操作が一つなら、どれの操作か
    /// 迷わない）。
    /// </summary>
    public static bool RowLineAll
    {
        get => Live.Bool(Read(), "row_line_all", false);
        set
        {
            Change(p => p["row_line_all"] = value);
            Changed?.Invoke();
        }
    }

    /// <summary>ボタンやアイコンの弾む動き（標準は入。Windows の「アニメーション効果」が切なら、入でも動かない）。Services/Bounce.cs</summary>
    public static bool Bounce
    {
        get => Live.Bool(Read(), "bounce", true);
        set => Change(p => p["bounce"] = value);
    }

    /// <summary>左の列を開いているか（閉じるとアイコンだけ）。</summary>
    public static bool PaneOpen
    {
        get => Live.Bool(Read(), "pane_open", true);
        set => Change(p => p["pane_open"] = value);
    }

    /// <summary>試作の窓で、始め方の見本をもう見せなくてよいか（1 度でも窓を訳せたら）。</summary>
    public static bool Learned
    {
        get => Live.Bool(Read(), "learned", false);
        set => Change(p => p["learned"] = value);
    }

    /// <summary>試作の窓で、はじめての人への短い説明を、もう見せた場面。</summary>
    public static string[] Met
    {
        get => Read()["met"] is JsonArray a ? [.. a.Select(x => x?.GetValue<string>() ?? "")] : [];
        set => Change(p => p["met"] = new JsonArray([.. value.Select(v => (JsonNode)v)]));
    }

    /// <summary>試作の窓の、置いた場所（画面の画素）と、たたんだとき・開いたときの大きさ（DIP）。</summary>
    public static int[] Neo
    {
        get => Read()["neo"] is JsonArray { Count: 6 } a ? [.. a.Select(x => (int)(Live.Num(x) ?? 0))] : [];
        set => Change(p => p["neo"] = new JsonArray([.. value.Select(v => (JsonNode)v)]));
    }

    /// <summary>黒い窓を、キーで呼び出すか（標準は入。「試作中のものを表示」を入れたときだけ、どのアプリの上でも効くキーを取る）。</summary>
    public static bool NeoCall
    {
        get => Live.Bool(Read(), "neo_call", true);
        set => Change(p => p["neo_call"] = value);
    }

    /// <summary>黒い窓を呼び出すキー（Services/Shortcut.cs の Chord の形）。</summary>
    public static string NeoKey
    {
        get => Live.Str(Read(), "neo_key", "Ctrl + Alt + K");
        set => Change(p => p["neo_key"] = value);
    }

    /// <summary>黒い窓の、訳し始めの動き（Controls/Onset.cs の Ways）。</summary>
    public static string NeoStart
    {
        get => Live.Str(Read(), "neo_start", "bloom");
        set
        {
            Change(p => p["neo_start"] = value);
            Changed?.Invoke();
        }
    }

    /// <summary>中を見る場面で、段の名前の札が、矢印の左右に付いてくるか（切なら、段ごとに決まった場所）。</summary>
    public static bool NeoFollow
    {
        get => Live.Bool(Read(), "neo_follow", true);
        set
        {
            Change(p => p["neo_follow"] = value);
            Changed?.Invoke();
        }
    }

    /// <summary>止まっている間は、黒い窓の最初の画面のどこを押しても起動するか（標準は入。題名の帯と、右下の「中を見る」は除く）。</summary>
    public static bool NeoPress
    {
        get => Live.Bool(Read(), "neo_press", true);
        set
        {
            Change(p => p["neo_press"] = value);
            Changed?.Invoke();
        }
    }

    /// <summary>黒い窓を、いつもほかの窓の手前に置くか（標準は切）。</summary>
    public static bool NeoTop
    {
        get => Live.Bool(Read(), "neo_top", false);
        set
        {
            Change(p => p["neo_top"] = value);
            Changed?.Invoke();
        }
    }

    /// <summary>黒い窓の上の帯に、見た目を切り替えて比べる印（Knobs）を並べるか（標準は切）。</summary>
    public static bool NeoTools
    {
        get => Live.Bool(Read(), "neo_tools", false);
        set
        {
            Change(p => p["neo_tools"] = value);
            Changed?.Invoke();
        }
    }

    /// <summary>窓の位置と大きさ（画面の画素）。</summary>
    public static Windows.Graphics.RectInt32? Bounds
    {
        get
        {
            if (Read()["window"] is not JsonArray a || a.Count != 4) return null;
            var v = a.Select(x => (int)(Live.Num(x) ?? 0)).ToArray();
            return v[2] < 200 || v[3] < 200 ? null : new Windows.Graphics.RectInt32(v[0], v[1], v[2], v[3]);
        }
        set => Change(p =>
        {
            if (value is { } r) p["window"] = new JsonArray(r.X, r.Y, r.Width, r.Height);
        });
    }
}
