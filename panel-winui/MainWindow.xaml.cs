using Kasane.Panel.Services;
using Microsoft.UI.Windowing;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media.Imaging;
using Windows.Graphics;

namespace Kasane.Panel;

public sealed partial class MainWindow : Window
{
    readonly string[] _args;

    public MainWindow(string[] args)
    {
        _args = args;
        InitializeComponent();
        ExtendsContentIntoTitleBar = true;
        SetTitleBar(TitleBar);
        AppWindow.TitleBar.PreferredHeightOption = TitleBarHeightOption.Tall;
        AppWindow.Title = "kasane";
        var icon = Path.Combine(AppContext.BaseDirectory, "Assets", "kasane.ico");
        if (File.Exists(icon)) AppWindow.SetIcon(icon);

        PlaceWindow();
        Look.Init(this, Root);
        Look.Applied += ShowDeepWater;
        ShowDeepWater();
        Live.Changed += ShowStatus;

        if (Arg("--look") is { } look && Enum.TryParse<LookKind>(look, true, out var kind)) Look.Set(kind);
        if (Arg("--page") is { } page) Go(page);

        Live.Start(DispatcherQueue);
        Root.Loaded += (_, _) =>
        {
            if (Nav.SelectedItem is NavigationViewItem item) item.Focus(FocusState.Programmatic);
        };
        Closed += (_, _) => SaveBounds();

        if (Arg("--layout-check") is { } output) LayoutCheck.Run(this, output);
    }

    string? Arg(string name)
    {
        var i = Array.IndexOf(_args, name);
        return i >= 0 && i + 1 < _args.Length ? _args[i + 1] : null;
    }

    /// <summary>前に閉じたときの位置と大きさ（無ければ 1040×720 を画面の中ほどに）。</summary>
    void PlaceWindow()
    {
        if (AppWindow.Presenter is OverlappedPresenter presenter)
        {
            var scale = DisplayScale();
            presenter.PreferredMinimumWidth = (int)(760 * scale);
            presenter.PreferredMinimumHeight = (int)(560 * scale);
        }
        if (Prefs.Bounds is { } saved && OnSomeScreen(saved))
        {
            AppWindow.MoveAndResize(saved);
            return;
        }
        var s = DisplayScale();
        var area = DisplayArea.GetFromWindowId(AppWindow.Id, DisplayAreaFallback.Primary).WorkArea;
        var w = (int)(1040 * s);
        var h = (int)(720 * s);
        AppWindow.MoveAndResize(new RectInt32(area.X + (area.Width - w) / 2, area.Y + (area.Height - h) / 2, w, h));
    }

    double DisplayScale()
    {
        var hwnd = WinRT.Interop.WindowNative.GetWindowHandle(this);
        var dpi = GetDpiForWindow(hwnd);
        return dpi > 0 ? dpi / 96.0 : 1.0;
    }

    static bool OnSomeScreen(RectInt32 r)
    {
        var area = DisplayArea.GetFromRect(r, DisplayAreaFallback.None);
        return area is not null;
    }

    void SaveBounds()
    {
        if (AppWindow.Presenter is OverlappedPresenter { State: OverlappedPresenterState.Restored })
            Prefs.Bounds = new RectInt32(AppWindow.Position.X, AppWindow.Position.Y, AppWindow.Size.Width, AppWindow.Size.Height);
    }

    void ShowDeepWater()
    {
        var deep = Look.Actual == LookKind.Deep;
        if (deep && DeepWater.Source is null)
        {
            var path = Path.Combine(AppContext.BaseDirectory, "Assets", "deep.png");
            if (File.Exists(path)) DeepWater.Source = new BitmapImage(new Uri(path));
        }
        DeepWater.Visibility = deep ? Visibility.Visible : Visibility.Collapsed;
    }

    void ShowStatus()
    {
        StatusText.Text = Live.Running ? "実行中" : "停止中";
        StatusDot.Opacity = Live.Running ? 1 : 0.3;
    }

    void OnNavigate(NavigationView sender, NavigationViewSelectionChangedEventArgs args)
    {
        if (args.SelectedItem is NavigationViewItem { Tag: string tag }) Show(tag);
    }

    /// <summary>頁を開く（名前は Tag: home / engine / display / recognition / learning / developer）。</summary>
    public void Go(string tag)
    {
        foreach (var item in Nav.MenuItems.OfType<NavigationViewItem>())
        {
            if ((string)item.Tag != tag) continue;
            Nav.SelectedItem = item;
            // 開いた頁の項目に焦点を置く（起動直後に、別の項目へ焦点の枠が出ないように）
            item.Focus(FocusState.Programmatic);
        }
        Show(tag);
    }

    void Show(string tag)
    {
        foreach (var page in Pages.Children.OfType<FrameworkElement>())
            page.Visibility = (string)page.Tag == tag ? Visibility.Visible : Visibility.Collapsed;
    }

    public IEnumerable<FrameworkElement> PageElements => Pages.Children.OfType<FrameworkElement>();

    [System.Runtime.InteropServices.DllImport("user32.dll")]
    static extern uint GetDpiForWindow(IntPtr hwnd);
}
