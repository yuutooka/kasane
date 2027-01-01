using System.Runtime.InteropServices.WindowsRuntime;
using Kasane.Panel.Services;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Automation.Peers;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml.Media.Imaging;
using Windows.Graphics.Imaging;
using Windows.UI;
using Windows.UI.ViewManagement;

namespace Kasane.Panel.Controls;

/// <summary>
/// 見本 2 枚の間の背景に置く、夜の桟橋と 1 つの灯り（2027-01-02）。窓と字の後ろにだけ出す。
/// - 形も光も、1 つのカメラから計算して焼いた絵（Assets/scene/pier-*.png。design/tools/make_pier.py）。素材は使っていない。
/// - 灯りの光は、点のオン・オフで描く。水に映った灯りは、短い線を縦に連ねる。始まり・幅・明るさは、焼いた絵のとおり。
///   どちらも画面の画素に合わせるので、表示倍率や配色が変わったときだけ、別のスレッドで描き直す。
/// - 水に当たった灯りは、上の天井にも返って、光の網になる。天井そのものは描かない（2027-01-02 にユーザーが選んだ形）。
/// - 出ているだけなら何もしない。桟橋は動かさず、水面（<see cref="Put"/> の level）だけが上下して、下を隠す。
/// </summary>
public sealed partial class Pier : Grid
{
    /// <summary>描く範囲（DIP）。原点は、手前の脚が水に入る所（x は桟橋の先）。焼いた絵の範囲と同じ。</summary>
    public const double FromX = -156, FromY = -132, Across = 392, Down = 192;
    /// <summary>水面の線から灯りの上の端まで・桟橋の先から縦長の見本の左の縁まで（桟橋は、その後ろへ入って消える）。</summary>
    public const double Tall = 76, ToTall = 188;

    const double BodyX = -15, BodyY = -76, AboveX = -156, AboveY = -132, AboveDown = 84, Fine = 2.5;
    /// <summary>目の高さ 2.2 m のときの、水平線から水面の線まで（DIP）と、水平線からの下がりを水面の上の距離（m）に直す数。絵を焼いたカメラと同じ。</summary>
    const double Horizon = 2.2 * 18.4, MetresAt = 18.4 * 13 * 2.2;

    /// <summary>焼いた絵の濃さの、左上からの積み上げ（どの倍率へ縮めても、引き算で平均が出る）。</summary>
    sealed record Body(int Width, int Height, double[] Sum)
    {
        /// <summary>左上が (u, v) の、一辺 size の四角の平均。積み上げた表を、画素の途中でも読む。</summary>
        public double Mean(double u, double v, double size) => (At(u + size, v + size) - At(u, v + size) - At(u + size, v) + At(u, v)) / (size * size);

        double At(double u, double v)
        {
            (u, v) = (Math.Clamp(u, 0, Width), Math.Clamp(v, 0, Height));
            var (x, y) = (Math.Min((int)u, Width - 1), Math.Min((int)v, Height - 1));
            var (a, b, i, wide) = (u - x, v - y, y * (Width + 1) + x, Width + 1);
            return (Sum[i] * (1 - a) + Sum[i + 1] * a) * (1 - b) + (Sum[i + wide] * (1 - a) + Sum[i + wide + 1] * a) * b;
        }
    }

    /// <summary>もやに散る光・水に映った灯り（1 DIP ごと）。</summary>
    sealed record Glow(int Width, int Height, float[] Air, float[] Glint);

    static readonly Dictionary<bool, Task<Body?>> Bodies = [];
    static Task<Glow?>? _glow;
    static Task<Body?>? _above;

    readonly Image _image = new() { Stretch = Stretch.Fill, HorizontalAlignment = HorizontalAlignment.Left, VerticalAlignment = VerticalAlignment.Top };
    readonly AccessibilitySettings _access = new();
    WriteableBitmap? _bitmap;
    byte[] _full = [];
    /// <summary>天井に返った光の濃さ（上の行だけ）と色。始まる高さが頁の大きさで変わるので、ほかの絵とは分けて持つ。</summary>
    float[] _roof = [];
    (double R, double G, double B) _warm;
    double _scale, _level = double.PositiveInfinity, _top = double.PositiveInfinity;
    ((double X, double Y) At, double Level)? _put;
    int _turn;

    public Pier()
    {
        IsHitTestVisible = false;
        AutomationProperties.SetAccessibilityView(this, AccessibilityView.Raw);
        Visibility = Visibility.Collapsed;
        Children.Add(_image);
        Loaded += (_, _) =>
        {
            Look.Applied += Redraw;
            XamlRoot.Changed += OnRoot;
            Redraw();
        };
        Unloaded += (_, _) => Look.Applied -= Redraw;
    }

    void OnRoot(XamlRoot sender, XamlRootChangedEventArgs e)
    {
        if (sender.RasterizationScale != _scale) Redraw();
    }

    /// <summary>桟橋の先と水面の場所（親の DIP。null なら出さない）と、上がってきた水面の高さ（同じく親の DIP）。親の上の端が、見出しの下の端。</summary>
    public void Put((double X, double Y)? place, double level)
    {
        var first = _put is null;
        if (place is not { } to)
        {
            (_put, Visibility) = (null, Visibility.Collapsed);
            return;
        }
        _put = (to, level);
        // 水面が灯りの高さまで上がったら、光も消える
        Opacity = Smooth(-Tall, -Tall / 2, level - to.Y);
        if (Opacity == 0)
        {
            Visibility = Visibility.Collapsed;
            return;
        }
        if (first || _bitmap is null)
        {
            if (first) Redraw();
            if (_bitmap is null) return;
        }
        // 点がぼけないように、画面の画素にそろえて置く
        double Snap(double v) => Math.Round(v * _scale) / _scale;
        Canvas.SetLeft(this, Snap(to.X + FromX));
        Canvas.SetTop(this, Snap(to.Y + FromY));
        Cut(level - to.Y, -to.Y);
        Visibility = Visibility.Visible;
    }

    async void Redraw()
    {
        if (_put is null || XamlRoot is null) return;
        var turn = ++_turn;
        var (scale, dark) = (XamlRoot.RasterizationScale, Look.Dark);
        // 背景の飾りなので、ハイコントラストでは出さない
        if (_access.HighContrast)
        {
            (_bitmap, Visibility) = (null, Visibility.Collapsed);
            return;
        }
        if (!Bodies.TryGetValue(dark, out var reading)) Bodies[dark] = reading = ReadBody(dark ? "pier-lit.png" : "pier-ink.png");
        var (body, glow, above) = (await reading, await (_glow ??= ReadGlow()), await (_above ??= ReadBody("pier-roof.png")));
        if (body is null || glow is null || turn != _turn) return;
        var ink = Look.Brush("Text1Brush") is SolidColorBrush { Color: var c } ? c : Microsoft.UI.Colors.Gray;
        var (width, height) = ((int)Math.Ceiling(Across * scale), (int)Math.Ceiling(Down * scale));
        var (full, roof) = await Task.Run(() => (Draw(body, glow, width, height, scale, dark, ink), Above(above, width, scale, dark)));
        if (turn != _turn) return;
        (_full, _roof, _warm) = (full, roof, dark ? (255, 218, 164) : (168, 128, 66));
        (_scale, _level, _top) = (scale, double.PositiveInfinity, double.PositiveInfinity);
        _bitmap = new WriteableBitmap(width, height);
        using (var pixels = _bitmap.PixelBuffer.AsStream()) pixels.Write(_full);
        (_image.Width, _image.Height) = (width / scale, height / scale);
        _image.Source = _bitmap;
        if (_put is { } put) Put(put.At, put.Level);
    }

    // ---- 焼いた絵を読む ----

    static async Task<(byte[] Pixels, int Width, int Height)> Read(string name)
    {
        using var file = File.OpenRead(Path.Combine(AppContext.BaseDirectory, "Assets", "scene", name)).AsRandomAccessStream();
        var decoder = await BitmapDecoder.CreateAsync(file);
        var data = await decoder.GetPixelDataAsync(BitmapPixelFormat.Bgra8, BitmapAlphaMode.Ignore, new BitmapTransform(), ExifOrientationMode.IgnoreExifOrientation, ColorManagementMode.DoNotColorManage);
        return (data.DetachPixelData(), (int)decoder.PixelWidth, (int)decoder.PixelHeight);
    }

    static async Task<Body?> ReadBody(string name)
    {
        try
        {
            var (pixels, w, h) = await Read(name);
            var sum = new double[(w + 1) * (h + 1)];
            for (var y = 0; y < h; y++)
            {
                var row = 0.0;
                for (var x = 0; x < w; x++)
                {
                    row += pixels[(y * w + x) * 4] / 255.0;
                    sum[(y + 1) * (w + 1) + x + 1] = sum[y * (w + 1) + x + 1] + row;
                }
            }
            return new(w, h, sum);
        }
        catch (Exception)
        {
            return null; // 飾りなので、読めなければ出さないだけ
        }
    }

    static async Task<Glow?> ReadGlow()
    {
        try
        {
            var (pixels, w, h) = await Read("pier-light.png");
            var (air, glint) = (new float[w * h], new float[w * h]);
            for (var i = 0; i < w * h; i++) (air[i], glint[i]) = (pixels[i * 4 + 2] / 255f, pixels[i * 4 + 1] / 255f);
            return new(w, h, air, glint);
        }
        catch (Exception)
        {
            return null;
        }
    }

    // ---- 描く ----

    static double Smooth(double from, double to, double v)
    {
        var t = Math.Clamp((v - from) / (to - from), 0, 1);
        return t * t * (3 - 2 * t);
    }

    /// <summary>天井に返った光の濃さ。目立たせない（2027-01-02、ユーザー: あくまで後ろの、静かな飾り）。</summary>
    static float[] Above(Body? above, int width, double scale, bool dark)
    {
        if (above is null) return [];
        var tones = new float[width * (int)Math.Ceiling(AboveDown * scale)];
        for (var i = 0; i < tones.Length; i++)
            tones[i] = (float)(above.Mean((i % width / scale + FromX - AboveX) * Fine, (i / width / scale + FromY - AboveY) * Fine, Fine / scale) * (dark ? 0.19 : 0.14));
        return tones;
    }

    static byte[] Draw(Body body, Glow glow, int width, int height, double scale, bool dark, Color ink)
    {
        var to = new byte[width * height * 4];
        void Over(int x, int y, double r, double g, double b, double alpha, double grain = 0.5)
        {
            if ((uint)x >= (uint)width || (uint)y >= (uint)height) return;
            var i = (y * width + x) * 4;
            var left = 1 - alpha;
            to[i] = (byte)Math.Min(255, b * alpha + to[i] * left + grain);
            to[i + 1] = (byte)Math.Min(255, g * alpha + to[i + 1] * left + grain);
            to[i + 2] = (byte)Math.Min(255, r * alpha + to[i + 2] * left + grain);
            to[i + 3] = (byte)Math.Min(255, 255 * alpha + to[i + 3] * left + grain);
        }

        // 灯りの真下の列（映った灯りがいちばん明るい所）と、灯りの高さ
        var lamp = Enumerable.Range(0, glow.Width).MaxBy(x => Enumerable.Range(0, glow.Height).Sum(y => glow.Glint[y * glow.Width + x]));
        var (lampX, lampY) = (lamp + 0.5 + FromX, -65.3);
        var grains = new Random(5);
        for (var y = 0; y < height; y++)
        {
            var down = (y + 0.5) / scale + FromY;
            for (var x = 0; x < width; x++)
            {
                var across = (x + 0.5) / scale + FromX;
                // 桟橋は、淡い階調
                var tone = body.Mean((x / scale + FromX - BodyX) * Fine, (y / scale + FromY - BodyY) * Fine, Fine / scale);
                var strength = tone * (dark ? 0.34 : down < 0 ? 0.235 : 0.28) * (1 - Smooth(1.6, 27.2, down)) * (1 - 0.35 * Smooth(16, 304, across)) * (1 - Smooth(ToTall + 3, ToTall + 46, across));
                if (strength > 0.002) Over(x, y, ink.R, ink.G, ink.B, strength);
                if (!dark) continue;
                // 灯りのまわりの、ごく薄い暖かさ。階調が粗いので、端数は散らす
                var far = Math.Sqrt((across - lampX) * (across - lampX) + (down - lampY) * (down - lampY)) / 70.4;
                var warm = far < 0.35 ? 0.15 - 0.10 * far / 0.35 : far < 1 ? 0.05 * (1 - far) / 0.65 : 0;
                if (warm > 0) Over(x, y, 255, 214, 157, warm, grains.NextDouble());
            }
        }

        // 光の点の間隔と大きさ（画素）。広さあたりの明るさの、125% との差は濃さで合わせる
        var (pitch, dot) = (Math.Max(3, (int)Math.Round(2.4 * scale)), Math.Max(1, (int)Math.Round(0.8 * scale)));
        var light = (dark ? 0.42 : 0.40) * Math.Clamp(pitch * pitch / (9.0 * dot * dot), 0.7, 1.6);
        var (red, green, blue) = dark ? (255, 226, 182) : (140, 104, 48);

        // もやに散る光: 誤差を隣へ渡しながら、点のオンとオフに分ける。行ごとに向きを変える
        var (columns, rows) = (width / pitch, height / pitch);
        var (tones, rest) = (new double[columns * rows], new double[columns * rows]);
        for (var y = 0; y < rows; y++)
            for (var x = 0; x < columns; x++)
            {
                var (a, b) = ((x + 0.5) * pitch / scale, (y + 0.5) * pitch / scale);
                var (i, j) = (Math.Min((int)a, glow.Width - 1), Math.Min((int)b, glow.Height - 1));
                tones[y * columns + x] = glow.Air[j * glow.Width + i] * (1 - Smooth(ToTall - 33, ToTall, a + FromX)) * (b + FromY < lampY ? 0.35 : 1);
                rest[y * columns + x] = tones[y * columns + x] * (dark ? 1 : 0.6);
            }
        for (var y = 0; y < rows; y++)
        {
            var step = y % 2 == 0 ? 1 : -1;
            for (var n = 0; n < columns; n++)
            {
                var x = step > 0 ? n : columns - 1 - n;
                var i = y * columns + x;
                var on = rest[i] > 0.5;
                var miss = rest[i] - (on ? 1 : 0);
                void Pass(int a, int b, double part)
                {
                    if (a >= 0 && a < columns && b < rows) rest[b * columns + a] += miss * part;
                }
                Pass(x + step, y, 7 / 16.0);
                Pass(x - step, y + 1, 3 / 16.0);
                Pass(x, y + 1, 5 / 16.0);
                Pass(x + step, y + 1, 1 / 16.0);
                if (!on) continue;
                for (var b = 0; b < dot; b++)
                    for (var a = 0; a < dot; a++)
                        Over(x * pitch + pitch / 2 + a, y * pitch + pitch / 2 + b, red, green, blue, light * (0.32 + 0.68 * tones[i]));
            }
        }

        // 水に映った灯り: 行ごとに短い線を置き、縦に連ねる。並びは、波の面に沿って左右へ折れる（2027-01-02 にユーザーが選んだ並び）。
        // 波も行も、水面の上の距離で決める。だから遠いほど詰まり、手前ほど行の間も折れも大きく開く。こちらを向いた面の所だけ、広く明るい
        static double Chance(int a, int b)
        {
            var v = Math.Abs(Math.Sin(a * 12.9898 + b * 78.233) * 43758.5453);
            return v - Math.Floor(v);
        }
        var centre = (lampX - FromX) * scale;
        var middle = (int)(centre / pitch);
        for (int y = (int)Math.Ceiling((3.2 - FromY) * scale / pitch) * pitch + pitch / 2, r = 0, step; y < height; y += step, r++)
        {
            var under = (y + 0.5 * dot) / scale + FromY;
            var (sunk, deep) = (under + Horizon, (under - 3.2) / 2.4);
            step = (int)Math.Clamp(Math.Round(scale * sunk * sunk / MetresAt * 0.30), Math.Max(2, dot + 1), pitch + 2);
            var row = Math.Min((int)(under - FromY), glow.Height - 1);
            var line = glow.Glint.AsSpan(row * glow.Width, glow.Width);
            var top = 0f;
            foreach (var v in line) top = Math.Max(top, v);
            if (top < 0.01) continue;
            var wide = 0;
            foreach (var v in line) wide += v > top / Math.E ? 1 : 0;
            // 水平線からの下がり（DIP）→ 水面の上の距離（m）→ 波のどこか
            var far = MetresAt / sunk;
            var (wave, small) = (Math.Tau * far / 1.5 + 2.4, Math.Tau * far / 0.705 + 2.1);
            var face = 0.5 + 0.5 * Math.Cos(wave - 0.9);
            var at = centre + scale * 4.2 * sunk / 62 * (Math.Sin(wave) + 0.30 * Math.Sin(2 * wave + 0.7) + 0.22 * Math.Sin(small) - 0.31); // 明るい所の重みで、列の中心を灯りの真下に置く
            var half = (0.64 + wide / 2.0 * (0.34 + 0.80 * Math.Min(1, deep / 15)) * (0.22 + 0.78 * face) * (0.92 + 0.08 * Math.Sin(r * 2.4 + 1)) * (1 + 0.22 * Math.Clamp((under - 14) / 24, 0, 1))) * scale;
            for (var x = (int)Math.Floor((at - half) / pitch); x <= (int)Math.Ceiling((at + half) / pitch); x++)
            {
                var off = ((x + 0.5) * pitch - at) / (half + 0.8 * scale);
                var near = Math.Exp(-off * off * 1.3);
                var chance = Chance(x - middle + 70, r);
                if (chance > 0.30 + 0.74 * near) continue;
                var alpha = Math.Min(0.8, (0.34 + 0.80 * face) * light * 1.15 * Math.Pow(top, 0.7) * near * (1 - 0.55 * Math.Min(1, deep / 20)));
                for (var b = 0; b < dot; b++)
                    for (var a = 0; a < (chance < 0.25 ? pitch : pitch - 1); a++)
                        Over(x * pitch + a, y + b, red, green, blue, alpha);
            }
        }
        return to;
    }

    /// <summary>水面より下を隠し、天井の光を見出しの下（top）から始める（境はどちらもやわらかく）。変わった行だけを書く。</summary>
    void Cut(double level, double top)
    {
        if ((level, top) == (_level, _top) || _bitmap is null) return;
        const double soft = 9, dim = 10;
        var (width, height) = (_bitmap.PixelWidth * 4, _bitmap.PixelHeight);
        var first = top != _top ? 0 : (int)Math.Clamp((Math.Min(level, _level) - soft - FromY) * _scale - 1, 0, height);
        (_level, _top) = (level, top);
        if (first >= height) return;
        var part = new byte[(height - first) * width];
        for (var y = first; y < height; y++)
        {
            var kept = 1 - Smooth(level - soft, level, (y + 0.5) / _scale + FromY);
            if (kept <= 0) break; // 残りは空のまま
            var (from, into) = (y * width, (y - first) * width);
            if (kept >= 1) Array.Copy(_full, from, part, into, width);
            else for (var i = 0; i < width; i++) part[into + i] = (byte)(_full[from + i] * kept + 0.5);
            var open = from / 4 < _roof.Length ? kept * Smooth(top, top + dim, (y + 0.5) / _scale + FromY) : 0;
            if (open <= 0) continue;
            for (var i = 0; i < width; i += 4)
            {
                // 桟橋と灯りの後ろへ敷く
                var at = into + i;
                var alpha = _roof[(from + i) / 4] * open * (255 - part[at + 3]) / 255;
                part[at] = (byte)(part[at] + _warm.B * alpha + 0.5);
                part[at + 1] = (byte)(part[at + 1] + _warm.G * alpha + 0.5);
                part[at + 2] = (byte)(part[at + 2] + _warm.R * alpha + 0.5);
                part[at + 3] = (byte)(part[at + 3] + 255 * alpha + 0.5);
            }
        }
        using (var pixels = _bitmap.PixelBuffer.AsStream())
        {
            pixels.Position = (long)first * width;
            pixels.Write(part);
        }
        _bitmap.Invalidate();
    }

    /// <summary>天井に返った光の、見えている上と下の端（親の DIP。見えていなければ null）。確かめる用。</summary>
    public (double Top, double Bottom)? Ceiling
    {
        get
        {
            if (Seen is null || _put is not { } put) return null;
            var (bytes, wide) = (_bitmap!.PixelBuffer.ToArray(), _bitmap.PixelWidth * 4);
            var rows = Enumerable.Range(0, _roof.Length * 4 / wide).Where(y => Enumerable.Range(y * wide, wide).Any(i => bytes[i] > _full[i] + 6)).ToList();
            return rows.Count == 0 ? null : (rows[0] / _scale + FromY + put.At.Y, (rows[^1] + 1) / _scale + FromY + put.At.Y);
        }
    }

    /// <summary>描いてある画素の大きさと、少しでも色のある、いちばん下の所（親の DIP。見えていなければ null）。確かめる用。</summary>
    public (int Width, int Height, double Low)? Seen
    {
        get
        {
            if (Visibility != Visibility.Visible || _bitmap is null || _put is not { } put) return null;
            var bytes = _bitmap.PixelBuffer.ToArray();
            var last = Array.FindLastIndex(bytes, b => b > 2);
            return last < 0 ? null : (_bitmap.PixelWidth, _bitmap.PixelHeight, last / 4 / _bitmap.PixelWidth / _scale + FromY + put.At.Y);
        }
    }
}
