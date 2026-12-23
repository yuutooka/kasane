using System.Numerics;
using Microsoft.UI.Composition;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Hosting;

namespace Kasane.Panel.Pages;

public sealed partial class HomePage
{
    const double SweepMs = 260, SweepGap = 55;

    static readonly Windows.UI.ViewManagement.UISettings Motion = new();

    InsetClip[]? _sweepClips;
    CompositionEasingFunction? _sweepEase;
    bool? _startOn;
    bool _covering;
    int _sweep;
    string _startWord = "起動";

    /// <summary>ボタンの字と色を合わせる。on は、もう動いているか、起動を頼んだ後か。</summary>
    void ShowStart(string word, bool on)
    {
        _startWord = word;
        AutomationProperties.SetName(StartStop, word);
        var turned = _startOn is { } was && was != on && Motion.AnimationsEnabled && Visibility == Visibility.Visible && StartStop.ActualWidth > 0;
        var first = _startOn != on;
        _startOn = on;
        if (turned)
        {
            // 引くときは、先に下のボタンを替えておく。かぶせるときは、かぶさってから替える
            if (on) DressStart();
            Sweep(cover: !on);
        }
        else if (first || !_covering) DressStart();
    }

    void DressStart()
    {
        StartText.Text = _startWord;
        // 待っている間だけ輪を回す（Windows の「アニメーション効果」が切なら、字だけ）
        var spin = Starting && Motion.AnimationsEnabled;
        StartRing.IsActive = spin;
        StartRing.Visibility = spin ? Visibility.Visible : Visibility.Collapsed;
        // 止まっているときの主な操作は起動なので、差し色のボタンにする
        StartStop.Style = (Style)Application.Current.Resources[_startOn == true ? "DefaultButtonStyle" : "AccentButtonStyle"];
    }

    void Sweep(bool cover)
    {
        var (w, h) = ((float)StartSweep.Width, (float)StartSweep.Height);
        var compositor = ElementCompositionPreview.GetElementVisual(StartSweep).Compositor;
        if (_sweepClips is null)
        {
            _sweepEase = compositor.CreateCubicBezierEasingFunction(new Vector2(0.4f, 0f), new Vector2(0.1f, 1f));
            _sweepClips = new InsetClip[StartSweep.Children.Count];
            for (var i = 0; i < _sweepClips.Length; i++)
            {
                _sweepClips[i] = compositor.CreateInsetClip();
                _sweepClips[i].LeftInset = cover ? w : 0;
                ElementCompositionPreview.GetElementVisual(StartSweep.Children[i]).Clip = _sweepClips[i];
            }
        }
        // 段の境目は画面の画素にそろえ、下へ 1 画素重ねる（拡大した画面で、境目に線が残らないように）
        var pixel = 1 / (float)(XamlRoot?.RasterizationScale ?? 1);
        var count = _sweepClips.Length;
        float Edge(int i) => MathF.Floor(h * i / count / pixel) * pixel;

        var turn = ++_sweep;
        _covering = cover;
        var moving = StartSweep.Visibility == Visibility.Visible; // 途中で逆へ戻るときは、今の位置から
        StartSweep.Visibility = Visibility.Visible;
        var batch = compositor.CreateScopedBatch(CompositionBatchTypes.Animation);
        for (var i = 0; i < count; i++)
        {
            var clip = _sweepClips[i];
            clip.TopInset = Edge(i);
            clip.BottomInset = i == count - 1 ? 0 : h - Edge(i + 1) - pixel;
            var run = compositor.CreateScalarKeyFrameAnimation();
            if (!moving) run.InsertKeyFrame(0, cover ? w : 0);
            run.InsertKeyFrame(1, cover ? 0 : w, _sweepEase);
            run.Duration = TimeSpan.FromMilliseconds(SweepMs);
            run.DelayTime = TimeSpan.FromMilliseconds(SweepGap * (cover ? count - 1 - i : i));
            run.DelayBehavior = AnimationDelayBehavior.SetInitialValueBeforeDelay;
            clip.StartAnimation("LeftInset", run);
        }
        batch.End();
        batch.Completed += (_, _) =>
        {
            if (turn != _sweep) return;
            _covering = false;
            DressStart();
            StartSweep.Visibility = Visibility.Collapsed;
        };
    }

    /// <summary>確かめる用: 起動を頼んだ見た目と、止まった見た目を、指定の間隔（ms）で行き来する（本体は起動しない）。</summary>
    public void PreviewSweep(int every)
    {
        var timer = new DispatcherTimer { Interval = TimeSpan.FromMilliseconds(every) };
        timer.Tick += (_, _) =>
        {
            _previewStarting = !_previewStarting;
            Show();
        };
        timer.Start();
    }
}
