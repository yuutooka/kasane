using Kasane.Panel.Controls;
using Kasane.Panel.Services;
using Microsoft.UI.Input;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Windows.System;
using Windows.UI.Core;

namespace Kasane.Panel.Pages;

/// <summary>開発者向けの頁の「neo の設定」: 開く・常に手前・画面を押して起動・訳し始めの動き・キーで呼び出す・呼び出すキーの置き替え。</summary>
public sealed partial class DeveloperPage
{
    /// <summary>新しいキーを押してもらっている間。</summary>
    bool _asking;

    void StartNeo()
    {
        void Shown()
        {
            NeoPartItem.Visibility = Prefs.Trials ? Visibility.Visible : Visibility.Collapsed;
            if (!Prefs.Trials && Part.SelectedItem == NeoPartItem) Part.SelectedItem = PanelPartItem;
        }
        Prefs.Changed += Shown;
        Shown();
        Trials.Toggled += (_, _) => Shortcut.Listen();
        NeoOpen.Click += (_, _) => ((App)Application.Current).OpenNeo();
        NeoPress.IsOn = Prefs.NeoPress;
        NeoPress.Toggled += (_, _) => Prefs.NeoPress = NeoPress.IsOn;
        void Follow() => NeoFollow.IsOn = Prefs.NeoFollow;
        Prefs.Changed += Follow; // 窓の中（N キー）でも替えられる
        Follow();
        NeoFollow.Toggled += (_, _) => { if (NeoFollow.IsOn != Prefs.NeoFollow) Prefs.NeoFollow = NeoFollow.IsOn; };
        NeoTop.IsOn = Prefs.NeoTop;
        NeoTop.Toggled += (_, _) => Prefs.NeoTop = NeoTop.IsOn;
        foreach (var (_, label) in Onset.Ways) NeoStart.Items.Add(label);
        void Start() => NeoStart.SelectedIndex = Math.Max(0, Array.FindIndex(Onset.Ways, w => w.Name == Prefs.NeoStart));
        Prefs.Changed += Start; // 窓の中（S キー）でも替えられる
        Start();
        NeoStart.SelectionChanged += (_, _) =>
        {
            if (NeoStart.SelectedIndex >= 0 && Onset.Ways[NeoStart.SelectedIndex].Name is var way && way != Prefs.NeoStart) Prefs.NeoStart = way;
        };
        NeoTools.IsOn = Prefs.NeoTools;
        NeoTools.Toggled += (_, _) => Prefs.NeoTools = NeoTools.IsOn;
        NeoCall.IsOn = Prefs.NeoCall;
        NeoCall.Toggled += (_, _) =>
        {
            Prefs.NeoCall = NeoCall.IsOn;
            Shortcut.Listen();
        };
        NeoKey.Click += (_, _) =>
        {
            _asking = true;
            Shortcut.Stop(); // いまのキーを押しても、呼び出さないように
            ShowKey("Ctrl・Alt・Shift のうち 2 つ以上と、もう 1 つのキーを一緒に押してください。Esc でやめます。");
        };
        NeoKey.PreviewKeyDown += (_, e) =>
        {
            if (!_asking || e.Key == VirtualKey.Tab) return;
            e.Handled = true;
            if (e.KeyStatus.WasKeyDown) return;
            if (e.Key is VirtualKey.Control or VirtualKey.Menu or VirtualKey.Shift or VirtualKey.LeftWindows or VirtualKey.RightWindows or VirtualKey.LeftControl
                or VirtualKey.RightControl or VirtualKey.LeftMenu or VirtualKey.RightMenu or VirtualKey.LeftShift or VirtualKey.RightShift) return;
            if (e.Key != VirtualKey.Escape)
            {
                static bool Held(VirtualKey key) => InputKeyboardSource.GetKeyStateForCurrentThread(key).HasFlag(CoreVirtualKeyStates.Down);
                var chord = new Chord(Held(VirtualKey.Control), Held(VirtualKey.Menu), Held(VirtualKey.Shift), (int)e.Key);
                if (chord.Trouble is { } trouble)
                {
                    ShowKey(trouble);
                    return;
                }
                Prefs.NeoKey = chord.ToString();
            }
            Answered();
        };
        NeoKey.LostFocus += (_, _) => { if (_asking) Answered(); };
        Shortcut.Changed += () => ShowKey(null);
        ShowKey(null);
    }

    void Answered()
    {
        _asking = false;
        Shortcut.Listen();
    }

    /// <summary>いまのキーと、その説明（told は、押してもらっている間の案内）。</summary>
    void ShowKey(string? told)
    {
        var key = Shortcut.Key.ToString();
        NeoKey.Content = _asking ? "キーを押す…" : key;
        AutomationProperties.SetName(NeoKey, _asking ? "呼び出すキー: キーを押してください" : $"呼び出すキー: {key}。押すと替えられます");
        NeoKeyRow.Description = told
            ?? (Shortcut.Refused is { } refused ? $"{refused} は、ほかのアプリか、もう 1 つのパネルが使っています。別のキーにしてください。"
                : Shortcut.WideKey is { } wide ? $"もう一度押すと、しまいます。{wide} では、広げる・縮めるを切り替えます。"
                : "もう一度押すと、しまいます。");
    }
}
