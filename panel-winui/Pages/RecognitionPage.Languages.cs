using Kasane.Panel.Controls;
using Kasane.Panel.Services;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;

namespace Kasane.Panel.Pages;

/// <summary>
/// 読む言語（本体の `source_lang`）を、メインの言語とサブの言語に分けて選ぶ所。言語パックが要る言語を選んだら、入れてよいか聞いてから替える。
/// </summary>
public sealed partial class RecognitionPage
{
    bool _showing, _asking, _installing;

    /// <summary>言語パックを入れている間と、入れられなかったときに、メインの行の説明に出す文。</summary>
    string _told = "";

    /// <summary>並べてあるサブの札。</summary>
    string[] _chips = [];

    void BindLanguages()
    {
        foreach (var _ in ReadLanguages.Mains) SourceLang.Items.Add(new ComboBoxItem());
        SourceLang.SelectionChanged += (_, _) =>
        {
            if (_showing || Live.Syncing || SourceLang.SelectedIndex < 0) return;
            var id = ReadLanguages.Mains[SourceLang.SelectedIndex];
            if (id != ReadLanguages.Now.Main) DispatcherQueue.TryEnqueue(() => ChooseMain(id));
        };
        SubMenu.Opening += (_, _) => FillSubs();
        ModelDialogs.Tint(PackLink);
        PackLink.Click += (_, _) => InstallUsed();
        Live.Changed += ShowLanguages;
        Loaded += (_, _) =>
        {
            if (!_installing) _told = "";
            OcrPacks.Refresh(DispatcherQueue, ShowLanguages);
        };
    }

    async void ChooseMain(string id)
    {
        _told = "";
        var keep = $"キャンセルすると、メインは{ReadLanguages.Name(ReadLanguages.Now.Main)}のままです。";
        if (await Ready(id, keep)) Live.Set("source_lang", ReadLanguages.Now.With(id).Text);
        else ShowLanguages();
    }

    async void ChooseSub(string id)
    {
        _told = "";
        if (!await Ready(id, "キャンセルすると、サブの言語は変わりません。")) return;
        Live.Set("source_lang", ReadLanguages.Now.Add(id).Text);
        // 足す所が押せなくなったら、焦点は足した札へ（迷子にしない）
        if (!AddSub.IsEnabled) Remover(id)?.Focus(FocusState.Programmatic);
    }

    void DropSub(string id)
    {
        _told = "";
        Live.Set("source_lang", ReadLanguages.Now.Without(id).Text);
        AddSub.Focus(FocusState.Programmatic);
    }

    /// <summary>いま使っているのに、言語パックの無い言語。</summary>
    static string? Lacking => ReadLanguages.Now.Subs.Prepend(ReadLanguages.Now.Main).FirstOrDefault(id => OcrPacks.Has(id) == false);

    async void InstallUsed()
    {
        _told = "";
        // 入ったら、出している訳を読み直させる（設定は変わらないので、本体には分からない）
        if (Lacking is { } id && await Install(id, "キャンセルしても、今の読み方は変わりません。")) Live.Send("refresh");
    }

    /// <summary>その言語を選べるか。言語パックが無いと読めない言語は、入れてから。</summary>
    async Task<bool> Ready(string id, string keep)
    {
        if (!OcrPacks.Needed(id)) return true;
        ShowLanguages(); // 選択欄は、入るまで今の言語のまま
        return await Install(id, keep);
    }

    async Task<bool> Install(string id, string keep)
    {
        if (_asking || _installing) return false;
        var name = ReadLanguages.Name(id);
        var why = OcrPacks.Needed(id)
            ? $"{name}を読むには、Windows の文字認識（OCR）の言語パックが要ります。"
            : $"今は{name}を英語の OCR で読んでいます。言語パックがあると、アクセントの付いた文字の読み違えが減ります。";
        _asking = true;
        try
        {
            if (!await ModelDialogs.InstallPack(XamlRoot, name, why, keep)) return false;
        }
        finally
        {
            _asking = false;
        }
        _installing = true;
        _told = "言語パックをインストールしています。数分かかることがあります。";
        ShowLanguages();
        try
        {
            (var done, _told) = await OcrPacks.Install(id);
            return done;
        }
        finally
        {
            _installing = false;
            ShowLanguages();
        }
    }

    void ShowLanguages()
    {
        var now = ReadLanguages.Now;
        _showing = true;
        var main = Array.IndexOf(ReadLanguages.Mains, now.Main);
        for (var i = 0; i < ReadLanguages.Mains.Length; i++)
        {
            var item = (ComboBoxItem)SourceLang.Items[i];
            var text = Label(ReadLanguages.Mains[i]);
            if (item.Content as string == text) continue;
            item.Content = text;
            if (i == main) SourceLang.SelectedIndex = -1; // 閉じた選択欄の字は、選び直さないと替わらない
        }
        if (SourceLang.SelectedIndex != main) SourceLang.SelectedIndex = main;
        _showing = false;
        ShowSubs(now.Subs);
        SourceLang.IsEnabled = !_installing;
        AddSub.IsEnabled = !_installing && now.CanAdd.Length > 0;
        MainRow.Description = MainNote(now);
        SubRow.Description = SubNote(now);
        var lacking = Lacking;
        if (lacking is not null) PackLink.Content = $"{ReadLanguages.Name(lacking)}の言語パックをインストール…";
        PackLink.Visibility = lacking is null ? Visibility.Collapsed : Visibility.Visible;
        PackLink.IsEnabled = !_installing;
    }

    /// <summary>選択肢の名前。言語パックが要るなら、そう添える。</summary>
    static string Label(string id)
    {
        var name = ReadLanguages.Name(id) + (id == "en" ? "（標準）" : "");
        if (!OcrPacks.Needed(id)) return name;
        return name.EndsWith('）') ? $"{name[..^1]}、言語パックが必要）" : $"{name}（言語パックが必要）";
    }

    static bool EnglishOnly => Live.Str(Live.Settings, "engine", "deepl") == "local-light";
    const string EnglishOnlyNote = "今の翻訳エンジンは英語しか訳せません。";

    /// <summary>メインの行の説明: いま困ることがあれば 1 つだけ、無ければいつもの説明。</summary>
    string MainNote(ReadLanguages now)
    {
        if (_told.Length > 0) return _told;
        if (now.Main != "en" && EnglishOnly) return EnglishOnlyNote;
        if (now.Main == "auto") return "ウィンドウごとに、英語と、言語パックのある韓国語・中国語から選びます。";
        if (OcrPacks.Needed(now.Main)) return "言語パックが無いので、まだ読めません。";
        if (now.Main != "en" && OcrPacks.Has(now.Main) == false) return "英語の OCR で読みます。アクセントの付いた文字は、読み違えることがあります。";
        if (now.Main != "en" && Live.Str(Live.Settings, "engine", "deepl") == "sarashina") return "Sarashina が公式に対応しているのは英語だけで、訳の質は保証されません。";
        return "画面でいちばん多い言語です。英語のほかは試験的です。";
    }

    static string SubNote(ReadLanguages now)
    {
        if (now.Main == "auto") return "メインが「自動」のときは選べません。";
        if (now.Subs.Length > 0 && EnglishOnly) return EnglishOnlyNote;
        if (now.Subs.FirstOrDefault(OcrPacks.Needed) is { } id) return $"{ReadLanguages.Name(id)}は、言語パックが無いので、まだ読めません。";
        return now.Main switch
        {
            "ko" => "中国語を 1 つ選べます。",
            "zh-Hans" or "zh-Hant" => "韓国語を選べます。",
            _ => "韓国語と中国語を 1 つずつ選べます。",
        };
    }

    void FillSubs()
    {
        SubMenu.Items.Clear();
        foreach (var id in ReadLanguages.Now.CanAdd)
        {
            var item = new MenuFlyoutItem { Text = Label(id), Tag = id };
            item.Click += (_, _) => ChooseSub(id);
            SubMenu.Items.Add(item);
        }
    }

    void ShowSubs(string[] subs)
    {
        if (!subs.SequenceEqual(_chips))
        {
            _chips = subs;
            while (SubLangs.Children[0] != AddSub) SubLangs.Children.RemoveAt(0);
            for (var i = 0; i < subs.Length; i++) SubLangs.Children.Insert(i, Chip(subs[i]));
        }
        foreach (var id in subs)
            if (Remover(id) is { } remove) remove.IsEnabled = !_installing;
    }

    Border Chip(string id)
    {
        var name = ReadLanguages.Name(id);
        var remove = new Button
        {
            Content = new FontIcon { Glyph = "\uE711", FontSize = 10 },
            Style = (Style)Resources["ChipRemove"], VerticalAlignment = VerticalAlignment.Center,
        };
        ToolTipService.SetToolTip(remove, "外す");
        AutomationProperties.SetName(remove, $"{name}を外す");
        remove.Click += (_, _) => DropSub(id);
        var line = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 4 };
        line.Children.Add(new TextBlock { Text = name, VerticalAlignment = VerticalAlignment.Center });
        line.Children.Add(remove);
        return new Border { Tag = id, Child = line, Style = (Style)Resources["LanguageChip"] };
    }

    /// <summary>その言語の札の「外す」。</summary>
    Button? Remover(string id) => SubLangs.Children.OfType<Border>().Where(c => (string)c.Tag == id)
        .SelectMany(c => ((StackPanel)c.Child).Children.OfType<Button>()).FirstOrDefault();
}
