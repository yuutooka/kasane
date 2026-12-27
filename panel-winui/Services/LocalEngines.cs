using Microsoft.UI.Dispatching;
using Microsoft.Win32;

namespace Kasane.Panel.Services;

/// <summary>ローカルの翻訳エンジンが、いま使えるか。</summary>
public enum ModelState
{
    /// <summary>まだ確かめていない（裏で確かめている間）。</summary>
    Unknown,
    Ready,
    /// <summary>要る物が入っていない。パネルから落とせる。</summary>
    Missing,
    /// <summary>この PC では動かない（NPU が無いなど）。</summary>
    Unsupported,
}

/// <summary>落としている（か、だめだった）仕事。</summary>
public sealed class ModelJob(string engine, ModelPart[] parts)
{
    public string Engine { get; } = engine;
    public ModelPart[] Parts { get; } = parts;
    FetchProgress _progress;
    // 転送は裏のスレッド。名前・段階・バイト数を一緒に受け取る。
    readonly object _gate = new();
    public FetchProgress Progress
    {
        get { lock (_gate) return _progress; }
        set { lock (_gate) _progress = value; }
    }
    public bool SwitchOnFinish { get; set; } = true;
    public string? Estimate { get; private set; }
    long _since, _bytes;

    public void Sample()
    {
        var p = Progress;
        var now = Environment.TickCount64;
        if (p.Checking || p.Total == 0 || _since == 0 || p.Done < _bytes)
        {
            Estimate = null;
            (_since, _bytes) = (now, p.Done);
        }
        else if (now - _since >= 4000)
        {
            var seconds = (now - _since) / 1000d * (p.Total - p.Done) / Math.Max(1, p.Done - _bytes);
            Estimate = p.Done == _bytes ? null : seconds < 60 ? $"残り約 {Math.Ceiling(seconds)} 秒"
                : $"残り約 {Math.Ceiling(seconds / 60)} 分";
            (_since, _bytes) = (now, p.Done);
        }
    }
    public bool Running { get; set; } = true;
    /// <summary>止まった理由（自分で止めたときは null）。</summary>
    public string? Why { get; set; }
    public CancellationTokenSource Stop { get; } = new();
}

/// <summary>
/// ローカルの翻訳エンジンに要る物を、画面のために見張り、落とし、消す（目録は LocalModels、落とすのは ModelFetch）。
/// 有無は裏のスレッドで確かめ、UI のスレッドはファイルを待たない。知らせ（Changed）はいつも UI のスレッドで出す。
/// ネットに出るのは、「ダウンロード」を押したときだけ。
/// </summary>
public static class LocalEngines
{
    public static readonly ModelPlaces Places = new(KasaneFiles.Dir, KasaneFiles.AppRoot);

    /// <summary>有無か、落としている様子が変わった。</summary>
    public static event Action? Changed;

    /// <summary>いまの仕事（終わったら null。止まった・だめだったときは、続きから始められるように残す）。</summary>
    public static ModelJob? Job { get; private set; }

    /// <summary>FastFlowLM が動く NPU（AMD の XDNA2）があるか。</summary>
    public static bool Npu { get; private set; }
    /// <summary>NPU のドライバーが、FastFlowLM の求める版より古ければ、その版。</summary>
    public static Version? OldDriver { get; private set; }

    /// <summary>FastFlowLM 1.0.17 の README が求める版。</summary>
    static readonly Version Driver = new(32, 0, 203, 311);

    static HashSet<string>? _have;
    static Dictionary<string, long> _begun = [];

    // ---- 有無 ----

    /// <summary>裏で確かめ直す。終わったら、UI のスレッドで Changed。</summary>
    public static void Refresh(DispatcherQueue queue) => Task.Run(() =>
    {
        var seen = Look();
        queue.TryEnqueue(() =>
        {
            Take(seen);
            Changed?.Invoke();
        });
    });

    static (HashSet<string> Have, Dictionary<string, long> Begun, bool Npu, Version? Driver) Look()
    {
        HashSet<string> have = [];
        Dictionary<string, long> begun = [];
        foreach (var part in LocalModels.All)
        {
            try
            {
                if (Places.Has(part)) have.Add(part.Id);
                else begun[part.Id] = Places.Begun(part);
            }
            catch (Exception e) when (e is IOException or UnauthorizedAccessException)
            {
                // 読めない所にある物は、無いとみなす
            }
        }
        var (npu, driver) = FindNpu();
        return (have, begun, npu, driver);
    }

    static void Take((HashSet<string> Have, Dictionary<string, long> Begun, bool Npu, Version? Driver) seen)
    {
        (_have, _begun, Npu) = (seen.Have, seen.Begun, seen.Npu);
        OldDriver = seen.Driver is { } driver && driver < Driver ? driver : null;
    }

    /// <summary>AMD の XDNA2（PCI の 1022:17F0。FastFlowLM の見分け方と同じ）と、そのドライバーの版。KASANE_NPU=none で、無い PC の見た目を確かめる。</summary>
    static (bool Has, Version? Driver) FindNpu()
    {
#if MODEL_UI_TEST
        return ModelFixture.Hardware();
#else
        if (Environment.GetEnvironmentVariable("KASANE_NPU") == "none") return (false, null);
        try
        {
            using var pci = Registry.LocalMachine.OpenSubKey(@"SYSTEM\CurrentControlSet\Enum\PCI");
            foreach (var name in pci?.GetSubKeyNames().Where(n => n.StartsWith("VEN_1022&DEV_17F0", StringComparison.OrdinalIgnoreCase)) ?? [])
            {
                using var device = pci!.OpenSubKey(name);
                foreach (var each in device?.GetSubKeyNames() ?? [])
                {
                    using var one = device!.OpenSubKey(each);
                    using var driver = one?.GetValue("Driver") is string at ? Registry.LocalMachine.OpenSubKey(@"SYSTEM\CurrentControlSet\Control\Class\" + at) : null;
                    return (true, Version.TryParse(driver?.GetValue("DriverVersion") as string, out var version) ? version : null);
                }
            }
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException or System.Security.SecurityException)
        {
            // 調べられなければ、無いとみなす（GPU だけの組を勧める）
        }
        return (false, null);
#endif
    }

    static bool Has(ModelPart part) => _have?.Contains(part.Id) == true;

    public static bool DriverBlocked(string id) =>
        OldDriver != null && Needs(id).Contains(LocalModels.Npu);

    /// <summary>いま要る物。NPU の無い PC でも、NPU 用の物が手で置いてあれば、本体はそれを使おうとするので、同じに数える。</summary>
    public static ModelPart[] Needs(string engine) => LocalModels.Needs(engine, Npu || Has(LocalModels.Npu));

    public static ModelState Of(string engine)
    {
        if (LocalModels.Needs(engine, true).Length == 0) return ModelState.Ready;
        if (_have is null) return ModelState.Unknown;
        if (Needs(engine).All(Has)) return ModelState.Ready;
        return engine == "local-npu" && !Npu ? ModelState.Unsupported : ModelState.Missing;
    }

    /// <summary>選んでも訳せない（入れるか、ほかを選ぶことになる）。</summary>
    public static bool Lacking(string engine) => Of(engine) is ModelState.Missing or ModelState.Unsupported;

    /// <summary>足りない物。</summary>
    public static ModelPart[] Lacks(string engine) => [.. Needs(engine).Where(p => !Has(p))];

    /// <summary>入れてもよい物のうち、まだ無い物。</summary>
    public static ModelPart[] Extras(string engine) => [.. LocalModels.Extras(engine, Npu).Where(p => !Has(p))];

    /// <summary>前に途中まで落とした大きさ。</summary>
    public static long Begun(ModelPart part) => Math.Min(part.Size, _begun.GetValueOrDefault(part.Id));

    // 高品質の必須分が先に揃っても、選んだ下訳の続きは残す。
    public static ModelPart[] Pending(string id) =>
        Job is { Running: false } job && job.Engine == id
            ? [.. job.Parts.Where(p => !Has(p))] : Lacks(id);

    /// <summary>そのエンジンのために入っていて、パネルから消せる物。</summary>
    public static ModelPart[] Removable(string engine) =>
        [.. Needs(engine).Concat(LocalModels.Extras(engine, true)).Where(Places.CanRemove)];

    /// <summary>それが無くなると使えなくなる、ほかのエンジンの名前。</summary>
    public static string[] Users(ModelPart part, string except) =>
        [.. Engines.All.Where(e => e.Id != except && Needs(e.Id).Contains(part) && Of(e.Id) == ModelState.Ready).Select(e => e.Name)];

    // ---- 落とす ----

    /// <summary>
    /// 落として置き、終わったら、そのエンジンに切り替える（待っている間に、ほかのエンジンを選んでいたら切り替えない）。
    /// 1 つずつしか動かさない。
    /// </summary>
    public static async void Start(DispatcherQueue queue, string engine, ModelPart[] parts)
    {
        if (Job is { Running: true } || parts.Length == 0) return;
        var job = Job = new ModelJob(engine, parts);
        var before = Live.Str(Live.Settings, "engine", "");
        // 進みは何百回も来るので、画面には 0.2 秒おきに出す
        var timer = queue.CreateTimer();
        timer.Interval = TimeSpan.FromMilliseconds(200);
        timer.Tick += (_, _) =>
        {
            job.Sample();
            Changed?.Invoke();
        };
        var completed = false;
        timer.Start();
        Changed?.Invoke();
        try
        {
#if MODEL_UI_TEST
            await Task.Run(() => ModelFixture.Run(Places, job));
#else
            await Task.Run(() => new ModelFetch(Places).Run(parts, p => job.Progress = p, job.Stop.Token));
#endif
            completed = true;
        }
        catch (OperationCanceledException)
        {
            // 自分で止めた: 続きから始められる
        }
        catch (FetchException e)
        {
            job.Why = e.Message;
        }
        catch (Exception e)
        {
            job.Why = $"ダウンロードできませんでした: {e.Message}";
        }
        finally
        {
            timer.Stop();
        }
        Take(await Task.Run(Look));
        job.Running = false;
        if (completed) Job = null;
        if (completed && job.SwitchOnFinish && Live.Str(Live.Settings, "engine", "") == before)
        {
            Live.Set("engine", engine);
            // 前から選んであった（足りなくて動かなかった）ときも、本体に作り直させる
            if (before == engine) Live.Send("reload_engine");
        }
        Changed?.Invoke();
    }

    /// <summary>止める（途中までの物は残り、続きから始められる）。</summary>
    public static void Pause() => Job?.Stop.Cancel();

    // ---- 消す ----

    /// <summary>消す物を、いま本体が使っているか（使っていれば、消す前に、同梱のいちばん軽いエンジンへ替える）。</summary>
    public static bool InUse(IEnumerable<ModelPart> parts)
    {
        bool Uses(string id) => Needs(id).Concat(LocalModels.Extras(id, true)).Intersect(parts).Any();
        return Uses(Live.Str(Live.Status, "engine", "")) || Uses(Live.Str(Live.Settings, "engine", ""));
    }

    /// <summary>消す。だめだったら理由を返す。</summary>
    public static async Task<string?> Remove(ModelPart[] parts, bool partial)
    {
        if (!partial && InUse(parts))
        {
            Live.Set("engine", Fallback);
            // 本体が前のエンジン（llama-server・FastFlowLM）を手放すまで待つ
            for (var i = 0; i < 100 && Live.Running && (Live.Str(Live.Status, "engine", "") != Fallback || Live.Str(Live.Status, "loading", "").Length > 0); i++)
                await Task.Delay(200);
        }
        var why = await Task.Run(async () =>
        {
            for (var left = 20; ; left--)
            {
                try
                {
                    foreach (var part in parts)
                    {
                        if (partial) Places.Forget(part);
                        else Places.Remove(part);
                    }
                    return null;
                }
                catch (Exception e) when (e is IOException or UnauthorizedAccessException)
                {
                    if (left == 0) return $"使用中のため、消せませんでした。kasane を停止してからお試しください。（{e.Message}）";
                }
                await Task.Delay(300);
            }
        });
        if (Job is { Running: false }) Job = null;
        Take(await Task.Run(Look));
        Changed?.Invoke();
        return why;
    }

    /// <summary>何も落とさなくても動くローカルのエンジン。</summary>
    public const string Fallback = "local-light";
}
