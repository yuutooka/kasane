using System.Runtime.InteropServices.WindowsRuntime;
using Microsoft.UI.Xaml.Media.Imaging;
using Windows.Graphics.Imaging;
using Windows.Storage;

namespace Kasane.Panel.Services;

/// <summary>
/// 背景の形の見本に、背景を重ねた広さを点線で描いた透明な絵を作る（見本の上にいつも出す）。
/// 範囲は、縞の絵（-zebra: 訳す前の上に、重ねる範囲を明暗の縞で）と訳す前の絵の違う所から取る。
/// 範囲の外は 2 枚が同じ絵なので違いは 0、範囲の中は縞の明か暗のどちらかが地と大きく違う。
/// 地と近い色の縞の所は、行と列の向きに縞の間をふさいで埋める。
/// パネルの絵（Assets）にも、本物の処理で作った見本にも縞の絵はあるので、見本を作り直さなくても出る。
/// </summary>
public static class RangeOutline
{
    /// 縞の絵と訳す前の絵が、これより違えば範囲の中（2 枚は範囲の外で同じ絵なので、低くてよい）
    const int Threshold = 8;

    /// 点線の明るい所（R, G, B, 濃さ）と、暗い所。明暗を交互にして、明るい地でも暗い地でも見える
    static readonly (int R, int G, int B, int A) Light = (240, 246, 255, 200);
    static readonly (int R, int G, int B, int A) Dark = (16, 20, 28, 110);

    public static async Task<WriteableBitmap?> MakeAsync(string zebraPath, string beforePath)
    {
        var (zebraPixels, w, h) = await Decode(zebraPath);
        var (beforePixels, bw, bh) = await Decode(beforePath);
        if (zebraPixels is null || beforePixels is null || w != bw || h != bh || w == 0 || h == 0) return null;
        byte[] zebra = zebraPixels, before = beforePixels;
        var pixels = await Task.Run(() => Draw(zebra, before, w, h));
        if (pixels is null) return null;
        var bitmap = new WriteableBitmap(w, h);
        using (var stream = bitmap.PixelBuffer.AsStream()) stream.Write(pixels, 0, pixels.Length);
        bitmap.Invalidate();
        return bitmap;
    }

    static async Task<(byte[]? Pixels, int W, int H)> Decode(string path)
    {
        try
        {
            var file = await StorageFile.GetFileFromPathAsync(path);
            using var stream = await file.OpenReadAsync();
            var decoder = await BitmapDecoder.CreateAsync(stream);
            var data = await decoder.GetPixelDataAsync(BitmapPixelFormat.Bgra8, BitmapAlphaMode.Ignore, new BitmapTransform(),
                ExifOrientationMode.IgnoreExifOrientation, ColorManagementMode.DoNotColorManage);
            return (data.DetachPixelData(), (int)decoder.PixelWidth, (int)decoder.PixelHeight);
        }
        catch (Exception)
        {
            return (null, 0, 0);
        }
    }

    /// <summary>点線の絵（BGRA、乗算済み）。範囲が無ければ null。</summary>
    internal static byte[]? Draw(byte[] zebra, byte[] before, int w, int h)
    {
        var on = new bool[w * h];
        var any = false;
        for (var i = 0; i < on.Length; i++)
        {
            var p = i * 4;
            var d = Math.Max(Math.Abs(zebra[p] - before[p]),
                Math.Max(Math.Abs(zebra[p + 1] - before[p + 1]), Math.Abs(zebra[p + 2] - before[p + 2])));
            if (d > Threshold)
            {
                on[i] = true;
                any = true;
            }
        }
        if (!any) return null;

        // 縞の幅は見本の大きさで変わる（元の絵で 7〜8 画素）。縞 2 本分より広くふさぐ
        var gap = Math.Max(8, w / 64);
        Close(on, w, h, gap, rows: true);
        Close(on, w, h, gap, rows: false);

        // 線は範囲の縁に、内側 thick 画素と外側 1 画素（縮めて出しても細くなりすぎず、強調の絵にある実線の縁も覆う）
        var thick = Math.Max(1, (int)Math.Round(w / 1000.0));
        var dash = Math.Max(4, w / 160);
        var light = Premultiply(Light);
        var dark = Premultiply(Dark);
        var pixels = new byte[w * h * 4];
        for (var y = 0; y < h; y++)
        {
            for (var x = 0; x < w; x++)
            {
                var i = y * w + x;
                if (on[i] ? Inside(on, w, h, x, y, thick) : !Near(on, w, h, x, y)) continue;
                var c = (x / dash + y / dash) % 2 == 0 ? light : dark;
                var p = i * 4;
                pixels[p] = c.B;
                pixels[p + 1] = c.G;
                pixels[p + 2] = c.R;
                pixels[p + 3] = c.A;
            }
        }
        return pixels;
    }

    static (byte R, byte G, byte B, byte A) Premultiply((int R, int G, int B, int A) c) =>
        ((byte)(c.R * c.A / 255), (byte)(c.G * c.A / 255), (byte)(c.B * c.A / 255), (byte)c.A);

    /// まわり（一辺 2r+1 の四角）がすべて範囲の中か。絵の外は範囲の外とみる（絵の端にかかる範囲にも線を引く）
    static bool Inside(bool[] on, int w, int h, int x, int y, int r)
    {
        if (x - r < 0 || y - r < 0 || x + r >= w || y + r >= h) return false;
        for (var yy = y - r; yy <= y + r; yy++)
        {
            var row = yy * w;
            for (var xx = x - r; xx <= x + r; xx++)
            {
                if (!on[row + xx]) return false;
            }
        }
        return true;
    }

    /// となり（3×3）に範囲の中があるか
    static bool Near(bool[] on, int w, int h, int x, int y)
    {
        for (var yy = Math.Max(0, y - 1); yy <= Math.Min(h - 1, y + 1); yy++)
        {
            for (var xx = Math.Max(0, x - 1); xx <= Math.Min(w - 1, x + 1); xx++)
            {
                if (on[yy * w + xx]) return true;
            }
        }
        return false;
    }

    /// 1 つの向き（行か列）に、r 画素までの隙間をふさぐ（広げてから同じだけ縮める。絵の端では縮めない）
    static void Close(bool[] on, int w, int h, int r, bool rows)
    {
        var n = rows ? w : h;
        var lines = rows ? h : w;
        var dil = new bool[n];
        var sum = new int[n + 1];
        for (var k = 0; k < lines; k++)
        {
            for (var j = 0; j < n; j++) sum[j + 1] = sum[j] + (on[rows ? k * w + j : j * w + k] ? 1 : 0);
            if (sum[n] == 0) continue;
            for (var j = 0; j < n; j++) dil[j] = sum[Math.Min(n, j + r + 1)] - sum[Math.Max(0, j - r)] > 0;
            for (var j = 0; j < n; j++) sum[j + 1] = sum[j] + (dil[j] ? 0 : 1);
            for (var j = 0; j < n; j++)
            {
                var off = sum[Math.Min(n, j + r + 1)] - sum[Math.Max(0, j - r)];
                on[rows ? k * w + j : j * w + k] = off == 0;
            }
        }
    }
}
