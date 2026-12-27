using System.IO.Compression;
using System.Net;
using System.Net.Http.Headers;
using System.Security.Cryptography;
using System.Text;

namespace Kasane.Panel.Services;

/// <summary>落としている様子。Done と Total は、頼まれた物ぜんぶのバイト数。</summary>
public readonly record struct FetchProgress(long Done, long Total, string Name, bool Checking);

/// <summary>落とせなかった理由（そのまま画面に出せる言葉）。</summary>
public sealed class FetchException(string message, Exception? inner = null) : Exception(message, inner);

/// <summary>
/// 配布元から落として、中身を確かめて、置く（画面の部品は使わない。確かめは tools/panel-tests）。
///
/// - 途中の物は downloads\（まとまり）\（中身の印の頭）.part に書く。止めても残し、次は続きから頼む。
/// - 全部届いたら、大きさと中身の印（SHA-256）を確かめて .done にする。違えば捨てる。
/// - まとまりの全部が .done になってから、本物の場所へ移す。途中で止めても、本体が半端な物を読むことは無い。
/// </summary>
public sealed class ModelFetch(ModelPlaces places, HttpClient? client = null)
{
    /// <summary>つながりが切れたとき、続きから頼み直す回数（1 バイトでも進めば、数え直す）と、その間。</summary>
    public int Retries { get; init; } = 5;
    public TimeSpan RetryWait { get; init; } = TimeSpan.FromSeconds(2);
    /// <summary>これだけの間、何も届かなければ、切れたとみなす。</summary>
    public TimeSpan Silence { get; init; } = TimeSpan.FromSeconds(30);

    readonly HttpClient _client = client ?? Shared;

    static readonly HttpClient Shared = Make();

    static HttpClient Make()
    {
        var made = new HttpClient(new SocketsHttpHandler { ConnectTimeout = TimeSpan.FromSeconds(20) }) { Timeout = Timeout.InfiniteTimeSpan };
        made.DefaultRequestHeaders.UserAgent.ParseAdd("kasane-panel");
        return made;
    }

    /// <summary>頼まれた物のうち、入っていない物を落として置く。止めたら OperationCanceledException、だめなら FetchException。</summary>
    public async Task Run(IReadOnlyList<ModelPart> parts, Action<FetchProgress> tell, CancellationToken stop)
    {
        var todo = parts.Where(p => !places.Has(p)).ToArray();
        var total = todo.Sum(p => p.Size);
        try
        {
            Room(todo, total);
            long before = 0;
            foreach (var part in todo)
            {
                var staging = Path.Combine(places.Staging, part.Id);
                Directory.CreateDirectory(staging);
                foreach (var file in part.Files)
                {
                    var start = before;
                    var name = Name(part, file);
                    await Bring(file, Path.Combine(staging, Mark(file)), (at, checking) => tell(new(start + Math.Min(at, file.Size), total, name, checking)), stop);
                    before += file.Size;
                }
                stop.ThrowIfCancellationRequested();
                tell(new(before, total, part.Name, true));
                await Task.Run(() => Place(part, staging), stop);
            }
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            throw new FetchException(e.Message, e);
        }
        finally
        {
            Tidy();
        }
    }

    /// <summary>画面に出す名前: 1 つだけならまとまりの名前、いくつもあればファイルの名前。</summary>
    static string Name(ModelPart part, ModelFile file) => part.Files.Length == 1 ? part.Name : file.Url[(file.Url.LastIndexOf('/') + 1)..];

    /// <summary>途中のファイルの名前。中身の印から取るので、目録の版が変わっても、前の版の途中の物と混ざらない。</summary>
    internal static string Mark(ModelFile file) => file.Hash[(file.Hash.IndexOf(':') + 1)..][..12];

    /// <summary>空きを先に確かめる（広げる分と、余裕を 500 MB 見る）。</summary>
    void Room(ModelPart[] todo, long total)
    {
        if (todo.Length == 0) return;
        Directory.CreateDirectory(places.Home);
        var need = total - todo.Sum(places.Begun) + todo.SelectMany(p => p.Files).Where(f => f.Zip).Sum(f => f.Size * 3) + 500_000_000;
        var free = Free(places.Home);
        if (free is { } left && left < need)
            throw new FetchException($"空き容量が足りません。あと {LocalModels.Bytes(need - left)} 空けてください。");
    }

    /// <summary>その場所の空き。調べられなければ null（ネットワークの場所など）。</summary>
    public static long? Free(string path)
    {
        try
        {
            return new DriveInfo(Path.GetFullPath(path)).AvailableFreeSpace;
        }
        catch (Exception e) when (e is IOException or ArgumentException or UnauthorizedAccessException)
        {
            return null;
        }
    }

    /// <summary>1 つを落として確かめ、at.done にする。</summary>
    async Task Bring(ModelFile file, string at, Action<long, bool> tell, CancellationToken stop)
    {
        var (part, done) = (at + ".part", at + ".done");
        if (File.Exists(done))
        {
            // 前回の検証後に壊れた可能性がある。名前だけで信用しない。
            tell(file.Size, true);
            if (new FileInfo(done).Length == file.Size && await Matches(done, file.Hash, stop)) return;
            File.Delete(done);
        }
        // 続きから始めた物が合わなければ、前の途中の分が傷んでいたのかもしれない。1 度だけ、頭から落とし直す
        for (var again = File.Exists(part); ; again = false)
        {
            await Download(file, part, tell, stop);
            tell(file.Size, true);
            if (new FileInfo(part).Length == file.Size && await Matches(part, file.Hash, stop)) break;
            File.Delete(part);
            if (!again) throw new FetchException("ダウンロードしたファイルが、配布元の物と一致しませんでした。もう一度お試しください。");
        }
        File.Move(part, done, overwrite: true);
    }

    async Task Download(ModelFile file, string part, Action<long, bool> tell, CancellationToken stop)
    {
        await using var output = Open(part);
        output.Seek(0, SeekOrigin.End);
        var left = Retries;
        for (var whole = false; !whole;)
        {
            var had = output.Length;
            string why;
            Exception? cause = null;
            try
            {
                why = await Receive(file, output, tell, stop);
                whole = why.Length == 0;
            }
            catch (Exception e) when (e is HttpRequestException or TimeoutException && !stop.IsCancellationRequested)
            {
                (why, cause) = ("配布元につながりません。ネットの接続を確かめて、「続きから」を押してください。", e);
            }
            if (whole) break;
            if (output.Length > had) left = Retries;
            if (left-- <= 0) throw new FetchException(why, cause);
            await Task.Delay(RetryWait, stop);
        }
        await output.FlushAsync(stop);
    }

    static FileStream Open(string part)
    {
        try
        {
            return new FileStream(part, FileMode.OpenOrCreate, FileAccess.Write, FileShare.Read, 1 << 20, useAsync: true);
        }
        catch (IOException e) when (File.Exists(part))
        {
            throw new FetchException("別のパネルがダウンロードしています。", e);
        }
    }

    /// <summary>続きを受け取る。全部そろったら空、まだなら理由を返す。もう直らない返事は FetchException。</summary>
    async Task<string> Receive(ModelFile file, FileStream output, Action<long, bool> tell, CancellationToken stop)
    {
        using var request = new HttpRequestMessage(HttpMethod.Get, file.Url);
        if (output.Length > 0) request.Headers.Range = new RangeHeaderValue(output.Length, null);
        using var silence = CancellationTokenSource.CreateLinkedTokenSource(stop);
        silence.CancelAfter(Silence);
        try
        {
            using var response = await _client.SendAsync(request, HttpCompletionOption.ResponseHeadersRead, silence.Token);
            // 続きがもう無い: 全部届いている（前に、確かめる手前で止めた）
            if (response.StatusCode == HttpStatusCode.RequestedRangeNotSatisfiable) return "";
            if (response.StatusCode is HttpStatusCode.NotFound or HttpStatusCode.Gone or HttpStatusCode.Unauthorized or HttpStatusCode.Forbidden)
                throw new FetchException($"配布元に、このファイルが見つかりません（{(int)response.StatusCode}）。kasane の新しい版を確かめてください。");
            if (!response.IsSuccessStatusCode) return $"配布元が混み合っているようです（{(int)response.StatusCode}）。少し待ってから「続きから」を押してください。";
            // 続きを頼んだのに、頭から（か、違う所から）届いた: 書き直す
            if (output.Length > 0 && (response.StatusCode != HttpStatusCode.PartialContent || response.Content.Headers.ContentRange?.From != output.Length))
            {
                if (response.StatusCode == HttpStatusCode.PartialContent) return "配布元の返事が、頼んだ続きと違います。";
                output.SetLength(0);
            }
            long? rest = response.Content.Headers.ContentLength;
            var end = output.Length + rest;
            await using var input = await response.Content.ReadAsStreamAsync(silence.Token);
            var buffer = new byte[1 << 18];
            for (int n; (n = await Read(input, buffer, silence.Token)) > 0;)
            {
                await output.WriteAsync(buffer.AsMemory(0, n), stop);
                silence.CancelAfter(Silence);
                tell(output.Length, false);
            }
            return end is null || output.Length >= end ? "" : "ダウンロードが途中で切れました。「続きから」を押してください。";
        }
        catch (OperationCanceledException) when (!stop.IsCancellationRequested)
        {
            throw new TimeoutException();
        }
    }

    /// <summary>受け取る。ここでの IOException は、書けないのではなく、つながりが切れた。</summary>
    static async Task<int> Read(Stream input, byte[] buffer, CancellationToken stop)
    {
        try
        {
            return await input.ReadAsync(buffer, stop);
        }
        catch (IOException e)
        {
            throw new HttpRequestException(e.Message, e);
        }
    }

    /// <summary>中身の印が合うか。</summary>
    public static async Task<bool> Matches(string path, string hash, CancellationToken stop)
    {
        var (kind, want) = hash.Split(':') is [var k, var w] ? (k, w) : throw new ArgumentException(hash);
        await using var input = new FileStream(path, FileMode.Open, FileAccess.Read, FileShare.Read, 1 << 20, useAsync: true);
        byte[] got;
        if (kind == "sha256") got = await SHA256.HashDataAsync(input, stop);
        else
        {
            using var sha = IncrementalHash.CreateHash(HashAlgorithmName.SHA1);
            sha.AppendData(Encoding.ASCII.GetBytes($"blob {input.Length}\0"));
            var buffer = new byte[1 << 16];
            for (int n; (n = await input.ReadAsync(buffer, stop)) > 0;) sha.AppendData(buffer, 0, n);
            got = sha.GetHashAndReset();
        }
        return Convert.ToHexStringLower(got) == want;
    }

    /// <summary>置く前に全部の行き先を確かめる。手で置いた物や編集した物に上書きしない。</summary>
    void Place(ModelPart part, string staging)
    {
        // 今回の展開用に作った場所だけをまとめて消す。中断しても .done は次に検証し直せる。
        var scratch = Path.Combine(staging, Guid.NewGuid().ToString("N"));
        try
        {
            Install(part, staging, scratch);
        }
        finally
        {
            if (Directory.Exists(scratch)) Directory.Delete(scratch, recursive: true);
        }
        places.Forget(part);
    }

    void Install(ModelPart part, string staging, string scratch)
    {
        var installed = places.Installed(part);
        var files = new List<(string From, string Relative, string Hash, bool Replace)>();
        void Plan(string from, string relative, string hash)
        {
            var to = places.At(relative);
            var replace = File.Exists(to);
            if (!places.InScope(part, relative) || Directory.Exists(to) ||
                replace && (!installed.TryGetValue(relative, out var old) || ModelPlaces.Digest(to) != old))
                throw new FetchException($"同じ場所に別のファイルがあります。別の場所に移してから再開してください。（{to}）");
            files.Add((from, relative, hash, replace));
        }
        foreach (var file in part.Files)
        {
            var at = Path.Combine(staging, Mark(file));
            var done = at + ".done";
            var save = ModelPlaces.Native(file.Save);
            if (!file.Zip)
            {
                Plan(done, save, file.Hash.StartsWith("sha256:") ? file.Hash : ModelPlaces.Digest(done));
                continue;
            }
            var open = Path.Combine(scratch, Mark(file));
            ZipFile.ExtractToDirectory(done, open);
            File.WriteAllText(Path.Combine(open, "SOURCE.txt"), $"{file.Url}\n{file.Hash}\n{string.Join("\n", part.Licenses.Select(l => $"{l.Name} {l.Url}"))}\n");
            foreach (var from in Directory.EnumerateFiles(open, "*", SearchOption.AllDirectories))
                Plan(from, Path.Combine(save, Path.GetRelativePath(open, from)), ModelPlaces.Digest(from));
        }
        // 強制終了時は finally も走らない。行き先を全件確認した後、最初の移動より先に予定を残す。
        places.PlanInstall(part, files.ToDictionary(f => f.Relative, f => f.Hash));
        // 起動に使うファイルは最後に置く。途中で失敗したら、それまでに移した分の記録を残す。
        try
        {
            var current = files.Select(f => f.Relative).ToHashSet(StringComparer.OrdinalIgnoreCase);
            foreach (var relative in installed.Keys.Where(p => !current.Contains(p)).ToArray())
            {
                var old = places.At(relative);
                if (places.InScope(part, relative) && File.Exists(old) && ModelPlaces.Digest(old) == installed[relative]) File.Delete(old);
                installed.Remove(relative);
            }
            foreach (var file in files.OrderBy(f => part.Proof.Any(p => ModelPlaces.Native(p) == f.Relative)))
            {
                var to = places.At(file.Relative);
                Directory.CreateDirectory(Path.GetDirectoryName(to)!);
                File.Move(file.From, to, overwrite: file.Replace);
                installed[file.Relative] = file.Hash;
            }
        }
        finally
        {
            if (installed.Count > 0) places.Record(part, installed);
        }
    }

    /// <summary>もう入っている物の途中の分と、空になった途中の置き場所を消す。</summary>
    void Tidy()
    {
        try
        {
            foreach (var part in LocalModels.All.Where(places.Has)) places.Forget(part);
            if (Directory.Exists(places.Staging) && !Directory.EnumerateFileSystemEntries(places.Staging).Any()) Directory.Delete(places.Staging);
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            // 残っていても困らない
        }
    }
}
