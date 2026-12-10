using System.Text.Json;

namespace Kasane.Panel.Services;

/// <summary>
/// kasane の遅れの記録（trace.jsonl の code "lag"。読み取りの係が窓ごとに 15 秒おきに書く。本体の src/lag.rs）から、
/// 窓（アプリ）ごとに最近の 1 件を読む。記録に文の中身は無い（指紋と字数だけ）。ファイルの終わりの 256 KB だけを読む。
/// </summary>
public static class LagLog
{
    /// <summary>1 つのアプリの最近 15 秒。Text は画面に出す数字の行。</summary>
    /// <summary>Mode: 本体の記録の mode（normal / all_out / low_latency）</summary>
    public sealed record Entry(string App, string Mode, string Text);

    const long Tail = 256 * 1024;
    /// <summary>記録の最後からこれより前の記録は見せない（閉じた窓の記録が残らないように。15 秒の 3 回分）。</summary>
    const long RecentMs = 45_000;

    /// <summary>最近の記録（アプリの名前順）。ファイルが無い・1 分書かれていない・読めないときは空。</summary>
    public static List<Entry> Recent()
    {
        var path = KasaneFiles.PathOf("trace.jsonl");
        string text;
        long start;
        try
        {
            if (!File.Exists(path) || DateTime.Now - File.GetLastWriteTime(path) > TimeSpan.FromMinutes(1)) return [];
            using var stream = new FileStream(path, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete);
            start = Math.Max(0, stream.Length - Tail);
            stream.Seek(start, SeekOrigin.Begin);
            using var reader = new StreamReader(stream);
            text = reader.ReadToEnd();
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            return [];
        }
        var lines = text.Split('\n');
        // 途中から読んだときの最初の行は欠けているので使わない
        var latest = new Dictionary<string, (long T, string Detail)>();
        long newest = long.MinValue;
        foreach (var line in lines.Skip(start > 0 ? 1 : 0))
        {
            if (line.Length < 2) continue;
            try
            {
                using var doc = JsonDocument.Parse(line);
                var root = doc.RootElement;
                if (!root.TryGetProperty("t", out var tv) || !tv.TryGetInt64(out var t)) continue;
                // t は起動してからのミリ秒。大きく戻ったら kasane を起動し直したので、前の記録は捨てる
                if (newest != long.MinValue && t < newest - 10_000)
                {
                    latest.Clear();
                    newest = t;
                }
                else newest = Math.Max(newest, t);
                if (root.TryGetProperty("code", out var code) && code.GetString() == "lag"
                    && root.TryGetProperty("app", out var app) && root.TryGetProperty("d", out var d))
                    latest[app.GetString() ?? ""] = (t, d.GetString() ?? "");
            }
            catch (Exception e) when (e is JsonException or InvalidOperationException)
            {
                // 書きかけの行・形の違う行は飛ばす
            }
        }
        return latest
            .Where(kv => kv.Value.T >= newest - RecentMs && kv.Key.Length > 0)
            .OrderBy(kv => kv.Key, StringComparer.OrdinalIgnoreCase)
            .Select(kv => Describe(kv.Key, kv.Value.Detail))
            .ToList();
    }

    /// <summary>"mode=normal tick_ms=5/6/91 ..." を、ふつうの言葉の 1 行にする（50% の値と、かっこに 90% の値）。</summary>
    static Entry Describe(string app, string detail)
    {
        var v = detail.Split(' ', StringSplitOptions.RemoveEmptyEntries)
            .Select(p => p.Split('=', 2))
            .Where(p => p.Length == 2)
            .GroupBy(p => p[0])
            .ToDictionary(g => g.Key, g => g.Last()[1]);
        string Ms(string key, bool slow = true)
        {
            if (!v.TryGetValue(key, out var s) || s == "-") return "—";
            var q = s.Split('/');
            return slow && q.Length >= 2 ? $"{q[0]} ms（{q[1]}）" : $"{q[0]} ms";
        }
        var stalled = v.TryGetValue("stalled_ms", out var st) && double.TryParse(st,
            System.Globalization.NumberStyles.Float, System.Globalization.CultureInfo.InvariantCulture, out var sv)
            ? Math.Abs(sv).ToString("0") : "—";
        var parts = new List<string>
        {
            $"見張りの間隔 {Ms("tick_ms")}",
            $"動きに合わせるまで {Ms("move_age_ms")}",
            $"訳が出るまで {Ms("show_ms")}",
            $"止まった時間 {stalled} ms",
            $"読み取りの稼働率 {(v.TryGetValue("busy", out var busy) ? busy : "—")}",
        };
        if (v.TryGetValue("painter_raised", out var raised)) parts.Add($"描画の優先度を上げた {raised} 回");
        return new Entry(app, v.GetValueOrDefault("mode") ?? "normal", string.Join("・", parts));
    }
}
