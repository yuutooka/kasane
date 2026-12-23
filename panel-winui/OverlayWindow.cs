using System.Runtime.InteropServices;
using Kasane.Panel.Pages;
using Microsoft.UI.Composition;
using Microsoft.UI.Input;
using Microsoft.UI.Windowing;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Media;
using Windows.Foundation;
using Windows.Graphics;

namespace Kasane.Panel;

/// <summary>
/// 小さな重ね窓（試し）: 見本と、触れる 3 つの名札だけを、枠も題名の帯も無しでほかの窓の上に出す。選ぶ物は、押した名札の下にだけ出る。
/// 地は透明で、必要な所だけ黒い面を敷く。何も無い所は窓の形から切り抜くので、後ろのアプリをそのまま押せる。
/// 左の印をつかむと動かせる。Esc か × で閉じる。確かめる用: --overlay で、この窓だけを開く。
/// </summary>
public sealed partial class OverlayWindow : Window
{
    readonly IntPtr _handle;
    readonly TouchPage _page = new(small: true);

    public OverlayWindow(Action<string> open, PointInt32? at = null)
    {
        Title = "kasane（小さく）";
        Content = _page;
        SystemBackdrop = new ClearBackdrop();
        _handle = WinRT.Interop.WindowNative.GetWindowHandle(this);
        if (AppWindow.Presenter is OverlappedPresenter presenter)
        {
            presenter.SetBorderAndTitleBar(false, false);
            presenter.IsResizable = presenter.IsMaximizable = presenter.IsMinimizable = false;
            presenter.IsAlwaysOnTop = true;
        }
        AppWindow.IsShownInSwitchers = false;
        // 題名の帯を外しても細い白い枠が残るので、窓の種類からも枠を外す
        const long frame = 0x00C00000 | 0x00040000 | 0x00800000; // WS_CAPTION・WS_THICKFRAME・WS_BORDER
        SetWindowLongPtr(_handle, -16 /* GWL_STYLE */, (nint)((long)GetWindowLongPtr(_handle, -16) & ~frame));
        SetWindowPos(_handle, 0, 0, 0, 0, 0, 0x0037 /* 大きさ・位置・順番はそのまま、枠を計り直す */);
        MakeClear();

        // 先に置く画面を決めてから、その画面の拡大率で大きさを決める
        if (at is { } point) AppWindow.Move(point);
        var scale = GetDpiForWindow(_handle) / 96.0;
        AppWindow.Resize(new SizeInt32((int)Math.Ceiling(TouchPage.SmallWidth * scale), (int)Math.Ceiling(TouchPage.SmallHeight * scale)));
        if (at is null && DisplayArea.GetFromWindowId(AppWindow.Id, DisplayAreaFallback.Primary)?.WorkArea is { } area)
            AppWindow.Move(new PointInt32(area.X + area.Width - AppWindow.Size.Width - 24, area.Y + 24));

        _page.Shaped += Shape;
        _page.Closed += () => Left?.Invoke();
        _page.ListAsked += () =>
        {
            open("neo");
            Left?.Invoke();
        };
        Services.Live.Sync();
    }

    /// <summary>しまってほしい（閉じるボタン・Esc・大きな窓で開いた後）。</summary>
    public event Action? Left;

    /// <summary>窓の形を、面のある所だけにする。つかんで動かせる所も合わせる。</summary>
    void Shape(IReadOnlyList<Rect> plates, Rect grip)
    {
        var scale = _page.XamlRoot?.RasterizationScale ?? GetDpiForWindow(_handle) / 96.0;
        RectInt32 Pixels(Rect r)
        {
            var (x, y) = ((int)Math.Floor(r.X * scale), (int)Math.Floor(r.Y * scale));
            return new(x, y, (int)Math.Ceiling(r.Right * scale) - x, (int)Math.Ceiling(r.Bottom * scale) - y);
        }
        var all = CreateRectRgn(0, 0, 0, 0);
        foreach (var plate in plates.Select(Pixels))
        {
            var one = CreateRectRgn(plate.X, plate.Y, plate.X + plate.Width, plate.Y + plate.Height);
            CombineRgn(all, all, one, 2 /* RGN_OR */);
            DeleteObject(one);
        }
        SetWindowRgn(_handle, all, true); // 渡した形は Windows が持つので、こちらでは消さない
        InputNonClientPointerSource.GetForWindowId(AppWindow.Id).SetRegionRects(NonClientRegionKind.Caption, [Pixels(grip)]);
    }

    // ---- 透明な地 ----

    SubclassProc? _proc;

    void MakeClear()
    {
        // 空の範囲をぼかす指定にすると、DWM が窓の濃さ（アルファ）を見るようになる。地は黒・濃さ 0 で塗る
        var nothing = CreateRectRgn(-2, -2, -1, -1);
        var blur = new BlurBehind { Flags = 3, Enable = 1, Region = nothing };
        DwmEnableBlurBehindWindow(_handle, ref blur);
        DeleteObject(nothing);
        var (square, none) = (1u, 0xFFFFFFFEu);
        DwmSetWindowAttribute(_handle, 33 /* 角 */, ref square, 4);
        DwmSetWindowAttribute(_handle, 34 /* 縁の色 */, ref none, 4);
        _proc = (window, message, w, l, _, _) =>
        {
            if (message != 0x0014 /* WM_ERASEBKGND */) return DefSubclassProc(window, message, w, l);
            GetClientRect(window, out var area);
            FillRect(w, ref area, GetStockObject(4 /* BLACK_BRUSH */));
            return 1;
        };
        SetWindowSubclass(_handle, _proc, 1, 0);
    }

    /// <summary>何も描かない後ろ（Mica などの代わり）。</summary>
    sealed partial class ClearBackdrop : SystemBackdrop
    {
        static Windows.UI.Composition.Compositor? _compositor;
        static object? _queue;

        protected override void OnTargetConnected(ICompositionSupportsSystemBackdrop target, XamlRoot root)
        {
            base.OnTargetConnected(target, root);
            if (_compositor is null)
            {
                if (Windows.System.DispatcherQueue.GetForCurrentThread() is null)
                {
                    CreateDispatcherQueueController(new QueueOptions { Size = Marshal.SizeOf<QueueOptions>(), Thread = 2, Apartment = 2 }, out var queue);
                    _queue = queue;
                }
                _compositor = new Windows.UI.Composition.Compositor();
            }
            target.SystemBackdrop = _compositor.CreateColorBrush(Windows.UI.Color.FromArgb(0, 255, 255, 255));
        }

        protected override void OnTargetDisconnected(ICompositionSupportsSystemBackdrop target)
        {
            base.OnTargetDisconnected(target);
            target.SystemBackdrop = null;
        }
    }

    [StructLayout(LayoutKind.Sequential)] struct QueueOptions { public int Size, Thread, Apartment; }
    [StructLayout(LayoutKind.Sequential)] struct BlurBehind { public uint Flags; public int Enable; public IntPtr Region; public int Transition; }
    [StructLayout(LayoutKind.Sequential)] struct Area { public int Left, Top, Right, Bottom; }
    delegate IntPtr SubclassProc(IntPtr window, uint message, IntPtr w, IntPtr l, nuint id, nuint data);

    [DllImport("CoreMessaging.dll")] static extern int CreateDispatcherQueueController(QueueOptions options, out IntPtr controller);
    [DllImport("dwmapi.dll")] static extern int DwmEnableBlurBehindWindow(IntPtr window, ref BlurBehind blur);
    [DllImport("dwmapi.dll")] static extern int DwmSetWindowAttribute(IntPtr window, int attribute, ref uint value, int size);
    [DllImport("comctl32.dll")] static extern bool SetWindowSubclass(IntPtr window, SubclassProc proc, nuint id, nuint data);
    [DllImport("comctl32.dll")] static extern IntPtr DefSubclassProc(IntPtr window, uint message, IntPtr w, IntPtr l);
    [DllImport("gdi32.dll")] static extern IntPtr CreateRectRgn(int left, int top, int right, int bottom);
    [DllImport("gdi32.dll")] static extern int CombineRgn(IntPtr to, IntPtr a, IntPtr b, int mode);
    [DllImport("gdi32.dll")] static extern bool DeleteObject(IntPtr item);
    [DllImport("gdi32.dll")] static extern IntPtr GetStockObject(int item);
    [DllImport("user32.dll")] static extern int SetWindowRgn(IntPtr window, IntPtr region, bool redraw);
    [DllImport("user32.dll")] static extern bool GetClientRect(IntPtr window, out Area area);
    [DllImport("user32.dll")] static extern int FillRect(IntPtr dc, ref Area area, IntPtr brush);
    [DllImport("user32.dll")] static extern nint GetWindowLongPtr(IntPtr window, int index);
    [DllImport("user32.dll")] static extern nint SetWindowLongPtr(IntPtr window, int index, nint value);
    [DllImport("user32.dll")] static extern bool SetWindowPos(IntPtr window, IntPtr after, int x, int y, int width, int height, uint flags);
    [DllImport("user32.dll")] static extern uint GetDpiForWindow(IntPtr window);
}
