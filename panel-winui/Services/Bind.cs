using System.Text.Json.Nodes;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Controls.Primitives;

namespace Kasane.Panel.Services;

/// <summary>
/// 画面の部品を settings.json の項目とつなぐ。部品を動かすと書き、本体やほかから変わると部品が合わせる。
/// 合わせている最中（Live.Syncing）は書き戻さない。
/// </summary>
public static class Bind
{
    /// <summary>真偽の項目。fit なら、前の設定（fit / notes）を読み替えた値を見せる。</summary>
    public static void Toggle(ToggleSwitch toggle, string key, Func<bool> fallback, bool fit = false)
    {
        toggle.Toggled += (_, _) =>
        {
            if (!Live.Syncing) Live.Set(key, toggle.IsOn);
        };
        Live.Changed += () =>
        {
            var on = Live.Bool(fit ? Live.FitView() : Live.Settings, key, fallback());
            if (toggle.IsOn != on) toggle.IsOn = on;
        };
    }

    public static void Toggle(ToggleSwitch toggle, string key, bool fallback, bool fit = false) =>
        Toggle(toggle, key, () => fallback, fit);

    public static void Check(CheckBox box, string key, bool fallback)
    {
        box.Click += (_, _) =>
        {
            if (!Live.Syncing) Live.Set(key, box.IsChecked == true);
        };
        Live.Changed += () =>
        {
            var on = Live.Bool(Live.Settings, key, fallback);
            if (box.IsChecked != on) box.IsChecked = on;
        };
    }

    /// <summary>いくつかから 1 つ選ぶ項目（ComboBox）。知らない値は標準として見せる（本体と同じ読み方）。</summary>
    /// <param name="renamed">無くした値と、その代わりの値（本体と同じ読み替え。設定のファイルに古い値が残っていても、
    /// 実際に使われる物を見せる）</param>
    public static void Choice(Selector box, string key, string[] values, string fallback, bool fit = false,
        (string Old, string New)? renamed = null)
    {
        box.SelectionChanged += (_, _) =>
        {
            if (Live.Syncing || box.SelectedIndex < 0) return;
            Live.Set(key, values[box.SelectedIndex]);
        };
        Live.Changed += () =>
        {
            var value = Live.Str(fit ? Live.FitView() : Live.Settings, key, fallback);
            if (renamed is { } r && value == r.Old) value = r.New;
            var i = Array.IndexOf(values, value);
            if (i < 0) i = Array.IndexOf(values, fallback);
            if (box.SelectedIndex != i) box.SelectedIndex = i;
        };
    }

    /// <summary>ラジオの組で 1 つ選ぶ項目。</summary>
    public static void Radios(RadioButton[] radios, string key, string[] values, string fallback, bool fit = false)
    {
        for (var i = 0; i < radios.Length; i++)
        {
            var value = values[i];
            radios[i].Checked += (_, _) =>
            {
                if (!Live.Syncing) Live.Set(key, value);
            };
        }
        Live.Changed += () =>
        {
            var current = Live.Str(fit ? Live.FitView() : Live.Settings, key, fallback);
            var i = Array.IndexOf(values, current);
            if (i < 0) i = Array.IndexOf(values, fallback);
            for (var j = 0; j < radios.Length; j++)
            {
                if (radios[j].IsChecked != (j == i)) radios[j].IsChecked = j == i;
            }
        };
    }

    /// <summary>
    /// 数の項目（スライダー）。スライダーの値 × factor を書く（小数 2 けた）。動かしている最中は書きすぎないよう
    /// 0.12 秒おきにまとめて書き、自分が書いた値と同じなら動かさない。
    /// </summary>
    public static void Slider(Slider slider, string key, double fallback, double factor, bool fit = false, Action<double>? shown = null)
    {
        double? written = null;
        slider.ValueChanged += (_, e) =>
        {
            shown?.Invoke(e.NewValue);
            if (Live.Syncing) return;
            var v = Math.Round(e.NewValue * factor, 2);
            written = v;
            Live.SetSoon(key, v);
        };
        Live.Changed += () =>
        {
            var v = Live.Num((fit ? Live.FitView() : Live.Settings)[key]) ?? fallback;
            if (written is double w && Math.Abs(w - v) < 0.004) return;
            written = null;
            var target = v / factor;
            if (Math.Abs(slider.Value - target) > 0.001) slider.Value = target;
            shown?.Invoke(slider.Value);
        };
    }
}
