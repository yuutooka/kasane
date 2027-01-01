using System.Runtime.InteropServices;
using Microsoft.UI.Xaml;
using Windows.UI;

namespace Kasane.Panel.Services;

/// <summary>
/// 窓の地の色。窓が出たときや広がったとき、中身が描かれるまでの間は、Windows が塗った窓の地が見える。
/// そのままだと、画面では暗い配色で真っ黒、明るい配色で真っ白の板になる（2026-12-31 に画面を撮って測った。暗い配色で、
/// 起動時に約 0.7 秒、広げるたびに 1〜2 コマ）。中身と同じ色で塗っておく。
/// </summary>
static class WindowGround
{
    /// <summary>窓が生きている間、Windows に渡した関数を残しておく。</summary>
    static readonly Dictionary<IntPtr, SubclassProc> Kept = [];

    /// <summary>窓の地を、この色で塗るようにする。色は塗るたびに尋ねる（配色を替えても合う）。</summary>
    public static void Paint(Window window, Func<Color> color)
    {
        var handle = WinRT.Interop.WindowNative.GetWindowHandle(window);
        SubclassProc proc = (at, message, w, l, _, _) =>
        {
            if (message == 0x0014 /* WM_ERASEBKGND */)
            {
                var c = color();
                GetClientRect(at, out var area);
                var brush = CreateSolidBrush((uint)(c.R | c.G << 8 | c.B << 16));
                FillRect(w, ref area, brush);
                DeleteObject(brush);
                return 1;
            }
            var result = DefSubclassProc(at, message, w, l);
            if (message == 0x0082 /* WM_NCDESTROY（最後の知らせ） */) Kept.Remove(at);
            return result;
        };
        Kept[handle] = proc;
        SetWindowSubclass(handle, proc, 2, 0);
    }

    /// <summary>窓を、この高さ（画素）より低くさせない。</summary>
    public static void KeepTall(IntPtr window, Func<int> least)
    {
        SubclassProc proc = (at, message, w, l, _, _) =>
        {
            // WINDOWPOS: 高さは 28 バイト目、印は 32 バイト目（1 は大きさを変えない）
            if (message == 0x0046 /* WM_WINDOWPOSCHANGING */ && (Marshal.ReadInt32(l, 32) & 1) == 0 && least() is var tall && Marshal.ReadInt32(l, 28) < tall)
                Marshal.WriteInt32(l, 28, tall);
            var result = DefSubclassProc(at, message, w, l);
            if (message == 0x0082 /* WM_NCDESTROY（最後の知らせ） */) Kept.Remove(at);
            return result;
        };
        Kept[window] = proc;
        SetWindowSubclass(window, proc, 3, 0);
    }

    [StructLayout(LayoutKind.Sequential)] struct Area { public int Left, Top, Right, Bottom; }
    delegate IntPtr SubclassProc(IntPtr window, uint message, IntPtr w, IntPtr l, nuint id, nuint data);

    [DllImport("comctl32.dll")] static extern bool SetWindowSubclass(IntPtr window, SubclassProc proc, nuint id, nuint data);
    [DllImport("comctl32.dll")] static extern IntPtr DefSubclassProc(IntPtr window, uint message, IntPtr w, IntPtr l);
    [DllImport("user32.dll")] static extern bool GetClientRect(IntPtr window, out Area area);
    [DllImport("user32.dll")] static extern int FillRect(IntPtr canvas, ref Area area, IntPtr brush);
    [DllImport("gdi32.dll")] static extern IntPtr CreateSolidBrush(uint color);
    [DllImport("gdi32.dll")] static extern bool DeleteObject(IntPtr one);
}
