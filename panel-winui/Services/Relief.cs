namespace Kasane.Panel.Services;

/// <summary>写真から色を抜き、濃淡を強めた絵にする（色が無くても、後ろに何があるか分かるように）。</summary>
internal static class Relief
{
    // 濃淡を広げる先。暗い側は床の黒に溶けきらず、明るい側は上に載る白い字が読める所まで。
    const float Low = 34, High = 124;
    // もともと濃淡の少ない絵で、むらだけを拡大しないための下限。
    const float Least = 40;
    // まわりとの差を足す強さと、まわりの広さ（絵の幅に対する割合）。
    const float Local = 1.5f, Around = 0.017f;

    /// <summary>picture（BGRA）を書き換える。within は、明るさの幅を測る画素（文のまわり）。</summary>
    public static void Carve(byte[] picture, int width, int height, Func<int, int, bool> within)
    {
        var light = new float[width * height];
        var count = new int[256];
        var total = 0;
        for (var i = 0; i < light.Length; i++)
        {
            var y = (54 * picture[i * 4 + 2] + 183 * picture[i * 4 + 1] + 19 * picture[i * 4] + 128) >> 8;
            light[i] = y;
            if (!within(i % width, i / width)) continue;
            count[y]++;
            total++;
        }
        if (total == 0) return;
        int At(double part)
        {
            var (sum, y) = (0, 0);
            while (y < 255 && (sum += count[y]) < total * part) y++;
            return y;
        }
        var (dark, bright) = (At(0.02), At(0.98));
        var scale = (High - Low) / Math.Max(Least, bright - dark);
        var near = Blur(light, width, height, Math.Max(2, (int)(width * Around)));
        for (var i = 0; i < light.Length; i++)
        {
            var y = Low + scale * Math.Clamp(light[i] - dark, -0.1f * (bright - dark), 1.1f * (bright - dark))
                + scale * Local * (light[i] - near[i]);
            picture[i * 4] = picture[i * 4 + 1] = picture[i * 4 + 2] = (byte)Math.Clamp(y, 18, High + 12);
        }
    }

    // 横と縦に 2 回ずつならす（山なりのぼかしに近い）。
    static float[] Blur(float[] from, int width, int height, int radius)
    {
        var (a, b) = ((float[])from.Clone(), new float[from.Length]);
        for (var pass = 0; pass < 2; pass++)
        {
            Parallel.For(0, height, y => Line(a, b, y * width, 1, width, radius));
            Parallel.For(0, width, x => Line(b, a, x, width, height, radius));
        }
        return a;
    }

    static void Line(float[] from, float[] to, int start, int step, int length, int radius)
    {
        float Of(int k) => from[start + Math.Clamp(k, 0, length - 1) * step];
        var sum = 0f;
        for (var k = -radius; k <= radius; k++) sum += Of(k);
        for (var k = 0; k < length; k++)
        {
            to[start + k * step] = sum / (2 * radius + 1);
            sum += Of(k + radius + 1) - Of(k - radius);
        }
    }
}
