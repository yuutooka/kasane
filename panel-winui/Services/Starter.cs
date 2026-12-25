using System.ComponentModel;
using System.Diagnostics;
using Microsoft.UI.Dispatching;

namespace Kasane.Panel.Services;

/// <summary>
/// 本体の起動と停止。頼んでから、本当に動き出す・止まるまでの様子を 1 か所で覚えて、どの窓のどこから押しても 2 つ起動しないようにする
/// （2026-11-20、動き出すまでの 1 秒ほどの間に「起動」が 2 回届き、kasane が 2 つ起動した）。UI のスレッドだけで使う。
/// </summary>
public static class Starter
{
    /// <summary>起動を頼んだ kasane の pid。動き出す（status.json が実行中になる）か、そのプロセスが終わるまで覚えておく。</summary>
    static int? _pid;

    /// <summary>
    /// ここから起動した kasane が動き出した直後（1.5 秒）。起動の二度押しで、動き出したとたんに止めてしまわないように、この間はまだ起動の途中として扱う。
    /// </summary>
    static bool _settling;

    /// <summary>止まりきる前に、また起動を頼まれた（止まったら起動する）。</summary>
    static bool _again;
    /// <summary>止まるのに時間がかかって、また「動いている」と見せたあとも、頼まれた起動を覚えておく時刻（ms）。</summary>
    static long _owed;
    static DispatcherQueueTimer? _settle, _watch, _giveUp;

    // 状態が変わったら、どの画面よりも先にここを合わせる（画面の側は、Changed を受けてから Live.Changed を受けるように作る）
    static Starter() => Live.Changed += Follow;

    /// <summary>起動を頼んで、動き出すのを待っているか（動き出した直後も含む）。この間は、押しても何もしない。</summary>
    public static bool Starting => _pid is not null || _settling || _again;

    /// <summary>停止を頼んで、止まるのを待っているか。</summary>
    public static bool Stopping { get; private set; }

    /// <summary>起動できなかった理由（動き出すか、もう一度頼むまで残る）。</summary>
    public static string? Failed { get; private set; }

    /// <summary>起動の途中で終わったときに、本体が記録（kasane.log）の最後に書いた理由。</summary>
    public static string? Reason { get; private set; }

    /// <summary>頼んだ・落ち着いた・失敗した。引数は、理由を見せるべき失敗か。</summary>
    public static event Action<bool>? Changed;

    public static void Start()
    {
        // 起動を頼んだ kasane がまだ動き出していない間は、続けて押されても起動しない
        if (_pid is not null || _again) return;
        (Failed, Reason) = (null, null);
        if (Stopping)
        {
            _again = true;
            Changed?.Invoke(false);
            return;
        }
        Failed = Launcher.Start(out var pid);
        if (Failed is null)
        {
            _pid = pid;
            Timer(ref _watch, 1000, true, Watch).Start();
        }
        Changed?.Invoke(Failed is not null);
    }

    public static void Stop()
    {
        if (Stopping || !Live.Running) return;
        (Stopping, _owed) = (true, 0);
        Live.Send("quit");
        // 返事が無いまま止まらなければ、また「動いている」として見せる
        Timer(ref _giveUp, 6000, false, () =>
        {
            if (_again) _owed = Environment.TickCount64 + 30_000;
            (Stopping, _again) = (false, false);
            Changed?.Invoke(false);
        }).Start();
        Changed?.Invoke(false);
    }

    /// <summary>
    /// 本体が動いていなければ起動する（`--start`: 配った形のスタートメニューとインストールの終わりから開いたとき）。
    /// 状態は裏で読む前なので、status.json をここで 1 回読んで確かめる。
    /// </summary>
    public static void StartIfStopped()
    {
        var raw = KasaneFiles.ReadObject("status.json");
        var running = raw is not null
            && raw["running"]?.GetValueKind() == System.Text.Json.JsonValueKind.True
            && KasaneFiles.Now() - (Live.Long(raw["updated"]) ?? 0) <= KasaneFiles.StaleSeconds;
        if (!running) Start();
    }

    /// <summary>本体の状態に合わせる（動き出した・止まった）。</summary>
    static void Follow()
    {
        if (Live.Running)
        {
            (Failed, Reason) = (null, null);
            if (_pid is null) return;
            _pid = null;
            _watch?.Stop();
            _settling = true;
            Timer(ref _settle, 1500, false, () =>
            {
                _settling = false;
                Changed?.Invoke(false);
            }).Start();
            return;
        }
        var owed = _owed > Environment.TickCount64;
        if (!Stopping && !owed) return;
        Stopping = false;
        _giveUp?.Stop();
        if (!_again && !owed) return;
        (_again, _owed) = (false, 0);
        Start();
    }

    /// <summary>起動を頼んだ kasane が、動き出す前に終わっていないか（終わっていれば、また起動できるようにする）。</summary>
    static void Watch()
    {
        if (_pid is int pid && Alive(pid)) return;
        _watch?.Stop();
        if (_pid is null) return;
        _pid = null;
        Failed = "kasane が起動の途中で終わりました。理由は開発者向けの頁の kasane.log にあります。";
        Reason = LastLine();
        Changed?.Invoke(true);
    }

    static string? LastLine()
    {
        try
        {
            using var stream = new FileStream(KasaneFiles.PathOf("kasane.log"), FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete);
            stream.Seek(-Math.Min(stream.Length, 2000), SeekOrigin.End);
            using var reader = new StreamReader(stream);
            return reader.ReadToEnd().Split('\n', StringSplitOptions.RemoveEmptyEntries | StringSplitOptions.TrimEntries).LastOrDefault();
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            return null;
        }
    }

    static bool Alive(int pid)
    {
        try
        {
            using var process = Process.GetProcessById(pid);
            return !process.HasExited;
        }
        catch (Exception e) when (e is ArgumentException or InvalidOperationException or Win32Exception)
        {
            return false;
        }
    }

    static DispatcherQueueTimer Timer(ref DispatcherQueueTimer? timer, double ms, bool again, Action then)
    {
        if (timer is not null) return timer;
        timer = DispatcherQueue.GetForCurrentThread().CreateTimer();
        (timer.Interval, timer.IsRepeating) = (TimeSpan.FromMilliseconds(ms), again);
        timer.Tick += (_, _) => then();
        return timer;
    }
}
