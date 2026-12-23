using System.Numerics;
using Kasane.Panel.Services;
using Microsoft.UI.Composition;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Hosting;
using Microsoft.UI.Xaml.Media;
using Windows.Foundation;

namespace Kasane.Panel.Controls;

/// <summary>
/// 面に刷る名前と、いまの値。触れる・選ぶと、黒い字の白い面が左から入れ替わる（起動の帯と同じ返り方で、白は「いま効いている・開いている」）。
/// 寝かせた面では縦が縮んで見えるので、道路の字と同じく縦に伸ばして刷り、大きく描いてから縮める（傾けても字の縁がざらつかない）。
/// </summary>
public sealed partial class Plate : Canvas
{
    /// <summary>試作の窓の書体。かなの幅を詰めていない物（入っていない PC では後ろの書体）。</summary>
    public static readonly FontFamily Face = new("Noto Sans JP, BIZ UDPGothic, Yu Gothic UI");

    sealed record Side(Canvas Sheet, TextBlock Name, TextBlock Note);

    readonly Side _rest, _lit;
    readonly InsetClip _clip;
    readonly float _tall, _fine;
    double _pad = 28, _name = 28, _note = 13;
    bool _row, _right, _on;

    public Plate(float tall = 1, float fine = 1)
    {
        (_tall, _fine) = (tall, fine);
        IsHitTestVisible = false;
        _rest = Make(null, Neo.Ink, Neo.Sub);
        _lit = Make(Neo.Ink, Neo.Black, Neo.Black);
        Children.Add(_rest.Sheet);
        Children.Add(_lit.Sheet);
        _clip = Tilt.Compositor.CreateInsetClip();
        _clip.RightInset = 8000;
        ElementCompositionPreview.GetElementVisual(_lit.Sheet).Clip = _clip;
    }

    Side Make(Brush? ground, Brush name, Brush note)
    {
        TextBlock Text(Brush ink, FontFamily face, Windows.UI.Text.FontWeight weight) => new()
        {
            Foreground = ink, FontFamily = face, FontWeight = weight, LineStackingStrategy = LineStackingStrategy.BlockLineHeight,
            RenderTransform = new ScaleTransform { ScaleX = 1 / _fine, ScaleY = _tall / _fine },
        };
        var side = new Side(new Canvas { Background = ground }, Text(name, Neo.Word, Microsoft.UI.Text.FontWeights.Normal), Text(note, Face, Microsoft.UI.Text.FontWeights.Medium));
        side.Sheet.Children.Add(side.Name);
        side.Sheet.Children.Add(side.Note);
        return side;
    }

    public bool On => _on;

    /// <summary>名前と値。変わった字は、記号から順に決まる。</summary>
    public void Say(string name, string note)
    {
        if (_lit.Name.Text == name && _lit.Note.Text == note) return;
        (_lit.Name.Text, _lit.Note.Text) = (name, note);
        Cipher.To(_rest.Name, name);
        Cipher.To(_rest.Note, note);
        Arrange();
    }

    /// <summary>もう一度、記号から字が決まるところを見せる（場面が変わったとき）。</summary>
    public void Play(int delay = 0)
    {
        Cipher.To(_rest.Name, _lit.Name.Text, again: true, delay: delay);
        Cipher.To(_rest.Note, _lit.Note.Text, again: true, delay: delay);
    }

    /// <summary>面の大きさ・余白・字の大きさ。row は名前と値を 1 行に並べる、right は右の縁にそろえる。</summary>
    public void Lay(double width, double height, double pad, double name, double note, bool row, bool right)
    {
        (Width, Height) = (width, height);
        (_pad, _name, _note, _row, _right) = (pad, name, note, row, right);
        foreach (var side in new[] { _rest, _lit })
        {
            (side.Sheet.Width, side.Sheet.Height) = (width, height);
            (side.Name.FontSize, side.Name.LineHeight) = (name * _fine, name * _fine * 1.2);
            (side.Note.FontSize, side.Note.LineHeight) = (note * _fine, note * _fine * 1.3);
        }
        Arrange();
    }

    /// <summary>字のある所の左の端と右の端（面の中）。</summary>
    public (double Left, double Right) Ink { get; private set; }

    void Arrange()
    {
        if (double.IsNaN(Width)) return;
        var all = new Size(double.PositiveInfinity, double.PositiveInfinity);
        // 記号から決まる途中の字は幅が違うので、終わりの字（白い面の側）で測って、両方を同じ所に置く
        _lit.Name.Measure(all);
        _lit.Note.Measure(all);
        var (name, note) = (_lit.Name.DesiredSize.Width / _fine, _lit.Note.Text.Length == 0 ? 0 : _lit.Note.DesiredSize.Width / _fine);
        var (high, low) = (_name * 1.2 * _tall, note == 0 ? 0 : _note * 1.3 * _tall);
        var between = note == 0 ? 0 : _row ? _name * 0.5 : _note * 0.12 * _tall;
        double Start(double wide) => _right ? Width - _pad - wide : _pad;
        var across = _row ? name + between + note : Math.Max(name, note);
        var left = Start(across);
        var top = (Height - (_row ? high : high + between + low)) / 2;
        foreach (var side in new[] { _rest, _lit })
        {
            SetLeft(side.Name, _row ? left : Start(name));
            SetTop(side.Name, top);
            SetLeft(side.Note, _row ? left + name + between : Start(note));
            SetTop(side.Note, _row ? top + (_lit.Name.BaselineOffset - _lit.Note.BaselineOffset) * _tall / _fine : top + high + between);
        }
        Ink = (left, left + across);
    }

    /// <summary>白い面の幅を、字の幅に合わせる（右に pad だけ余らせる）。</summary>
    public void Fit(double pad) => _lit.Sheet.Width = Math.Ceiling(Ink.Right + pad);

    /// <summary>白い面にする・戻す。</summary>
    public void Light(bool on, bool animate = true, double ms = 170, double delay = 0)
    {
        if (_on == on) return;
        _on = on;
        // 見えている所だけを渡るように、字の少し左から始める
        var span = (float)Math.Max(1, _lit.Sheet.Width);
        Motion.Slide(_clip, "RightInset", on ? 0 : span + 1, animate ? ms : 1, animate ? delay : 0);
    }

    /// <summary>白い面を、いったん幅ぴったりに畳んでおく（大きさが決まったとき）。</summary>
    public void Rest()
    {
        _clip.StopAnimation("RightInset");
        _clip.RightInset = _on ? 0 : (float)Math.Max(1, _lit.Sheet.Width) + 1;
    }
}
