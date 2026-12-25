using System.Runtime.InteropServices;

namespace Kasane.Panel.Services;

/// <summary>キーの組み合わせ 1 つ（Ctrl・Alt・Shift と、もう 1 つのキー）。</summary>
readonly record struct Chord(bool Ctrl, bool Alt, bool Shift, int Key)
{
    static readonly (int Key, string Name)[] Named =
    [
        (0x20, "Space"), (0x21, "PageUp"), (0x22, "PageDown"), (0x23, "End"), (0x24, "Home"),
        (0x25, "←"), (0x26, "↑"), (0x27, "→"), (0x28, "↓"), (0x2D, "Insert"),
    ];

    static string? NameOf(int key) => key switch
    {
        >= '0' and <= '9' or >= 'A' and <= 'Z' => ((char)key).ToString(),
        >= 0x70 and <= 0x7B => $"F{key - 0x6F}",
        _ => Named.FirstOrDefault(n => n.Key == key).Name,
    };

    /// <summary>見せる形。設定にも、この形のまま残す。</summary>
    public override string ToString() => string.Join(" + ", new[] { Ctrl ? "Ctrl" : null, Alt ? "Alt" : null, Shift ? "Shift" : null, NameOf(Key) }.Where(p => p is not null));

    public static Chord? Parse(string text)
    {
        var parts = text.Split(" + ");
        var last = parts[^1];
        var key = Enumerable.Range(0x20, 0x5C).FirstOrDefault(k => NameOf(k) == last);
        var chord = new Chord(parts.Contains("Ctrl"), parts.Contains("Alt"), parts.Contains("Shift"), key);
        return key != 0 && chord.Trouble is null ? chord : null;
    }

    /// <summary>使えない理由（使えるなら null）。</summary>
    public string? Trouble
    {
        get
        {
            if (NameOf(Key) is null) return "このキーは使えません。文字・数字・F1〜F12・矢印などを使ってください。";
            var held = (Ctrl ? 1 : 0) + (Alt ? 1 : 0) + (Shift ? 1 : 0);
            if (held < 2) return "Ctrl・Alt・Shift のうち 2 つ以上と、もう 1 つのキーを一緒に押してください。";
            // 本体のキー（src/main.rs、src/clip.rs）。先に取ると、T では本体が起動できずに終わる
            if (Ctrl && Alt && !Shift && Key is ('T' or 'R' or 'M' or 'J')) return $"{this} は、kasane がほかの操作に使っています。";
            return null;
        }
    }
}

/// <summary>
/// 黒い窓を呼び出すキー。どのアプリが前でも届く（RegisterHotKey）。受けるのはこのパネルなので、パネルが動いている間だけ使える。
/// 決めたキーで呼び出す・しまう。Shift を足すと、中まで開く・1 つ手前へ戻る（決めたキーに Shift が入っているときは、無し）。
/// </summary>
static class Shortcut
{
    const int Call = 1, Wide = 2;
    const uint Pressed = 0x0312; // WM_HOTKEY
    /// <summary>知らせを受けるだけの、見えない窓の名前（確かめるときは、ここへ WM_HOTKEY を送る）。</summary>
    const string Name = "kasane-panel-shortcut";

    delegate nint Subclass(nint window, uint message, nint w, nint l, nuint id, nuint data);
    static Subclass? _proc;
    static nint _window;
    static Action<bool>? _called;

    /// <summary>いま受けられるか。</summary>
    public static bool Ready { get; private set; }

    /// <summary>取れなかったキー（ほかのアプリが使っている）。</summary>
    public static Chord? Refused { get; private set; }

    /// <summary>受けられるかどうかが変わった。</summary>
    public static event Action? Changed;

    public static Chord Key => Chord.Parse(Prefs.NeoKey) ?? new Chord(true, true, false, 'K');

    /// <summary>中まで開くキー。</summary>
    public static Chord? WideKey => Key.Shift ? null : Key with { Shift = true };

    /// <summary>受け始める（called の引数は、中まで開くか）。</summary>
    public static void Start(Action<bool> called)
    {
        _called = called;
        Listen();
    }

    /// <summary>いまの設定どおりに、キーを取り直す。</summary>
    public static void Listen()
    {
        Stop();
        if (_called is not null && Prefs.Trials && Prefs.NeoCall)
        {
            if (_window == 0)
            {
                _window = CreateWindowEx(0, "STATIC", Name, 0, 0, 0, 0, 0, -3, 0, 0, 0); // -3: 知らせを受けるだけの窓
                _proc = (window, message, w, l, _, _) =>
                {
                    if (message != Pressed) return DefSubclassProc(window, message, w, l);
                    _called?.Invoke(w == Wide);
                    return 0;
                };
                SetWindowSubclass(_window, _proc, 1, 0);
            }
            Ready = Take(Call, Key);
            if (!Ready) Refused = Key;
            else if (WideKey is { } wide && !Take(Wide, wide)) Refused = wide;
        }
        Changed?.Invoke();
    }

    /// <summary>キーを放す（新しいキーを押してもらう間は、押しても呼び出さないように）。</summary>
    public static void Stop()
    {
        (Ready, Refused) = (false, null);
        if (_window == 0) return;
        UnregisterHotKey(_window, Call);
        UnregisterHotKey(_window, Wide);
    }

    static bool Take(int id, Chord c) => RegisterHotKey(_window, id, (c.Alt ? 1u : 0) | (c.Ctrl ? 2u : 0) | (c.Shift ? 4u : 0) | 0x4000, (uint)c.Key); // 0x4000: 押し続けても 1 回だけ

    [DllImport("user32.dll", EntryPoint = "CreateWindowExW", CharSet = CharSet.Unicode)]
    static extern nint CreateWindowEx(uint ex, string kind, string name, uint style, int x, int y, int width, int height, nint parent, nint menu, nint module, nint data);
    [DllImport("user32.dll")]
    static extern bool RegisterHotKey(nint window, int id, uint held, uint key);
    [DllImport("user32.dll")]
    static extern bool UnregisterHotKey(nint window, int id);
    [DllImport("comctl32.dll")]
    static extern bool SetWindowSubclass(nint window, Subclass proc, nuint id, nuint data);
    [DllImport("comctl32.dll")]
    static extern nint DefSubclassProc(nint window, uint message, nint w, nint l);
}
