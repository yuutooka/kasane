using Kasane.Panel.Services;
using Microsoft.UI.Xaml;

namespace Kasane.Panel;

public partial class App : Application
{
    MainWindow? _window;

    public App()
    {
        Warm();
        InitializeComponent();
    }

    /// <summary>
    /// 前に開いたときに使った所の記録（.NET の ProfileOptimization。データの置き場所の cache）を読み、窓を作るのと並べて先に用意する。
    /// 記録は、はじめの 1 分の分を毎回書き直す（途中で終わったら、そこまで）。無くても、書けなくても、遅いだけで動きは同じ。
    /// </summary>
    static void Warm()
    {
        try
        {
            var folder = KasaneFiles.PathOf("cache");
            Directory.CreateDirectory(folder);
            System.Runtime.ProfileOptimization.SetProfileRoot(folder);
            System.Runtime.ProfileOptimization.StartProfile(Environment.GetCommandLineArgs().Contains("--neo") ? "panel-neo.jit" : "panel.jit");
            _ = Task.Delay(60_000).ContinueWith(_ => System.Runtime.ProfileOptimization.StartProfile(null));
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException) { }
    }

    protected override void OnLaunched(LaunchActivatedEventArgs args)
    {
        var given = Environment.GetCommandLineArgs().Skip(1).ToArray();
        // 確かめるときは、ユーザーの入力先を奪わない（窓が手前にあるときの動きを見る --stage-front だけは別）
        if (MainWindow.TestScreenAt() is not null && !given.Contains("--stage-front")) Quiet.Keep();
#if PANEL_CHECKS
        CheckPanel(given);
#elif MODEL_UI_TEST
        ModelFixture.Check();
#else
        Shortcut.Start(Call);
#endif
        // 確かめる用: 試作の窓だけを開く。頁を選んだら、いまのパネルをその頁で開く
        if ((given.Contains("--neo") || given.Contains("--overlay")) && Prefs.Trials)
        {
            Live.Start(Microsoft.UI.Dispatching.DispatcherQueue.GetForCurrentThread());
            if (given.Contains("--overlay"))
            {
                OpenPage("overlay");
                return;
            }
            var i = Array.IndexOf(given, "--size");
            var size = i >= 0 && i + 1 < given.Length && given[i + 1].Split('x') is [var w, var h] && int.TryParse(w, out var tw) && int.TryParse(h, out var th)
                ? new Windows.Graphics.SizeInt32(tw, th) : (Windows.Graphics.SizeInt32?)null;
            OpenNeo(size);
            return;
        }
        _window = new MainWindow(given);
        _window.Closed += (_, _) => { _window = null; Tidy(); };
        if (MainWindow.TestScreenAt() is not null && !given.Contains("--stage-front")) _window.AppWindow.Show(false);
        else _window.Activate();
    }

    /// <summary>
    /// 試作の 2 つの窓は、ほかの窓が残っている間は閉じずに隠す（中の頁は設定の知らせを受け続けるので、開くたびに作ると溜まる）。
    /// 見えている窓が無くなったら、隠した物も閉じて終わる。
    /// </summary>
    void Tidy()
    {
        if (_window is not null || _neo?.AppWindow.IsVisible == true || _overlay?.AppWindow.IsVisible == true) return;
        if (_tucked && Shortcut.Ready) return; // キーでしまった窓は、同じキーでまた出てくる
        var (neo, overlay) = (_neo, _overlay);
        (_neo, _overlay) = (null, null);
        neo?.PrepareToClose();
        neo?.Close();
        overlay?.Close();
    }

    NeoWindow? _neo;

    /// <summary>試作の窓を開く（開いていれば前に出す）。</summary>
    public void OpenNeo(Windows.Graphics.SizeInt32? size = null)
    {
        if (_neo is null)
        {
            var at = MainWindow.TestScreenAt();
            var neo = _neo = new NeoWindow(size, at);
            _neo.Paneled += OpenPanel;
            _neo.Lacked += id =>
            {
                OpenPage("engine");
                _window?.PageElements.OfType<Pages.EnginePage>().First().Choose(id);
            };
            _neo.AppWindow.Closing += (window, e) =>
            {
                // 最後の窓はそのまま閉じる。Closing の中で縮めたり、もう一度 Close したりしない。
                if (_window is not null || _overlay?.AppWindow.IsVisible == true)
                {
                    e.Cancel = true;
                    window.Hide();
                    neo.ResetForReuse();
                }
                else neo.PrepareToClose();
                if (at is null) neo.SaveBounds();
            };
            neo.Closed += (_, _) =>
            {
                if (_neo != neo) return;
                _neo = null;
                Tidy();
            };
            _neo.Activated += (_, e) =>
            {
                if (e.WindowActivationState == WindowActivationState.Deactivated) _before = 0; // 自分でほかの窓へ移ったら、もう返さない
            };
        }
        _tucked = false;
        if (_neo.AppWindow.Presenter is Microsoft.UI.Windowing.OverlappedPresenter { State: Microsoft.UI.Windowing.OverlappedPresenterState.Minimized } presenter) presenter.Restore(false);
        // 確かめるときは、ユーザーの入力先を奪わないように、前に出さずに見せる
        if (MainWindow.TestScreenAt() is null) _neo.Activate();
        else _neo.AppWindow.Show(false);
    }

    /// <summary>キーでしまってあるか（× で閉じたのとは別。パネルは終わらずに、呼び出しを待つ）。</summary>
    bool _tucked;
    /// <summary>呼び出す前に使っていた窓。</summary>
    nint _before;

    /// <summary>キーで呼び出す・しまう。wide は、中まで開く（手前に出ているときは、広げる・縮める）。</summary>
    void Call(bool wide)
    {
        var testing = MainWindow.TestScreenAt() is not null;
        var now = GetForegroundWindow();
        var here = _neo is { AppWindow.IsVisible: true } && (testing || now == WinRT.Interop.WindowNative.GetWindowHandle(_neo));
        if (here && !wide)
        {
            _tucked = true;
            if (!testing && _before != 0 && IsWindowVisible(_before) && !IsIconic(_before)) SetForegroundWindow(_before); // 前の窓へ、入力先を返す
            _neo!.AppWindow.Hide();
            return;
        }
        if (!here)
        {
            OpenNeo();
            _before = now;
        }
        if (wide && (here || !_neo!.Opened)) _neo!.Turn();
    }

    [System.Runtime.InteropServices.DllImport("user32.dll")]
    static extern nint GetForegroundWindow();
    [System.Runtime.InteropServices.DllImport("user32.dll")]
    static extern bool SetForegroundWindow(nint window);
    [System.Runtime.InteropServices.DllImport("user32.dll")]
    static extern bool IsWindowVisible(nint window);
    [System.Runtime.InteropServices.DllImport("user32.dll")]
    static extern bool IsIconic(nint window);

    /// <summary>前のパネルを開く。もう開いていれば、見ていた頁のまま前に出す。</summary>
    void OpenPanel()
    {
        if (_window is null)
        {
            OpenPage("home");
            return;
        }
        if (_window.AppWindow.Presenter is Microsoft.UI.Windowing.OverlappedPresenter { State: Microsoft.UI.Windowing.OverlappedPresenterState.Minimized } presenter) presenter.Restore(false);
        _window.Activate();
    }

    OverlayWindow? _overlay;

    void OpenPage(string page)
    {
        if (page == "neo")
        {
            OpenNeo();
            return;
        }
        if (page == "overlay")
        {
            if (_overlay is null)
            {
                _overlay = new OverlayWindow(OpenPage, MainWindow.TestScreenAt());
                _overlay.Left += () =>
                {
                    _overlay?.AppWindow.Hide();
                    Tidy();
                };
            }
            _overlay.Activate();
            return;
        }
        if (_window is null)
        {
            _window = new MainWindow(["--page", page]);
            _window.Closed += (_, _) => { _window = null; Tidy(); };
        }
        else _window.Go(page);
        _window.Activate();
    }
}
