using System.Numerics;
using Kasane.Panel.Services;
using Microsoft.UI.Composition;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media;
using Windows.Foundation;
using Color = Windows.UI.Color;

namespace Kasane.Panel.Controls;

/// <summary>
/// 1 枚の紙を、中の部品に分けて浮かべた束（ホームの紙と同じ向き）。下から、本体が進む順。部品は後から足したり外したりでき、
/// 残りが間を詰め直す。名札は、紙の左の余白の手前の縁に、紙と同じ面で刷る。選んだ部品は名札が白くなり、縁が明るくなる。
/// それより上（まだ重ねていない部品）は薄くする。動きは合成の明示のアニメーションだけで、止まっている間は何も動かさない。
/// </summary>
public sealed partial class PartStack : UserControl
{
    const double Ms = 420;
    static readonly Windows.UI.ViewManagement.UISettings System = new();

    sealed record Part(string Id, Tilt.Layer Layer, Grid Body, FrameworkElement Tab, Tilt.Dots Cut, CompositionColorBrush Edge, List<ScaleTransform> Scales, RadioButton Tag, Stub Stub)
    {
        public float Height { get; set; }
        public bool On { get; set; } = true;
    }

    readonly Tilt _tilt = new();
    readonly Grid _root = new();
    readonly List<Part> _parts = [];
    readonly Compositor _compositor = Tilt.Compositor;
    readonly CompositionEasingFunction _ease;
    string _chosen = "", _pointed = "";
    bool _spread = true;
    /// <summary>絵の幅と、名札の余白の幅。</summary>
    float _picture, _margin;

    public PartStack()
    {
        IsTabStop = false;
        Content = _root;
        _ease = _compositor.CreateCubicBezierEasingFunction(new Vector2(0.3f, 0f), new Vector2(0.1f, 1f));
        SizeChanged += (_, _) => Place(false);
    }

    /// <summary>部品に触れた（null は離れた）・押した。</summary>
    public event Action<string?>? Pointed;
    public event Action<string>? Chosen;
    /// <summary>紙の行き先が決まった（つなぐ線を引き直す）。紙が着くまでの長さ（ms）を渡す。</summary>
    public event Action<double>? Placed;

    /// <summary>部品を上に足して、名札（同じ組の 1 つを選ぶボタン）を返す。中身は絵の入る所いっぱいに広がる絵（Image）か、scales で大きさを決める形（Path）。</summary>
    public RadioButton Add(string id, string group, IEnumerable<UIElement> content, params ScaleTransform[] scales)
    {
        var layer = Tilt.Make();
        var edge = _compositor.CreateColorBrush(EdgeColor(false));
        var (body, frame, stub, cut) = (new Grid(), Tilt.Frame(edge), new Stub(lying: true, turned: true), new Tilt.Dots(Color.FromArgb(0xB0, 0xE8, 0xEC, 0xEE)));
        foreach (var part in content) body.Children.Add(part);
        var tab = new Microsoft.UI.Xaml.Shapes.Rectangle { Fill = SheetStack.TabFill, HorizontalAlignment = HorizontalAlignment.Left, IsHitTestVisible = false };
        var tag = Stub.Host<RadioButton>(stub);
        tag.GroupName = group;
        tag.Tapped += (_, e) => e.Handled = true; // 紙の側でもう一度受けない
        layer.Paper.Children.Add(tab);
        layer.Paper.Children.Add(body);
        layer.Paper.Children.Add(cut);
        layer.Paper.Children.Add(frame);
        layer.Paper.Children.Add(tag);
        layer.Paper.PointerEntered += (_, _) => Pointed?.Invoke(id);
        layer.Paper.PointerExited += (_, _) => Pointed?.Invoke(null);
        layer.Paper.Tapped += (_, _) => Chosen?.Invoke(id);
        _root.Children.Add(layer.Eye);
        _parts.Add(new(id, layer, body, tab, cut, edge, [.. scales], tag, stub));
        return tag;
    }

    public void Say(string id, string name, string value) => _parts.First(p => p.Id == id).Stub.Say(name, value);

    public void UseFont(FontFamily family)
    {
        foreach (var part in _parts) part.Stub.UseFont(family);
    }

    /// <summary>頁を開いたとき: 名札の字が記号から決まる。</summary>
    public void PlayNames(int delay)
    {
        for (var i = 0; i < _parts.Count; i++) _parts[i].Stub.Play(delay + i * 40);
    }

    /// <summary>出す部品（下からの順は足した順のまま）。</summary>
    public void Use(ICollection<string> ids)
    {
        if (_parts.All(p => p.On == ids.Contains(p.Id))) return;
        foreach (var part in _parts) part.On = ids.Contains(part.Id);
        Place(true);
    }

    /// <summary>明るくする部品。</summary>
    public void Light(string chosen, string pointed)
    {
        if ((_chosen, _pointed) == (chosen, pointed)) return;
        (_chosen, _pointed) = (chosen, pointed);
        Tones(System.AnimationsEnabled ? 140 : 0);
    }

    /// <summary>
    /// 1 枚に重なった所から、部品に分かれる（頁を開いたとき）。from は、開く前にその紙があった所の真ん中と絵の幅（この束の中の位置）で、
    /// そこから今の場所へ移る。with は、分かれ終わるころに出す線。
    /// </summary>
    public void Spread((Point Center, double Width)? from, params UIElement[] with)
    {
        _spread = false;
        Place(false);
        _spread = true;
        Place(true);
        if (from is { } start && _picture > 0 && System.AnimationsEnabled)
        {
            // 絵の真ん中どうしを合わせる（名札の余白のぶん、紙の真ん中からずれている）
            var middle = _tilt.Project(_margin / 2, 0, 0);
            _root.CenterPoint = new Vector3((float)middle.X, (float)middle.Y, 0);
            var k = (float)(start.Width / _picture);
            Come("Scale", new Vector3(k, k, 1), Vector3.One);
            Come("Translation", new Vector3((float)(start.Center.X - middle.X), (float)(start.Center.Y - middle.Y), 0), Vector3.Zero);
        }
        foreach (var element in with)
        {
            var a = _compositor.CreateScalarKeyFrameAnimation();
            a.Target = "Opacity";
            a.InsertKeyFrame(0, 0);
            a.InsertKeyFrame(0.55f, 0);
            a.InsertKeyFrame(1, 1);
            a.Duration = TimeSpan.FromMilliseconds(System.AnimationsEnabled ? Ms : 1);
            element.StartAnimation(a);
        }
    }

    void Come(string property, Vector3 from, Vector3 to)
    {
        var a = _compositor.CreateVector3KeyFrameAnimation();
        a.Target = property;
        a.InsertKeyFrame(0, from);
        a.InsertKeyFrame(1, to, _ease);
        a.Duration = TimeSpan.FromMilliseconds(Ms);
        _root.StartAnimation(a);
    }

    /// <summary>紙の右の縁の真ん中・絵の奥の 2 つの角（この束の中の位置）。</summary>
    public Point Right(string id) => _tilt.Project(_tilt.Width / 2, 0, HeightOf(id));
    public (Point Left, Point Right) Back(string id) =>
        (_tilt.Project(-_tilt.Width / 2 + _margin, -_tilt.Height / 2, HeightOf(id)), _tilt.Project(_tilt.Width / 2, -_tilt.Height / 2, HeightOf(id)));

    /// <summary>見本の絵の中の位置（横 1280・縦 314）が、この束のどこに来るか。</summary>
    public Vector2 At(string id, double x, double y)
    {
        var k = _picture / (float)SampleParts.Width;
        var p = _tilt.Project(-_tilt.Width / 2 + _margin + (float)x * k, ((float)y - (float)SampleParts.Height / 2) * k, HeightOf(id));
        return new Vector2((float)p.X, (float)p.Y);
    }

    float HeightOf(string id) => _parts.First(p => p.Id == id).Height;

    static Color EdgeColor(bool lit) => Color.FromArgb(lit ? (byte)0xFF : (byte)0x5A, 255, 255, 255);

    void Tones(double ms)
    {
        var at = _parts.FindIndex(p => p.Id == _chosen);
        for (var i = 0; i < _parts.Count; i++)
        {
            var part = _parts[i];
            var lit = part.Id == _chosen || part.Id == _pointed;
            var a = _compositor.CreateColorKeyFrameAnimation();
            a.InsertKeyFrame(1, EdgeColor(lit));
            a.Duration = TimeSpan.FromMilliseconds(Math.Max(1, ms));
            part.Edge.StartAnimation("Color", a);
            part.Stub.Light(part.Id == _chosen, ms > 0);
            Animate(part.Layer.Eye, "Opacity", part.On ? 1 : 0, ms);
            // 絵だけを薄くする（名札は、どの部品も読めるまま）
            Animate(part.Body, "Opacity", lit || at < 0 ? 1 : i > at ? 0.34f : 0.8f, ms);
            part.Layer.Paper.IsHitTestVisible = part.On;
            part.Tag.IsTabStop = part.On;
        }
    }

    void Place(bool animate)
    {
        var (w, h) = ((float)ActualWidth, (float)ActualHeight);
        if (w < 60 || h < 60) return;
        var ms = animate && System.AnimationsEnabled ? Ms : 0;
        var on = _parts.Where(p => p.On).ToList();
        // 絵の幅は、束の幅と、1 枚が高さの半分ほどに収まる所で決める
        _picture = MathF.Min(w * 0.985f / 1.27f, h * 0.53f / 0.35f);
        _margin = Math.Clamp(_picture * 0.27f, 128, 170);
        if (_picture + _margin > w * 0.985f) _picture = w * 0.985f - _margin;
        (_tilt.Width, _tilt.Height) = (_picture + _margin, _picture * (float)(SampleParts.Height / SampleParts.Width));
        _tilt.Center = new Vector2(w / 2, h / 2);
        // 残りの高さを、部品の間に等しく分ける（空きすぎないように上限を置く）
        var one = _tilt.Project(-_tilt.Width / 2, _tilt.Height / 2, 0).Y - _tilt.Project(_tilt.Width / 2, -_tilt.Height / 2, 0).Y;
        var per = (_tilt.Project(0, 0, 0).Y - _tilt.Project(0, 0, 100).Y) / 100;
        var gap = on.Count < 2 ? 0 : (float)Math.Min((h - one - 6) / per / (on.Count - 1), _picture * 0.4);
        for (var i = 0; i < _parts.Count; i++)
        {
            var part = _parts[i];
            var n = part.On ? on.IndexOf(part) : on.Count(p => _parts.IndexOf(p) < i) - 0.5f; // 外した部品は、すぐ下の部品のそばへ
            part.Height = (n - (on.Count - 1) / 2f) * gap;
            if (!animate)
            {
                _tilt.Lay(part.Layer);
                part.Body.Margin = new Thickness(_margin, 0, 0, 0);
                part.Tab.Width = _margin;
                part.Stub.Lay(_margin, Math.Clamp(Math.Round(_picture / 427 * 16.5), 15, 20), 12.5, row: true);
                const float step = 6.4f;
                var count = (int)(_tilt.Height / step);
                part.Cut.Set(Enumerable.Range(1, Math.Max(1, count) - 1).Select(d => new Vector2(_margin, d * _tilt.Height / count)), 2.4f);
            }
            foreach (var scale in part.Scales) scale.ScaleX = scale.ScaleY = _picture / SampleParts.Width;
            Animate(part.Layer.Lean, "Rotation", Tilt.Lean, 0);
            Animate(part.Layer.Turn, "Rotation", Tilt.Turn, 0);
            Animate(part.Layer.Paper, "Translation", new Vector3(0, 0, _spread ? part.Height : i * 0.1f), ms);
        }
        Tones(ms * 0.6);
        Placed?.Invoke(ms);
    }

    void Animate(UIElement element, string property, float to, double ms)
    {
        var a = _compositor.CreateScalarKeyFrameAnimation();
        a.Target = property;
        a.InsertKeyFrame(1, to, _ease);
        a.Duration = TimeSpan.FromMilliseconds(Math.Max(1, ms));
        element.StartAnimation(a);
    }

    void Animate(UIElement element, string property, Vector3 to, double ms)
    {
        var a = _compositor.CreateVector3KeyFrameAnimation();
        a.Target = property;
        a.InsertKeyFrame(1, to, _ease);
        a.Duration = TimeSpan.FromMilliseconds(Math.Max(1, ms));
        element.StartAnimation(a);
    }
}
