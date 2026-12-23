using System.Runtime.CompilerServices;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;

namespace Kasane.Panel.Services;

/// <summary>
/// 字を、点・線・四角の記号から順に決まっていく形で出す（試作の窓）。長さは文の長さによらず同じで、待たせない。
/// 読み上げには初めから終わりの文を渡す。動きを減らす設定では、すぐ終わりの文を出す。
/// </summary>
public static class Cipher
{
    const string Marks = "・＋─□│■／＼";
    /// <summary>全部決まるまで（ms）と、先頭で記号のまま並ぶ字の数。</summary>
    const int Ms = 280, Head = 4;

    static readonly Windows.UI.ViewManagement.UISettings System = new();
    static readonly ConditionalWeakTable<TextBlock, DispatcherTimer> Running = new();

    /// <param name="again">同じ文でも、もう一度見せる。</param>
    /// <param name="delay">始めるまでの間（ms）。その間は何も出さない。</param>
    public static void To(TextBlock block, string text, bool again = false, int delay = 0)
    {
        if (!again && AutomationProperties.GetName(block) == text) return;
        AutomationProperties.SetName(block, text);
        if (Running.TryGetValue(block, out var last))
        {
            last.Stop();
            Running.Remove(block);
        }
        if (!System.AnimationsEnabled || text.Length == 0 || !block.IsLoaded)
        {
            block.Text = text;
            return;
        }
        var clock = global::System.Diagnostics.Stopwatch.StartNew();
        var timer = new DispatcherTimer { Interval = TimeSpan.FromMilliseconds(24) };
        Running.Add(block, timer);
        timer.Tick += (_, _) => Step();
        Step();
        timer.Start();

        void Step()
        {
            var done = (int)Math.Floor((clock.ElapsedMilliseconds - delay) / (double)Ms * (text.Length + Head)) - Head;
            if (done >= text.Length)
            {
                timer.Stop();
                Running.Remove(block);
                block.Text = text;
                return;
            }
            block.Text = string.Create(text.Length, done, (to, at) =>
            {
                for (var i = 0; i < to.Length; i++)
                    to[i] = i < at || text[i] is '\n' ? text[i]
                        : i < at + Head ? text[i] < 0x80 ? '-' : Marks[Random.Shared.Next(Marks.Length)]
                        : text[i] < 0x80 ? ' ' : '　'; // まだの字は同じ幅の空きにして、行の折り返しを変えない
            });
        }
    }
}
