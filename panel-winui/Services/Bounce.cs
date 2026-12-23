using System.Numerics;
using Microsoft.UI.Composition;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Hosting;
using Microsoft.UI.Xaml.Input;

namespace Kasane.Panel.Services;

/// <summary>
/// 乗せると少しふくらみ、押すと少しへこむ、弾む動き（ホームの小さなボタン・背景の形の絵）。大きさだけを Composition のばねで変えるので、
/// 配置はやり直さず（ほかの要素は動かない）、毎コマの計算は UI のスレッドの外で進む。動くのは触っている間だけ。
/// このパネルの設定（<see cref="Prefs.Bounce"/>）か、Windows の「アニメーション効果」が切なら動かさない。
/// 暗黙のアニメーションは使わない（スクロールの最中に WinUI が落ちた件。Fade の注を参照）。
/// </summary>
public static class Bounce
{
    static readonly Windows.UI.ViewManagement.UISettings System = new();

    static bool On => Prefs.Bounce && System.AnimationsEnabled;

    /// <param name="area">触る範囲（ボタンそのものなど）。</param>
    /// <param name="target">大きさを変える物（触る範囲と同じでもよい）。</param>
    public static void Attach(UIElement area, FrameworkElement target, float over = 1.05f, float down = 0.94f)
    {
        var inside = false;
        area.PointerEntered += (_, e) =>
        {
            // 指では「乗せる」が無いので、押したときだけ動かす
            if (e.Pointer.PointerDeviceType == Microsoft.UI.Input.PointerDeviceType.Touch) return;
            inside = true;
            To(target, over, 0.38f);
        };
        void Leave(object sender, PointerRoutedEventArgs e)
        {
            inside = false;
            To(target, 1, 0.85f); // 戻るときは弾ませない
        }
        area.PointerExited += Leave;
        area.PointerCanceled += Leave;
        // ボタンは押した・離したを自分で処理済みにするので、処理済みでも受け取る
        area.AddHandler(UIElement.PointerPressedEvent, new PointerEventHandler((_, _) => To(target, down, 0.7f)), true);
        area.AddHandler(UIElement.PointerReleasedEvent, new PointerEventHandler((_, _) => To(target, inside ? over : 1, 0.38f)), true);
    }

    static void To(FrameworkElement target, float scale, float damping)
    {
        var visual = ElementCompositionPreview.GetElementVisual(target);
        if (!On)
        {
            // 動いている途中で切られても、元の大きさに戻す
            visual.StopAnimation("Scale");
            visual.Scale = Vector3.One;
            return;
        }
        visual.CenterPoint = new Vector3((float)target.ActualWidth / 2, (float)target.ActualHeight / 2, 0);
        SpringVector3NaturalMotionAnimation spring = visual.Compositor.CreateSpringVector3Animation();
        spring.FinalValue = new Vector3(scale, scale, 1);
        spring.DampingRatio = damping;
        spring.Period = TimeSpan.FromMilliseconds(55);
        visual.StartAnimation("Scale", spring);
    }
}
