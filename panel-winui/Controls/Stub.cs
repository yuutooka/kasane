using System.Numerics;
using Kasane.Panel.Services;
using Microsoft.UI.Composition;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Hosting;
using Microsoft.UI.Xaml.Markup;
using Microsoft.UI.Xaml.Media;
using Windows.Foundation;
using Color = Windows.UI.Color;

namespace Kasane.Panel.Controls;

/// <summary>
/// 紙の面に刷る名札（名前と、いまの値）。紙と一緒に傾くので、字も絵の一部に見える。寝かせた紙では縦が 0.64 倍に縮むので、
/// 道路の字と同じく、縦に伸ばして刷る。触れた・選んだときは、黒い字の白い面が左から入れ替わる（下の帯 PowerBand と同じ返り方）。
/// </summary>
public sealed partial class Stub : Grid
{
    /// <summary>白い面が渡り切る長さ（ms）。</summary>
    const double Ms = 160;

    static readonly Windows.UI.ViewManagement.UISettings System = new();
    static readonly SolidColorBrush White = new(Color.FromArgb(255, 0xF5, 0xF5, 0xF3)), Black = new(Color.FromArgb(255, 0x0B, 0x0E, 0x10)),
        Soft = new(Color.FromArgb(255, 0xB9, 0xC0, 0xC4));

    sealed record Face(Canvas Sheet, TextBlock Name, TextBlock Value);

    readonly Face _rest, _lit;
    readonly InsetClip _clip;
    readonly CompositionEasingFunction _ease;
    /// <summary>縦に伸ばす割合と、大きく描いてから縮める割合（傾けても字の縁がざらつかない）。</summary>
    readonly float _tall, _fine;
    double _name = 17, _value = 12.5;
    bool _row, _on;

    /// <param name="lying">寝かせた紙に刷るか（false は、正面を向いた面）。</param>
    /// <param name="turned">面が回っているか（字を大きく描いてから縮める）。</param>
    public Stub(bool lying, bool turned)
    {
        (_tall, _fine) = (lying ? 1.36f : 1, turned ? 2 : 1);
        Background = new SolidColorBrush(Color.FromArgb(1, 0, 0, 0));
        _rest = Make(null, White, Soft);
        _lit = Make(White, Black, Black);
        Children.Add(_rest.Sheet);
        Children.Add(_lit.Sheet);
        _ease = Tilt.Compositor.CreateCubicBezierEasingFunction(new Vector2(0.4f, 0f), new Vector2(0.1f, 1f));
        _clip = Tilt.Compositor.CreateInsetClip();
        ElementCompositionPreview.GetElementVisual(_lit.Sheet).Clip = _clip;
        SizeChanged += (_, _) =>
        {
            if (!_on) _clip.RightInset = (float)ActualWidth + 1;
        };
        _clip.RightInset = 4000;
    }

    Face Make(Brush? ground, Brush name, Brush value)
    {
        TextBlock Text(Brush ink) => new()
        {
            Foreground = ink, LineStackingStrategy = LineStackingStrategy.BlockLineHeight, TextTrimming = TextTrimming.CharacterEllipsis,
            Scale = new Vector3(1 / _fine, _tall / _fine, 1),
        };
        var face = new Face(new Canvas { Background = ground, IsHitTestVisible = false }, Text(name), Text(value));
        face.Name.FontWeight = Microsoft.UI.Text.FontWeights.Bold;
        face.Value.FontWeight = Microsoft.UI.Text.FontWeights.Medium;
        face.Sheet.Children.Add(face.Name);
        face.Sheet.Children.Add(face.Value);
        return face;
    }

    /// <summary>名前と値。変わった字は、記号から順に決まる。</summary>
    public void Say(string name, string value)
    {
        if (_lit.Name.Text == name && _lit.Value.Text == value) return;
        (_lit.Name.Text, _lit.Value.Text) = (name, value);
        Cipher.To(_rest.Name, name);
        Cipher.To(_rest.Value, value);
        Arrange();
    }

    /// <summary>もう一度、記号から字が決まるところを見せる（頁を開いたとき）。</summary>
    public void Play(int delay = 0)
    {
        Cipher.To(_rest.Name, _lit.Name.Text, again: true, delay: delay);
        Cipher.To(_rest.Value, _lit.Value.Text, again: true, delay: delay);
    }

    public void UseFont(FontFamily family)
    {
        foreach (var face in new[] { _rest, _lit }) face.Name.FontFamily = face.Value.FontFamily = family;
        Arrange();
    }

    /// <summary>幅と字の大きさ。row は、名前と値を 1 行に並べる。</summary>
    public void Lay(double width, double name, double value, bool row)
    {
        Width = Math.Round(width);
        (_name, _value, _row) = (name, value, row);
        foreach (var face in new[] { _rest, _lit })
        {
            (face.Name.FontSize, face.Name.LineHeight) = (name * _fine, name * _fine * 1.24);
            (face.Value.FontSize, face.Value.LineHeight) = (value * _fine, value * _fine * 1.3);
        }
        Arrange();
    }

    void Arrange()
    {
        if (double.IsNaN(Width)) return;
        const double side = 11;
        var edge = _row ? 5.0 : 8.0;
        var all = new Size(double.PositiveInfinity, double.PositiveInfinity);
        // 記号から決まる途中の字は幅が違うので、終わりの字（白い面の側）で測って、両方を同じ所に置く
        var (name, value) = (_lit.Name, _lit.Value);
        name.Measure(all);
        value.Measure(all);
        var (across, down) = (name.DesiredSize.Width / _fine, _name * 1.24 * _tall);
        var x = _row && value.Text.Length > 0 ? side + across + 9 : side;
        var y = _row ? edge + (name.BaselineOffset - value.BaselineOffset) * _tall / _fine : edge + down;
        foreach (var face in new[] { _rest, _lit })
        {
            Canvas.SetLeft(face.Name, side);
            Canvas.SetTop(face.Name, edge);
            Canvas.SetLeft(face.Value, x);
            Canvas.SetTop(face.Value, y);
            face.Name.MaxWidth = Math.Max(10, Width - side) * _fine;
            face.Value.MaxWidth = Math.Max(10, Width - x - 6) * _fine;
        }
        Height = Math.Ceiling(edge * 2 + down + (_row ? 0 : _value * 1.3 * _tall));
    }

    /// <summary>白い面にする・戻す。</summary>
    public void Light(bool on, bool animate = true)
    {
        if (_on == on) return;
        _on = on;
        var to = on ? 0 : (float)Math.Max(ActualWidth, 1) + 1;
        _clip.StopAnimation("RightInset");
        if (!animate || !System.AnimationsEnabled || ActualWidth <= 0)
        {
            _clip.RightInset = on ? 0 : 4000;
            return;
        }
        var run = Tilt.Compositor.CreateScalarKeyFrameAnimation();
        run.InsertKeyFrame(1, to, _ease);
        run.Duration = TimeSpan.FromMilliseconds(Ms);
        _clip.StartAnimation("RightInset", run);
    }

    /// <summary>名札を押せるようにする入れ物（見た目は名札だけ）。</summary>
    public static T Host<T>(Stub stub) where T : Control, new()
    {
        var host = new T
        {
            Template = (ControlTemplate)XamlReader.Load(
                $"<ControlTemplate xmlns='http://schemas.microsoft.com/winfx/2006/xaml/presentation' TargetType='{typeof(T).Name}'><ContentPresenter Content='{{TemplateBinding Content}}' /></ControlTemplate>"),
            MinWidth = 0, MinHeight = 0, Padding = new Thickness(0), BorderThickness = new Thickness(0), CornerRadius = new CornerRadius(0),
            HorizontalAlignment = HorizontalAlignment.Left, VerticalAlignment = VerticalAlignment.Bottom, UseSystemFocusVisuals = true,
        };
        ((ContentControl)(Control)host).Content = stub;
        return host;
    }
}
