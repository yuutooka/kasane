using System.Numerics;
using System.Runtime.InteropServices.WindowsRuntime;
using Kasane.Panel.Services;
using Microsoft.UI.Composition;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Automation.Peers;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Hosting;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml.Media.Imaging;
using Windows.Foundation;
using Color = Windows.UI.Color;

namespace Kasane.Panel.Controls;

/// <summary>
/// 試作の窓の地: 深い青黒と細かなざらつきの上の、小さな点の格子。ふだんは画面と平行で、奥行きのある場面（紙が離れているとき）は、
/// 紙と同じ向きに倒れて床になる。変わるときは、きっかけの所から波が広がる。止まっている間は何も動かさない。
/// 点は窓の大きさから並べるので、絵を引き伸ばさない。
/// </summary>
public sealed partial class DotField : UserControl
{
    /// <summary>倒れるまでの長さと、波が 1 つの点を通る長さ（ms）。</summary>
    const double Ms = 640, WaveMs = 460;
    /// <summary>点の大きさ（ぼけた縁まで。DIP）。</summary>
    const float DotSize = 3.6f;
    /// <summary>床になったときの、紙の束の真ん中からの深さ（DIP）。</summary>
    const float Floor = -230;

    static readonly Windows.UI.ViewManagement.UISettings System = new();

    sealed record Dot(SpriteVisual Visual, Vector2 At, float Rest);

    readonly Grid _root = new();
    readonly Canvas _grain = new() { IsHitTestVisible = false };
    readonly Tilt _tilt = new();
    readonly Tilt.Layer _plane = Tilt.Make();
    readonly ContainerVisual _host;
    readonly List<Dot> _dots = [];
    readonly Compositor _compositor;
    readonly CompositionBrush _ink;
    readonly CompositionEasingFunction _ease, _soft;
    readonly WriteableBitmap _noise = Noise();
    (int Columns, int Rows, float Pitch) _grid;
    bool _deep;

    public DotField()
    {
        IsTabStop = false;
        IsHitTestVisible = false;
        AutomationProperties.SetAccessibilityView(this, AccessibilityView.Raw);
        _compositor = Tilt.Compositor;
        _ink = Tilt.Dot(Color.FromArgb(255, 0xD8, 0xDE, 0xE0));
        _ease = _compositor.CreateCubicBezierEasingFunction(new Vector2(0.3f, 0f), new Vector2(0.1f, 1f)); // 紙の束と同じ曲線
        _soft = _compositor.CreateCubicBezierEasingFunction(new Vector2(0.4f, 0f), new Vector2(0.5f, 1f));
        _root.Background = new RadialGradientBrush
        {
            Center = new Point(0.44, 0.36), GradientOrigin = new Point(0.44, 0.36), RadiusX = 0.95, RadiusY = 1.05,
            GradientStops =
            {
                new GradientStop { Offset = 0, Color = Color.FromArgb(255, 0x20, 0x28, 0x2D) },
                new GradientStop { Offset = 0.55, Color = Color.FromArgb(255, 0x18, 0x1E, 0x22) },
                new GradientStop { Offset = 1, Color = Color.FromArgb(255, 0x0E, 0x12, 0x15) },
            },
        };
        _root.Children.Add(_grain);
        _root.Children.Add(_plane.Eye);
        _host = _compositor.CreateContainerVisual();
        _host.BorderMode = CompositionBorderMode.Soft;
        ElementCompositionPreview.SetElementChildVisual(_plane.Paper, _host);
        Content = _root;
        SizeChanged += (_, _) => Place();
    }

    /// <summary>床に倒れているか。</summary>
    public bool Deep => _deep;

    /// <summary>画面と平行な格子と、床との間を移る。from は、波の始まる所（この部品の中の位置。null は真ん中の下）。</summary>
    public void SetDeep(bool deep, bool animate = true, Point? from = null)
    {
        if (_deep == deep) return;
        _deep = deep;
        var ms = animate && System.AnimationsEnabled ? Ms : 0;
        Pose(ms);
        if (ms > 0) Wave(from ?? new Point(ActualWidth / 2, ActualHeight * 0.8), 62);
    }

    /// <summary>at の所から広がる波。height は、いちばん近い点が浮く高さ（DIP）。</summary>
    public void Wave(Point at, float height = 40)
    {
        if (!System.AnimationsEnabled || _dots.Count == 0) return;
        // 画面の点に対応する床の上の所は、いちばん近い点で代える（逆の計算をしなくてよい）
        var start = _dots.MinBy(d =>
        {
            var p = Screen(d.At);
            return (p.X - at.X) * (p.X - at.X) + (p.Y - at.Y) * (p.Y - at.Y);
        })!.At;
        var reach = Math.Max(500, _tilt.Width * 0.42f);
        foreach (var dot in _dots)
        {
            var far = Vector2.Distance(dot.At, start);
            var lift = height * MathF.Exp(-far / reach * 1.6f);
            if (lift < 1.5f) continue;
            var delay = TimeSpan.FromMilliseconds(far * 0.42);
            var up = _compositor.CreateScalarKeyFrameAnimation();
            up.InsertKeyFrame(0.36f, lift, _soft);
            up.InsertKeyFrame(1, 0, _soft);
            up.Duration = TimeSpan.FromMilliseconds(WaveMs);
            up.DelayTime = delay;
            dot.Visual.StartAnimation("Offset.Z", up);
            var light = _compositor.CreateScalarKeyFrameAnimation();
            light.InsertKeyFrame(0.36f, Math.Min(1, dot.Rest + lift / 40), _soft);
            light.InsertKeyFrame(1, dot.Rest, _soft);
            light.Duration = TimeSpan.FromMilliseconds(WaveMs + 120);
            light.DelayTime = delay;
            dot.Visual.StartAnimation("Opacity", light);
        }
    }

    Point Screen(Vector2 at)
    {
        var (x, y) = (at.X - _tilt.Width / 2, at.Y - _tilt.Height / 2);
        return _deep ? _tilt.Project(x, y, Floor) : new Point(_tilt.Center.X + x, _tilt.Center.Y + y);
    }

    void Pose(double ms)
    {
        Turn(_plane.Lean, "Rotation", _deep ? Tilt.Lean : 0);
        Turn(_plane.Turn, "Rotation", _deep ? Tilt.Turn : 0);
        var drop = _compositor.CreateVector3KeyFrameAnimation();
        drop.Target = "Translation";
        drop.InsertKeyFrame(1, new Vector3(0, 0, _deep ? Floor : 0), _ease);
        drop.Duration = TimeSpan.FromMilliseconds(Math.Max(1, ms));
        _plane.Paper.StartAnimation(drop);

        void Turn(UIElement element, string property, float to)
        {
            var a = _compositor.CreateScalarKeyFrameAnimation();
            a.Target = property;
            a.InsertKeyFrame(1, to, _ease);
            a.Duration = TimeSpan.FromMilliseconds(Math.Max(1, ms));
            element.StartAnimation(a);
        }
    }

    void Place()
    {
        var (w, h) = ((float)ActualWidth, (float)ActualHeight);
        if (w < 40 || h < 40) return;
        // 倒れても画面の端まで届く広さ（寝かせると縦が 0.64 倍に縮み、回すと角が空く）
        var pitch = MathF.Round(Math.Clamp(w / 18, 48, 76));
        var columns = (int)MathF.Ceiling(w * 1.42f / pitch / 2) * 2 + 1;
        var rows = (int)MathF.Ceiling((h / 0.6f + w * 0.42f) / pitch / 2) * 2 + 1;
        // 平らなとき、窓の上の見出しと右上の言葉の行に点が重ならないように、上から決まった所に行をそろえる
        const float firstRow = 52, firstColumn = 20;
        _tilt.Center = new Vector2(firstColumn + MathF.Round((w / 2 - firstColumn) / pitch) * pitch, firstRow + MathF.Round((h / 2 - firstRow) / pitch) * pitch);
        (_tilt.Width, _tilt.Height) = ((columns - 1) * pitch, (rows - 1) * pitch);
        _tilt.Lay(_plane);
        if (_grid != (columns, rows, pitch))
        {
            _grid = (columns, rows, pitch);
            Fill(w, h);
        }
        Pose(0);
        Grain(w, h);
    }

    void Fill(float w, float h)
    {
        _host.Children.RemoveAll();
        _dots.Clear();
        var (columns, rows, pitch) = _grid;
        var middle = new Vector2(_tilt.Width / 2, _tilt.Height / 2);
        for (var row = 0; row < rows; row++)
            for (var column = 0; column < columns; column++)
            {
                var at = new Vector2(column * pitch, row * pitch);
                var far = Vector2.Distance(at, middle) / (MathF.Max(w, h) * 0.72f);
                var rest = Math.Clamp(0.62f - far * far * 0.42f, 0.1f, 0.62f); // 端へ行くほど、地に溶ける
                var dot = _compositor.CreateSpriteVisual();
                dot.Brush = _ink;
                dot.Size = new Vector2(DotSize);
                dot.Offset = new Vector3(at - new Vector2(DotSize / 2), 0);
                dot.Opacity = rest;
                _host.Children.InsertAtTop(dot);
                _dots.Add(new(dot, at, rest));
            }
    }

    // ---- ざらつき（暗い色の移り変わりに出る縞も消える） ----

    void Grain(float w, float h)
    {
        var side = _noise.PixelWidth / (XamlRoot?.RasterizationScale ?? 1);
        int across = (int)Math.Ceiling(w / side), down = (int)Math.Ceiling(h / side);
        while (_grain.Children.Count < across * down) _grain.Children.Add(new Image { Source = _noise, Stretch = Stretch.Fill });
        while (_grain.Children.Count > across * down) _grain.Children.RemoveAt(_grain.Children.Count - 1);
        for (var i = 0; i < _grain.Children.Count; i++)
        {
            var tile = (Image)_grain.Children[i];
            tile.Width = tile.Height = side;
            Canvas.SetLeft(tile, i % across * side);
            Canvas.SetTop(tile, i / across * side);
        }
    }

    static WriteableBitmap Noise()
    {
        const int side = 256;
        var bitmap = new WriteableBitmap(side, side);
        var bytes = new byte[side * side * 4];
        var random = new Random(7);
        for (var i = 0; i < bytes.Length; i += 4)
        {
            // 白か黒を、ごく薄く（色はアルファを掛けた値）
            var alpha = (byte)random.Next(0, 9);
            var ink = random.Next(2) == 0 ? alpha : (byte)0;
            (bytes[i], bytes[i + 1], bytes[i + 2], bytes[i + 3]) = (ink, ink, ink, alpha);
        }
        using var pixels = bitmap.PixelBuffer.AsStream();
        pixels.Write(bytes);
        return bitmap;
    }
}
