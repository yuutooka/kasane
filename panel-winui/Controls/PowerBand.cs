using System.Numerics;
using Microsoft.UI.Composition;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Hosting;
using Microsoft.UI.Xaml.Media;
using Color = Windows.UI.Color;

namespace Kasane.Panel.Controls;

/// <summary>
/// 起動・停止の帯（試し）。止まっている間は黒い面の「起動」、動いている間は白い面の「停止」（白は、いま効いている物）。3 段の四角が少しずつずれて入れ替わる。
/// 字は両方の面の同じ所に置くので、境目が通った所から色だけが返る。
/// 途中で押し直すと、今の位置から戻る。止まっている間は何も動かさない。
/// </summary>
public sealed partial class PowerBand : Button
{
    const int Steps = 3;
    /// <summary>1 段が渡り切る長さと、次の段までのずれ（ms）。全部で 420。</summary>
    const double Ms = 300, Gap = 60;

    static readonly Windows.UI.ViewManagement.UISettings System = new();
    static readonly SolidColorBrush White = Neo.Ink, Black = Neo.Black;

    readonly InsetClip[] _clips = new InsetClip[Steps];
    readonly Compositor _compositor;
    readonly CompositionEasingFunction _ease;
    bool _on;

    public PowerBand()
    {
        HorizontalAlignment = HorizontalAlignment.Stretch;
        VerticalAlignment = VerticalAlignment.Stretch;
        HorizontalContentAlignment = HorizontalAlignment.Stretch;
        VerticalContentAlignment = VerticalAlignment.Stretch;
        CornerRadius = new CornerRadius(0);
        BorderThickness = Padding = new Thickness(0);
        _compositor = ElementCompositionPreview.GetElementVisual(this).Compositor;
        _ease = _compositor.CreateCubicBezierEasingFunction(new Vector2(0.4f, 0f), new Vector2(0.1f, 1f));

        var faces = new Grid { Children = { Face("起動", Black, White) } };
        for (var i = 0; i < Steps; i++)
        {
            var face = Face("停止", White, Black);
            var clip = _compositor.CreateInsetClip();
            _clips[i] = clip;
            ElementCompositionPreview.GetElementVisual(face).Clip = clip;
            faces.Children.Add(face);
        }
        Content = faces;
        SizeChanged += (_, _) => Lay();
        Name(false);
    }

    /// <summary>動いているか（白い「停止」）、止まっているか（黒い「起動」）を出す。</summary>
    public void Show(bool on, bool animate = true)
    {
        if (_on == on) return;
        _on = on;
        Name(on);
        var width = (float)ActualWidth;
        for (var i = 0; i < Steps; i++)
        {
            var clip = _clips[i];
            clip.StopAnimation("RightInset");
            var to = on ? 0 : width;
            if (!animate || !System.AnimationsEnabled || width <= 0)
            {
                clip.RightInset = to;
                continue;
            }
            var run = _compositor.CreateScalarKeyFrameAnimation();
            run.InsertKeyFrame(1, to, _ease);
            run.Duration = TimeSpan.FromMilliseconds(Ms);
            // 起動は上の段から、停止は下の段から
            run.DelayTime = TimeSpan.FromMilliseconds(Gap * (on ? i : Steps - 1 - i));
            clip.StartAnimation("RightInset", run);
        }
    }

    void Name(bool on) => AutomationProperties.SetName(this, on ? "kasane を停止" : "kasane を起動");

    void Lay()
    {
        var (w, h) = ((float)ActualWidth, (float)ActualHeight);
        // 段の境目は画面の画素にそろえ、下へ 1 画素重ねる（125% などの拡大で、境目に後ろの面が線になって残っていた）
        var pixel = 1 / (float)(XamlRoot?.RasterizationScale ?? 1);
        float Edge(int i) => MathF.Floor(h * i / Steps / pixel) * pixel;
        for (var i = 0; i < Steps; i++)
        {
            var clip = _clips[i];
            clip.StopAnimation("RightInset");
            clip.TopInset = Edge(i);
            clip.BottomInset = i == Steps - 1 ? 0 : h - Edge(i + 1) - pixel;
            clip.RightInset = _on ? 0 : w;
        }
    }

    static Grid Face(string text, Brush ground, Brush ink) => new()
    {
        Background = ground,
        Children =
        {
            new Border { BorderBrush = new SolidColorBrush(Color.FromArgb(0x57, 255, 255, 255)), BorderThickness = new Thickness(0, 1, 0, 0) },
            new TextBlock
            {
                Text = text, FontFamily = Neo.Word, FontSize = 32, Foreground = ink, VerticalAlignment = VerticalAlignment.Center, Margin = new Thickness(24, 0, 0, 2),
            },
        },
    };
}
