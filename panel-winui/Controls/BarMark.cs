using Microsoft.UI.Composition;
using Microsoft.UI.Input;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Hosting;
using Microsoft.UI.Xaml.Markup;

namespace Kasane.Panel.Controls;

/// <summary>題名の帯に、動いているかの印（Badge）と並べて置く、点でかいた押せる印。ふだんは控えめで、指すと明るくなる。言葉は、指したときに出す（Pop）。</summary>
public sealed partial class BarMark : Button
{
    const double Pitch = 2.4;

    /// <summary>左に項目が並ぶ、前のパネル。</summary>
    public static readonly string[] Panel = ["+++++++++++", "+##+      +", "+  + #### +", "+##+      +", "+  + ##   +", "+##+      +", "+++++++++++"];
    /// <summary>つまみを動かす調整。</summary>
    public static readonly string[] Dials = ["  ##       ", "++##+++++++", "  ##       ", "           ", "       ##  ", "+++++++##++", "       ##  "];

    readonly Visual _seen;
    bool _near, _keyed;

    public event Action<bool>? Near;
    public bool IsNear => _near;

    public BarMark(string[] form, string name)
    {
        var made = Sign.Dotted(form, Pitch, Neo.Ink);
        (MinWidth, MinHeight, Padding, BorderThickness) = (0, 0, new Thickness(0), new Thickness(0));
        (Width, Height) = (made.Wide + 18, NeoWindow.BarHeight);
        (UseSystemFocusVisuals, FocusVisualMargin) = (true, new Thickness(3));
        Template = (ControlTemplate)XamlReader.Load("<ControlTemplate xmlns='http://schemas.microsoft.com/winfx/2006/xaml/presentation' TargetType='Button'><Grid Background='#01000000'><ContentPresenter HorizontalAlignment='Center' VerticalAlignment='Center' /></Grid></ControlTemplate>");
        ProtectedCursor = InputSystemCursor.Create(InputSystemCursorShape.Hand);
        Content = new Canvas { Width = made.Wide, Height = made.Tall, Children = { made.Picture } };
        AutomationProperties.SetName(this, name);
        _seen = ElementCompositionPreview.GetElementVisual(made.Picture);
        _seen.Opacity = 0.62f;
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
        Motion.Slide(_seen, "Opacity", near ? 1 : 0.62f, near ? 110 : 260);
        Near?.Invoke(near);
    }
}
