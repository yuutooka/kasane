using Kasane.Panel.Services;
using Microsoft.UI.Xaml;

namespace Kasane.Panel;

public partial class App : Application
{
    MainWindow? _window;

    public App()
    {
        InitializeComponent();
    }

    protected override void OnLaunched(LaunchActivatedEventArgs args)
    {
        var given = Environment.GetCommandLineArgs().Skip(1).ToArray();
        // 確かめるときは、ユーザーの入力先を奪わない（窓が手前にあるときの動きを見る --stage-front だけは別）
        if (MainWindow.TestScreenAt() is not null && !given.Contains("--stage-front")) Quiet.Keep();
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
        _window.Activate();
    }

    /// <summary>
    /// 試作の 2 つの窓は、ほかの窓が残っている間は閉じずに隠す（中の頁は設定の知らせを受け続けるので、開くたびに作ると溜まる）。
    /// 見えている窓が無くなったら、隠した物も閉じて終わる。
    /// </summary>
    void Tidy()
    {
        if (_window is not null || _neo?.AppWindow.IsVisible == true || _overlay?.AppWindow.IsVisible == true) return;
        var (neo, overlay) = (_neo, _overlay);
        (_neo, _overlay) = (null, null);
        neo?.Close();
        overlay?.Close();
    }

    NeoWindow? _neo;

    /// <summary>試作の窓を開く（開いていれば前に出す）。</summary>
    public void OpenNeo(Windows.Graphics.SizeInt32? size = null)
    {
        if (_neo is null)
        {
            _neo = new NeoWindow(size, MainWindow.TestScreenAt());
            _neo.AppWindow.Closing += (window, e) =>
            {
                e.Cancel = true;
                window.Hide();
                Tidy();
            };
        }
        // 確かめるときは、ユーザーの入力先を奪わないように、前に出さずに見せる
        if (MainWindow.TestScreenAt() is null) _neo.Activate();
        else _neo.AppWindow.Show(false);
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
