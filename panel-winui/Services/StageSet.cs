using System.Numerics;
using System.Text.Json;
using Kasane.Panel.Controls;
using Microsoft.UI.Composition;
using Microsoft.UI.Xaml.Media;
using Windows.Foundation;

namespace Kasane.Panel.Services;

/// <summary>
/// 試作の窓の見本一式: アプリの画面の絵と、それを本物の kasane に通した途中の絵（読んだ字・翻訳・消した地・4 つの形・訳文）、場面で使うために焼いた絵（design/tools/make_scene.py）。
/// %USERPROFILE%\.kasane\panel-samples\stage があればそれを（自分の画面の絵から design/tools/make_stage.py で作る）、
/// 無ければ同梱の絵（Assets/city。自作の街の絵）を使う。位置の単位は、元の絵の 1 画素。
/// </summary>
public sealed class StageSet
{
    /// <summary>画面の絵（まわりに足した分も含む）、部品の絵、背景の形の見本に使う切り出し、壁に落ちた光（無ければ空）の場所。</summary>
    public Rect Screen { get; private init; }
    public Rect Part { get; private init; }
    public Rect Look { get; private init; }
    /// <summary>形の見本で、塗り終わった所とまだ字が残る所の境目（横の位置）。</summary>
    public float Front { get; private init; }
    public Rect Wall { get; private init; }
    /// <summary>原文の字の場所。</summary>
    public Rect En { get; private init; }
    /// <summary>画面の上下の縁と、段の帯の上下の縁。</summary>
    public (float Top, float Bottom) Frame { get; private init; }
    public (float Top, float Bottom) Band { get; private init; }
    /// <summary>横に長い絵か（窓の高さには足りないので、窓を横切る 1 本の帯として見せる）。</summary>
    public bool Strip => Frame.Bottom - Frame.Top < Screen.Width / 2;
    public float Middle => (float)(Part.X + Part.Width / 2);
    /// <summary>訳文の字の場所（無ければ空）。</summary>
    public Rect Ja { get; private init; }
    /// <summary>点の画面の、点と点の間（絵の画素。点の画面が無ければ 0）。</summary>
    public int Cell { get; private init; }
    /// <summary>選ぶ場面で文を 4 つに区切る横の位置 3 つ（原文・訳文）。</summary>
    public float[] Cuts { get; private init; } = [];
    public float[] JaCuts { get; private init; } = [];
    /// <summary>
    /// 斜めに分けて見せるときに使う、文の後ろ半分（字を大きく見せるため）: 原文と訳文を切る横の位置、訳文を右へ寄せる量、寄せたあとの字の左と右の端。
    /// 訳文が 2 行の見本には無い。
    /// </summary>
    public (float En, float Ja, float Shift, float Left, float Right)? Half { get; private init; }
    /// <summary>札の右の端（無ければ、訳文の右の端）。</summary>
    public float Plate { get; private init; }
    /// <summary>低い窓で見せる範囲: 絵の左と右の端、窓の中での文の高さ（0〜1）。無ければ、文の後ろ半分に寄る（文のまわりが暗いだけの絵では、景色まで入れたほうがよい）。</summary>
    public (float Left, float Right, float At)? Small { get; private init; }
    /// <summary>飛ぶ点: 原文の字の中の点から、同じ意味の訳文の字の中の点へ。</summary>
    public (Vector2 From, Vector2 To)[] Motes { get; private init; } = [];
    /// <summary>升で描いた短いアニメ（こまを縦に並べた絵）の、上の端の升・1 こまの升の行数・こまの数。無い一式では、こま 0。</summary>
    public (int Top, int Rows, int Frames) Slide { get; private init; }
    public (int Top, int Rows, int Frames) Drip { get; private init; }
    /// <summary>翻訳の段で流れ続ける点: ほどけかけた原文の字の中から、集まりかけた訳文の字の中へ。</summary>
    public (Vector2 From, Vector2 To)[] Flow { get; private init; } = [];
    /// <summary>翻訳の段を指したときに、左から右へ渡っていく点: 残っている原文の字の中から、少し先の訳文の字の中へ。Turned は、その段の字の左の端・ふだんから訳文になっている所の始まり・右の端。</summary>
    public (Vector2 From, Vector2 To)[] Sweep { get; private init; } = [];
    public (float Left, float Done, float Right) Turned { get; private init; }

    /// <summary>読み取った語の囲み（文字認識の段の、四角の線）と、その下の写真の色（囲みの中と、すぐ上下の画素の平均）。</summary>
    public (Rect At, Windows.UI.Color Under)[] Words { get; private init; } = [];

    string _folder = "";
    HashSet<string> _own = [];
    readonly Dictionary<(string, int), LoadedImageSurface> _surfaces = [];

    public static StageSet Load() =>
        Read(KasaneFiles.PathOf(Path.Combine("panel-samples", "stage"))) ?? Read(Path.Combine(AppContext.BaseDirectory, "Assets", "city")) ?? throw new FileNotFoundException("見本の一式がありません");

    static StageSet? Read(string folder)
    {
        try
        {
            using var file = JsonDocument.Parse(File.ReadAllText(Path.Combine(folder, "set.json")));
            var root = file.RootElement;
            float[] Numbers(string name) => root.TryGetProperty(name, out var v) ? v.Deserialize<float[]>()! : [];
            (Vector2, Vector2)[] Pairs(string name) => [.. Numbers(name).Chunk(4).Select(m => (new Vector2(m[0], m[1]), new Vector2(m[2], m[3])))];
            (int, int, int) Reel(string name) => Numbers(name) is [var top, var rows, var frames] ? ((int)top, (int)rows, (int)frames) : default;
            Rect Area(string name) => Numbers(name) is [var x, var y, var w, var h] ? new Rect(x, y, w, h) : default;
            var (en, frame) = (Numbers("en"), Numbers("frame"));
            var look = Area("look");
            var band = Numbers("band") is [var upper, var lower] ? (upper, lower) : (frame[0], frame[1]);
            return new StageSet
            {
                _folder = folder, Screen = Area("screen"), Part = Area("part"), Look = look, Wall = Area("wall"),
                Front = root.TryGetProperty("front", out var front) ? front.GetSingle() : (float)(look.X + look.Width * 0.56),
                En = new Rect(en[0], en[1], en[2] - en[0], en[3] - en[1]), Frame = (frame[0], frame[1]), Band = band,
                _own = root.TryGetProperty("own", out var own) ? [.. own.Deserialize<string[]>()!] : [],
                Ja = Numbers("ja") is [var a, var b, var c, var d] ? new Rect(a, b, c - a, d - b) : default, Cell = root.TryGetProperty("cell", out var cell) ? cell.GetInt32() : 0, Cuts = Numbers("cuts"), JaCuts = Numbers("jacuts"),
                Half = Numbers("half") is [var p, var q, var r, var s, var t] ? (p, q, r, s, t) : null,
                Plate = root.TryGetProperty("plate", out var plate) ? plate.GetSingle() : Numbers("ja") is [_, _, var end, _] ? end : 0,
                Small = Numbers("small") is [var from, var to, var at] ? (from, to, at) : null,
                Motes = Pairs("motes"), Flow = Pairs("flow"), Sweep = Pairs("sweep"), Turned = Numbers("turned") is [var began, var done, var ended] ? (began, done, ended) : default, Slide = Reel("slide"), Drip = Reel("drip"),
                Words = [.. Numbers("words").Chunk(7).Select(w => (new Rect(w[0], w[1], w[2] - w[0], w[3] - w[1]), Windows.UI.Color.FromArgb(255, (byte)w[4], (byte)w[5], (byte)w[6])))],
            };
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException or JsonException or IndexOutOfRangeException or InvalidOperationException)
        {
            return null;
        }
    }

    public bool Has(string name) => File.Exists(Path.Combine(_folder, name + ".png"));

    /// <summary>その形のときだけ別に用意した絵があれば、その名前。</summary>
    public string Of(string name, string shape) => _own.Contains($"{name}-{shape}") ? $"{name}-{shape}" : name;

    /// <summary>部品の絵の色。大きさは、塗る四角に合わせて伸び縮みする。wide は読み込む幅（斜めから見る段は、縮めて読んでおく。細かい絵のまま縮めると、細い線が途切れる）。</summary>
    public CompositionSurfaceBrush Brush(string name, int wide = 0)
    {
        if (!_surfaces.TryGetValue((name, wide), out var surface))
        {
            var path = Path.Combine(_folder, name + ".png");
            if (!File.Exists(path)) path = Path.Combine(AppContext.BaseDirectory, "Assets", "city", name + ".png"); // 点や覆いは、どの見本でも同じ物
            var stream = File.OpenRead(path).AsRandomAccessStream();
            _surfaces[(name, wide)] = surface = wide > 0 ? LoadedImageSurface.StartLoadFromStream(stream, new Size(wide, wide)) : LoadedImageSurface.StartLoadFromStream(stream);
        }
        var brush = Tilt.Compositor.CreateSurfaceBrush(surface);
        brush.Stretch = CompositionStretch.Fill;
        brush.BitmapInterpolationMode = CompositionBitmapInterpolationMode.MagLinearMinLinearMipLinear; // 奥へ行くほど縮むので、縮めた絵を使う
        return brush;
    }

    /// <summary>白い絵を型にして、好きな色で塗る。</summary>
    public CompositionMaskBrush Ink(string name, Windows.UI.Color colour)
    {
        var brush = Tilt.Compositor.CreateMaskBrush();
        brush.Source = Tilt.Compositor.CreateColorBrush(colour);
        brush.Mask = Brush(name);
        return brush;
    }
}
