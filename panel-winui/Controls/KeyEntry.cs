using System.Numerics;
using Kasane.Panel.Services;
using Microsoft.UI.Composition;
using Microsoft.UI.Input;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Automation.Peers;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Hosting;
using Microsoft.UI.Xaml.Markup;
using Microsoft.UI.Xaml.Media;
using Windows.Foundation;
using Windows.System;
using Color = Windows.UI.Color;

namespace Kasane.Panel.Controls;

/// <summary>
/// API キーの入れ口。押した印のすぐ下で、画面を作っている点がそこだけ抜けて、黒いすき間になる。貼ると、すき間が左から点で埋まる（字は見せない）。
/// 「保存」を押すと、その点が錠へ飛び込んで、錠が開く。外を押すか Esc で閉じる。
/// Enter では保存しない（ほかの窓へ打っていた字と Enter が欄に入り、鍵が書き換わったことがある。2026-11-27）。値はどこにも見せない・残さない。
/// </summary>
public sealed partial class KeyEntry : UserControl
{
    /// <summary>入れ口を開ける所: 点の格子の升にそろえた四角（高さは使わない）、2 つ要るとき横に並べるか、升の大きさ、錠の印の点。</summary>
    public sealed record Spot(Rect At, bool Across, double Cell, IReadOnlyList<Vector2> Gate);

    /// <summary>すき間 1 つ。Rim は、すき間を縁取る 1 列の点。</summary>
    sealed record Slot(string Name, Control Box, Func<string> Value, TextBlock Hint, Grid All, ContainerVisual Rim)
    {
        public Rect At { get; set; }
    }

    /// <summary>選んでいない欄の、縁の点の濃さ。</summary>
    const float Dim = 0.45f;
    const string Mark = "•";
    const double Letters = 14, Tall = 38, SaveWide = 124;
    static readonly FontFamily Dots = new("Segoe UI");

    readonly Canvas _sheet = new();
    readonly Button _save, _get;
    readonly TextBlock _text = new() { FontFamily = Plate.Face, FontSize = 12, Foreground = Neo.Ink, TextWrapping = TextWrapping.Wrap };
    readonly Border _note;
    readonly Dust _dust = new();
    readonly InsetClip _clip = Tilt.Compositor.CreateInsetClip();
    readonly List<Slot> _slots = [];
    Func<string, bool> _have = _ => false;
    Spot? _spot;
    Engine? _engine;
    bool _failed;
    int _pointed;

    /// <summary>「保存」を押した（空でない欄の、名前と値）。返すのは、書けなかったときの理由（書けたら null）。</summary>
    public Func<Engine, IReadOnlyList<(string Name, string Value)>, Task<string?>>? Save { get; set; }

    public Engine? For => _engine;

    /// <summary>「キーを取得」を押した。</summary>
    public Action<Engine>? Get { get; set; }
    /// <summary>鍵が入って、点が錠に届いた。</summary>
    public event Action? Opened;
    /// <summary>閉じた（true は、鍵が入って、点が錠に届いたとき）。</summary>
    public event Action<bool>? Closed;

    public KeyEntry()
    {
        Visibility = Visibility.Collapsed;
        _save = new Button
        {
            Content = "保存して使う", FontFamily = Neo.Word, FontSize = 17, Foreground = Neo.Black, UseSystemFocusVisuals = true, FocusVisualMargin = new Thickness(-4), Visibility = Visibility.Collapsed,
            Template = (ControlTemplate)XamlReader.Load("<ControlTemplate xmlns='http://schemas.microsoft.com/winfx/2006/xaml/presentation' TargetType='Button'><Grid Background='#F5F5F3'><ContentPresenter HorizontalAlignment='Center' VerticalAlignment='Center' Margin='0,0,0,1' /></Grid></ControlTemplate>"),
        };
        // まだ何も入れていない間は、「保存して使う」の出る所に、キーを作る頁への入口を出しておく
        var (word, arrow) = (new TextBlock { Text = "キーを取得", FontFamily = Plate.Face, FontSize = 13, Foreground = Neo.Ink, VerticalAlignment = VerticalAlignment.Center }, Sign.Out(2.2, Neo.Ink).Picture);
        (arrow.VerticalAlignment, arrow.Margin) = (VerticalAlignment.Center, new Thickness(8, 1, 0, 0));
        _get = new Button
        {
            Content = new StackPanel { Orientation = Orientation.Horizontal, Children = { word, arrow } }, Opacity = 0.8, UseSystemFocusVisuals = true, FocusVisualMargin = new Thickness(-4), Visibility = Visibility.Collapsed,
            Template = (ControlTemplate)XamlReader.Load("<ControlTemplate xmlns='http://schemas.microsoft.com/winfx/2006/xaml/presentation' TargetType='Button'><Grid Background='#F40B0B0D'><ContentPresenter HorizontalAlignment='Center' VerticalAlignment='Center' /></Grid></ControlTemplate>"),
        };
        _get.Click += (_, _) => { if (_engine is { KeyPage: not null } engine) Get?.Invoke(engine); };
        _get.PointerEntered += (_, _) => Fade.To(_get, 1, 100);
        _get.PointerExited += (_, _) => Fade.To(_get, 0.8, 160);
        AutomationProperties.SetHelpText(_get, "ブラウザーで開く");
        AutomationProperties.SetHelpText(_save, Where);
        _save.Click += (_, _) => Store();
        // どこに入るかは、「保存」を指すか、キーボードで選んだときだけ言う
        _save.PointerEntered += (_, _) => Tell(320);
        _save.PointerExited += (_, _) => Untell();
        _save.GotFocus += (_, _) => { if (_save.FocusState == FocusState.Keyboard) Tell(0); };
        _save.LostFocus += (_, _) => Untell();
        _note = new Border { Background = new SolidColorBrush(Color.FromArgb(0xF4, 0x0B, 0x0B, 0x0D)), Padding = new Thickness(10, 5, 10, 6), Opacity = 0, IsHitTestVisible = false, Child = _text };
        AutomationProperties.SetLiveSetting(_text, AutomationLiveSetting.Polite);
        ElementCompositionPreview.GetElementVisual(_sheet).Clip = _clip;
        // 外を押すと閉じる
        var around = new Grid { Background = new SolidColorBrush(Color.FromArgb(1, 0, 0, 0)) };
        around.PointerPressed += (_, e) =>
        {
            e.Handled = true;
            Hide();
        };
        Content = new Grid { Children = { around, new Canvas { Children = { _sheet, _note } }, _dust } };
        KeyDown += (_, e) =>
        {
            if (e.Key == VirtualKey.Escape) Hide();
            else if (e.Key is not (VirtualKey.Left or VirtualKey.Right or VirtualKey.Up or VirtualKey.Down)) return;
            e.Handled = true; // 欄の中の矢印で、後ろの場面の選ぶ物が動かないように
        };
        ProtectedCursor = InputSystemCursor.Create(InputSystemCursorShape.Arrow);
    }

    const string Where = "Windows の資格情報マネージャーに入れる";

    /// <summary>have は、もうある鍵か。</summary>
    public void Show(Engine engine, Spot spot, Func<string, bool> have)
    {
        (_engine, _have, _failed) = (engine, have, false);
        Empty();
        foreach (var name in engine.KeyVariables) _slots.Add(Make(engine, name, spot));
        foreach (var one in new[] { _save, _get }) _sheet.Children.Add(one);
        _save.IsEnabled = true;
        _get.Visibility = engine.KeyPage is null ? Visibility.Collapsed : Visibility.Visible;
        AutomationProperties.SetName(_get, $"{engine.Name} の API キーを作るページ");
        Untell();
        Visibility = Visibility.Visible;
        UpdateLayout(); // はじめて開くときは、ここで窓の幅が決まる
        Lay(spot);
        // 錠の真下から、左右へ点が抜けていく
        var gate = (float)(spot.Gate.Count > 0 ? spot.Gate.Average(p => p.X) : spot.At.X) - (float)Canvas.GetLeft(_sheet);
        (_clip.LeftInset, _clip.RightInset) = (Math.Clamp(gate, 0, (float)_sheet.Width), Math.Clamp((float)_sheet.Width - gate, 0, (float)_sheet.Width));
        foreach (var side in new[] { "LeftInset", "RightInset" }) Motion.Slide(_clip, side, 0, 260, 30);
        DispatcherQueue.TryEnqueue(() => _slots.FirstOrDefault()?.Box.Focus(FocusState.Programmatic));
    }

    Slot Make(Engine engine, string name, Spot spot)
    {
        // リージョン（japaneast など）は秘密ではないので、見える欄にする
        var plain = name.EndsWith("_REGION", StringComparison.Ordinal);
        var (word, have) = (plain ? "リージョン" : "API キー", _have(name));
        Control box;
        Func<string> value;
        if (plain)
        {
            var text = new TextBox { FontFamily = Plate.Face };
            text.TextChanged += (_, _) => Typed();
            (box, value) = (text, () => text.Text.Trim());
        }
        else
        {
            // 伏せ字は、画面の点の格子と同じ間で並ぶ点に見せる。中身をのぞく目の印は出さない
            var secret = new PasswordBox { PasswordChar = Mark, PasswordRevealMode = PasswordRevealMode.Hidden, FontFamily = Dots };
            secret.PasswordChanged += (_, _) => Typed();
            (box, value) = (secret, () => secret.Password.Trim());
        }
        Plain(box);
        AutomationProperties.SetName(box, $"{engine.Name} の {word}");
        AutomationProperties.SetHelpText(box, have ? "入力済み。貼り付けて保存すると替わる" : plain ? "例: japaneast" : "貼り付けて、「保存して使う」を押す");
        var hint = new TextBlock
        {
            Text = have ? "入力済み" : plain ? spot.Across ? "リージョン" : "リージョン（例: japaneast）" : "API キーを貼る",
            FontFamily = Plate.Face, FontSize = 13, Foreground = Neo.Ink, Opacity = 0.62, VerticalAlignment = VerticalAlignment.Center, IsHitTestVisible = false,
        };
        AutomationProperties.SetAccessibilityView(hint, AccessibilityView.Raw);
        var (rim, host) = (Tilt.Compositor.CreateContainerVisual(), new Border { IsHitTestVisible = false });
        ElementCompositionPreview.SetElementChildVisual(host, rim);
        void Light(float to, double ms)
        {
            foreach (var row in rim.Children) Motion.Slide(row, "Opacity", to, ms);
        }
        box.GotFocus += (_, _) => Light(1, 120);
        box.LostFocus += (_, _) => Light(Dim, 160);
        var all = new Grid { Background = new SolidColorBrush(Color.FromArgb(0xF4, Neo.BlackColor.R, Neo.BlackColor.G, Neo.BlackColor.B)), Children = { host, hint, box } };
        _sheet.Children.Add(all);
        return new(name, box, value, hint, all, rim);
    }

    /// <summary>置く（窓の大きさが変わったときも）。横に広い列では縦に積み、狭い窓では横に並べる。</summary>
    public void Lay(Spot spot)
    {
        if (_engine is null) return;
        _spot = spot;
        double Snap(double v) => Math.Ceiling(v / spot.Cell - 0.01) * spot.Cell;
        var (at, tall, gap, side, save) = (spot.At, Snap(Tall), Snap(8) + spot.Cell, spot.Cell, Snap(SaveWide));
        // 縁の点まで入るように、1 升ずつ外まで取る
        Canvas.SetLeft(_sheet, at.X - side);
        Canvas.SetTop(_sheet, at.Y - side);
        var free = spot.Across ? at.Width - save - gap : at.Width;
        var x = side;
        for (var i = 0; i < _slots.Count; i++)
        {
            var wide = !spot.Across || _slots.Count == 1 ? free : i == 0 ? Math.Floor((free - gap) * 0.56 / spot.Cell) * spot.Cell : free - gap - x + side + gap;
            if (spot.Across && i > 0) wide = free - (x - side);
            Set(_slots[i], new Rect(x, spot.Across ? side : side + i * (tall + gap), wide, tall));
            if (spot.Across) x += wide + gap;
        }
        var row = spot.Across ? side : side + _slots.Count * (tall + gap);
        foreach (var one in new[] { _save, _get })
        {
            (one.Width, one.Height) = (save, tall);
            Canvas.SetLeft(one, side + at.Width - save);
            Canvas.SetTop(one, row);
        }
        (_sheet.Width, _sheet.Height) = (at.Width + side * 2, row + tall + side);
        _text.MaxWidth = Math.Max(120, at.Width - 20);
        _note.UpdateLayout();
        _note.Measure(new Size(double.PositiveInfinity, double.PositiveInfinity));
        Canvas.SetLeft(_note, at.Right - _note.DesiredSize.Width);
        Canvas.SetTop(_note, at.Y - side + row + tall + gap / 2);
    }

    void Set(Slot slot, Rect at)
    {
        var cell = (float)_spot!.Cell;
        slot.At = at;
        Canvas.SetLeft(slot.All, at.X);
        Canvas.SetTop(slot.All, at.Y);
        (slot.All.Width, slot.All.Height) = (at.Width, at.Height);
        // すき間のまわりの、点 1 列
        slot.Rim.Children.RemoveAll();
        var (w, h) = ((float)at.Width, (float)at.Height);
        foreach (var (from, length, down) in new[] { (new Vector2(-cell, -cell), w + cell * 2, false), (new Vector2(-cell, h), w + cell * 2, false), (new Vector2(-cell, 0), h, true), (new Vector2(w, 0), h, true) })
        {
            var row = Cells.Row(from, length, down, cell, 0xE0);
            row.Opacity = slot.Box.FocusState == FocusState.Unfocused ? Dim : 1;
            slot.Rim.Children.InsertAtTop(row);
        }
        // 伏せ字の点を、格子の升の真ん中に置く
        var (pitch, size) = (Pitch, new Size(double.PositiveInfinity, double.PositiveInfinity));
        var probe = new TextBlock { Text = string.Concat(Enumerable.Repeat(slot.Box is PasswordBox ? Mark : "あ", 10)), FontFamily = slot.Box.FontFamily, FontSize = Letters };
        probe.Measure(size);
        var (wide, line) = (probe.DesiredSize.Width / 10, probe.DesiredSize.Height);
        if (slot.Box is PasswordBox) slot.Box.CharacterSpacing = (int)Math.Round((pitch - wide) / Letters * 1000);
        slot.Box.Padding = new Thickness(slot.Box is PasswordBox ? Math.Max(2, First - wide / 2) : cell + 4, (at.Height - line) / 2, cell, 0);
        slot.Hint.Margin = new Thickness(cell + 10, 0, 0, 1);
    }

    /// <summary>伏せ字の点の間（格子の升のちょうど何倍か）と、1 つ目の点の真ん中。</summary>
    double Pitch => Math.Ceiling(6.5 / _spot!.Cell) * _spot.Cell;
    double First => _spot!.Cell * (Pitch > _spot.Cell ? 2.5 : 1.5);

    void Typed()
    {
        foreach (var slot in _slots) slot.Hint.Visibility = Length(slot) == 0 ? Visibility.Visible : Visibility.Collapsed;
        var any = _slots.Any(slot => slot.Value().Length > 0);
        _save.Visibility = any ? Visibility.Visible : Visibility.Collapsed;
        _get.Visibility = !any && _engine?.KeyPage is not null ? Visibility.Visible : Visibility.Collapsed;
        _failed = false;
        Untell();

        static int Length(Slot slot) => slot.Box is PasswordBox secret ? secret.Password.Length : ((TextBox)slot.Box).Text.Length;
    }

    // ---- 「保存」の下の、短い説明 ----

    void Tell(double delay)
    {
        if (_failed) return;
        var turn = ++_pointed;
        Motion.After(Math.Max(1, delay), () =>
        {
            if (turn != _pointed || _engine is null) return;
            _text.Text = Where;
            if (_spot is not null) Lay(_spot);
            Fade.To(_note, 1, 160);
        });
    }

    void Untell()
    {
        _pointed++;
        if (!_failed) Fade.To(_note, 0, 100);
    }

    void Fail(string text)
    {
        _pointed++;
        (_failed, _text.Text) = (true, text);
        Lay(_spot!);
        Fade.To(_note, 1, 120);
    }

    // ---- 保存・閉じる ----

    async void Store()
    {
        if (_engine is not { } engine || Save is null) return;
        var given = _slots.Select(s => (s.Name, Value: s.Value())).Where(s => s.Value.Length > 0).ToArray();
        // まだ空いている所があれば、閉じずに、そこへ移る
        if (_slots.FirstOrDefault(s => s.Value().Length == 0 && !_have(s.Name)) is { } empty)
        {
            empty.Hint.Opacity = 1;
            empty.Box.Focus(FocusState.Programmatic);
            return;
        }
        if (given.Length == 0) return;
        _save.IsEnabled = false;
        var problem = await Save(engine, given);
        if (_engine != engine) return;
        _save.IsEnabled = true;
        if (problem is not null)
        {
            Fail("保存できなかった: " + problem);
            return;
        }
        await Into();
        if (_engine != engine) return;
        // 錠が開くのを見せてから、閉じる
        Opened?.Invoke();
        await Motion.Wait(360);
        if (_engine == engine) Hide(true);
    }

    /// <summary>すき間を埋めている点が、錠へ飛び込む。</summary>
    async Task Into()
    {
        var (gate, dice, size) = (_spot!.Gate, new Random(3), 3.6f);
        if (!Motion.On || gate.Count == 0) return;
        var (left, top, motes) = (Canvas.GetLeft(_sheet), Canvas.GetTop(_sheet), new List<Mote>());
        foreach (var slot in _slots)
        {
            var count = Math.Min(slot.Value().Length, (int)((slot.At.Width - First - 4) / Pitch) + 1);
            for (var i = 0; i < count; i++)
                for (var k = 0; k < 3; k++)
                    motes.Add(new(new Vector2((float)(left + slot.At.X + First + i * Pitch), (float)(top + slot.At.Y + slot.At.Height / 2)) - new Vector2(size / 2), gate[dice.Next(gate.Count)] - new Vector2(size / 2), 0.8f + 0.2f * dice.NextSingle(), k * 34 + dice.Next(60)));
        }
        Empty();
        _dust.Fly(motes, 330, 60, size, 1);
        await Motion.Wait(400);
    }

    public void Hide(bool opened = false)
    {
        if (_engine is null) return;
        (_engine, _failed) = (null, false);
        _pointed++;
        Empty();
        Fade.To(_note, 0, 1);
        Visibility = Visibility.Collapsed;
        Closed?.Invoke(opened);
    }

    /// <summary>打ちかけの値を残さない。</summary>
    void Empty()
    {
        foreach (var slot in _slots)
            if (slot.Box is PasswordBox secret) secret.Password = "";
        _slots.Clear();
        _sheet.Children.Clear();
        _save.Visibility = _get.Visibility = Visibility.Collapsed;
    }

    /// <summary>角の丸みと枠と青い線と地の色を外し、字と縦線だけにする。</summary>
    static void Plain(Control box)
    {
        (box.CornerRadius, box.BorderThickness, box.MinHeight, box.MinWidth, box.FontSize, box.IsTextScaleFactorEnabled) = (new CornerRadius(0), new Thickness(0), 0, 0, Letters, false);
        (box.VerticalAlignment, box.HorizontalAlignment, box.UseSystemFocusVisuals) = (VerticalAlignment.Stretch, HorizontalAlignment.Stretch, false);
        var none = new SolidColorBrush(Color.FromArgb(0, 0, 0, 0));
        foreach (var state in new[] { "", "PointerOver", "Focused" })
        {
            box.Resources["TextControlBackground" + state] = none;
            box.Resources["TextControlBorderBrush" + state] = none;
            box.Resources["TextControlForeground" + state] = Neo.Ink;
        }
        box.Resources["TextControlSelectionHighlightColor"] = new SolidColorBrush(Color.FromArgb(0xFF, 0x5A, 0x5A, 0x62));
        box.Resources["TextControlBorderThemeThicknessFocused"] = new Thickness(0);
    }

    // ---- 確かめる用（本物の鍵は使わない） ----

    /// <summary>焦点のある欄（無ければ、いちばん上）に、意味の無い字を入れる。</summary>
    public void Try(string text)
    {
        var slot = _slots.FirstOrDefault(s => s.Box.FocusState != FocusState.Unfocused) ?? _slots.FirstOrDefault();
        if (slot?.Box is PasswordBox secret) secret.Password = text;
        else if (slot?.Box is TextBox plain) plain.Text = text;
    }

    public void Press() => Store();
    public void Tell() => Tell(0);
}
