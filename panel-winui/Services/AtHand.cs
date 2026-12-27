using System.Runtime.InteropServices;
using Microsoft.UI.Windowing;
using Microsoft.UI.Xaml;
using Windows.Graphics;

namespace Kasane.Panel.Services;

static class AtHand
{
    /// <summary>押した部品のある所。</summary>
    public static RectInt32 Of(FrameworkElement pressed, IntPtr window)
    {
        var scale = pressed.XamlRoot?.RasterizationScale ?? 1;
        var at = pressed.TransformToVisual(null).TransformPoint(new(0, 0));
        var origin = new PointInt32(0, 0);
        ClientToScreen(window, ref origin);
        int Px(double dip) => (int)Math.Round(dip * scale);
        return new(origin.X + Px(at.X), origin.Y + Px(at.Y), Px(pressed.ActualWidth), Px(pressed.ActualHeight));
    }

    /// <summary>手元: マウスが押した部品の上なら（押したばかりなら）その場所、そうでなければ（キーで押した）部品の真ん中。</summary>
    public static PointInt32 Point(RectInt32 pressed) =>
        GetCursorPos(out var at) && at.X >= pressed.X && at.X < pressed.X + pressed.Width && at.Y >= pressed.Y && at.Y < pressed.Y + pressed.Height
            ? at : new(pressed.X + pressed.Width / 2, pressed.Y + pressed.Height / 2);

    /// <summary>
    /// 手元のそばの置き場所。keep は隠さない所（押したボタンと、その並び）、head は窓の題の帯の高さ、
    /// spare はなるべく隠さない所（重ねると困るほど Weight を大きく）。
    /// </summary>
    public static RectInt32 Beside(PointInt32 at, RectInt32 keep, SizeInt32 size, int head, int gap, params (RectInt32 Area, int Weight)[] spare)
    {
        var work = DisplayArea.GetFromPoint(at, DisplayAreaFallback.Nearest).WorkArea;
        var (w, h) = (size.Width, size.Height);
        int InX(int x) => Math.Clamp(x, work.X, Math.Max(work.X, work.X + work.Width - w));
        int InY(int y) => Math.Clamp(y, work.Y, Math.Max(work.Y, work.Y + work.Height - h));
        // 横に出すときは題の帯をマウスの高さに、上下に出すときは窓の真ん中をマウスの所にそろえる
        RectInt32[] sides =
        [
            new(keep.X + keep.Width + gap, InY(at.Y - head / 2), w, h),
            new(keep.X - gap - w, InY(at.Y - head / 2), w, h),
            new(InX(at.X - w / 2), keep.Y + keep.Height + gap, w, h),
            new(InX(at.X - w / 2), keep.Y - gap - h, w, h),
        ];
        var fit = sides.Where(r => r.X >= work.X && r.Y >= work.Y && r.X + w <= work.X + work.Width && r.Y + h <= work.Y + work.Height).ToArray();
        return fit.Length == 0 ? new(InX(at.X), InY(keep.Y + keep.Height + gap), w, h) : fit.MinBy(r => spare.Sum(s => Shared(r, s.Area) * s.Weight));
    }

    static long Shared(RectInt32 a, RectInt32 b) =>
        Math.Max(0L, Math.Min(a.X + a.Width, b.X + b.Width) - Math.Max(a.X, b.X)) * Math.Max(0L, Math.Min(a.Y + a.Height, b.Y + b.Height) - Math.Max(a.Y, b.Y));

    [DllImport("user32.dll")] static extern bool GetCursorPos(out PointInt32 point);
    [DllImport("user32.dll")] static extern bool ClientToScreen(IntPtr window, ref PointInt32 point);
}
