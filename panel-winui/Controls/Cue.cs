using System.Numerics;
using Kasane.Panel.Services;
using Microsoft.UI.Composition;
using Microsoft.UI.Input;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Hosting;
using Microsoft.UI.Xaml.Markup;
using Microsoft.UI.Xaml.Shapes;
using Windows.Foundation;

namespace Kasane.Panel.Controls;

/// <summary>
/// 窓の下の真ん中に出る、次にすること・いましていること。言葉ではなく、点でかいた物で見せる: 訳したい窓に置いた矢印と、訳しはじめるキーの並び（CTRL・ALT・T）、
/// 訳している窓（数だけ並ぶ。新しい文を訳すたびに、中の行を光が渡る）、用意している翻訳エンジン（字の上を光が渡り続ける）、使えない翻訳エンジン（錠か ! が付く）、
/// 起動できなかった印（!）。言葉は、指したときに出す（Pop）。
/// </summary>
public sealed partial class Cue : Button
{
    public enum Kinds { None, Run, Keys, Windows, Wait, Trouble, Failed }

    /// <summary>「RUN」の字が、左から灯りきるまでの長さ（ms）。</summary>
    public const double Lighting = 380;

    /// <summary>点の間。どの拡大率でも画面の画素で割り切れるようにする（点がにじまない）。</summary>
    double Pitch => Math.Round(2.4 * Scale) / Scale;
    double Scale => XamlRoot?.RasterizationScale ?? 1;
    static readonly string[] Chord = ["CTRL", "ALT", "T"];

    /// <summary>キー 1 つ: 全体、本当に押したときの白い面と字、ふだんの字と枠、見本で押すときに左から灯る字と枠。</summary>
    sealed record Key(Visual All, Visual Plate, Visual Up, Visual Down, Visual Lit, InsetClip Band, float Wide);

    readonly Canvas _room = new();
    readonly List<Key> _keys = [];
    readonly List<Badge.Rows> _windows = [];
    (Kinds, string, bool, double, double) _now;
    bool _near, _keyed;

    public Kinds Kind => _now.Item1;
    /// <summary>指している・離れた。</summary>
    public event Action<bool>? Near;
    public bool IsNear => _near;
    /// <summary>点の場所（この部品の中）。</summary>
    public IReadOnlyList<Point> Dots { get; private set; } = [];

    public Cue()
    {
        (MinWidth, MinHeight, Padding, BorderThickness) = (0, 0, new Thickness(0), new Thickness(0));
        (UseSystemFocusVisuals, FocusVisualMargin) = (true, new Thickness(3));
        (HorizontalAlignment, VerticalAlignment, Visibility) = (HorizontalAlignment.Left, VerticalAlignment.Top, Visibility.Collapsed);
        Template = (ControlTemplate)XamlReader.Load("<ControlTemplate xmlns='http://schemas.microsoft.com/winfx/2006/xaml/presentation' TargetType='Button'><Grid Background='#01000000'><ContentPresenter HorizontalAlignment='Center' VerticalAlignment='Center' /></Grid></ControlTemplate>");
        ProtectedCursor = InputSystemCursor.Create(InputSystemCursorShape.Hand);
        Content = _room;
        Opacity = 0;
        PointerEntered += (_, _) => Point(true);
        PointerExited += (_, _) => Point(false);
        PointerCanceled += (_, _) => Point(false);
        GotFocus += (_, _) => { if (_keyed = FocusState == FocusState.Keyboard) Point(true); };
        LostFocus += (_, _) => { if (_keyed) Point(false); };
    }

    public void Point(bool near)
    {
        if (_near == near) return;
        _near = near;
        Near?.Invoke(near);
    }

    /// <summary>見せる物を決める。word は翻訳エンジンの名前（点の字にする）か、訳している窓の数、locked は API キーが無いか、wide は使える幅。</summary>
    public void Set(Kinds kind, string word = "", bool locked = false, double wide = 400)
    {
        var next = (kind, word, locked, Math.Round(wide), Scale);
        if (_now == next) return;
        _now = next;
        _room.Children.Clear();
        _keys.Clear();
        _windows.Clear();
        var (dots, x) = (new List<Point>(), 0.0);
        switch (kind)
        {
            case Kinds.Keys:
                // 狭い窓では、キーだけ
                var here = Sign.Dotted(Sign.PaneHere, Pitch, Neo.Ink);
                if (Chord.Sum(t => Sign.Letter(t)[0].Length + 8) * Pitch + here.Wide + Pitch * 3 + 24 <= wide)
                {
                    _room.Children.Add(here.Picture);
                    dots.AddRange(here.Dots);
                    x = here.Wide + Pitch * 5;
                }
                foreach (var text in Chord) x = Cap(text, x, dots) + Pitch * 2;
                (_room.Width, _room.Height) = (x - Pitch * 2, Pitch * 11);
                break;
            case Kinds.Windows:
                var count = int.Parse(word);
                for (var i = 0; i < Math.Min(count, 4); i++)
                {
                    var one = new Badge.Rows(Sign.Pane, Pitch, true);
                    _windows.Add(one);
                    Canvas.SetLeft(one.Picture, x);
                    _room.Children.Add(one.Picture);
                    var left = x;
                    dots.AddRange(one.Dots.Select(p => new Point(p.X + left, p.Y)));
                    x += one.Picture.Width + Pitch * 3;
                }
                if (count > 4)
                {
                    var more = Sign.Spell("+", Pitch, 40, Neo.Ink);
                    Canvas.SetLeft(more.Picture, x);
                    _room.Children.Add(more.Picture);
                    x += more.Wide + Pitch * 3;
                }
                (_room.Width, _room.Height) = (x - Pitch * 3, Pitch * 7);
                break;
            case Kinds.Run:
                // 左から灯る。まだ動き出さなければ、光が右へ抜けて、また左から灯るのを繰り返す
                var (rest, lamp) = (Sign.Spell("RUN", Pitch * 1.25, wide, Neo.Ink), Sign.Spell("RUN", Pitch * 1.25, wide, Neo.Ink));
                rest.Picture.Opacity = 0.26;
                foreach (var one in new[] { rest, lamp }) _room.Children.Add(one.Picture);
                (_room.Width, _room.Height) = (rest.Wide, rest.Tall);
                dots.AddRange(rest.Dots);
                ElementCompositionPreview.GetElementVisual(lamp.Picture).Clip = _light = Tilt.Compositor.CreateInsetClip();
                break;
            case Kinds.Wait:
                var (dim, lit) = (Sign.Spell(word, Pitch, wide, Neo.Ink), Sign.Spell(word, Pitch, wide, Neo.Ink));
                dim.Picture.Opacity = 0.3;
                foreach (var one in new[] { dim, lit }) _room.Children.Add(one.Picture);
                (_room.Width, _room.Height) = (dim.Wide, dim.Tall);
                dots.AddRange(dim.Dots);
                // 字の上を、光の帯が左から右へ渡り続ける
                var band = Tilt.Compositor.CreateInsetClip();
                foreach (var (name, form) in new[] { ("LeftInset", "Clamp(at - w * 0.45, 0, w)"), ("RightInset", "Clamp(w - at, 0, w)") })
                {
                    var run = Tilt.Compositor.CreateExpressionAnimation(form.Replace("at", "(Mod(beat.S / 1.7, 1) * w * 1.45)"));
                    run.SetReferenceParameter("beat", Pulse.At);
                    run.SetScalarParameter("w", (float)dim.Wide);
                    band.StartAnimation(name, run);
                }
                ElementCompositionPreview.GetElementVisual(lit.Picture).Clip = band;
                break;
            case Kinds.Trouble or Kinds.Failed:
                var mark = locked ? Sign.Lock(true, Pitch, Neo.Ink) : Sign.Spell("!", Pitch, 40, Neo.Ink);
                if (word.Length > 0)
                {
                    var name = Sign.Spell(word, Pitch, wide - mark.Wide - Pitch * 3, Neo.Ink);
                    name.Picture.Opacity = 0.55;
                    _room.Children.Add(name.Picture);
                    dots.AddRange(name.Dots);
                    x = name.Wide + Pitch * 3;
                }
                _room.Children.Add(mark.Picture);
                Canvas.SetLeft(mark.Picture, x);
                dots.AddRange(mark.Dots.Select(p => new Point(p.X + x, p.Y)));
                (_room.Width, _room.Height) = (x + mark.Wide, mark.Tall);
                break;
        }
        (Width, Height) = (Math.Max(44, _room.Width + 24), Math.Max(44, _room.Height + 16));
        var (dx, dy) = ((Width - _room.Width) / 2, (Height - _room.Height) / 2);
        Dots = [.. dots.Select(p => new Point(p.X + dx, p.Y + dy))];
    }

    InsetClip? _light;

    /// <summary>「RUN」の字を灯し始める。</summary>
    void Light()
    {
        if (_light is not { } clip || !Motion.On) return;
        var (c, wide) = (Tilt.Compositor, (float)_room.Width + 1);
        var (soft, even) = (c.CreateCubicBezierEasingFunction(new(0.3f, 0.1f), new(0.3f, 1)), c.CreateCubicBezierEasingFunction(new(0.5f, 0), new(0.5f, 1)));
        var first = c.CreateScalarKeyFrameAnimation();
        first.InsertKeyFrame(0, wide);
        first.InsertKeyFrame(1, 0, soft);
        first.Duration = TimeSpan.FromMilliseconds(Lighting);
        clip.LeftInset = 0;
        clip.StartAnimation("RightInset", first);
        var turn = ++_lights;
        Motion.After(Lighting + 260, () =>
        {
            if (turn != _lights || !_shown || Kind != Kinds.Run) return;
            var (leave, come) = (c.CreateScalarKeyFrameAnimation(), c.CreateScalarKeyFrameAnimation());
            // 右へ抜ける（左の端が進む）→ 左から灯る（右の端が開く）→ 少し灯ったまま
            leave.InsertKeyFrame(0, 0);
            leave.InsertKeyFrame(0.36f, wide, even);
            leave.InsertKeyFrame(0.37f, 0, c.CreateStepEasingFunction());
            leave.InsertKeyFrame(1, 0);
            come.InsertKeyFrame(0, 0);
            come.InsertKeyFrame(0.36f, 0);
            come.InsertKeyFrame(0.361f, wide, c.CreateStepEasingFunction());
            come.InsertKeyFrame(0.38f, wide);
            come.InsertKeyFrame(0.76f, 0, soft);
            come.InsertKeyFrame(1, 0);
            foreach (var (name, turnOver) in new[] { ("LeftInset", leave), ("RightInset", come) })
            {
                (turnOver.Duration, turnOver.IterationBehavior) = (TimeSpan.FromMilliseconds(1500), AnimationIterationBehavior.Forever);
                clip.StartAnimation(name, turnOver);
            }
        });
    }

    int _lights;

    /// <summary>キーを 1 つ置いて、右の端を返す。</summary>
    double Cap(string text, double x, List<Point> dots)
    {
        var letters = Sign.Letter(text);
        var across = letters[0].Length + 6;
        string Row(int y, char edge) => y is 0 or 10 ? new string(edge, across) : y is 1 or 9 ? edge + new string(' ', across - 2) + edge : $"{edge}  {letters[y - 2].Replace('.', ' ')}  {edge}";
        string[] Form(char edge) => [.. Enumerable.Range(0, 11).Select(y => Row(y, edge))];
        var (up, lit, down) = (Sign.Dotted(Form('+'), Pitch, Neo.Ink), Sign.Dotted(Form('#'), Pitch, Neo.Ink), Sign.Dotted(Form(' '), Pitch, Neo.Black));
        foreach (var one in lit.Lit) one.Opacity = 1; // 点ではなく、詰まった升で
        var plate = new Rectangle { Width = up.Wide, Height = up.Tall, Fill = Neo.Ink };
        var all = new Canvas { Children = { up.Picture, lit.Picture, plate, down.Picture } };
        Canvas.SetLeft(all, x);
        _room.Children.Add(all);
        ElementCompositionPreview.SetIsTranslationEnabled(all, true);
        Visual Of(UIElement one) => ElementCompositionPreview.GetElementVisual(one);
        var key = new Key(Of(all), Of(plate), Of(up.Picture), Of(down.Picture), Of(lit.Picture), Tilt.Compositor.CreateInsetClip(), (float)up.Wide);
        (key.Plate.Opacity, key.Down.Opacity, key.Lit.Opacity, key.Lit.Clip) = (0, 0, 0, key.Band);
        _keys.Add(key);
        dots.AddRange(up.Dots.Select(p => new Point(p.X + x, p.Y)));
        return x + up.Wide;
    }

    /// <summary>出す・引っ込める。キーは、左から 1 つずつ浮かび上がる。</summary>
    public void Show(bool on, bool animate = true)
    {
        if (on)
        {
            if (Visibility == Visibility.Collapsed)
                foreach (var (key, i) in _keys.Select((k, i) => (k, i)))
                {
                    key.All.StopAnimation("Opacity");
                    key.All.Opacity = 0;
                    key.All.Properties.InsertVector3("Translation", new Vector3(0, Motion.On ? 7 : 0, 0));
                    Motion.Slide(key.All, "Opacity", 1, 200, 90 * i);
                    Motion.Slide(key.All, "Translation.Y", 0, 300, 90 * i);
                }
            Visibility = Visibility.Visible;
            if (!_shown && Kind == Kinds.Run) Light();
        }
        else Point(false);
        IsHitTestVisible = IsTabStop = on && Kind != Kinds.Run;
        Fade.To(this, on ? 1 : 0, animate ? on ? 160 : 120 : 1);
        _shown = on;
        if (!on) Motion.After(animate ? 140 : 1, () => { if (!_shown) Visibility = Visibility.Collapsed; });
    }

    bool _shown;

    /// <summary>新しい文を訳した。</summary>
    public void Beat()
    {
        foreach (var one in _windows) one.Beat();
    }

    /// <summary>
    /// 見本: キーが左から順に沈んで、いっしょに離れる。沈んだキーは、縁の点が左から詰まった升に替わる（白く埋まるのは、本当に押したときだけ）。
    /// 押しきったところで戻る（離れるのは、そのあと）。
    /// </summary>
    public async Task Push(Func<bool> gone)
    {
        if (_keys.Count == 0) return;
        var keys = _keys.ToArray();
        foreach (var key in keys)
        {
            key.Band.StopAnimation("RightInset");
            key.Band.RightInset = key.Wide;
            key.Lit.StopAnimation("Opacity");
            key.Lit.Opacity = 1;
            Motion.Slide(key.Band, "RightInset", 0, 130);
            Motion.Slide(key.All, "Translation.Y", 2, 60);
            await Motion.Wait(130);
            if (gone()) break;
        }
        Motion.After(gone() ? 1 : 240, () =>
        {
            foreach (var key in keys)
            {
                Motion.Slide(key.Lit, "Opacity", 0, 320);
                Motion.Slide(key.All, "Translation.Y", 0, 220);
            }
        });
    }

    readonly bool[] _held = new bool[3];

    /// <summary>本当に押しているキー（CTRL・ALT・T の順）を、白く埋める。</summary>
    public void Hold(bool ctrl, bool alt, bool t)
    {
        foreach (var (down, i) in new[] { ctrl, alt, t }.Select((d, i) => (d, i)))
        {
            if (_held[i] == down) continue;
            _held[i] = down;
            if (i >= _keys.Count) continue;
            var (key, ms) = (_keys[i], down ? 50 : 200);
            Motion.Slide(key.Plate, "Opacity", down ? 1 : 0, ms);
            Motion.Slide(key.Down, "Opacity", down ? 1 : 0, ms);
            Motion.Slide(key.Up, "Opacity", down ? 0 : 1, ms);
            Motion.Slide(key.All, "Translation.Y", down ? 2 : 0, ms);
        }
    }

    public void Name(string name) => AutomationProperties.SetName(this, name);
}
