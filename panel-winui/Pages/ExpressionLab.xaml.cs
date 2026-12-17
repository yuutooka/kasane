using System;
using System.Collections.Generic;
using System.Numerics;
using Kasane.Panel.Services;
using Microsoft.UI;
using Microsoft.UI.Composition;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Hosting;
using Microsoft.UI.Xaml.Media;
using Windows.Foundation;
using Windows.UI;

namespace Kasane.Panel.Pages;

/// <summary>
/// C 案（舞台と操作台）の表現の試し: 奥行きのホバー・線の描画・光と影。設定は何も変えない。
/// 動きはすべて合成の明示のアニメーション（UIElement.StartAnimation と、合成の図形）。
/// </summary>
public sealed partial class ExpressionLab : UserControl
{
    readonly Compositor _compositor;
    ShapeVisual? _lines;
    readonly List<FrameworkElement> _cards = [];
    RadialGradientBrush? _spot;

    /// <summary>速さ（動きの長さをこれで割る）。選び肢は ×0.5・×1・×2・×4。</summary>
    float _speed = 1f;
    static readonly float[] Speeds = [0.5f, 1f, 2f, 4f];

    /// <summary>自動で繰り返すときの刻み（約 30 コマ/秒）と、始めてからの時間。</summary>
    readonly DispatcherTimer _auto = new() { Interval = TimeSpan.FromMilliseconds(33) };
    readonly System.Diagnostics.Stopwatch _clock = new();
    double _lastDraw, _lastLift;
    bool _lifted;

    /// <summary>線を描き終えるまで（×1、ms）: いちばん遅い線の待ち 300 + 2 × 140 と、引く長さ 600。</summary>
    const double LineCycle = 300 + 2 * 140 + 600;

    /// <summary>遠近の強さ（DIP。小さいほど強く見える）と、いちばん傾けたときの角度（度）。</summary>
    const float Depth = 600f;
    const float MaxTilt = 9f;

    public ExpressionLab()
    {
        InitializeComponent();
        _compositor = ElementCompositionPreview.GetElementVisual(this).Compositor;

        foreach (var (title, note) in new[]
                 {
                     ("表示のしかた", "モード・追従・試験的な機能"),
                     ("訳文の見た目", "背景の形・文字・待ちの印"),
                     ("収まらないとき", "縮める・広げる・優先度"),
                 })
        {
            var card = MakeTiltCard(title, note);
            _cards.Add(card);
            TiltRow.Children.Add(card);
        }

        LineHost.Loaded += (_, _) => DrawLines();
        LineHost.SizeChanged += (_, e) =>
        {
            if (Math.Abs(e.NewSize.Width - e.PreviousSize.Width) > 1) DrawLines();
        };
        // 連打しても詰まらない: 押すたびに今の線を消して頭から描く
        Redraw.Click += (_, _) =>
        {
            DrawLines();
            _lastDraw = _clock.Elapsed.TotalSeconds;
        };

        SetUpLight();

        SpeedChoice.SelectionChanged += (_, _) =>
        {
            if (SpeedChoice.SelectedIndex >= 0) _speed = Speeds[SpeedChoice.SelectedIndex];
        };
        AutoPlay.Toggled += (_, _) =>
        {
            if (AutoPlay.IsOn) StartAuto();
            else StopAuto();
        };
        _auto.Tick += (_, _) => AutoStep();
        // 頁を閉じたら止め、戻ったら続ける
        Unloaded += (_, _) => _auto.Stop();
        Loaded += (_, _) =>
        {
            if (AutoPlay.IsOn) _auto.Start();
        };
    }

    /// <summary>速さを掛けた長さ（ms）。</summary>
    double Ms(double ms) => ms / _speed;

    // ---- 自動で繰り返す ----

    void StartAuto()
    {
        _clock.Restart();
        _lastDraw = double.NegativeInfinity;
        _lastLift = 0;
        ShowSpot(true);
        _auto.Start();
    }

    void StopAuto()
    {
        _auto.Stop();
        foreach (var card in _cards) Rest(card);
        Fade.To(Spot, 0, 300);
        _lifted = false;
        Lift(false);
    }

    /// <summary>カードの上で円を描くように傾け、線を描き終えたら少し置いて描き直し、光を舞台に回し、札を浮かせては沈める。</summary>
    void AutoStep()
    {
        if (!Shown()) return;
        var t = _clock.Elapsed.TotalSeconds;
        // ×1 で 2.4 秒に 1 周
        var turn = t * _speed * Math.PI * 2 / 2.4;
        for (var i = 0; i < _cards.Count; i++)
        {
            var c = _cards[i];
            var a = turn + i * 0.9;
            Tilt(c, new Point(c.ActualWidth / 2 * (1 + 0.85 * Math.Cos(a)), c.ActualHeight / 2 * (1 + 0.85 * Math.Sin(a))));
        }
        if (t - _lastDraw >= Ms(LineCycle) / 1000 + 0.35)
        {
            _lastDraw = t;
            DrawLines();
        }
        var (w, h) = (LightStage.ActualWidth, LightStage.ActualHeight);
        MoveSpot(new Point(w / 2 + w * 0.38 * Math.Cos(turn * 0.7), h / 2 + h * 0.32 * Math.Sin(turn * 1.4)));
        if (t - _lastLift >= 1.2 / _speed)
        {
            _lastLift = t;
            _lifted = !_lifted;
            Lift(_lifted);
        }
    }

    /// <summary>この試しが画面に出ているか（ほかの頁を開いている間は、自動の動きを休む）。</summary>
    bool Shown()
    {
        for (DependencyObject? d = this; d is not null; d = VisualTreeHelper.GetParent(d))
        {
            if (d is UIElement { Visibility: Visibility.Collapsed }) return false;
        }
        return true;
    }

    // ---- 奥行きのホバー ----

    FrameworkElement MakeTiltCard(string title, string note)
    {
        var card = new Border
        {
            Width = 190,
            Height = 108,
            CornerRadius = new CornerRadius(8),
            Padding = new Thickness(16, 14, 16, 14),
            Background = Look.Brush("ListBrush"),
            BorderBrush = Look.Brush("RowBorderBrush"),
            BorderThickness = new Thickness(1),
            Child = new StackPanel
            {
                Spacing = 6,
                Children =
                {
                    new TextBlock { Text = title, FontWeight = Microsoft.UI.Text.FontWeights.SemiBold, Foreground = Look.Brush("Text1Brush") },
                    new TextBlock { Text = note, FontSize = 12, TextWrapping = TextWrapping.Wrap, Foreground = Look.Brush("Text2Brush") },
                },
            },
        };
        card.Loaded += (_, _) => Aim(card);
        card.SizeChanged += (_, _) => Aim(card);
        card.PointerMoved += (_, e) => Tilt(card, e.GetCurrentPoint(card).Position);
        card.PointerExited += (_, _) => Rest(card);
        card.PointerCanceled += (_, _) => Rest(card);
        return card;
    }

    /// <summary>傾ける中心をカードの真ん中に置き、真ん中から見た透視を付ける（行ベクトルの行列: 中心へ寄せ → 透視 → 戻す）。</summary>
    static void Aim(FrameworkElement card)
    {
        var c = new Vector3((float)card.ActualWidth / 2, (float)card.ActualHeight / 2, 0);
        card.CenterPoint = c;
        var perspective = Matrix4x4.Identity;
        perspective.M34 = -1f / Depth;
        card.TransformMatrix = Matrix4x4.CreateTranslation(-c) * perspective * Matrix4x4.CreateTranslation(c);
    }

    /// <summary>ポインターのある側へ傾ける（真ん中からの離れ具合で角度を決める）。少し大きくして浮いて見せる。</summary>
    void Tilt(FrameworkElement card, Point p)
    {
        var w = card.ActualWidth;
        var h = card.ActualHeight;
        if (w <= 0 || h <= 0) return;
        var nx = (float)Math.Clamp(p.X / w * 2 - 1, -1, 1);
        var ny = (float)Math.Clamp(p.Y / h * 2 - 1, -1, 1);
        var len = MathF.Sqrt(nx * nx + ny * ny);
        // 軸はポインターの向きに直交。逆向きに傾くように見えたら、符号を入れ替える
        if (len > 0.001f) card.RotationAxis = new Vector3(ny / len, -nx / len, 0);
        Animate(card, "Rotation", MaxTilt * Math.Min(1f, len), Ms(90));
        Animate(card, "Scale", new Vector3(1.03f, 1.03f, 1), Ms(140));
    }

    void Rest(FrameworkElement card)
    {
        Animate(card, "Rotation", 0, Ms(260));
        Animate(card, "Scale", Vector3.One, Ms(260));
    }

    void Animate(UIElement element, string property, float to, double ms)
    {
        var a = _compositor.CreateScalarKeyFrameAnimation();
        a.Target = property;
        a.InsertKeyFrame(1, to);
        a.Duration = TimeSpan.FromMilliseconds(ms);
        element.StartAnimation(a);
    }

    void Animate(UIElement element, string property, Vector3 to, double ms)
    {
        var a = _compositor.CreateVector3KeyFrameAnimation();
        a.Target = property;
        a.InsertKeyFrame(1, to);
        a.Duration = TimeSpan.FromMilliseconds(ms);
        element.StartAnimation(a);
    }

    // ---- 線の描画 ----

    /// <summary>枠を一周なぞり、そのあと 3 本の線を少しずつ遅らせて引く。</summary>
    void DrawLines()
    {
        var w = (float)LineHost.ActualWidth;
        var h = (float)LineHost.ActualHeight;
        if (w <= 80 || h <= 80) return;
        if (_lines is null)
        {
            _lines = _compositor.CreateShapeVisual();
            ElementCompositionPreview.SetElementChildVisual(LineHost, _lines);
        }
        _lines.Size = new Vector2(w, h);
        _lines.Shapes.Clear();
        var accent = (Look.Brush("AccentBrush") as SolidColorBrush)?.Color ?? ColorHelper.FromArgb(255, 0x6A, 0xB0, 0xE8);

        var frame = _compositor.CreateRoundedRectangleGeometry();
        frame.Offset = new Vector2(12, 12);
        frame.Size = new Vector2(w - 24, h - 24);
        frame.CornerRadius = new Vector2(8, 8);
        Stroke(frame, accent, 1.5f, 0, Ms(900));

        for (var i = 0; i < 3; i++)
        {
            var line = _compositor.CreateLineGeometry();
            var y = 48 + i * 28f;
            line.Start = new Vector2(36, y);
            line.End = new Vector2(36 + (w - 72) * (i == 2 ? 0.55f : 1f), y);
            Stroke(line, accent, 2f, Ms(300 + i * 140), Ms(600));
        }
    }

    void Stroke(CompositionGeometry geometry, Color color, float thickness, double delayMs, double ms)
    {
        var shape = _compositor.CreateSpriteShape(geometry);
        shape.StrokeBrush = _compositor.CreateColorBrush(color);
        shape.StrokeThickness = thickness;
        shape.StrokeStartCap = CompositionStrokeCap.Round;
        shape.StrokeEndCap = CompositionStrokeCap.Round;
        geometry.TrimEnd = 0;
        _lines!.Shapes.Add(shape);

        var draw = _compositor.CreateScalarKeyFrameAnimation();
        draw.InsertKeyFrame(0, 0);
        draw.InsertKeyFrame(1, 1, _compositor.CreateCubicBezierEasingFunction(new Vector2(0.2f, 0f), new Vector2(0f, 1f)));
        draw.Duration = TimeSpan.FromMilliseconds(ms);
        draw.DelayTime = TimeSpan.FromMilliseconds(delayMs);
        draw.DelayBehavior = AnimationDelayBehavior.SetInitialValueBeforeDelay;
        geometry.StartAnimation("TrimEnd", draw);
    }

    // ---- 光と影 ----

    /// <summary>舞台の上の光（ポインターを追う丸いグラデーション）と、ポイントすると浮く札の影（ThemeShadow）。</summary>
    void SetUpLight()
    {
        var spot = new RadialGradientBrush
        {
            MappingMode = BrushMappingMode.Absolute,
            RadiusX = 170,
            RadiusY = 170,
            GradientStops =
            {
                new GradientStop { Color = ColorHelper.FromArgb(0x3A, 0xBF, 0xDD, 0xFF), Offset = 0 },
                new GradientStop { Color = ColorHelper.FromArgb(0x00, 0xBF, 0xDD, 0xFF), Offset = 1 },
            },
        };
        Spot.Background = spot;
        _spot = spot;
        LightStage.PointerMoved += (_, e) => MoveSpot(e.GetCurrentPoint(LightStage).Position);
        LightStage.PointerEntered += (_, _) => ShowSpot(true);
        // 自動で繰り返している間は、ポインターが出ても光は消さない
        LightStage.PointerExited += (_, _) =>
        {
            if (!AutoPlay.IsOn) Fade.To(Spot, 0, 300);
        };

        // 舞台を透かす: 頁の地はウィンドウの背景（PageBrush は透明）なので、床もほぼ透明にする。
        // 影を受ける床は描く物が要るので、まったくの透明ではなく、見えないほど薄い黒（1/255）を塗る
        var stage = ShadowFloor.Background;
        var clear = new SolidColorBrush(ColorHelper.FromArgb(0x01, 0, 0, 0));
        // 透かした舞台では、ポインターの光は出さない（頁の地の上では、舞台の縁で切れるぼやけた光になるため）。札の浮きと影はそのまま
        SeeThrough.Toggled += (_, _) =>
        {
            ShadowFloor.Background = SeeThrough.IsOn ? clear : stage;
            if (SeeThrough.IsOn) Fade.To(Spot, 0, 200);
        };

        var shadow = new ThemeShadow();
        shadow.Receivers.Add(ShadowFloor);
        LiftCard.Shadow = shadow;
        LiftCard.Translation = new Vector3(0, 0, 8);
        LiftCard.PointerEntered += (_, _) => Lift(true);
        LiftCard.PointerExited += (_, _) =>
        {
            if (!AutoPlay.IsOn) Lift(false);
        };
    }

    /// <summary>ポインターの光を出す（舞台を透かしている間は出さない）。</summary>
    void ShowSpot(bool on)
    {
        if (on && SeeThrough.IsOn) return;
        Fade.To(Spot, on ? 1 : 0, on ? 160 : 300);
    }

    void MoveSpot(Point p)
    {
        if (_spot is null) return;
        _spot.Center = p;
        _spot.GradientOrigin = p;
    }

    /// <summary>札を浮かせる（影が伸びる）か、沈める。</summary>
    void Lift(bool up) =>
        Animate(LiftCard, "Translation", up ? new Vector3(0, -4, 40) : new Vector3(0, 0, 8), Ms(up ? 160 : 260));
}
