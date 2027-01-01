using System.Text.Encodings.Web;
using System.Text.Json;
using System.Text.Json.Nodes;

namespace Kasane.Panel.Services;

/// <summary>
/// kasane 本体とやり取りするファイル（本体の src/panel.rs と同じ置き場所・同じ書き方）。
/// - settings.json: パネルが書き、本体が見張って読む。ほかの項目は残して一部だけ書き換える（本体も Ctrl+Alt+M で書く）
/// - command.json: 頼みごと。{"id": 時刻（ミリ秒）, "cmd": "refresh" | "retranslate" | "clear_tm" | "reload_engine" | "quit"}
/// - status.json: 本体が 1 秒ごとに書く。updated が 4 秒より古ければ止まっているとみなす
/// 書くときは一時ファイルに書いてから置き換える（読む側が書きかけを読まないように）。
/// </summary>
public static class KasaneFiles
{
    /// <summary>これより古い status.json は、本体が止まっているとみなす（秒）。</summary>
    public const long StaleSeconds = 4;

    static readonly JsonSerializerOptions Compact = new()
    {
        WriteIndented = false,
        // 日本語やプロセス名をそのまま書く（本体の serde_json と同じ）
        Encoder = JavaScriptEncoder.UnsafeRelaxedJsonEscaping,
    };

    /// <summary>
    /// データの置き場所。環境変数 KASANE_HOME があればそこ、ポータブル版（本体の隣に portable.txt）なら本体の隣の data、
    /// どちらでもなければ %USERPROFILE%\.kasane
    /// （%LOCALAPPDATA% は使わない: MSIX のアプリから起動すると振り替えられる。本体の panel::dir と同じ）。
    /// </summary>
    public static string Dir
    {
        get
        {
            var home = Environment.GetEnvironmentVariable("KASANE_HOME");
            if (!string.IsNullOrEmpty(home)) return home;
            if (AppRoot is { } root && File.Exists(Path.Combine(root, "portable.txt"))) return Path.Combine(root, "data");
            return Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.UserProfile), ".kasane");
        }
    }

    /// <summary>
    /// 配った形のフォルダー（kasane.exe があり、このパネルはその panel\ の中）。開発の組み立て（panel-winui\bin\…）では null。
    /// </summary>
    public static string? AppRoot { get; } = FindAppRoot();

    static string? FindAppRoot()
    {
        var parent = Path.GetDirectoryName(Path.TrimEndingDirectorySeparator(AppContext.BaseDirectory));
        return parent is not null && File.Exists(Path.Combine(parent, "kasane.exe")) ? parent : null;
    }

    /// <summary>配った形の本体（panel\ の 1 つ上の kasane.exe）。無ければ null。</summary>
    public static string? BundledExe => AppRoot is { } root ? Path.Combine(root, "kasane.exe") : null;

    /// <summary>
    /// 開発の組み立て（リポジトリの panel-winui\bin\…）なら、同じリポジトリで組んだ本体（target\release\kasane.exe）の場所。まだ組んでいなくても返す。
    /// </summary>
    static readonly string? _built = FindBuilt();

    static string? FindBuilt()
    {
        for (var at = new DirectoryInfo(AppContext.BaseDirectory); at?.Parent is { } up; at = up)
            if (at.Name.Equals("bin", StringComparison.OrdinalIgnoreCase) && up.Name.Equals("panel-winui", StringComparison.OrdinalIgnoreCase) && up.Parent is { } root)
                return Path.Combine(root.FullName, "target", "release", "kasane.exe");
        return null;
    }

    /// <summary>
    /// このパネルと組になっている本体: 環境変数 KASANE_EXE、配った形の本体、同じリポジトリで組んだ本体の順。無ければ null。
    /// status.json の exe より先に見る（最後に動かした本体の場所なので、試しに動かした古い版を指していることがある）。
    /// </summary>
    public static string? OwnExe => new[] { Environment.GetEnvironmentVariable("KASANE_EXE"), BundledExe, _built }.FirstOrDefault(File.Exists);

    public static string PathOf(string name) => Path.Combine(Dir, name);

    public static JsonObject? ReadObject(string name)
    {
        if (!File.Exists(PathOf(name))) return null; // 0.5 秒ごとに見る物もあるので、無いことを例外で知らない
        try
        {
            using var stream = new FileStream(PathOf(name), FileMode.Open, FileAccess.Read,
                FileShare.ReadWrite | FileShare.Delete);
            using var reader = new StreamReader(stream);
            return JsonNode.Parse(reader.ReadToEnd()) as JsonObject;
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException or JsonException)
        {
            return null;
        }
    }

    /// <summary>
    /// いつもある物を読む。書き換えの途中などで読めなければ、少し置いて読み直す（1 回の読みそこねを「無い」と取ると、動いている本体が一瞬
    /// 止まったように見え、設定も初期値に戻って見える）。前に読めたことが無い物は、待たない。
    /// </summary>
    public static JsonObject? ReadAgain(string name, bool had)
    {
        for (var left = had ? 3 : 0; ; left--)
        {
            if (ReadObject(name) is { } read) return read;
            if (left == 0) return null;
            Thread.Sleep(20);
        }
    }

    /// <summary>一時ファイルに書いてから置き換える。</summary>
    public static void Write(string name, JsonNode value)
    {
        Directory.CreateDirectory(Dir);
        var tmp = PathOf(name + ".tmp");
        File.WriteAllText(tmp, value.ToJsonString(Compact));
        // 読む側がちょうど開いていると置き換えに失敗することがあるので、少し待ってやり直す
        for (var attempt = 0; ; attempt++)
        {
            try
            {
                File.Move(tmp, PathOf(name), overwrite: true);
                return;
            }
            catch (Exception e) when ((e is IOException or UnauthorizedAccessException) && attempt < 8)
            {
                Thread.Sleep(15);
            }
        }
    }

    /// <summary>settings.json の一部だけ書き換える（ほかの項目は残す）。</summary>
    public static JsonObject UpdateSettings(Action<JsonObject> change)
    {
        var settings = ReadObject("settings.json") ?? new JsonObject();
        change(settings);
        Write("settings.json", settings);
        // 書いたとおりに読み直した物を返す（数や真偽の扱いを、ファイルから読んだときとそろえる）
        return JsonNode.Parse(settings.ToJsonString(Compact)) as JsonObject ?? new JsonObject();
    }

    /// <summary>本体に頼みごとを送る（番号は時刻。本体は前と違う番号のときだけ実行する）。</summary>
    public static void Send(string cmd)
    {
        var id = DateTimeOffset.UtcNow.ToUnixTimeMilliseconds();
        Write("command.json", new JsonObject { ["id"] = id, ["cmd"] = cmd });
    }

    /// <summary>
    /// 前の「枠に入らない訳」の設定（1 つだけ選ぶ fit、さらに前の吹き出しのオン・オフ notes）を、新しい項目に移して消す。
    /// 読み替えは本体の panel::Fit::from_settings と同じ: shrink → 下限 0.5 / english・notes=false → 英語のまま /
    /// note・wrap・extend → 標準（全部入）。新しい項目がすでにあれば、そちらを残す。Godot のパネルの migrate_fit と同じ。
    /// </summary>
    public static void MigrateFit(JsonObject s)
    {
        var fit = s.TryGetPropertyValue("fit", out var f) ? f : null;
        var notes = s.TryGetPropertyValue("notes", out var n) ? n : null;
        s.Remove("fit");
        s.Remove("notes");
        var fitName = fit is JsonValue fv && fv.TryGetValue<string>(out var str) ? str : null;
        switch (fitName)
        {
            case "shrink":
                if (!s.ContainsKey("min_scale")) s["min_scale"] = 0.5;
                break;
            case "english":
                if (!s.ContainsKey("fallback")) s["fallback"] = "english";
                break;
            case null when notes is JsonValue nv && nv.TryGetValue<bool>(out var on) && !on:
                if (!s.ContainsKey("fallback")) s["fallback"] = "english";
                break;
        }
    }

    public static long Now() => DateTimeOffset.UtcNow.ToUnixTimeSeconds();
}
