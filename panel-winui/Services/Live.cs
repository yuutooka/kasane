using System.Text.Json.Nodes;
using Microsoft.UI.Dispatching;

namespace Kasane.Panel.Services;

/// <summary>
/// 本体の状態と設定を見張り、画面に配る。status.json と settings.json を、ファイルの見張りと 0.5 秒ごとの見回りで読む。
/// 画面の部品は <see cref="Bind"/> で項目とつなぐ。本体やほかから設定が変わると、つないだ部品が合わせて動く。
///
/// UI のスレッドはファイルを待たない: 読むのも書くのも裏のスレッドで、UI のスレッドは結果を受け取って合わせるだけ。
/// 書くときは、まず手元の設定を変えて画面をすぐ合わせ、ファイルへは裏で順に書く（本体が読んでいて置き換えを
/// 待たされても、画面は止まらない）。書き終えるまでの変更は、読んだ設定に重ねて見せる（古い設定に戻って見えないように）。
/// </summary>
public static class Live
{
    public static JsonObject Settings { get; private set; } = new();
    /// <summary>最後に読んだ状態（本体が動いていなければ null）。</summary>
    public static JsonObject? Status { get; private set; }
    public static bool Running => Status is not null;
    /// <summary>止まっていても残っている status.json（前に動いていた本体の場所を知るため）。</summary>
    public static JsonObject? LastStatus { get; private set; }
    /// <summary>起動する本体の場所（パネルと組になっている本体、status.json の exe、置き場所の kasane.exe の順）。裏で確かめた物。</summary>
    public static string Exe { get; private set; } = KasaneFiles.OwnExe ?? KasaneFiles.PathOf("kasane.exe");

    /// <summary>画面を合わせている最中（部品の変化を設定に書き戻さない）。</summary>
    public static bool Syncing { get; private set; }

    /// <summary>状態か設定が変わった。</summary>
    public static event Action? Changed;

    static DispatcherQueue? _queue;
    static DispatcherQueueTimer? _timer;
    static FileSystemWatcher? _watcher;
    static string _settingsText = "";
    static string _statusKey = "";

    // 裏のスレッドとの受け渡し（_gate で守る）
    static readonly object _gate = new();
    /// <summary>まだファイルに書き終えていない変更（古い順）。</summary>
    static readonly List<Action<JsonObject>> _unwritten = [];
    static bool _writing;
    static long _writes;
    static bool _reading;
    static bool _readAgain;

    public static void Start(DispatcherQueue queue)
    {
        _queue = queue;
        _timer = queue.CreateTimer();
        _timer.Interval = TimeSpan.FromMilliseconds(500);
        _timer.Tick += (_, _) => PollSoon();
        _timer.Start();
        try
        {
            Directory.CreateDirectory(KasaneFiles.Dir);
            _watcher = new FileSystemWatcher(KasaneFiles.Dir, "*.json")
            {
                NotifyFilter = NotifyFilters.LastWrite | NotifyFilters.FileName | NotifyFilters.Size,
                EnableRaisingEvents = true,
            };
            // 見張りの知らせは裏のスレッドで来る。そのまま裏で読み始める
            _watcher.Changed += (_, _) => PollSoon();
            _watcher.Created += (_, _) => PollSoon();
            _watcher.Renamed += (_, _) => PollSoon();
        }
        catch (Exception e) when (e is IOException or ArgumentException or UnauthorizedAccessException)
        {
            // 見張れなくても、見回りで追いつく
        }
        // 最初の 1 回だけは読み終えてから合わせる（最初の画面を正しい状態で出すため）
        Poll(force: true);
    }

    /// <summary>読んだ物（裏のスレッドで作る）。Writes は読み始めたときに書き終えていた回数。</summary>
    sealed record Snapshot(JsonObject Settings, JsonObject? Raw, bool Running, string Exe, long Writes);

    static Snapshot Read()
    {
        long writes;
        lock (_gate) writes = _writes;
        var settings = KasaneFiles.ReadAgain("settings.json", _settingsText is { Length: > 2 }) ?? new JsonObject();
        var raw = KasaneFiles.ReadAgain("status.json", LastStatus is not null);
        var running = raw is not null
            && raw["running"]?.GetValueKind() == System.Text.Json.JsonValueKind.True
            && KasaneFiles.Now() - (Long(raw["updated"]) ?? 0) <= KasaneFiles.StaleSeconds;
        // パネルと組になっている本体があれば、それを起動する（status.json は前に動かした別の本体を指していることがある）
        var exe = KasaneFiles.OwnExe ?? Str(raw ?? LastStatus, "exe", "");
        if (exe.Length == 0 || !File.Exists(exe)) exe = KasaneFiles.PathOf("kasane.exe");
        return new Snapshot(settings, raw, running, exe, writes);
    }

    /// <summary>
    /// 裏のスレッドで読み、UI のスレッドで合わせる。読んでいる間にまた頼まれたら、読み終えてからもう 1 回だけ読む。
    /// どのスレッドから呼んでもよい。
    /// </summary>
    static void PollSoon()
    {
        lock (_gate)
        {
            if (_reading)
            {
                _readAgain = true;
                return;
            }
            _reading = true;
        }
        Task.Run(() =>
        {
            Snapshot? snapshot = null;
            try
            {
                snapshot = Read();
            }
            catch (Exception e) when (e is IOException or UnauthorizedAccessException)
            {
                // 読めなかったら、次の見回りで
            }
            var queued = _queue?.TryEnqueue(() =>
            {
                if (snapshot is not null) Apply(snapshot, force: false);
                Done();
            }) ?? false;
            if (!queued) Done();
        });

        static void Done()
        {
            bool again;
            lock (_gate)
            {
                _reading = false;
                again = _readAgain;
                _readAgain = false;
            }
            if (again) PollSoon();
        }
    }

    /// <summary>読み終えるまで待って合わせる（最初と、確かめる用。普段は PollSoon）。</summary>
    public static void Poll(bool force = false) => Apply(Read(), force);

    /// <summary>読んだ物を画面に合わせる（UI のスレッド）。</summary>
    static void Apply(Snapshot snapshot, bool force)
    {
        var settings = snapshot.Settings;
        lock (_gate)
        {
            // 読んでいる間に書き終えた変更があれば、読んだ設定は古い。読み直す
            if (snapshot.Writes != _writes && !force)
            {
                _readAgain = true;
                return;
            }
            // まだ書き終えていない変更を重ねる（書く前の古い設定で、画面が戻らないように）
            if (_unwritten.Count > 0)
            {
                settings = settings.DeepClone().AsObject();
                foreach (var change in _unwritten) change(settings);
            }
        }
        LastStatus = snapshot.Raw ?? LastStatus;
        Exe = snapshot.Exe;
        var settingsText = settings.ToJsonString();
        var status = snapshot.Running ? snapshot.Raw : null;
        // 古くなったかどうかも変化に数える（updated は除いて比べる）
        var statusKey = status is null ? "stopped" : StatusKey(status);
        if (!force && settingsText == _settingsText && statusKey == _statusKey) return;
        _settingsText = settingsText;
        _statusKey = statusKey;
        Settings = settings;
        Status = status;
        Raise();
    }

    static string StatusKey(JsonObject status)
    {
        var copy = status.DeepClone().AsObject();
        copy.Remove("updated");
        return copy.ToJsonString();
    }

    /// <summary>後から作った画面に、今の設定と状態を合わせる（<see cref="Start"/> の最初の知らせに間に合わなかった物のため）。</summary>
    public static void Sync() => Raise();

    static void Raise()
    {
        Syncing = true;
        try
        {
            Changed?.Invoke();
        }
        finally
        {
            Syncing = false;
        }
    }

    // ---- 書く ----

    static readonly HashSet<string> FitKeys = ["shrink", "min_scale", "extend", "wrap", "fallback"];

    /// <summary>設定の項目を書く（収まらない訳の項目なら、前の設定を先に移す）。null なら項目を消す。</summary>
    public static void Set(string key, JsonNode? value) => SetMany((key, value));

    /// <summary>いくつかの項目をまとめて書く。</summary>
    public static void SetMany(params (string Key, JsonNode? Value)[] items)
    {
        if (Syncing) return;
        // 同じ変更を、手元の設定・読んだ設定への重ね・ファイルへの書き込みに何度か当てるので、値は毎回写して入れる
        // （JsonNode は 1 つの親にしか入れられない）
        Change(s =>
        {
            if (items.Any(i => FitKeys.Contains(i.Key))) KasaneFiles.MigrateFit(s);
            foreach (var (key, value) in items)
            {
                if (value is null) s.Remove(key);
                else s[key] = value.DeepClone();
            }
        });
    }

    /// <summary>手元の設定をすぐ変えて画面を合わせ、ファイルへは裏で書く。</summary>
    static void Change(Action<JsonObject> change)
    {
        var copy = Settings.DeepClone().AsObject();
        change(copy);
        // ファイルから読んだときと同じ形にそろえる（数や真偽の扱い）
        Settings = JsonNode.Parse(copy.ToJsonString()) as JsonObject ?? new JsonObject();
        _settingsText = Settings.ToJsonString();
        lock (_gate) _unwritten.Add(change);
        WriteSoon();
        Raise();
    }

    /// <summary>書き終えていない変更を、裏のスレッドで古い順に書く（続けて来た物はまとめて 1 回で）。</summary>
    static void WriteSoon()
    {
        lock (_gate)
        {
            if (_writing) return;
            _writing = true;
        }
        Task.Run(() =>
        {
            while (true)
            {
                Action<JsonObject>[] batch;
                lock (_gate)
                {
                    if (_unwritten.Count == 0)
                    {
                        _writing = false;
                        return;
                    }
                    batch = [.. _unwritten];
                }
                var failed = false;
                try
                {
                    KasaneFiles.UpdateSettings(s =>
                    {
                        foreach (var change in batch) change(s);
                    });
                }
                catch (Exception e) when (e is IOException or UnauthorizedAccessException)
                {
                    // 書けなかった変更は捨て、ファイルを読み直して画面を本当の設定に戻す
                    failed = true;
                }
                lock (_gate)
                {
                    _unwritten.RemoveRange(0, batch.Length);
                    _writes++;
                }
                if (failed) PollSoon();
            }
        });
    }

    // スライダーは書きすぎないように、0.12 秒おきにまとめて書く（本体は書かれるたびに訳を描き直す）
    static readonly Dictionary<string, JsonNode> _later = [];
    static DispatcherQueueTimer? _laterTimer;

    public static void SetSoon(string key, JsonNode value)
    {
        if (Syncing) return;
        _later[key] = value;
        if (_laterTimer is null && _queue is not null)
        {
            _laterTimer = _queue.CreateTimer();
            _laterTimer.Interval = TimeSpan.FromMilliseconds(120);
            _laterTimer.IsRepeating = false;
            _laterTimer.Tick += (_, _) =>
            {
                var items = _later.Select(kv => (kv.Key, (JsonNode?)kv.Value)).ToArray();
                _later.Clear();
                if (items.Length > 0) SetMany(items);
            };
        }
        if (_laterTimer is { IsRunning: false }) _laterTimer.Start();
    }

    /// <summary>本体に頼みごとを送る（裏のスレッドで書く）。</summary>
    public static void Send(string cmd) => Task.Run(() =>
    {
        try
        {
            KasaneFiles.Send(cmd);
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            // 送れなければ、それまで（本体が止まっているときなど）
        }
    });

    // ---- 読む ----

    /// <summary>前の設定（fit / notes）を読み替えた設定（収まらない訳の項目を見せるとき用。書き換えはしない）。</summary>
    public static JsonObject FitView()
    {
        var copy = Settings.DeepClone().AsObject();
        KasaneFiles.MigrateFit(copy);
        return copy;
    }

    public static bool Bool(JsonObject s, string key, bool fallback) =>
        s[key]?.GetValueKind() switch
        {
            System.Text.Json.JsonValueKind.True => true,
            System.Text.Json.JsonValueKind.False => false,
            _ => fallback,
        };

    public static string Str(JsonObject? s, string key, string fallback) =>
        s?[key] is JsonValue v && v.TryGetValue<string>(out var str) ? str : fallback;

    public static double? Num(JsonNode? node)
    {
        if (node is not JsonValue v || v.GetValueKind() != System.Text.Json.JsonValueKind.Number) return null;
        if (v.TryGetValue<double>(out var d)) return d;
        if (v.TryGetValue<long>(out var l)) return l;
        if (v.TryGetValue<int>(out var i)) return i;
        if (v.TryGetValue<float>(out var f)) return f;
        return double.TryParse(v.ToJsonString(), System.Globalization.NumberStyles.Float,
            System.Globalization.CultureInfo.InvariantCulture, out var parsed) ? parsed : null;
    }

    public static long? Long(JsonNode? node) =>
        Num(node) is double d ? (long)d : null;
}
