using System.Runtime.CompilerServices;
using Microsoft.UI.Input;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Controls.Primitives;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml.Media.Animation;
using Microsoft.UI.Xaml.Shapes;
using Windows.Foundation;
using Path = Microsoft.UI.Xaml.Shapes.Path;

namespace Kasane.Panel.Services;

public static class RowLink
{
    sealed class Parts(Canvas rest, Path still, Canvas layer, Border glow, Path trace, Path back, Rectangle start,
        Rectangle end, Path cap)
    {
        /// <summary>普段の灰色の線（"rest" のときだけ）。乗せたときの線の下に置く。</summary>
        public readonly Canvas Rest = rest;
        public readonly Path Still = still;
        public readonly Canvas Layer = layer;
        public readonly Border Glow = glow;
        /// <summary>字の側から伸ばす線と、操作の側から伸ばす線（同じ道筋を逆に。両端から伸ばすときは両方）。</summary>
        public readonly Path Trace = trace;
        public readonly Path Back = back;
        public readonly Rectangle Start = start;
        public readonly Rectangle End = end;
        /// <summary>帯（スライダー）の手前の「[」。帯へ引くときだけ。出し方は終わりの印と同じ。</summary>
        public readonly Path Cap = cap;
        public Storyboard? Draw;
        /// <summary>乗せてから出すまでの待ち（待ちが 0 でなければ）と、待っている間のマウスの場所。</summary>
        public Microsoft.UI.Dispatching.DispatcherQueueTimer? Wait;
        public Point Pointer;
    }

    static readonly ConditionalWeakTable<Grid, Parts> Rows = new();

    /// <summary>乗せたときの見せ方（設定を毎回ファイルから読まないように、変わったときだけ読む）。</summary>
    static string _mode = Prefs.RowHover;

    static bool _marks = Prefs.RowLineMarks;
    static string _from = Prefs.RowLineFrom;
    static int _delay = Prefs.RowLineDelay;
    static bool _all = Prefs.RowLineAll;
    static string _bar = Prefs.RowLineBar;
    static int _barGap = Prefs.RowLineBarGap;

    static RowLink() => Prefs.Changed += () =>
    {
        var (mode, all, bar, barGap) = (_mode, _all, _bar, _barGap);
        _mode = Prefs.RowHover;
        _marks = Prefs.RowLineMarks;
        _from = Prefs.RowLineFrom;
        _delay = Prefs.RowLineDelay;
        _all = Prefs.RowLineAll;
        _bar = Prefs.RowLineBar;
        _barGap = Prefs.RowLineBarGap;
        if ((mode == "rest") != (_mode == "rest") || all != _all || bar != _bar || barGap != _barGap)
            foreach (var (row, _) in Rows) Refresh(row);
    };

    static bool Lines => _mode is "line" or "rest" or "both";

    /// <summary>字と操作の間がこれより狭ければ、線を引かない（DIP）。</summary>
    const double MinGap = 40;
    /// <summary>字の終わりと線の始まりの間、線の終わりと操作の間（DIP）。</summary>
    const double FromGap = 6, ToGap = 3;
    /// <summary>折れるときの、折れ目から操作までの長さ（DIP）。</summary>
    const double Bend = 14;
    /// <summary>両端の印の一辺（画面の画素）。</summary>
    const double Mark = 3;
    /// <summary>帯（スライダー）の手前の「[」の縦の半分と腕の長さ（DIP）。帯との間は設定（_barGap）。</summary>
    const double CapHalf = 5, CapArm = 3;
    const int DrawMs = 300;

    public static void Attach(Grid row)
    {
        if (Rows.TryGetValue(row, out _)) return;
        var glow = new Border { Opacity = 0, IsHitTestVisible = false, Background = Look.Brush("RowGlowBrush") };
        var layer = new Canvas { IsHitTestVisible = false, Opacity = 0 };
        var rest = new Canvas { IsHitTestVisible = false };
        var still = new Path { StrokeLineJoin = PenLineJoin.Miter };
        rest.Children.Add(still);
        foreach (var e in new FrameworkElement[] { glow, rest, layer })
        {
            Grid.SetRowSpan(e, 99);
            Grid.SetColumnSpan(e, 99);
        }
        var trace = new Path { StrokeLineJoin = PenLineJoin.Miter };
        var back = new Path { StrokeLineJoin = PenLineJoin.Miter };
        var start = new Rectangle { Opacity = 0 };
        var end = new Rectangle { Opacity = 0 };
        var cap = new Path { Opacity = 0, StrokeLineJoin = PenLineJoin.Miter };
        layer.Children.Add(cap);
        layer.Children.Add(trace);
        layer.Children.Add(back);
        layer.Children.Add(start);
        layer.Children.Add(end);
        row.Children.Insert(0, layer);
        row.Children.Insert(0, rest);
        row.Children.Insert(0, glow);
        var parts = new Parts(rest, still, layer, glow, trace, back, start, end, cap);
        Rows.Add(row, parts);
        // 普段の線は、行の大きさが変わったら引き直す（中の配置が決まってから）
        row.SizeChanged += (_, _) => Refresh(row);
        row.PointerEntered += (_, e) =>
        {
            if (e.Pointer.PointerDeviceType == PointerDeviceType.Touch) return;
            parts.Pointer = e.GetCurrentPoint(row).Position;
            if (_delay <= 0)
            {
                Enter(row, parts, parts.Pointer);
                return;
            }
            if (parts.Wait is null)
            {
                parts.Wait = row.DispatcherQueue.CreateTimer();
                parts.Wait.IsRepeating = false;
                parts.Wait.Tick += (_, _) => Enter(row, parts, parts.Pointer);
            }
            parts.Wait.Interval = TimeSpan.FromMilliseconds(_delay);
            parts.Wait.Start();
        };
        // 待っている間は、マウスの場所を追う（近い端から伸ばすときのため）
        row.PointerMoved += (_, e) =>
        {
            if (parts.Wait?.IsRunning == true) parts.Pointer = e.GetCurrentPoint(row).Position;
        };
        row.PointerExited += (_, _) => Leave(parts);
        row.PointerCanceled += (_, _) => Leave(parts);
        row.PointerCaptureLost += (_, _) => Leave(parts);
    }

    /// <summary>確かめる用（--hover-text）: その部品を含む行に、マウスを乗せたときと同じ見せ方をする。</summary>
    public static bool Preview(FrameworkElement inside)
    {
        for (DependencyObject? node = inside; node is not null; node = VisualTreeHelper.GetParent(node))
        {
            if (node is Grid row && Rows.TryGetValue(row, out var parts))
            {
                Enter(row, parts, null);
                return true;
            }
        }
        return false;
    }

    /// <param name="pointer">乗せた所（行の左上からの座標）。マウスに近い端から伸ばすときに使う。</param>
    static void Enter(Grid row, Parts parts, Point? pointer)
    {
        if (_mode is "glow" or "both")
        {
            // 行の余白と角は、形を変えると変わるので、照らすたびに合わせる
            var p = row.Padding;
            parts.Glow.Margin = new Thickness(-p.Left, -p.Top, -p.Right, -p.Bottom);
            parts.Glow.CornerRadius = row.CornerRadius;
            Fade.To(parts.Glow, 1, 160);
        }
        if (!Lines) return;
        // 前に描いた線は、止めると隠れた状態（下の値）に戻る
        parts.Draw?.Stop();
        if (Place(row, parts) is not var (points, length, px)) return;
        Fade.To(parts.Layer, 1, 0);
        var draw = new Storyboard();
        // 線の太さを単位にして、見える長さを 0 から visible まで伸ばす（Place の注を参照）
        void Grow(Path path, double visible)
        {
            var grow = new DoubleAnimation
            {
                From = length / px,
                To = (length - visible) / px,
                Duration = TimeSpan.FromMilliseconds(DrawMs),
                EasingFunction = new CubicEase { EasingMode = EasingMode.EaseOut },
                EnableDependentAnimation = true,
            };
            Storyboard.SetTarget(grow, path);
            Storyboard.SetTargetProperty(grow, "StrokeDashOffset");
            draw.Children.Add(grow);
        }
        void Show(UIElement mark, int at)
        {
            var show = new DoubleAnimation
            {
                From = 0,
                To = 1,
                BeginTime = TimeSpan.FromMilliseconds(at),
                Duration = TimeSpan.FromMilliseconds(at == 0 ? 60 : 80),
            };
            Storyboard.SetTarget(show, mark);
            Storyboard.SetTargetProperty(show, "Opacity");
            draw.Children.Add(show);
        }
        var (first, last) = (points[0], points[^1]);
        if (_from == "fade")
        {
            // 引かずに、線全体と両端の印が一緒にうっすら浮かぶ（線の濃さは、ほかの形では動かさない）
            parts.Trace.StrokeDashOffset = 0;
            var rise = new DoubleAnimation
            {
                From = 0,
                To = 1,
                Duration = TimeSpan.FromMilliseconds(DrawMs),
                EasingFunction = new CubicEase { EasingMode = EasingMode.EaseOut },
            };
            Storyboard.SetTarget(rise, parts.Trace);
            Storyboard.SetTargetProperty(rise, "Opacity");
            draw.Children.Add(rise);
            foreach (var mark in new UIElement[] { parts.Start, parts.End, parts.Cap })
            {
                var show = new DoubleAnimation { From = 0, To = 1, Duration = TimeSpan.FromMilliseconds(DrawMs) };
                Storyboard.SetTarget(show, mark);
                Storyboard.SetTargetProperty(show, "Opacity");
                draw.Children.Add(show);
            }
        }
        else if (_from == "both" || (_from == "near" && pointer is null))
        {
            // 両端から同時に伸ばし、真ん中（画素の境）で出会う。重ならないので、出会う所が濃くならない
            var half = Snap(row, length / 2);
            Grow(parts.Trace, half);
            Grow(parts.Back, length - half);
            Show(parts.Start, 0);
            Show(parts.End, 0);
            Show(parts.Cap, 0);
        }
        else if (_from == "near" && Distance(pointer!.Value, last) < Distance(pointer.Value, first))
        {
            Grow(parts.Back, length);
            Show(parts.End, 0);
            Show(parts.Cap, 0);
            Show(parts.Start, DrawMs - 60);
        }
        else
        {
            Grow(parts.Trace, length);
            Show(parts.Start, 0);
            Show(parts.End, DrawMs - 60);
            Show(parts.Cap, DrawMs - 60);
        }
        parts.Draw = draw;
        draw.Begin();
    }

    static double Distance(Point a, Point b) => Math.Sqrt((a.X - b.X) * (a.X - b.X) + (a.Y - b.Y) * (a.Y - b.Y));

    static void Leave(Parts parts)
    {
        parts.Wait?.Stop();
        Fade.To(parts.Layer, 0, 200);
        Fade.To(parts.Glow, 0, 280);
    }

    /// <summary>
    /// 普段の灰色の線を引き直す（"rest" のときだけ。ほかのときは消す）。配置が決まってから、手すきのときに。
    /// 行の中の形を変えたとき（大きさが同じでも）にも呼ぶ。
    /// </summary>
    public static void Refresh(Grid row)
    {
        if (!Rows.TryGetValue(row, out var parts)) return;
        if (_mode != "rest")
        {
            parts.Rest.Visibility = Visibility.Collapsed;
            return;
        }
        row.DispatcherQueue.TryEnqueue(Microsoft.UI.Dispatching.DispatcherQueuePriority.Low, () =>
        {
            if (_mode != "rest" || row.ActualWidth <= 0) return;
            if (Route(row, out var points, out var px, out var cap) is not { } figure)
            {
                parts.Rest.Visibility = Visibility.Collapsed;
                return;
            }
            Spread(row, parts.Rest);
            parts.Still.Data = new PathGeometry { Figures = { figure } };
            if (cap is not null) ((PathGeometry)parts.Still.Data).Figures.Add(cap);
            parts.Still.Stroke = Look.Brush("RowRestBrush");
            parts.Still.StrokeThickness = px;
            parts.Rest.Visibility = Visibility.Visible;
        });
    }

    /// <summary>層は行の縁と余白の内側に置かれるので、その分だけ外へ広げる（層の座標 = 行の左上からの座標）。</summary>
    static void Spread(Grid row, FrameworkElement layer)
    {
        var p = row.Padding;
        var b = row.BorderThickness;
        layer.Margin = new Thickness(-p.Left - b.Left, -p.Top - b.Top, -p.Right - b.Right, -p.Bottom - b.Bottom);
    }

    /// <summary>
    /// 乗せたときの線の形と両端の印を決める。引く所が無ければ null。length は線の長さ（DIP）、px は画面の 1 画素（DIP）。
    /// 線は破線の模様で隠しておく: 模様は「線の長さだけ描き、同じだけ空ける」で、ずらし（StrokeDashOffset、線の太さが
    /// 単位）が o のとき、始まりから length - o だけ見える。o = length で隠れ、o = 0 で全部見える。
    /// Back は同じ道筋を逆向きにたどる（操作の側から伸ばす）。
    /// </summary>
    static (List<Point> Points, double Length, double Px)? Place(Grid row, Parts parts)
    {
        if (Route(row, out var points, out var px, out var cap) is not { } figure) return null;
        Spread(row, parts.Layer);
        var length = 0.0;
        for (var i = 1; i < points.Count; i++)
            length += Math.Abs(points[i].X - points[i - 1].X) + Math.Abs(points[i].Y - points[i - 1].Y);
        var brush = Look.Brush("RowLinkBrush");
        var reversed = new PathFigure { StartPoint = points[^1], IsClosed = false, IsFilled = false };
        for (var i = points.Count - 2; i >= 0; i--) reversed.Segments.Add(new LineSegment { Point = points[i] });
        foreach (var (path, shape) in new[] { (parts.Trace, figure), (parts.Back, reversed) })
        {
            path.Data = new PathGeometry { Figures = { shape } };
            path.Stroke = brush;
            path.StrokeThickness = px;
            // 少し長めの模様（端の丸めで、最後の 1 画素が欠けないように）
            path.StrokeDashArray = [length / px + 0.01, length / px + 0.01];
            path.StrokeDashOffset = length / px + 0.01;
        }
        // 帯の手前の「[」（あれば、終わりの印の代わり）
        parts.Cap.Visibility = cap is null ? Visibility.Collapsed : Visibility.Visible;
        if (cap is not null)
        {
            parts.Cap.Data = new PathGeometry { Figures = { cap } };
            parts.Cap.Stroke = brush;
            parts.Cap.StrokeThickness = px;
        }
        // 両端の小さな四角い印（画素の格子にそろえる）
        var side = Mark * px;
        var (s, t) = (points[0], points[^1]);
        foreach (var (mark, x, y) in new[] { (parts.Start, s.X, s.Y), (parts.End, t.X - side, t.Y) })
        {
            mark.Visibility = _marks && (mark == parts.Start || cap is null) ? Visibility.Visible : Visibility.Collapsed;
            mark.Width = mark.Height = side;
            mark.Fill = brush;
            Canvas.SetLeft(mark, Snap(row, x));
            Canvas.SetTop(mark, Snap(row, y - side / 2));
        }
        return (points, length, px);
    }

    static double Snap(FrameworkElement e, double v)
    {
        var scale = e.XamlRoot?.RasterizationScale ?? 1;
        return Math.Round(v * scale) / scale;
    }

    /// <summary>
    /// 線の道筋（行の左上からの座標）。字の塊の右の辺の中ほど → 字から十分離れた操作の左の辺の中ほど。高さが違えば、
    /// 操作の手前で直角に折れる。引く所が無ければ null。px は画面の 1 画素の長さ（DIP）。
    /// 操作が帯（スライダー）なら、帯の線と続いて見えないよう、手前で空けるか「[」で止める（cap がその形）。
    /// </summary>
    static PathFigure? Route(Grid row, out List<Point> points, out double px, out PathFigure? cap)
    {
        points = [];
        px = 1;
        cap = null;
        var labels = new List<Rect>();
        var controls = new List<Rect>();
        var bars = new List<Rect>();
        Collect(row, row, labels, controls, bars);
        if (labels.Count == 0 || controls.Count == 0 || (controls.Count < 2 && !_all)) return null;
        // 字の塊は、いちばん左の操作より左で終わる字だけ。操作の横の値の字（帯の右の「80%」など）は入れない（2026-12-10、
        // 値の字が右端にあるので、帯への線が出なかった）
        var firstControl = controls.Min(c => c.Left);
        labels.RemoveAll(r => r.Right > firstControl + 2);
        if (labels.Count == 0) return null;
        var textRight = labels.Max(r => r.Right);
        // 字より右にある操作のうち、いちばん近いもの。それが字のすぐ横なら引かない（その先の操作へ引くと、間の操作の上を
        // 横切る。2026-12-10、狭い窓で選択欄の上を通って「既定」へ引いていた）
        var target = controls.Where(c => c.Left >= textRight - 2).OrderBy(c => c.Left).FirstOrDefault();
        if (target.Width <= 0 || target.Left - textRight < MinGap) return null;

        // 画面の 1 画素の太さで、画素の真ん中を通す（にじまない）。行の左上は、配置で画素にそろっている
        var scale = row.XamlRoot?.RasterizationScale ?? 1;
        px = 1 / scale;
        double Mid(double v) => (Math.Floor(v * scale) + 0.5) / scale;
        double Edge(double v) => Math.Round(v * scale) / scale;

        // 字の塊（見出しと説明）の右の辺の中ほど → 操作の左の辺の中ほど
        var sx = Edge(textRight + FromGap);
        var sy = Mid((labels.Min(r => r.Top) + labels.Max(r => r.Bottom)) / 2);
        var bar = bars.Contains(target) ? _bar : "touch";
        var tx = Edge(target.Left - (bar == "touch" ? ToGap : _barGap + CapArm + 1));
        var ty = Mid(target.Top + target.Height / 2);
        if (bar is "bracket" or "tick")
        {
            // 縦の棒は画素の真ん中、線はその画素の左の縁で止める（重ねない）。腕の先・棒の端は画素の縁まで（端が欠けない）。
            // 腕の先（「|」なら棒。画素の右の縁）が、帯の端から _barGap 手前に来るように
            var arm = bar == "bracket" ? Math.Round(CapArm * scale) / scale : 0;
            var bx = Mid(target.Left - _barGap - arm - px / 2);
            tx = bx - px / 2;
            var half = Math.Round(CapHalf * scale) / scale;
            if (bar == "bracket")
            {
                var tip = bx + arm + px / 2;
                cap = new PathFigure { StartPoint = new Point(tip, ty - half), IsClosed = false, IsFilled = false };
                cap.Segments.Add(new LineSegment { Point = new Point(bx, ty - half) });
                cap.Segments.Add(new LineSegment { Point = new Point(bx, ty + half) });
                cap.Segments.Add(new LineSegment { Point = new Point(tip, ty + half) });
            }
            else
            {
                cap = new PathFigure { StartPoint = new Point(bx, ty - half - px / 2), IsClosed = false, IsFilled = false };
                cap.Segments.Add(new LineSegment { Point = new Point(bx, ty + half + px / 2) });
            }
        }
        if (Math.Abs(ty - sy) < 2.5) sy = ty; // 1、2 画素の違いなら、まっすぐにする
        points.Add(new Point(sx, sy));
        if (sy != ty)
        {
            // 操作の手前で直角に折れる
            var bx = Mid(Math.Max(sx + 8, tx - Bend));
            points.Add(new Point(bx, sy));
            points.Add(new Point(bx, ty));
        }
        points.Add(new Point(tx, ty));
        var figure = new PathFigure { StartPoint = points[0], IsClosed = false, IsFilled = false };
        foreach (var point in points.Skip(1)) figure.Segments.Add(new LineSegment { Point = point });
        return figure;
    }

    /// <summary>行の中の字（操作の外の TextBlock、字の幅）と操作（Control）の場所を、行の左上からの座標で集める。</summary>
    static void Collect(DependencyObject node, Grid row, List<Rect> labels, List<Rect> controls, List<Rect> bars)
    {
        for (var i = 0; i < VisualTreeHelper.GetChildrenCount(node); i++)
        {
            if (VisualTreeHelper.GetChild(node, i) is not FrameworkElement child) continue;
            if (child.Visibility != Visibility.Visible || child.ActualWidth <= 0 || child is Canvas) continue;
            var at = child.TransformToVisual(row).TransformPoint(new Point(0, 0));
            switch (child)
            {
                case TextBlock text when !string.IsNullOrEmpty(text.Text):
                    // 字の幅（欄の幅ではなく）。折り返す字は、欄いっぱいになる
                    var width = Math.Min(text.DesiredSize.Width, text.ActualWidth);
                    labels.Add(new Rect(at.X, at.Y, width, text.ActualHeight));
                    break;
                case Controls.RowMark mark: // 見出しの右の目印は、字の続き（線が重ならないように）
                    labels.Add(new Rect(at.X, at.Y, mark.ActualWidth, mark.ActualHeight));
                    break;
                case Slider slider:
                    var rect = new Rect(at.X, at.Y, slider.ActualWidth, slider.ActualHeight);
                    controls.Add(rect);
                    bars.Add(rect);
                    break;
                case Control control when control is not ContentControl { Content: Microsoft.UI.Xaml.Controls.Panel } || control is ButtonBase:
                    controls.Add(new Rect(at.X, at.Y, control.ActualWidth, control.ActualHeight));
                    break;
                default:
                    Collect(child, row, labels, controls, bars);
                    break;
            }
        }
    }
}
