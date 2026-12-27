using Kasane.Panel.Services;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;

namespace Kasane.Panel.Controls;

internal enum ModelAction { None, Download, Resume, Retry, Pause, Remove, Forget, Details, Manage }

internal sealed record ModelLine(string Status, string Note = "", ModelAction Action = ModelAction.None,
    string? Details = null, bool Warning = false, bool Disabled = false, double? Fraction = null, bool CanForget = false,
    bool CanRemove = false)
{
    public ModelAction MoreAction => (CanRemove, CanForget, Details != null && Action != ModelAction.Details) switch
    {
        (true, false, false) => ModelAction.Remove,
        (false, true, false) => ModelAction.Forget,
        (false, false, true) => ModelAction.Details,
        (false, false, false) => ModelAction.None,
        _ => ModelAction.Manage,
    };
}

public sealed partial class ModelRow : UserControl
{
    internal const double WideWidth = 640;
    readonly Engine _engine;
    internal string StateText => _line.Status;
    bool _compact;
    ModelLine _line = new("");
    bool _rendered;
    bool _npu;

    internal ModelRow(Engine engine, Action pick, Action<ModelAction, string?> act)
    {
        InitializeComponent();
        _engine = engine;
        Title.Text = SmallTitle.Text = Short(engine.Id);
        AutomationProperties.SetName(Pick, engine.Name);
        ModelDialogs.Tint(More);
        Pick.Click += (_, _) => pick();
        ActionButton.Click += (_, _) => act(_line.Action, _line.Details);
        More.Click += (_, _) => act(_line.MoreAction, _line.Details);
        SizeChanged += (_, e) =>
        {
            var compact = e.NewSize.Width < WideWidth;
            if (_compact == compact) return;
            _compact = compact;
            ArrangeRow();
            SetText();
        };
        ArrangeRow();
    }

    /// <summary>一覧での短い名前（「ローカル（高速）」の「高速」）。</summary>
    internal static string Short(string id) =>
        Engines.All.First(e => e.Id == id).Name.Replace("ローカル（", "").TrimEnd('）');

    // 状態ごとに列を増減させない。狭いときは、説明と操作を下段に移す。
    void ArrangeRow()
    {
        Surface.Height = _compact ? 104 : 80;
        Wide.Visibility = _compact ? Visibility.Collapsed : Visibility.Visible;
        Narrow.Visibility = _compact ? Visibility.Visible : Visibility.Collapsed;
        Current.VerticalAlignment = Status.VerticalAlignment = VerticalAlignment.Top;
        Current.Margin = new Thickness(15, _compact ? 12 : 29, 0, 0);
        Status.Margin = _compact ? new Thickness(0, 12, 15, 0) : new Thickness(0, 19, 127, 0); // 名前と同じ高さ
        Status.TextAlignment = _compact ? TextAlignment.Right : TextAlignment.Left;
        Note.Width = _compact ? double.NaN : 160;
        Note.Margin = _compact ? new Thickness(47, 0, 135, 15) : new Thickness(0, 0, 127, 18); // 説明と同じ高さ
        Note.HorizontalAlignment = _compact ? HorizontalAlignment.Stretch : HorizontalAlignment.Right;
        Progress.Margin = _compact ? new Thickness(47, 0, 135, 6) : new Thickness(0, 0, 147, 9);
        Progress.Width = _compact ? double.NaN : 140;
        Progress.HorizontalAlignment = _compact ? HorizontalAlignment.Stretch : HorizontalAlignment.Right;
        // 広いときは状態のすぐ下。説明は消さない
        More.Width = _compact ? double.NaN : 160;
        More.HorizontalAlignment = _compact ? HorizontalAlignment.Left : HorizontalAlignment.Right;
        More.Margin = _compact ? new Thickness(47, 0, 0, 15) : new Thickness(0, 0, 127, 18);
        ActionButton.VerticalAlignment = _compact ? VerticalAlignment.Bottom : VerticalAlignment.Center;
        ActionButton.Margin = new Thickness(0, 0, 15, _compact ? 10 : 0);
    }

    internal void Show(ModelLine line, bool current, bool preview)
    {
        Current.Visibility = current ? Visibility.Visible : Visibility.Collapsed;
        Fade.To(Preview, preview ? 1 : 0, 150);
        if (_rendered && _line == line && _npu == LocalEngines.Npu) return;
        _npu = LocalEngines.Npu;
        _line = line;
        _rendered = true;
        SetText();
        Progress.Visibility = line.Fraction.HasValue ? Visibility.Visible : Visibility.Collapsed;
        Progress.Value = line.Fraction ?? 0;
        More.Visibility = line.MoreAction == ModelAction.None ? Visibility.Collapsed : Visibility.Visible;
        More.Content = line.MoreAction switch
        {
            ModelAction.Remove => "導入済みを削除…",
            ModelAction.Forget => "途中の分を削除…",
            ModelAction.Manage => line.Details == null ? "削除する分を選択…" : "詳細・削除…",
            _ => "詳細",
        };
        ActionButton.Visibility = line.Action == ModelAction.None ? Visibility.Collapsed : Visibility.Visible;
        ActionButton.IsEnabled = !line.Disabled;
        ActionButton.Content = line.Action switch
        {
            ModelAction.Download => "ダウンロード…",
            ModelAction.Pause => "中断",
            ModelAction.Resume => "再開…",
            ModelAction.Retry => "再試行…",
            ModelAction.Remove => "削除…",
            ModelAction.Details => "詳細",
            _ => "",
        };
        var accent = line.Action is ModelAction.Download or ModelAction.Resume or ModelAction.Retry;
        var style = (Style)Application.Current.Resources[accent ? "AccentButtonStyle" : "DefaultButtonStyle"];
        if (ActionButton.Style != style) ActionButton.Style = style;
        AutomationProperties.SetItemStatus(Pick, $"{line.Status} {line.Note}");
    }

    void SetText()
    {
        var cpu = _engine.Id == LocalEngines.Fallback;
        var npu = LocalEngines.Npu;
        var description = _engine.Id switch
        {
            "local-light" => "すぐ使えます",
            "local" => npu ? "GPU と NPU を併用" : "GPU を使用",
            "local-npu" => "GPU を使いません",
            _ => "GPU メモリ 約 9 GB",
        };
        var speed = _engine.Id == "local-quality"
            ? npu ? "NPU で下訳を先に表示・あとで置き換え" : "GPU で翻訳・下訳なし"
            : _engine.Speed;
        var parts = speed.Split('・', 2);
        Speed1.Text = parts[0];
        Speed2.Text = parts.ElementAtOrDefault(1) ?? "";
        SmallSpeed.Text = speed.Replace('・', '　');
        var more = _line.MoreAction != ModelAction.None;
        Description.Text = description;
        Status.Text = _line.Status;
        Status.Foreground = Look.Brush(_line.Warning ? "CautionBrush" : "Text1Brush");
        Note.Text = more ? "" : _compact && _line.Note.Length == 0 ? description : _line.Note;
        AutomationProperties.SetHelpText(Pick, cpu ? "CPU のみ。訳の質は少し下がります。" : $"{description}。{speed}");
    }
}
