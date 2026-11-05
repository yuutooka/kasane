using System.Text.Json.Nodes;
using Microsoft.UI.Dispatching;

namespace Kasane.Panel.Services;

/// <summary>
/// 本体の状態と設定を見張り、画面に配る。status.json と settings.json を、ファイルの見張りと 0.5 秒ごとの見回りで読む。
/// 画面の部品は <see cref="Bind"/> で項目とつなぐ。本体やほかから設定が変わると、つないだ部品が合わせて動く。
/// </summary>
public static class Live
{
    public static JsonObject Settings { get; private set; } = new();
    /// <summary>最後に読んだ状態（本体が動いていなければ null）。</summary>
    public static JsonObject? Status { get; private set; }
    public static bool Running => Status is not null;
    /// <summary>止まっていても残っている status.json（前に動いていた本体の場所を知るため）。</summary>
    public static JsonObject? LastStatus { get; private set; }

    /// <summary>画面を合わせている最中（部品の変化を設定に書き戻さない）。</summary>
    public static bool Syncing { get; private set; }

    /// <summary>状態か設定が変わった。</summary>
    public static event Action? Changed;

    static DispatcherQueue? _queue;
    static DispatcherQueueTimer? _timer;
    static FileSystemWatcher? _watcher;
    static string _settingsText = "";
    static string _statusKey = "";
    static bool _pending;

    public static void Start(DispatcherQueue queue)
    {
        _queue = queue;
        _timer = queue.CreateTimer();
        _timer.Interval = TimeSpan.FromMilliseconds(500);
        _timer.Tick += (_, _) => Poll();
        _timer.Start();
        try
        {
            Directory.CreateDirectory(KasaneFiles.Dir);
            _watcher = new FileSystemWatcher(KasaneFiles.Dir, "*.json")
            {
                NotifyFilter = NotifyFilters.LastWrite | NotifyFilters.FileName | NotifyFilters.Size,
                EnableRaisingEvents = true,
            };
            _watcher.Changed += (_, _) => Soon();
            _watcher.Created += (_, _) => Soon();
            _watcher.Renamed += (_, _) => Soon();
        }
        catch (Exception e) when (e is IOException or ArgumentException or UnauthorizedAccessException)
        {
            // 見張れなくても、見回りで追いつく
        }
        Poll(force: true);
    }

    /// <summary>ファイルが変わったら、すぐ読む（続けて来ても 1 回にまとめる）。</summary>
    static void Soon()
    {
        if (_pending) return;
        _pending = true;
        _queue?.TryEnqueue(DispatcherQueuePriority.Low, () =>
        {
            _pending = false;
            Poll();
        });
    }

    public static void Poll(bool force = false)
    {
        var settings = KasaneFiles.ReadObject("settings.json") ?? new JsonObject();
        var settingsText = settings.ToJsonString();
        var raw = KasaneFiles.ReadObject("status.json");
        LastStatus = raw ?? LastStatus;
        var running = raw is not null
            && raw["running"]?.GetValueKind() == System.Text.Json.JsonValueKind.True
            && KasaneFiles.Now() - (Long(raw["updated"]) ?? 0) <= KasaneFiles.StaleSeconds;
        var status = running ? raw : null;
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
    public static void Set(string key, JsonNode? value)
    {
        if (Syncing) return;
        Settings = KasaneFiles.UpdateSettings(s =>
        {
            if (FitKeys.Contains(key)) KasaneFiles.MigrateFit(s);
            if (value is null) s.Remove(key);
            else s[key] = value;
        });
        _settingsText = Settings.ToJsonString();
        Raise();
    }

    /// <summary>いくつかの項目をまとめて書く。</summary>
    public static void SetMany(params (string Key, JsonNode? Value)[] items)
    {
        if (Syncing) return;
        Settings = KasaneFiles.UpdateSettings(s =>
        {
            if (items.Any(i => FitKeys.Contains(i.Key))) KasaneFiles.MigrateFit(s);
            foreach (var (key, value) in items)
            {
                if (value is null) s.Remove(key);
                else s[key] = value;
            }
        });
        _settingsText = Settings.ToJsonString();
        Raise();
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
