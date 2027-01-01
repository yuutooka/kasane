using Windows.Foundation;

namespace Kasane.Panel.Controls;

/// <summary>左から並べ、幅が足りなければ次の段へ送る（WinUI には無い）。</summary>
public sealed partial class Wrap : global::Microsoft.UI.Xaml.Controls.Panel
{
    public double Gap { get; set; } = 8;

    protected override Size MeasureOverride(Size room)
    {
        foreach (var child in Children) child.Measure(new Size(room.Width, double.PositiveInfinity));
        return Place(room.Width, arrange: false);
    }

    protected override Size ArrangeOverride(Size size)
    {
        Place(size.Width, arrange: true);
        return size;
    }

    Size Place(double width, bool arrange)
    {
        double x = 0, y = 0, line = 0, widest = 0;
        foreach (var child in Children)
        {
            var size = child.DesiredSize;
            if (size.Width == 0) continue; // 隠れている物
            if (x > 0 && x + size.Width > width)
            {
                (x, y) = (0, y + line + Gap);
                line = 0;
            }
            if (arrange) child.Arrange(new Rect(new Point(x, y), size));
            widest = Math.Max(widest, x + size.Width);
            line = Math.Max(line, size.Height);
            x += size.Width + Gap;
        }
        return new Size(widest, y + line);
    }
}
