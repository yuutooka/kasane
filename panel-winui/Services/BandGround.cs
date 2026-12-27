using System.Runtime.InteropServices.WindowsRuntime;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media.Imaging;
using Windows.Graphics.Imaging;

namespace Kasane.Panel.Services;

public static class BandGround
{
    /// <summary>1 枚の絵と、上下に延ばした分（元の高さに対する比）。</summary>
    public sealed record Picture(WriteableBitmap Bitmap, double Extra);

    public static async Task<Picture?> MakeAsync(string path, double extra)
    {
        using var file = File.OpenRead(path).AsRandomAccessStream();
        var decoder = await BitmapDecoder.CreateAsync(file);
        var data = await decoder.GetPixelDataAsync(BitmapPixelFormat.Bgra8, BitmapAlphaMode.Ignore, new BitmapTransform(),
            ExifOrientationMode.IgnoreExifOrientation, ColorManagementMode.DoNotColorManage);
        var (pixels, w, h) = (data.DetachPixelData(), (int)decoder.PixelWidth, (int)decoder.PixelHeight);
        var more = Math.Min(h - 1, (int)Math.Round(h * extra));
        var made = await Task.Run(() => Soften(Extend(pixels, w, h, more), w, h + more * 2, Math.Max(1, w / 100)));
        var bitmap = new WriteableBitmap(w, h + more * 2);
        using (var stream = bitmap.PixelBuffer.AsStream()) stream.Write(made, 0, made.Length);
        bitmap.Invalidate();
        return new Picture(bitmap, (double)more / h);
    }

    /// <summary>帯の下に置く。width・height・left・top は、見本の絵そのものの大きさと、帯の左上から見た場所。</summary>
    public static void Put(Canvas band, Picture? picture, double strength, double width, double height, double left, double top)
    {
        if (picture is null || !(width > 0) || !(height > 0)) return;
        if (band.Children.FirstOrDefault() is not Image image)
            band.Children.Add(image = new Image { Stretch = Microsoft.UI.Xaml.Media.Stretch.Fill });
        if (image.Source != picture.Bitmap) image.Source = picture.Bitmap;
        image.Width = width;
        image.Height = height * (1 + picture.Extra * 2);
        Canvas.SetLeft(image, left);
        Canvas.SetTop(image, top - height * picture.Extra);
        // 後ろは窓の地（MiniWindowBrush）。絵を薄く重ねるのは、地を strength の濃さで上に敷くのと同じ
        image.Opacity = 1 - strength;
        image.Visibility = strength < 1 ? Microsoft.UI.Xaml.Visibility.Visible : Microsoft.UI.Xaml.Visibility.Collapsed;
    }

    /// <summary>上下を、縁で折り返して more 行ずつ延ばす（BGRA）。</summary>
    internal static byte[] Extend(byte[] pixels, int w, int h, int more)
    {
        var row = w * 4;
        var wide = new byte[row * (h + more * 2)];
        for (var y = 0; y < h + more * 2; y++)
        {
            var from = y - more;
            if (from < 0) from = -from;
            else if (from >= h) from = 2 * h - 2 - from;
            Buffer.BlockCopy(pixels, from * row, wide, y * row, row);
        }
        for (var i = 3; i < wide.Length; i += 4) wide[i] = 255;
        return wide;
    }

    /// <summary>まわり r 画素の平均を、縦横 3 回ずつ（ガウスのぼかしに近い）。</summary>
    internal static byte[] Soften(byte[] pixels, int w, int h, int r)
    {
        var (a, b) = (pixels, new byte[pixels.Length]);
        for (var pass = 0; pass < 3; pass++)
        {
            Sweep(a, b, h, w, w * 4, 4, r);
            Sweep(b, a, w, h, 4, w * 4, r);
        }
        return a;

        // lines 本の列を、それぞれ n 画素ならす。縁の外は、縁の画素が続いているとみる
        static void Sweep(byte[] from, byte[] to, int lines, int n, int line, int step, int r)
        {
            for (var k = 0; k < lines; k++)
                for (var c = 0; c < 4; c++)
                {
                    var at = k * line + c;
                    var sum = from[at] * (r + 1);
                    for (var i = 1; i <= r; i++) sum += from[at + Math.Min(i, n - 1) * step];
                    for (var i = 0; i < n; i++)
                    {
                        to[at + i * step] = (byte)((sum + r) / (r * 2 + 1));
                        sum += from[at + Math.Min(i + r + 1, n - 1) * step] - from[at + Math.Max(i - r, 0) * step];
                    }
                }
        }
    }
}
