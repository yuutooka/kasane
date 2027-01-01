using Microsoft.UI.Xaml.Media;
using Windows.Graphics.Imaging;
using Windows.UI;

namespace Kasane.Panel.Services;

/// <summary>
/// 見本の帯と一言の段の色: 窓の地に、絵の縁の色を横に並べて混ぜる（下の絵がうっすら透ける見え方）。
/// はじめはぼかした絵を敷いていた。引くと帯の形が伸びるようになり（2027-01-01）、どの形にも同じに塗れる色の並びにした。
/// </summary>
public static class BandGround
{
    const int Columns = 12, Rows = 8;

    /// <summary>絵の上の縁と下の縁の、左から右への色。</summary>
    public sealed record Edges(Color[] Top, Color[] Bottom);

    public static async Task<Edges> ReadAsync(string path)
    {
        using var file = File.OpenRead(path).AsRandomAccessStream();
        var decoder = await BitmapDecoder.CreateAsync(file);
        var small = new BitmapTransform { ScaledWidth = Columns, ScaledHeight = Rows, InterpolationMode = BitmapInterpolationMode.Fant };
        var data = await decoder.GetPixelDataAsync(BitmapPixelFormat.Bgra8, BitmapAlphaMode.Ignore, small, ExifOrientationMode.IgnoreExifOrientation, ColorManagementMode.DoNotColorManage);
        var pixels = data.DetachPixelData();
        // 絵の上下は少し切って見せるので、縁の 1 段内側まで
        Color[] Of(int a, int b) => [.. Enumerable.Range(0, Columns).Select(x => Mix(At(x, a), At(x, b), 0.5))];
        Color At(int x, int y)
        {
            var i = (y * Columns + x) * 4;
            return Color.FromArgb(255, pixels[i + 2], pixels[i + 1], pixels[i]);
        }
        return new(Of(0, 1), Of(Rows - 2, Rows - 1));
    }

    static Color Mix(Color a, Color b, double t)
    {
        byte One(byte p, byte q) => (byte)Math.Round(p + (q - p) * t);
        return Color.FromArgb(255, One(a.R, b.R), One(a.G, b.G), One(a.B, b.B));
    }

    /// <summary>
    /// 左から右への色の並び。strength は窓の地の濃さ（1 で絵の色を混ぜない）。x と width を渡すと、その範囲に合わせて塗る
    /// （形が伸びても色はずれない）。渡さなければ、塗る物の左端から右端まで。
    /// </summary>
    public static Brush Across(Color[]? colours, Color ground, double strength, double x = 0, double width = 0)
    {
        if (colours is null || strength >= 1) return new SolidColorBrush(ground);
        var made = new LinearGradientBrush { StartPoint = new(x, 0), EndPoint = new(width > 0 ? x + width : 1, 0) };
        if (width > 0) made.MappingMode = BrushMappingMode.Absolute;
        for (var i = 0; i < colours.Length; i++)
            made.GradientStops.Add(new GradientStop { Offset = (i + 0.5) / colours.Length, Color = Mix(colours[i], ground, strength) });
        return made;
    }
}
