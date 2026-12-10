using System.Runtime.CompilerServices;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Media.Animation;

namespace Kasane.Panel.Services;

/// <summary>
/// 濃さを時間をかけて変える（Storyboard）。暗黙のアニメーション（OpacityTransition・BackgroundTransition・
/// TranslationTransition）は使わない: スクロールの最中にそれが動くと、WinUI 自身が落ちる
/// （2026-12-10、翻訳エンジンの頁でタッチのスクロールを送って再現。外すと 8 回とも落ちなかった。
/// Microsoft.UI.Xaml.dll のポインターの処理の中、それまでの 30 日で 51 回落ちていたのと同じ場所）。
/// 濃さを変えるときは、この要素に直接 Opacity を入れない（アニメーションの値が勝つ）。
/// </summary>
public static class Fade
{
    static readonly ConditionalWeakTable<UIElement, StrongBox<double>> Targets = new();

    public static void To(UIElement element, double opacity, double ms)
    {
        if (Targets.TryGetValue(element, out var last))
        {
            if (last.Value == opacity) return;
            last.Value = opacity;
        }
        else if (element.Opacity == opacity) // まだ動かしていなくて、もうその濃さ
        {
            Targets.Add(element, new StrongBox<double>(opacity));
            return;
        }
        else Targets.Add(element, new StrongBox<double>(opacity));
        var animation = new DoubleAnimation { To = opacity, Duration = TimeSpan.FromMilliseconds(ms) };
        Storyboard.SetTarget(animation, element);
        Storyboard.SetTargetProperty(animation, "Opacity");
        new Storyboard { Children = { animation } }.Begin();
    }
}
