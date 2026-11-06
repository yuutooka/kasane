using System.Diagnostics;
using Kasane.Panel.Pages;
using Microsoft.UI.Xaml;

namespace Kasane.Panel.Services;

/// <summary>
/// 本物の kasane でエンジンを切り替えて、パネルが固まらないかと、行の「読み込み中」「切り替え待ち」が本体の状態に
/// 合わせて動くかを確かめる（kasane-panel --engine-check 出力フォルダ）。行は、押したときと同じ形で選ぶ。
/// 順: local を選んで準備ができるまで → 最初のエンジンに戻す → local を選び、読み込み中に deepl を選び直す →
/// 最初のエンジンに戻す。本物の設定を変えるので、終わったら（失敗しても）最初のエンジンに戻す。
/// UI のスレッドには 16 ms ごとの脈を打たせ、間が空いた最大を書く（固まれば、そこが大きくなる）。
/// 結果は 出力フォルダ\engine.txt。
/// </summary>
public static class EngineCheck
{
    public static async void Run(MainWindow window, string outDir)
    {
        Directory.CreateDirectory(outDir);
        var log = new List<string>();
        var clock = Stopwatch.StartNew();
        var beat = window.DispatcherQueue.CreateTimer();
        beat.Interval = TimeSpan.FromMilliseconds(16);
        double last = 0, worst = 0;
        var worstAt = "";
        var gaps = 0;
        var phase = "始め";
        beat.Tick += (_, _) =>
        {
            var now = clock.Elapsed.TotalMilliseconds;
            if (last > 0)
            {
                var gap = now - last;
                if (gap > 100) gaps++;
                if (gap > worst)
                {
                    worst = gap;
                    worstAt = $"{phase}、{now / 1000:0.0} 秒の所";
                }
            }
            last = now;
        };
        string? original = null;
        EnginePage? page = null;
        try
        {
            await Task.Delay(1500);
            window.Go("engine");
            await Task.Delay(500);
            beat.Start();
            page = (EnginePage)window.PageElements.First(p => (string)p.Tag == "engine");
            if (!Live.Running)
            {
                log.Add("kasane が動いていないので、確かめられません。");
                return;
            }
            original = Live.Str(Live.Status, "engine", "azure");
            log.Add($"最初のエンジン: {original}");

            phase = "1. local を選ぶ";
            Pick(page, "local", log, clock, phase);
            await Watch(page, log, clock, () => Engine() == "local" && Ready(), 40);

            phase = $"2. {original} に戻す";
            Pick(page, original, log, clock, phase);
            await Watch(page, log, clock, () => Engine() == original && Ready(), 40);

            phase = "3. local を選び、読み込み中に deepl を選び直す";
            Pick(page, "local", log, clock, phase);
            var started = clock.Elapsed.TotalSeconds;
            await Watch(page, log, clock, () => Loading() == "local" || clock.Elapsed.TotalSeconds - started > 5, 6);
            log.Add(Loading() == "local" ? "  （local を読み込み中に選び直す）" : "  （local の読み込み中は見えなかった。そのまま選び直す）");
            Pick(page, "deepl", log, clock, phase);
            await Watch(page, log, clock, () => (Engine() == "deepl" && Ready()) || Failed(), 40);
        }
        catch (Exception e)
        {
            log.Add(e.ToString());
        }
        finally
        {
            if (original is not null && page is not null)
            {
                phase = $"4. {original} に戻す";
                if (Live.Str(Live.Settings, "engine", "") != original || Engine() != original)
                    Pick(page, original, log, clock, phase);
                await Watch(page, log, clock, () => Engine() == original && Ready(), 40);
                log.Add(Engine() == original && Ready()
                    ? $"終わり: {original} に戻り、準備ができている"
                    : $"終わり: まだ {original} に戻っていない（本体 {Engine()}・{Live.Str(Live.Status, "state", "")}）");
                log.Add($"設定の engine: {Live.Str(Live.Settings, "engine", "")}");
            }
            beat.Stop();
            log.Add($"UI のスレッドの脈: 最大の間 {worst:0} ms（{worstAt}）、100 ms を超えた間 {gaps} 回");
            File.WriteAllLines(Path.Combine(outDir, "engine.txt"), log);
            Application.Current.Exit();
        }
    }

    static string Engine() => Live.Str(Live.Status, "engine", "");
    static string Loading() => Live.Str(Live.Status, "loading", "");
    static bool Ready() => Live.Str(Live.Status, "state", "") == "ready" && Loading().Length == 0;
    static bool Failed() => Live.Str(Live.Status, "state", "") == "error" && Loading().Length == 0;

    /// <summary>押したときと同じ形で行を選び、UI のスレッドにかかった時間を書く。</summary>
    static void Pick(EnginePage page, string id, List<string> log, Stopwatch clock, string phase)
    {
        log.Add($"[{phase}]");
        var watch = Stopwatch.StartNew();
        page.Choose(id);
        log.Add($"{Time(clock)} {id} を選んだ（UI のスレッド {watch.Elapsed.TotalMilliseconds:0.0} ms）  {page.Describe()}");
    }

    /// <summary>0.1 秒ごとに、本体の状態とパネルの見た目を見て、変わったときだけ書く。done になるか、seconds 秒で終わる。</summary>
    static async Task Watch(EnginePage page, List<string> log, Stopwatch clock, Func<bool> done, double seconds)
    {
        var until = clock.Elapsed.TotalSeconds + seconds;
        var shown = "";
        while (clock.Elapsed.TotalSeconds < until)
        {
            var now = page.Describe();
            if (now != shown)
            {
                log.Add($"{Time(clock)} {now}");
                shown = now;
            }
            if (done()) return;
            await Task.Delay(100);
        }
        log.Add($"{Time(clock)} （{seconds:0} 秒待っても終わらなかった）");
    }

    static string Time(Stopwatch clock) => $"{clock.Elapsed.TotalSeconds,6:0.0} 秒";
}
