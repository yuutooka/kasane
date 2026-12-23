using System.Numerics;
using Microsoft.UI.Composition;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Hosting;
using Microsoft.UI.Xaml.Media;
using Windows.Foundation;
using Color = Windows.UI.Color;

namespace Kasane.Panel.Controls;

/// <summary>
/// 紙を斜めから見せる置き方（試作の窓の、ホームの紙・部品に分けた束・地の点で共通）。遠近 → 寝かせる → 回す → 高さ、の入れ子を作り、
/// 紙の上の点が画面のどこに来るかも同じ式で求める（帯や飛ぶ点をつなぐため）。
/// 遠近は外の入れ物に 1 つだけ付け、中の紙は向きと高さだけを変えるので、消える先がそろう。
/// </summary>
public sealed class Tilt
{
    /// <summary>寝かせる角度と回す角度（度）、遠近の強さ（DIP。小さいほど強い）。</summary>
    public const float Lean = 50, Turn = -11, Depth = 2600;

    /// <summary>1 枚の紙。中身は Paper に入れる。</summary>
    public sealed record Layer(Grid Eye, Grid Lean, Grid Turn, Grid Paper);

    /// <summary>
    /// 合成の部品を作る口。要素から取る（ElementCompositionPreview.GetElementVisual）と、その要素の CenterPoint・Scale などが
    /// 使えなくなり、触った所で落ちる（2026-12-23）。
    /// </summary>
    public static Compositor Compositor => CompositionTarget.GetCompositorForCurrentThread();

    /// <summary>紙の真ん中（置く先の中の位置）と大きさ。</summary>
    public Vector2 Center;
    public float Width, Height;

    public static Layer Make()
    {
        var paper = new Grid { HorizontalAlignment = HorizontalAlignment.Left, VerticalAlignment = VerticalAlignment.Top };
        var turn = new Grid { Children = { paper } };
        var lean = new Grid { Children = { turn } };
        return new(new Grid { Children = { lean } }, lean, turn, paper);
    }

    /// <summary>紙の大きさと向きの中心を、いまの Center・Width・Height に合わせる。</summary>
    public void Lay(Layer layer)
    {
        var middle = new Vector3(Center, 0);
        layer.Eye.TransformMatrix = Matrix4x4.CreateTranslation(-middle) * Eye() * Matrix4x4.CreateTranslation(middle);
        layer.Lean.CenterPoint = layer.Turn.CenterPoint = middle;
        layer.Lean.RotationAxis = Vector3.UnitX;
        layer.Turn.RotationAxis = Vector3.UnitZ;
        layer.Paper.Width = Width;
        layer.Paper.Height = Height;
        // 右と下は大きく負に取る: 置く先より大きい紙が、置く先の縁で切られないように
        layer.Paper.Margin = new Thickness(Center.X - Width / 2, Center.Y - Height / 2, -8000, -8000);
    }

    /// <summary>斜めに見ているときの、紙の上の点（真ん中が 0,0）の画面での位置。h は紙の高さ。</summary>
    public Point Project(float x, float y, float h)
    {
        var p = Vector4.Transform(new Vector4(x, y, h, 1), Matrix4x4.CreateRotationZ(Turn * MathF.PI / 180) * Matrix4x4.CreateRotationX(Lean * MathF.PI / 180) * Eye());
        return new Point(Center.X + p.X / p.W, Center.Y + p.Y / p.W);
    }

    static Matrix4x4 Eye()
    {
        var m = Matrix4x4.Identity;
        m.M34 = -1 / Depth;
        return m;
    }

    /// <summary>
    /// 紙の縁。Border の線は斜めにすると点線のように欠けるので、縁より少し大きい合成の絵の中に引く（外側に透明な余りがあると、なめらかに写る）。
    /// </summary>
    public static Grid Frame(CompositionColorBrush color)
    {
        const float room = 4;
        var host = new Grid { Background = new SolidColorBrush(Color.FromArgb(1, 0, 0, 0)) }; // 触れられるように、見えない地を敷く
        var box = Compositor.CreateRectangleGeometry();
        box.Offset = new Vector2(room);
        var line = Compositor.CreateSpriteShape(box);
        line.StrokeBrush = color;
        line.StrokeThickness = 1.2f;
        var visual = Compositor.CreateShapeVisual();
        visual.Offset = new Vector3(-room, -room, 0);
        visual.Shapes.Add(line);
        ElementCompositionPreview.SetElementChildVisual(host, visual);
        host.SizeChanged += (_, e) =>
        {
            var size = new Vector2((float)e.NewSize.Width, (float)e.NewSize.Height);
            box.Size = size;
            visual.Size = size + new Vector2(room * 2);
        };
        return host;
    }

    /// <summary>縁のぼけた丸い点の色。1〜2 画素の点は、四角いままだと傾けたときに大きさがばらつく。</summary>
    public static CompositionBrush Dot(Color color)
    {
        var brush = Compositor.CreateRadialGradientBrush();
        brush.ColorStops.Add(Compositor.CreateColorGradientStop(0, color));
        brush.ColorStops.Add(Compositor.CreateColorGradientStop(0.42f, color));
        brush.ColorStops.Add(Compositor.CreateColorGradientStop(1, Color.FromArgb(0, color.R, color.G, color.B)));
        return brush;
    }

    /// <summary>紙の上に並べる点（切り取り線など）。</summary>
    public sealed partial class Dots : Grid
    {
        readonly ContainerVisual _host = Compositor.CreateContainerVisual();
        readonly CompositionBrush _ink;

        public Dots(Color color)
        {
            IsHitTestVisible = false;
            _ink = Dot(color);
            ElementCompositionPreview.SetElementChildVisual(this, _host);
        }

        public void Set(IEnumerable<Vector2> at, float size)
        {
            _host.Children.RemoveAll();
            foreach (var point in at)
            {
                var dot = Compositor.CreateSpriteVisual();
                dot.Brush = _ink;
                dot.Size = new Vector2(size);
                dot.Offset = new Vector3(point - new Vector2(size / 2), 0);
                _host.Children.InsertAtTop(dot);
            }
        }
    }
}
