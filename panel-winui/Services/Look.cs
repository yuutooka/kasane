using System.Text.Json.Nodes;
using Microsoft.UI;
using Microsoft.UI.Composition;
using Microsoft.UI.Composition.SystemBackdrops;
using Microsoft.UI.Windowing;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Media;
using Windows.UI;
using Windows.UI.ViewManagement;

namespace Kasane.Panel.Services;

/// <summary>パネルの外観（design/directions の A〜D）。</summary>
public enum LookKind
{
    /// <summary>Windows の設定に合わせて、ダークかライト</summary>
    System,
    /// <summary>A: Windows の標準の部品と Mica、差し色は深い青</summary>
    Dark,
    /// <summary>C: 明るい紙の地に青墨の差し色</summary>
    Light,
    /// <summary>B: 奥へ続く深い水の上に、透ける青の面と黒い細い枠（いまは選択肢に出さない）</summary>
    Deep,
    /// <summary>D: 後ろの画面がぼけて透けるアクリル</summary>
    Acrylic,
}

/// <summary>
/// 外観を当てはめる: 窓の地（Mica・アクリル・単色・深い水の絵）、ブラシの色、題名の帯のボタンの色、面の角と間。
/// 選んだ外観は panel-winui.json に残す（本体は読まない）。
/// </summary>
public static class Look
{
    public static LookKind Chosen { get; private set; } = LookKind.System;
    public static LookKind Actual { get; private set; } = LookKind.Dark;

    /// <summary>外観が変わった（面の角や間を合わせる部品が聞く）。</summary>
    public static event Action? Applied;

    /// <summary>面の角の丸み。</summary>
    public static double Radius => Actual == LookKind.Deep ? 0 : 4;
    /// <summary>一覧の行どうしの間（標準とアクリルは Windows の設定のように少し空ける）。</summary>
    public static double RowGap => Actual is LookKind.Dark or LookKind.Acrylic ? 2 : 0;
    /// <summary>行に縁を付けるか（標準だけ）。</summary>
    public static bool RowEdge => Actual == LookKind.Dark;
    /// <summary>一覧のまわりに黒い細い枠（深い青だけ）。</summary>
    public static bool GroupFrame => Actual == LookKind.Deep;

    static Window? _window;
    static FrameworkElement? _root;
    static readonly UISettings _ui = new();

    public static readonly (LookKind Kind, string Label)[] Choices =
    [
        (LookKind.System, "システム設定に従う"),
        (LookKind.Dark, "ダーク"),
        (LookKind.Light, "ライト"),
        (LookKind.Acrylic, "アクリル"),
    ];

    public static void Init(Window window, FrameworkElement root)
    {
        _window = window;
        _root = root;
        Chosen = Prefs.Look;
        _ui.ColorValuesChanged += (_, _) => window.DispatcherQueue.TryEnqueue(() =>
        {
            if (Chosen == LookKind.System) Apply();
        });
        Apply();
    }

    public static void Set(LookKind kind)
    {
        Chosen = kind;
        Prefs.Look = kind;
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
        Actual = Chosen == LookKind.System ? (SystemIsDark() ? LookKind.Dark : LookKind.Light) : Chosen;
        _root.RequestedTheme = Actual == LookKind.Light ? ElementTheme.Light : ElementTheme.Dark;

        var palette = Palettes[Actual];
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

        _window.SystemBackdrop = Actual switch
        {
            LookKind.Dark => new MicaBackdrop { Kind = MicaKind.Base },
            LookKind.Acrylic => new TintedAcrylic(Color.FromArgb(255, 0x1C, 0x1E, 0x22), 0.62f, 0.80f),
            _ => null,
        };

        var bar = _window.AppWindow.TitleBar;
        var dark = Actual != LookKind.Light;
        var fg = palette["Text1Brush"];
        bar.ButtonForegroundColor = Color.FromArgb(255, fg.R, fg.G, fg.B);
        bar.ButtonHoverForegroundColor = bar.ButtonForegroundColor;
        bar.ButtonPressedForegroundColor = bar.ButtonForegroundColor;
        bar.ButtonInactiveForegroundColor = palette["Text3Brush"];
        bar.ButtonBackgroundColor = Colors.Transparent;
        bar.ButtonInactiveBackgroundColor = Colors.Transparent;
        bar.ButtonHoverBackgroundColor = dark ? Color.FromArgb(0x18, 255, 255, 255) : Color.FromArgb(0x10, 0, 0, 0);
        bar.ButtonPressedBackgroundColor = dark ? Color.FromArgb(0x10, 255, 255, 255) : Color.FromArgb(0x0A, 0, 0, 0);

        Applied?.Invoke();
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

    /// <summary>今の外観での色（コードで部品に塗るとき）。</summary>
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
        uint navSelected, uint navHover, uint navText, uint caution, uint sampleSurface)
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
    ];

    // 色は design/directions/engine.html の A〜D と同じ
    static readonly Dictionary<LookKind, Dictionary<string, Color>> Palettes = new()
    {
        [LookKind.Dark] = Palette(
            text1: 0xEBFFFFFF, text2: 0xADFFFFFF, text3: 0x8CFFFFFF, accent: 0xFF6AB0E8, ink: 0xFF111111,
            page: 0x00000000, titleBar: 0x00000000, navPane: 0x00000000,
            list: 0x0DFFFFFF, rowHover: 0x08FFFFFF, rowSelected: 0x0DFFFFFF, rowBorder: 0x1F000000,
            detail: 0x0DFFFFFF, frame: 0x00000000, ring: 0x99FFFFFF,
            navSelected: 0x0FFFFFFF, navHover: 0x0AFFFFFF, navText: 0xDBFFFFFF, caution: 0xFFE3B27A,
            sampleSurface: 0xFFF4F3EF),
        [LookKind.Light] = Palette(
            text1: 0xFF2A2722, text2: 0xFF6E675C, text3: 0xFF8A8274, accent: 0xFF2B4C70, ink: 0xFFF3EFE6,
            page: 0xFFF3EFE6, titleBar: 0xFFF3EFE6, navPane: 0xFFECE7DB,
            list: 0x00000000, rowHover: 0x0A3C321E, rowSelected: 0x142B4C70, rowBorder: 0x00000000,
            detail: 0xFFFAF8F2, frame: 0x00000000, ring: 0xFF8A8274,
            navSelected: 0x172B4C70, navHover: 0x0D3C321E, navText: 0xFF3D3933, caution: 0xFF9A6A2E,
            sampleSurface: 0xFFFFFFFF),
        [LookKind.Deep] = Palette(
            text1: 0xFFDCEBF5, text2: 0xFF93B2C6, text3: 0xFF7D9BB2, accent: 0xFF8FD6EC, ink: 0xFF0B2135,
            page: 0xFF03101A, titleBar: 0xFF030E17, navPane: 0xFF030E17,
            list: 0x401E5A80, rowHover: 0x1A5AA0C8, rowSelected: 0x9E1A5A82, rowBorder: 0x00000000,
            detail: 0x00000000, frame: 0xC7000000, ring: 0xFF6E8FA6,
            navSelected: 0xFF0C2A40, navHover: 0xFF071B2A, navText: 0xFFA3BCCD, caution: 0xFFE0B784,
            sampleSurface: 0xFFF4F3EF),
        [LookKind.Acrylic] = Palette(
            text1: 0xEBFFFFFF, text2: 0xB3FFFFFF, text3: 0x8CFFFFFF, accent: 0xFF6AB0E8, ink: 0xFF111111,
            page: 0x00000000, titleBar: 0x00000000, navPane: 0x00000000,
            list: 0x0EFFFFFF, rowHover: 0x0AFFFFFF, rowSelected: 0x0EFFFFFF, rowBorder: 0x00000000,
            detail: 0x0EFFFFFF, frame: 0x00000000, ring: 0x99FFFFFF,
            navSelected: 0x12FFFFFF, navHover: 0x0AFFFFFF, navText: 0xDBFFFFFF, caution: 0xFFE3B27A,
            sampleSurface: 0xFFF4F3EF),
    };
}

/// <summary>色を付けたアクリル。ほかの窓を触っている間も、アクリルのまま（標準では単色に落ちる）。</summary>
public sealed partial class TintedAcrylic(Color tint, float tintOpacity, float luminosityOpacity) : SystemBackdrop
{
    DesktopAcrylicController? _controller;
    SystemBackdropConfiguration? _config;

    protected override void OnTargetConnected(ICompositionSupportsSystemBackdrop target, XamlRoot xamlRoot)
    {
        base.OnTargetConnected(target, xamlRoot);
        _config = new SystemBackdropConfiguration { IsInputActive = true, Theme = SystemBackdropTheme.Dark };
        _controller = new DesktopAcrylicController
        {
            Kind = DesktopAcrylicKind.Base,
            TintColor = tint,
            TintOpacity = tintOpacity,
            LuminosityOpacity = luminosityOpacity,
            FallbackColor = Color.FromArgb(255, 0x20, 0x22, 0x26),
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

/// <summary>パネルだけの設定（外観・窓の位置と大きさ）。panel-winui.json（本体は読まない）。</summary>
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

    public static LookKind Look
    {
        get => Enum.TryParse<LookKind>(Live.Str(Read(), "look", "System"), true, out var k) && k != LookKind.Deep ? k : LookKind.System;
        set => Change(p => p["look"] = value.ToString().ToLowerInvariant());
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
