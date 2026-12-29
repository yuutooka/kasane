using Kasane.Panel.Services;
using Microsoft.UI.Xaml;

// 専用ビルドのみ。実際の WinUI の画面と、通常の終了経路を使う。
namespace Kasane.Panel
{
    public partial class App
    {
        async void CheckPanel(string[] args)
        {
            var dir = Environment.GetEnvironmentVariable("KASANE_HOME");
            if (string.IsNullOrEmpty(dir) || MainWindow.TestScreenAt() is null ||
                !File.Exists(Path.Combine(dir, "panel-test.tmp")) ||
                Environment.GetEnvironmentVariable("KASANE_TRY") is null)
                Environment.Exit(2);

            var log = Path.Combine(dir, "result.txt");
            void Check(bool pass, string detail) =>
                File.AppendAllText(log, $"{(pass ? "OK" : "FAIL")} {detail}\n");
            try
            {
                await Task.Delay(1000);
                if (args.Contains("--neo") != (_neo is not null)) throw new InvalidOperationException("wrong window");
                if (_neo is { } neo) await neo.CheckHome(Check);
                else await _window!.CheckPane(args, Check);
                File.AppendAllText(log, "DONE\n");
                ((Window?)_neo ?? _window!).Close();
            }
            catch (Exception e)
            {
                File.AppendAllText(log, $"FAIL {e}\n");
                Environment.Exit(1);
            }
        }
    }

    public sealed partial class MainWindow
    {
        internal async Task CheckPane(string[] args, Action<bool, string> check)
        {
            // 初回レイアウト後、保存した開閉状態が適用されてから測る。
            for (int i = 0; !_paneReady && i < 100; i++) await Task.Delay(50);
            check(_paneReady, "pane initialized");
            bool open = args.Contains("--initial-open");
            async Task Bounds(string step)
            {
                // アニメーションが終わってから、安定した位置で判定する。
                await Task.Delay(800);
                var left = Pages.TransformToVisual(Root).TransformPoint(default).X;
                var right = left + Pages.ActualWidth;
                var expected = open ? Nav.OpenPaneLength : Nav.CompactPaneLength;
                check(Nav.IsPaneOpen == open && Pages.ActualWidth > 0 &&
                    Math.Abs(left - expected) < 2 && Math.Abs(right - Root.ActualWidth) < 2,
                    $"{step}: open={Nav.IsPaneOpen} left={left:F1}/{expected} right={right:F1}/{Root.ActualWidth:F1}");
            }

            await Bounds("startup");
            foreach (var page in new[] { "home", "engine", "display" })
            {
                Go(page);
                Nav.IsPaneOpen = open = !open;
                await Bounds(page);
            }
            // 幅が狭いときのメニューは本文に重なる。広げると直前の状態に戻る。
            var size = AppWindow.Size;
            var scale = Root.XamlRoot.RasterizationScale;
            var saved = open;
            AppWindow.Resize(new((int)(620 * scale), size.Height));
            open = false;
            await Bounds("narrow");
            AppWindow.Resize(size);
            open = saved;
            await Bounds("restore");
            Nav.IsPaneOpen = !open; // 開閉中に終了
        }
    }

    public sealed partial class NeoWindow
    {
        internal Task CheckHome(Action<bool, string> check) => _page.CheckHome(check);
    }
}

namespace Kasane.Panel.Pages
{
    public sealed partial class StagePage
    {
        internal async Task CheckHome(Action<bool, string> check)
        {
            Controls.DotMark.CheckLayers(check);
            _learned = true;
            Teach(false);
            foreach (int targets in new[] { 0, 1, 0 })
            {
                _pretend = Pretend(targets);
                Say();
                foreach (var (mode, away, over) in new[] {
                    ("always", true, true), ("hover", false, true),
                    ("replace", true, false), ("off", false, false) })
                {
                    Live.Set("mode", mode);
                    foreach (var (pointed, expected) in new[] { (false, away), (true, over), (false, away) })
                    {
                        Read(pointed);
                        await Task.Delay(pointed ? 520 : 180);
                        check(_world.Told == expected && _reading == pointed,
                            $"targets={targets} mode={mode} hover={pointed} translated={_world.Told}/{expected}");
                    }
                }
            }
            Live.Set("mode", "always");
            // 案内が「原文」を見せている途中で中断しても、普段の設定に戻る。
            Teach(true);
            Hand(true);
            Speak();
            check(!_world.Told, "lesson: original");
            Teach(false);
            check(_world.Told, "lesson: restore always");
            _pretend = null;
            Say();
            check(!_world.Told, "stopped");
        }
    }
}

namespace Kasane.Panel.Controls
{
    public sealed partial class DotMark
    {
        internal static void CheckLayers(Action<bool, string> check)
        {
            var mark = Layers();
            // 物理演算による微小な揺れは許し、2 枚の形自体が開閉しないことを全フレームで確認する。
            bool KeepsShape(bool open)
            {
                mark.Show(open, animate: false);
                mark.Point(true);
                for (var i = 0; i < 120; i++)
                {
                    if (i == 80) mark.Point(false);
                    mark.Step(1f / 60);
                    var shape = open ? mark._to : mark._from;
                    for (int j = 0; j < shape.Length; j++)
                        if (System.Numerics.Vector2.Distance(mark._beads.Home[j], shape[j]) > 0.01f)
                            return false;
                }
                return true;
            }
            check(KeepsShape(false), "closed hover");
            check(KeepsShape(true), "open hover");
            mark.PressLayers(true);
            mark.Step(1f / 60);
            check(mark._beads.Home[0].X > mark._to[0].X, "press to close");
            mark.PressLayers(false);
            mark.Show(false, animate: false);
            mark.Step(1f / 60);
            check(mark._beads.Home[0] == mark._from[0], "release to home");
        }
    }
}
