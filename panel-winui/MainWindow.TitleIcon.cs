using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml.Media.Animation;
using Microsoft.UI.Xaml.Media.Imaging;
using Windows.Storage;
using Windows.Storage.FileProperties;

namespace Kasane.Panel;

/// <summary>
/// 題名の帯の左上のアイコン（暫定。2026-12-16）。タスクバーと同じ kasane のアイコンを出し、立ち上がったときに一度だけ
/// 少し浮いてずれ、ばねで「かちゃ」と収まる。外すときは、このファイルと、MainWindow.xaml の TitleIcon（Image）と
/// TitleIconHost（Grid）、MainWindow.xaml.cs の ShowTitleIcon の 1 行を消す（仮の絵 TitleIconDrawn は残す）。
/// </summary>
public sealed partial class MainWindow
{
    /// <summary>
    /// タスクバーに出るのと同じ絵を出す。kasane.ico があればそれ、無ければこの exe のアイコン（シェルが返す絵。
    /// 新しく描かない）。読めなければ仮の絵のまま。
    /// </summary>
    async void ShowTitleIcon(string? path)
    {
        TitleIconHost.Loaded += (_, _) => Settle();
        if (string.IsNullOrEmpty(path)) return;
        try
        {
            var file = await StorageFile.GetFileFromPathAsync(path);
            using var thumb = await file.GetThumbnailAsync(ThumbnailMode.SingleItem, 32, ThumbnailOptions.UseCurrentScale);
            if (thumb is null) return;
            var image = new BitmapImage();
            await image.SetSourceAsync(thumb);
            TitleIcon.Source = image;
            TitleIcon.Visibility = Visibility.Visible;
            TitleIconDrawn.Visibility = Visibility.Collapsed;
        }
        catch (Exception)
        {
            // 読めなければ仮の絵のまま
        }
    }

    /// <summary>
    /// 立ち上がったときに一度だけ、少し浮いて右上へずれ、ばねで戻る（全部で 0.5 秒ほど）。Windows の
    /// 「アニメーション効果」を切っているときと、見た目を確かめる起動（--*-check）では動かさない。
    /// </summary>
    void Settle()
    {
        if (!new Windows.UI.ViewManagement.UISettings().AnimationsEnabled) return;
        if (_args.Any(a => a.StartsWith("--", StringComparison.Ordinal) && a.EndsWith("-check", StringComparison.Ordinal))) return;
        var move = new CompositeTransform();
        TitleIconHost.RenderTransform = move;
        var board = new Storyboard();
        board.Children.Add(Spring(move, "TranslateX", 0, 2));
        board.Children.Add(Spring(move, "TranslateY", 0, -2));
        board.Children.Add(Spring(move, "ScaleX", 1, 1.08));
        board.Children.Add(Spring(move, "ScaleY", 1, 1.08));
        board.Begin();
    }

    /// <summary>静かな値 rest から、すっと peak へ浮き、ばねで rest に戻る。</summary>
    static DoubleAnimationUsingKeyFrames Spring(DependencyObject target, string property, double rest, double peak)
    {
        var a = new DoubleAnimationUsingKeyFrames { BeginTime = TimeSpan.FromMilliseconds(200) };
        a.KeyFrames.Add(new DiscreteDoubleKeyFrame { KeyTime = KeyTime.FromTimeSpan(TimeSpan.Zero), Value = rest });
        a.KeyFrames.Add(new EasingDoubleKeyFrame
        {
            KeyTime = KeyTime.FromTimeSpan(TimeSpan.FromMilliseconds(90)),
            Value = peak,
            EasingFunction = new QuadraticEase { EasingMode = EasingMode.EaseOut },
        });
        a.KeyFrames.Add(new EasingDoubleKeyFrame
        {
            KeyTime = KeyTime.FromTimeSpan(TimeSpan.FromMilliseconds(480)),
            Value = rest,
            EasingFunction = new ElasticEase { EasingMode = EasingMode.EaseOut, Oscillations = 1, Springiness = 4 },
        });
        Storyboard.SetTarget(a, target);
        Storyboard.SetTargetProperty(a, property);
        return a;
    }
}
