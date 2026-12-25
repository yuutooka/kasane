using System.Runtime.InteropServices;

namespace Kasane.Panel.Services;

/// <summary>文字を消した絵のうち、塗りの外だけを境界の画素で延ばす。</summary>
internal static class PaintEdge
{
    // 絵と型は BGRA。型は画面内の切り出しで、札のように絵より細かい場合もある。
    public static bool Extend(byte[] picture, int width, int height, byte[] mask, int mw, int mh,
        int left, int top, int span, int tall)
    {
        if (span < 1 || tall < 1 || mw < 1 || mh < 1) return false;
        var pixels = MemoryMarshal.Cast<byte, uint>(picture.AsSpan());
        var previous = -1;
        for (var x = Math.Max(0, left); x < Math.Min(width, left + span); x++)
        {
            var mx = (int)((x - left + 0.5) * mw / span);
            var above = -1;
            for (var y = Math.Max(0, top); y < Math.Min(height, top + tall); y++)
            {
                var my = (int)((y - top + 0.5) * mh / tall);
                if (mask[(my * mw + mx) * 4 + 3] < 128) continue;
                // 字の穴は上下の近い側から埋める。型の中には書き込まない。
                for (var row = above + 1; row < y; row++)
                {
                    var edge = above >= 0 && row - above <= y - row ? above : y;
                    pixels[row * width + x] = pixels[edge * width + x];
                }
                above = y;
            }
            if (above < 0) continue;
            for (var row = above + 1; row < height; row++)
                pixels[row * width + x] = pixels[above * width + x];

            // 型が一度も通らない列は、近いほうの列から同じ高さの色を横に引く。
            for (var col = previous + 1; col < x; col++)
            {
                var edge = previous >= 0 && col - previous <= x - col ? previous : x;
                for (var row = 0; row < height; row++)
                    pixels[row * width + col] = pixels[row * width + edge];
            }
            previous = x;
        }
        if (previous < 0) return false;
        for (var row = 0; row < height; row++)
            pixels.Slice(row * width + previous + 1, width - previous - 1).Fill(pixels[row * width + previous]);
        return true;
    }
}
