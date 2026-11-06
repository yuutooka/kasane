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
        uint content = 0, uint contentBorder = 0)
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
            ["NavigationViewDefaultPaneBackground"] = C(navPane),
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
            content: 0xFFF6F3EC, contentBorder: 0x14000000),
        [(LookStyle.Paper, true)] = Palette(
            text1: 0xFFECE6DA, text2: 0xFFB4AC9E, text3: 0xFF8E8678, accent: 0xFF9DB8D8, ink: 0xFF1B1A17,
            page: 0xFF1A1916, titleBar: 0x00000000, navPane: 0x00000000,
            list: 0x00000000, rowHover: 0x0AFFF8E8, rowSelected: 0x1FE8D8BC, rowBorder: 0x00000000,
            detail: 0xFF2A2824, frame: 0x00000000, ring: 0xFF8E8678,
            navSelected: 0x1CE8D8BC, navHover: 0x0AFFF8E8, navText: 0xFFD8D1C4, caution: 0xFFD9A55A,
            sampleSurface: 0xFFF4F1EA,
            content: 0xFF25231F, contentBorder: 0x40000000),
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

    /// <summary>見本にポイントしたとき、作り直した所を強調するか（見本の右クリックで入り切り）。</summary>
    public static bool SamplePixels
    {
        get => Live.Bool(Read(), "sample_pixels", true);
        set => Change(p => p["sample_pixels"] = value);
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

    /// <summary>左の列を開いているか（閉じるとアイコンだけ）。</summary>
    public static bool PaneOpen
    {
        get => Live.Bool(Read(), "pane_open", true);
        set => Change(p => p["pane_open"] = value);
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
