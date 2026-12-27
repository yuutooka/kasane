using Kasane.Panel.Services;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;
using Microsoft.UI.Xaml.Markup;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml.Media.Animation;
using Path = Microsoft.UI.Xaml.Shapes.Path;

namespace Kasane.Panel.Controls;

/// <summary>
/// 見出しの右の小さな目印（2026-12-24、ユーザーが形を決めた）: 緑の新芽 = 新しい項目、黄色の ⇋ = ここから移す予定の項目。
/// 左の並びのアイコンと同じ 16px・同じ線の太さで、指すかキーで移ると、言葉が出る。はじめて出たときに芽が 1 度だけ伸び、
/// 指すと、葉が 1 度揺れる・矢印が左右へ 1 度動く。Windows の「アニメーション効果」が切なら動かない。
/// 新芽は、版が進むと枯れていく（2026-12-26、ユーザーが色と言葉を決めた）: 今の版は緑、ひとつ前は黄緑、二つ前は枯れ葉の色。
/// どの項目に付くかは、組み立てのときに決まる（Services/Fresh.cs）。
/// </summary>
public sealed partial class RowMark : UserControl
{
    string _kind = "", _tip = "", _item = "";
    int _age;
    Storyboard? _grow, _touch;

    public RowMark()
    {
        (Width, Height, IsTabStop, UseSystemFocusVisuals, VerticalAlignment) = (16, 16, true, true, VerticalAlignment.Center);
        FocusVisualMargin = new Thickness(-3);
        Loaded += (_, _) =>
        {
            if (Motion.On) _grow?.Begin();
            _grow = null; // 1 度だけ
        };
        PointerEntered += (_, _) => Touch();
        GotFocus += (_, _) => { if (FocusState == FocusState.Keyboard) Touch(); };
    }

    /// <summary>
    /// 新芽を手で置くとき、どの項目の物か（その頁の x:Name。囲みでもよい）。設定の行の外にある項目に使う。期限が過ぎれば、書いたままでも出ない。
    /// </summary>
    public string Item
    {
        get => _item;
        set
        {
            _item = value;
            Visibility = Visibility.Collapsed; // 頁に入ってから、新しい項目かを見る
            Loaded += (_, _) =>
            {
                if (_kind.Length > 0 || Fresh.Age(Fresh.Page(this) + "." + _item) is not { } age) return;
                (Age, Visibility) = (age, Visibility.Visible);
                if (Motion.On) _grow?.Begin();
            };
        }
    }

    /// <summary>何版前に増えた項目か（0 = 今の版）。入れると、その古さの新芽になる。</summary>
    public int Age
    {
        get => _age;
        set
        {
            (_age, _kind) = (value, "new");
            Told = Words[Math.Min(value, Words.Length - 1)];
            Draw();
        }
    }

    /// <summary>枯れるほど、少し透ける（行の地との差は 3:1 より下げない）。</summary>
    static readonly double[] Clear = [1, 0.88, 0.8];
    static readonly string[] Words = ["新しく追加", "最近追加", "ちょっと前に追加"];

    /// <summary>新しい項目に、新芽を付けない理由。組み立てのときの点検が読む（囲みに付けると、中の項目すべてに効く）。</summary>
    public static readonly DependencyProperty SkipProperty = DependencyProperty.RegisterAttached("Skip", typeof(string), typeof(RowMark), new PropertyMetadata(""));

    public static string GetSkip(DependencyObject e) => (string)e.GetValue(SkipProperty);
    public static void SetSkip(DependencyObject e, string value) => e.SetValue(SkipProperty, value);

    /// <summary>"new"（新芽）か "move"（⇋）。</summary>
    public string Kind
    {
        get => _kind;
        set
        {
            if (_kind == value) return;
            _kind = value;
            Draw();
        }
    }

    /// <summary>指したときに出す言葉。読み上げの名前にもなる。</summary>
    public string Told
    {
        get => _tip;
        set
        {
            _tip = value;
            Tip.Set(this, value);
            AutomationProperties.SetName(this, value);
        }
    }

    void Touch()
    {
        if (Motion.On) _touch?.Begin();
    }

    void Draw()
    {
        // 升は 14 × 14。座標は左上が (1, 1)
        var sheet = new Canvas { Width = 14, Height = 14 };
        var ink = new Canvas();
        Canvas.SetLeft(ink, -1);
        Canvas.SetTop(ink, -1);
        sheet.Children.Add(ink);
        (_grow, _touch) = (new Storyboard(), new Storyboard());
        if (_kind == "move")
        {
            var brush = Look.Brush("MarkMoveBrush");
            foreach (var (line, to) in new[] { ("M13.6 6.4H2.6L6 3", -2), ("M2.4 9.6H13.4L10 13", 2) })
            {
                var shift = new TranslateTransform();
                ink.Children.Add(Line(line, brush, shift));
                Play(_touch, shift, "X", 0, 420, (0, 0), (0.45, to), (1, 0));
            }
        }
        else
        {
            var brush = Look.Brush(_age switch { 0 => "MarkNewBrush", 1 => "MarkNew1Brush", _ => "MarkNew2Brush" });
            var stem = new ScaleTransform { CenterX = 8, CenterY = 14.2 };
            ink.Children.Add(Line("M8 14.2V8", brush, stem));
            ink.Children.Add(Line("M5.4 14.2H10.6", brush, null));
            if (_age == 0) Play(_grow, stem, "ScaleY", 0, 300, (0, 0), (1, 1)); // 伸びるのは新しい芽だけ
            foreach (var (shape, root, delay, turn) in new[]
            {
                ("M8 10.4C4.4 10.6 2 8.8 2 5.9 2 5.3 2.4 5 2.9 5 6.2 4.9 8 7 8 10.4Z", 10, 260, -11),
                ("M8 8C7.9 4.3 10 2 13.1 2 13.7 2 14 2.3 14 2.9 14 6 11.7 8.1 8 8Z", 8, 340, 10),
            })
            {
                var (open, sway) = (new ScaleTransform { CenterX = 8, CenterY = root }, new RotateTransform { CenterX = 8, CenterY = root });
                var leaf = new Canvas { RenderTransform = new TransformGroup { Children = { open, sway } } };
                var inside = Line(shape, brush, null);
                (inside.Fill, inside.Stroke, inside.Opacity) = (brush, null, 0.34);
                leaf.Children.Add(inside);
                leaf.Children.Add(Line(shape, brush, null));
                ink.Children.Add(leaf);
                foreach (var axis in _age == 0 ? new[] { "ScaleX", "ScaleY" } : []) Play(_grow, open, axis, delay, 400, (0, 0), (1, 1));
                Play(_touch, sway, "Angle", 0, 520, (0, 0), (0.3, turn), (0.65, turn > 0 ? -6 : 6), (1, 0));
            }
        }
        // 線の間を指しても、目印として受け取る
        Content = new Grid { Background = new SolidColorBrush(Microsoft.UI.Colors.Transparent), Children = { new Viewbox { Width = 16, Height = 16, Child = sheet, Opacity = Clear[Math.Min(_age, Clear.Length - 1)] } } };
    }

    static Path Line(string shape, Brush brush, Transform? moved) => new()
    {
        Data = (Geometry)XamlBindingHelper.ConvertValue(typeof(Geometry), shape), Stroke = brush, StrokeThickness = 1, RenderTransform = moved,
        StrokeStartLineCap = PenLineCap.Round, StrokeEndLineCap = PenLineCap.Round, StrokeLineJoin = PenLineJoin.Round,
    };

    static void Play(Storyboard board, DependencyObject target, string property, double delay, double ms, params (double At, double Value)[] keys)
    {
        var frames = new DoubleAnimationUsingKeyFrames();
        foreach (var (at, value) in keys)
            frames.KeyFrames.Add(new EasingDoubleKeyFrame { KeyTime = TimeSpan.FromMilliseconds(delay + ms * at), Value = value, EasingFunction = new CubicEase { EasingMode = EasingMode.EaseOut } });
        if (delay > 0) frames.KeyFrames.Insert(0, new DiscreteDoubleKeyFrame { KeyTime = TimeSpan.Zero, Value = keys[0].Value });
        Storyboard.SetTarget(frames, target);
        Storyboard.SetTargetProperty(frames, property);
        board.Children.Add(frames);
    }
}
