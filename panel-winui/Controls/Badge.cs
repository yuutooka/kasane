using Kasane.Panel.Services;
using Microsoft.UI.Composition;
using Microsoft.UI.Input;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Hosting;
using Microsoft.UI.Xaml.Markup;

namespace Kasane.Panel.Controls;

/// <summary>
/// 題名の横に置く、翻訳が動いているかの印。訳している窓の数だけ、字の詰まった小さな窓が並ぶ。訳す窓を待っている間は空の枠、止まっている間は薄い点の枠、使えないときは !。
/// 新しい文を訳すたびに、窓の中の行を光が 1 度渡る。言葉は、指したときに出す（Pop）。
/// </summary>
public sealed partial class Badge : Button
{
    public enum Kinds { Off, Idle, Wait, Work, Trouble }

    const double Pitch = 2.4;
    readonly Canvas _room = new();
    readonly List<Rows> _rows = [];
    (Kinds, int)? _now;
    bool _near, _keyed;

    public event Action<bool>? Near;
    public bool IsNear => _near;

    public Badge()
    {
        (MinWidth, MinHeight, Padding, BorderThickness, Height) = (0, 0, new Thickness(0), new Thickness(0), 40);
        (UseSystemFocusVisuals, FocusVisualMargin) = (true, new Thickness(3));
        (HorizontalAlignment, VerticalAlignment, Visibility) = (HorizontalAlignment.Left, VerticalAlignment.Center, Visibility.Collapsed);
        Template = (ControlTemplate)XamlReader.Load("<ControlTemplate xmlns='http://schemas.microsoft.com/winfx/2006/xaml/presentation' TargetType='Button'><Grid Background='#01000000'><ContentPresenter HorizontalAlignment='Center' VerticalAlignment='Center' /></Grid></ControlTemplate>");
        ProtectedCursor = InputSystemCursor.Create(InputSystemCursorShape.Hand);
        Content = _room;
        PointerEntered += (_, _) => Point(true);
        PointerExited += (_, _) => Point(false);
        PointerCanceled += (_, _) => Point(false);
        GotFocus += (_, _) => { if (_keyed = FocusState == FocusState.Keyboard) Point(true); };
        LostFocus += (_, _) => { if (_keyed) Point(false); };
        Set(Kinds.Off, 0);
    }

    public void Point(bool near)
    {
        if (_near == near) return;
        _near = near;
        Near?.Invoke(near);
    }

    public void Set(Kinds kind, int count)
    {
        if (_now == (kind, count)) return;
        _now = (kind, count);
        _room.Children.Clear();
        _rows.Clear();
        var x = 0.0;
        for (var i = 0; i < (kind == Kinds.Work ? Math.Clamp(count, 1, 3) : 1); i++)
        {
            var one = kind == Kinds.Trouble ? null : new Rows(kind == Kinds.Work ? Sign.Pane : kind == Kinds.Off ? Sign.PaneOff : Sign.PaneIdle, Pitch, kind == Kinds.Work);
            var picture = one?.Picture ?? Sign.Spell("!", Pitch, 40, Neo.Ink).Picture;
            if (one is not null) _rows.Add(one);
            Canvas.SetLeft(picture, x);
            _room.Children.Add(picture);
            (x, _room.Height) = (x + picture.Width + Pitch * 2, picture.Height);
        }
        _room.Width = x - Pitch * 2;
        Width = Math.Max(44, _room.Width + 20);
    }

    /// <summary>新しい文を訳した。</summary>
    public void Beat()
    {
        foreach (var one in _rows) one.Beat();
    }

    public void Name(string name) => AutomationProperties.SetName(this, name);

    /// <summary>小さな窓の絵。中の行を、光が左から右へ渡る。</summary>
    internal sealed class Rows
    {
        readonly InsetClip _band = Tilt.Compositor.CreateInsetClip();
        readonly Visual _lit;
        readonly float _wide;

        public FrameworkElement Picture { get; }
        public IReadOnlyList<Windows.Foundation.Point> Dots { get; }

        /// <summary>lit なら、中の行を渡る光を持つ。</summary>
        public Rows(string[] form, double pitch, bool lit)
        {
            var (made, over) = (Sign.Dotted(form, pitch, Neo.Ink), Sign.Dotted(form, pitch, Neo.Ink));
            foreach (var one in over.Lit) one.Opacity = 1;
            var all = new Canvas { Width = made.Wide, Height = made.Tall, Children = { made.Picture } };
            if (lit) all.Children.Add(over.Picture);
            (Picture, Dots, _wide) = (all, made.Dots, (float)made.Wide);
            _lit = ElementCompositionPreview.GetElementVisual(over.Picture);
            (_lit.Clip, _lit.Opacity) = (_band, 0);
        }

        public void Beat()
        {
            if (!Motion.On) return;
            foreach (var name in new[] { "LeftInset", "RightInset" }) _band.StopAnimation(name);
            (_band.LeftInset, _band.RightInset) = (0, _wide);
            _lit.StopAnimation("Opacity");
            _lit.Opacity = 1;
            Motion.Slide(_band, "RightInset", 0, 420);
            Motion.Slide(_band, "LeftInset", _wide, 620, 300);
        }
    }
}
