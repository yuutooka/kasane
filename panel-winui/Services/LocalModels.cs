using System.Security.Cryptography;
using System.Text.Json;

namespace Kasane.Panel.Services;

/// <summary>配布元から落とすファイル 1 つ。Save は、Zip なら広げる先のフォルダー、そうでなければ置く所（どちらもデータの置き場所から）。</summary>
/// <param name="Hash">中身の印。sha256:… か、git:…（Hugging Face が小さいファイルに付ける git の印）。</param>
public sealed record ModelFile(string Url, string Save, long Size, string Hash, bool Zip = false);

/// <summary>画面に出す名前と、押すと開く頁（配布元・ライセンス）。</summary>
public sealed record ModelLink(string Name, string Url);

/// <summary>まとめて入れて、まとめて消す物（モデル 1 つ、動かすソフト 1 つなど）。</summary>
/// <param name="Limit">使う前に見せておく、ライセンスの条件（無ければ null）。</param>
/// <param name="Proof">あれば入っているとみなす物（データの置き場所か、本体の隣から）。全部そろって 1 つ。</param>
/// <param name="Owns">消してよい範囲。この中で、配置した記録と中身が一致するファイルだけを消す。</param>
public sealed record ModelPart(
    string Id, string What, string Name, ModelLink[] From, ModelLink[] Licenses, ModelFile[] Files, string[] Proof, string[] Owns, string? Limit = null)
{
    public long Size => Files.Sum(f => f.Size);
}

/// <summary>
/// ローカルの翻訳エンジンに要る物の目録と、入っているかの確かめ（画面の部品は使わない。確かめは tools/panel-tests）。
/// kasane には同梱せず、パネルのボタンで配布元から落とす。版と中身は、ここに書いた物に固定する（配布元の「最新」は追わない）。
/// 探す順は本体の src/local.rs と同じ: 環境変数、本体の隣、データの置き場所。落とした物は、いつもデータの置き場所に置く。
/// 決めた理由は docs/design-local-models-2026-12-26.md。
/// </summary>
public static class LocalModels
{
    const string Hub = "https://huggingface.co/";
    const string NpuModel = @"flm_models\models\Hy-MT2-1.8B-NPU2";
    const string NpuFrom = Hub + "FastFlowLM/Hy-MT2-1.8B-NPU2/resolve/ddf15e3d04fbe2b446839aff9723c0ee3a1fa61d/";

    /// <summary>GPU で動かすソフト（kasane で測った版）。</summary>
    public static readonly ModelPart Llama = new("llama", "動かすソフト", "llama.cpp",
        [new("GitHub（ggml-org）", "https://github.com/ggml-org/llama.cpp/releases/tag/b11368")],
        [new("MIT", "https://github.com/ggml-org/llama.cpp/blob/b11368/LICENSE")],
        [new("https://github.com/ggml-org/llama.cpp/releases/download/b11368/llama-b11368-bin-win-vulkan-x64.zip", "llama", 33_260_765,
            "sha256:5fff9677b214277154a601ad9b565787007b8582a46146b7f6cbdfa273f86bb1", Zip: true)],
        [@"llama\llama-server.exe"], ["llama"]);

    public static readonly ModelPart Large = Gguf("hy7b", "Hy-MT2-7B", "Hy-MT2-7B-Q4_K_M.gguf", "tencent/Hy-MT2-7B-GGUF",
        "707464294cf5b2a5a69982855020858ed58cf1d1", 4_624_648_896, "9f96256500f3fc1ab4d64336b58f52a949a95ad7516b0c229476eef782f9f77b");

    public static readonly ModelPart Small = Gguf("hy18b", "Hy-MT2-1.8B", "Hy-MT2-1.8B-Q4_K_M.gguf", "tencent/Hy-MT2-1.8B-GGUF",
        "b27182d810fa3ceb6ed04e7c324c54e35c0d209c", 1_133_080_448, "dc5f44fcf1fa496ee7ad725982c0c8c553a4de00259b53af84c4b89fb0c06699");

    /// <summary>文章用の小さいモデル。本体は lfm2-enjp-q8.gguf の名前で読む。</summary>
    public static readonly ModelPart Prose = new("lfm", "文章用のモデル", "LFM2-350M-ENJP-MT",
        [new("Hugging Face（Liquid AI）", Hub + "LiquidAI/LFM2-350M-ENJP-MT-GGUF")],
        [new("LFM 1.0", Hub + "LiquidAI/LFM2-350M-ENJP-MT-GGUF/blob/main/LICENSE")],
        [new(Hub + "LiquidAI/LFM2-350M-ENJP-MT-GGUF/resolve/01e658adb1c97d5f4a2799c7c263361939c13ad9/LFM2-350M-ENJP-MT-Q8_0.gguf",
            @"models\lfm2-enjp-q8.gguf", 379_215_648, "sha256:261dbe17e21116329b7d131865f4300e3ddfef584999c8bd90ec7e3d199cba7a")],
        [@"models\lfm2-enjp-q8.gguf"], [@"models\lfm2-enjp-q8.gguf"],
        "年間の売上が 1,000 万ドル以上の会社は、商用に使えません。");

    /// <summary>NPU で動かすソフトと、その形に直したモデル。片方だけでは動かず、版も組で決まるので、1 つにまとめる。</summary>
    public static readonly ModelPart Npu = new("npu", "NPU 用のモデルとソフト", "Hy-MT2-1.8B・FastFlowLM",
        [new("Hugging Face（FastFlowLM）", Hub + "FastFlowLM/Hy-MT2-1.8B-NPU2"), new("GitHub（AMD ROCm）", "https://github.com/ROCm/FastFlowLM/releases/tag/v1.0.17")],
        [new("Apache 2.0", Hub + "FastFlowLM/Hy-MT2-1.8B-NPU2"), new("MIT", "https://github.com/ROCm/FastFlowLM/blob/v1.0.17/THIRD_PARTY_NOTICES.txt")],
        [
            new("https://github.com/ROCm/FastFlowLM/releases/download/v1.0.17/fastflowlm_1.0.17_windows_amd64.zip", "flm", 67_482_834,
                "sha256:1cfa27b8663189ec5f3e51fef097b007dc8401fed9a3e6db4c1a86eb9b6f7ec5", Zip: true),
            new(NpuFrom + "config.json", NpuModel + @"\config.json", 1_402, "git:4fa55b83bdae66953911dbb6ddcf70892ab51668"),
            new(NpuFrom + "chat_template.jinja", NpuModel + @"\chat_template.jinja", 654, "git:11f06996e3fdef5fc75a350af36dc9862e34cbde"),
            new(NpuFrom + "tokenizer_config.json", NpuModel + @"\tokenizer_config.json", 165_888, "git:87251909381820c7bf485695d95785eb8df6b287"),
            new(NpuFrom + "tokenizer.json", NpuModel + @"\tokenizer.json", 9_527_287, "git:bc8fca20a7f6dbb3c6a6d9e814c6efc999ec80fe"),
            new(NpuFrom + "model.q4nx", NpuModel + @"\model.q4nx", 1_650_461_696, "sha256:237c98cb12901e31b18127dbca6fe0ba56188f66284a46d1d1f043e5c3f8a9b7"),
        ],
        [@"flm\flm.exe", NpuModel + @"\model.q4nx"], ["flm", NpuModel]);

    static ModelPart Gguf(string id, string name, string file, string repo, string commit, long size, string sha256) =>
        new(id, "翻訳モデル", name, [new("Hugging Face（Tencent）", Hub + repo)], [new("Apache 2.0", Hub + repo + "/blob/main/LICENSE.txt")],
            [new($"{Hub}{repo}/resolve/{commit}/{file}", @"models\" + file, size, "sha256:" + sha256)], [@"models\" + file], [@"models\" + file]);

    public static readonly ModelPart[] All = [Llama, Large, Small, Prose, Npu];

    /// <summary>そのエンジンに要る物（同梱の物で動くエンジンと、ネットのエンジンは空）。本体の Local::new と同じ分け方。</summary>
    public static ModelPart[] Needs(string engine, bool npu) => engine switch
    {
        "local" => npu ? [Npu, Prose, Llama] : [Small, Prose, Llama],
        "local-npu" => [Npu],
        "local-quality" => [Large, Llama],
        _ => [],
    };

    /// <summary>無くても動くが、あると良くなる物（高品質の下訳）。</summary>
    public static ModelPart[] Extras(string engine, bool npu) => engine == "local-quality" && npu ? [Npu] : [];

    /// <summary>容量の書き方（4.7 GB、32 MB）。</summary>
    public static string Bytes(long n) => n >= 995_000_000 ? $"{n / 1e9:0.0} GB" : $"{Math.Max(1, n / 1e6):0} MB";
}

/// <summary>置き場所。Home がデータの置き場所（書くのはここだけ）、App が配った形の本体のフォルダー（無ければ null）。</summary>
public sealed record ModelPlaces(string Home, string? App, Func<string, string?>? Variable = null)
{
    /// <summary>落としている途中の物を置く所。</summary>
    public string Staging => Path.Combine(Home, "downloads");

    /// <summary>入っているか（本体が見つけられるか）。</summary>
    public bool Has(ModelPart part) => part.Proof.All(p => Find(p) is not null);

    /// <summary>本体と同じ順で探す。無ければ null。</summary>
    public string? Find(string path)
    {
        if (Special(path) is { } given && File.Exists(given)) return given;
        foreach (var root in new[] { App, Home })
            if (root is not null && Path.Combine(root, Native(path)) is var at && File.Exists(at)) return at;
        return null;
    }

    /// <summary>環境変数で別の所が指してあるとき（KASANE_MODELS はフォルダー、KASANE_LLAMA は llama-server.exe）。</summary>
    string? Special(string path)
    {
        var parts = path.Split('\\');
        if (parts is ["models", var file] && Read("KASANE_MODELS") is { Length: > 0 } dir) return Path.Combine(dir, file);
        return path == LocalModels.Llama.Proof[0] && Read("KASANE_LLAMA") is { Length: > 0 } exe ? exe : null;
    }

    string? Read(string name) => (Variable ?? Environment.GetEnvironmentVariable)(name);

    /// <summary>この目録の区切り（\）を、動いている所の区切りに直す（確かめは Linux でも走る）。</summary>
    public static string Native(string path) => path.Replace('\\', Path.DirectorySeparatorChar);

    public string At(string path) => Path.Combine(Home, Native(path));

    // 手で置いた物も翻訳には使えるが、パネルの管理下には置かない。
    string Receipt(ModelPart part) => Path.Combine(Home, "model-files", part.Id + ".json");

    string PendingReceipt(ModelPart part) => Receipt(part) + ".pending";

    public bool CanRemove(ModelPart part) => File.Exists(Receipt(part)) || File.Exists(PendingReceipt(part));

    internal static string Digest(string file)
    {
        using var input = File.OpenRead(file);
        return "sha256:" + Convert.ToHexStringLower(SHA256.HashData(input));
    }

    internal Dictionary<string, string> Installed(ModelPart part)
    {
        var files = ReadRecord(Receipt(part));
        // 配置中にパネルが終了しても、実際に移動が済んだファイルだけを引き継ぐ。
        foreach (var (relative, hash) in ReadRecord(PendingReceipt(part)))
            if (InScope(part, relative) && File.Exists(At(relative)) && Digest(At(relative)) == hash)
                files[relative] = hash;
        return files;
    }

    static Dictionary<string, string> ReadRecord(string path)
    {
        if (!File.Exists(path)) return [];
        try
        {
            return JsonSerializer.Deserialize<Dictionary<string, string>>(File.ReadAllText(path)) ?? [];
        }
        catch (JsonException e)
        {
            throw new IOException($"モデルの配置記録を読めません。{path}", e);
        }
    }

    internal void Record(ModelPart part, Dictionary<string, string> files)
    {
        WriteRecord(Receipt(part), files);
        File.Delete(PendingReceipt(part));
    }

    internal void PlanInstall(ModelPart part, Dictionary<string, string> files) =>
        WriteRecord(PendingReceipt(part), files);

    static void WriteRecord(string path, Dictionary<string, string> files)
    {
        Directory.CreateDirectory(Path.GetDirectoryName(path)!);
        var temp = path + "." + Guid.NewGuid().ToString("N");
        File.WriteAllText(temp, JsonSerializer.Serialize(files));
        File.Move(temp, path, overwrite: true);
    }

    // 記録が壊れた場合も目録の外には出ない。リンクを経由した別のフォルダーにも触らない。
    internal bool InScope(ModelPart part, string relative)
    {
        if (string.IsNullOrEmpty(relative) || Path.IsPathRooted(relative) || relative.Contains(':')) return false;
        var pieces = relative.Split('/', '\\');
        if (pieces.Any(p => p.Length == 0 || p.EndsWith('.') || p.EndsWith(' '))) return false;
        if (!part.Files.Any(f => relative == Native(f.Save) ||
            f.Zip && relative.StartsWith(Native(f.Save) + Path.DirectorySeparatorChar, StringComparison.Ordinal))) return false;
        var at = Home;
        foreach (var piece in pieces)
        {
            at = Path.Combine(at, piece);
            if ((File.Exists(at) || Directory.Exists(at)) && File.GetAttributes(at).HasFlag(FileAttributes.ReparsePoint)) return false;
        }
        return true;
    }

    /// <summary>消す。使っている最中のファイルがあれば IOException（本体が手放すのを待って、呼ぶ側がやり直す）。</summary>
    public void Remove(ModelPart part)
    {
        if (!CanRemove(part)) return;
        var folders = new HashSet<string>();
        foreach (var (relative, hash) in Installed(part))
        {
            if (!InScope(part, relative)) continue;
            var at = At(relative);
            if (!File.Exists(at) || Digest(at) != hash) continue;
            File.Delete(at);
            for (var dir = Path.GetDirectoryName(relative); !string.IsNullOrEmpty(dir); dir = Path.GetDirectoryName(dir))
            {
                if (!part.Owns.Any(o => dir == Native(o) || dir.StartsWith(Native(o) + Path.DirectorySeparatorChar, StringComparison.Ordinal))) break;
                folders.Add(dir);
            }
        }
        foreach (var dir in folders.OrderByDescending(d => d.Length).Select(At))
            if (Directory.Exists(dir) && !Directory.EnumerateFileSystemEntries(dir).Any()) Directory.Delete(dir);
        File.Delete(PendingReceipt(part));
        File.Delete(Receipt(part));
    }

    /// <summary>落としている途中の物を消す。</summary>
    public void Forget(ModelPart part)
    {
        var at = Path.Combine(Staging, part.Id);
        if (!Directory.Exists(at)) return;
        foreach (var file in PartialFiles(part)) File.Delete(file.FullName);
        if (!Directory.EnumerateFileSystemEntries(at).Any()) Directory.Delete(at);
    }

    IEnumerable<FileInfo> PartialFiles(ModelPart part) =>
        from file in part.Files
        from suffix in new[] { ".part", ".done" }
        let info = new FileInfo(Path.Combine(Staging, part.Id, ModelFetch.Mark(file) + suffix))
        where info.Exists
        select info;

    /// <summary>落としている途中の大きさ（続きから始められる分）。</summary>
    public long Begun(ModelPart part) => PartialFiles(part).Sum(f => f.Length);
}
