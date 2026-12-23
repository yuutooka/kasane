using System.Numerics;
using Kasane.Panel.Services;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Automation.Peers;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml.Shapes;
using Windows.Foundation;
using Color = Windows.UI.Color;
using Path = Microsoft.UI.Xaml.Shapes.Path;

namespace Kasane.Panel.Controls;

/// <summary>背景を作る処理の、どこまでを重ねた絵か（本体が進む順）。</summary>
public enum Stage { Screen, Letters, Fill, Shape, Plate }

/// <summary>
/// 見本の見え方。Shape は背景の形（soft・rect・brush・slip）、Light・Strength は札の色と濃さ、Text は訳文を載せるか、
/// Outline は覆う広さを線で示すか、Tint はその中を薄く明るくするか（小さな絵で、広さが一目で分かるように）、Alone は重ねる物だけ（画面の写しなし）。
/// </summary>
public readonly record struct SampleLook(Stage Stage, string Shape, bool Light, double Strength, bool Text, bool Outline, bool Tint = false, bool Alone = false);

/// <summary>
/// 見本を正面から見た絵。画面の写しの上に、本物の処理の途中の絵（字の所・埋めた色・形で切った背景・札・訳文）を、選んだ段まで重ねる。
/// 後ろの画面だけを上へ送れる: 画面が動いてから訳が追いつくまでの一瞬と同じで、背景と訳文は前の場所に残る。
/// 大きな絵・候補の小さな絵・拡大のどれもこれで描くので、選んだ物と結果が食い違わない。
/// </summary>
public sealed partial class SampleView : UserControl
{
    static readonly Color White = Color.FromArgb(255, 0xF5, 0xF5, 0xF3);

    readonly SampleParts _parts;
    Rect _crop;
    readonly Canvas _world = new();
    readonly Image _screen = new() { Stretch = Stretch.Fill }, _letters = new() { Stretch = Stretch.Fill }, _fill = new() { Stretch = Stretch.Fill };
    /// <summary>形で切った背景。替えるときに前の形と重ねて替わるので 2 枚。</summary>
    readonly Image[] _patches = [new() { Stretch = Stretch.Fill }, new() { Stretch = Stretch.Fill }];
    readonly Rectangle _plate = new(), _plateLine = new() { StrokeThickness = 1 };
    readonly Path _text;
    readonly Dictionary<string, Path> _outlines = [];
    readonly List<ScaleTransform> _scales = [];
    readonly RectangleGeometry _clip = new();
    SampleLook? _look;
    string _patch = "";
    int _front;
    double _shift, _scale;

    /// <param name="crop">見せる所（見本の絵の中の位置）。</param>
    public SampleView(SampleParts parts, Rect? crop = null)
    {
        _parts = parts;
        _crop = crop ?? new Rect(0, 0, SampleParts.Width, SampleParts.Height);
        IsTabStop = false;
        AutomationProperties.SetAccessibilityView(this, AccessibilityView.Raw);
        foreach (var image in new[] { _screen, _letters, _fill, _patches[0], _patches[1] }) _world.Children.Add(image);
        _world.Children.Add(_plate);
        _world.Children.Add(_plateLine);
        foreach (var name in new[] { "mask", "soft", "rect", "brush", "slip" })
        {
            var line = _outlines[name] = parts.Outline(name, out var size);
            line.Stroke = new SolidColorBrush(White);
            line.StrokeThickness = 1;
            line.Opacity = 0;
            _scales.Add(size);
            _world.Children.Add(line);
        }
        _text = parts.Outline("translated", out var scale);
        _scales.Add(scale);
        _world.Children.Add(_text);
        foreach (var part in new UIElement[] { _letters, _fill, _patches[0], _patches[1], _plate, _plateLine, _text }) part.Opacity = 0;
        Content = _world;
        Clip = _clip;
        SizeChanged += (_, _) => Place();
    }

    /// <summary>見せる所（見本の絵の中の位置）。</summary>
    public Rect Crop
    {
        get => _crop;
        set
        {
            if (_crop == value) return;
            _crop = value;
            Place();
        }
    }

    /// <summary>この絵の縦と横の比（高さ ÷ 幅）。</summary>
    public double Ratio => _crop.Height / _crop.Width;

    /// <summary>後ろの画面を上へ送った量（見本の絵の画素。0 は止まっている）。</summary>
    public double Shift
    {
        get => _shift;
        set
        {
            _shift = value;
            _screen.Translation = new Vector3(0, (float)(-value * _scale), 0);
        }
    }

    /// <summary>縦に引いて動かせることを、矢印の形で示す。</summary>
    public void ShowDraggable() => ProtectedCursor = Microsoft.UI.Input.InputSystemCursor.Create(Microsoft.UI.Input.InputSystemCursorShape.SizeNorthSouth);

    /// <summary>見本の絵の 1 画素が、出ている大きさでいくつか。</summary>
    public double PixelSize => _scale;

    public void Show(SampleLook look, double ms = 180)
    {
        if (_look == look) return;
        var first = _look is null;
        _look = look;
        if (first) ms = 0;
        var laid = look.Stage >= Stage.Shape;
        Fade.To(_screen, look.Alone ? 0 : 1, ms);
        Fade.To(_letters, look.Stage == Stage.Letters ? 1 : 0, ms);
        Fade.To(_fill, look.Stage == Stage.Fill ? 1 : 0, ms);
        if (laid && _patch != look.Shape)
        {
            _patch = look.Shape;
            _front = 1 - _front;
            Load();
        }
        Fade.To(_patches[_front], laid ? 1 : 0, ms);
        Fade.To(_patches[1 - _front], 0, ms);
        var plate = laid && look.Shape == "slip";
        _plate.Fill = new SolidColorBrush(look.Light ? Color.FromArgb(255, 236, 239, 244) : Color.FromArgb(255, 22, 24, 30)); // ground.rs の SLIP_LIGHT・SLIP_DARK
        Fade.To(_plate, plate ? look.Strength : 0, first ? 0 : Math.Min(ms, 120));
        _plateLine.Stroke = new SolidColorBrush(White);
        Fade.To(_plateLine, plate && look.Outline ? 0.9 : 0, ms);
        _text.Fill = new SolidColorBrush(plate && look.Light ? Color.FromArgb(255, 22, 24, 30) : Color.FromArgb(255, 236, 239, 244));
        Fade.To(_text, laid && look.Text ? 1 : 0, ms);
        var outline = !look.Outline ? "" : look.Stage is Stage.Letters or Stage.Fill ? "mask" : laid && !plate ? look.Shape : "";
        foreach (var (name, line) in _outlines)
        {
            line.Fill = look.Tint ? new SolidColorBrush(Color.FromArgb(0x24, 255, 255, 255)) : null;
            Fade.To(line, name == outline ? 0.9 : 0, ms);
        }
    }

    void Load()
    {
        if (_scale <= 0) return;
        var pixels = SampleParts.Width * _scale * (XamlRoot?.RasterizationScale ?? 1);
        _screen.Source = _parts.Picture("screen", pixels);
        _letters.Source = _parts.Picture("mask", pixels);
        _fill.Source = _parts.Picture("fill", pixels);
        if (_patch != "") _patches[_front].Source = _parts.Picture(_patch, pixels);
    }

    void Place()
    {
        if (ActualWidth <= 0 || ActualHeight <= 0) return;
        _clip.Rect = new Rect(0, 0, ActualWidth, ActualHeight);
        _scale = ActualWidth / _crop.Width;
        Lay(_screen, new Rect(0, -_parts.Margin, SampleParts.Width, SampleParts.Height + _parts.Margin * 2));
        var all = new Rect(0, 0, SampleParts.Width, SampleParts.Height);
        foreach (var image in new[] { _letters, _fill, _patches[0], _patches[1] }) Lay(image, all);
        Lay(_plate, _parts.Plate);
        Lay(_plateLine, _parts.Plate);
        foreach (var scale in _scales) scale.ScaleX = scale.ScaleY = _scale;
        foreach (var path in _outlines.Values.Append(_text))
        {
            Canvas.SetLeft(path, -_crop.X * _scale);
            Canvas.SetTop(path, -_crop.Y * _scale);
        }
        Load();
        Shift = _shift;

        void Lay(FrameworkElement part, Rect at)
        {
            part.Width = at.Width * _scale;
            part.Height = at.Height * _scale;
            Canvas.SetLeft(part, (at.X - _crop.X) * _scale);
            Canvas.SetTop(part, (at.Y - _crop.Y) * _scale);
        }
    }
}
