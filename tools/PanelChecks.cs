using Kasane.Panel.Services;
using Microsoft.UI.Xaml;

// 専用ビルドのみ。実際の WinUI の画面と、通常の終了経路を使う。
namespace Kasane.Panel
{
    public partial class App
    {
        async void CheckPanel(string[] args)
        {
            var dir = Environment.GetEnvironmentVariable("KASANE_HOME");
            if (args.Contains("--page"))
            {
                // 写真を撮るとき。何も確かめず、ふつうに開く
                if (Array.IndexOf(args, "--sample-path") is not (var at and >= 0) || at + 1 >= args.Length) return;
                await Task.Delay(1000); // 窓ができるまで
                await _window!.PlaySample(args[at + 1], dir);
                return;
            }
            if (string.IsNullOrEmpty(dir) || MainWindow.TestScreenAt() is null ||
                !File.Exists(Path.Combine(dir, "panel-test.tmp")) ||
                Environment.GetEnvironmentVariable("KASANE_TRY") is null)
                Environment.Exit(2);

            var log = Path.Combine(dir, "result.txt");
            void Check(bool pass, string detail) =>
                File.AppendAllText(log, $"{(pass ? "OK" : "FAIL")} {detail}\n");
            try
            {
                await Task.Delay(1000);
                if (args.Contains("--neo") != (_neo is not null)) throw new InvalidOperationException("wrong window");
                if (_neo is { } neo) await neo.CheckHome(Check);
                else if (args.Contains("--languages")) await _window!.CheckLanguages(Check);
                else if (args.Contains("--samples")) await _window!.CheckSamples(Check);
                else if (args.Contains("--looks")) await _window!.CheckLooks(Check);
                else await _window!.CheckPane(args, Check);
                File.AppendAllText(log, "DONE\n");
                ((Window?)_neo ?? _window!).Close();
            }
            catch (Exception e)
            {
                File.AppendAllText(log, $"FAIL {e}\n");
                Environment.Exit(1);
            }
        }
    }

    public sealed partial class MainWindow
    {
        internal async Task CheckPane(string[] args, Action<bool, string> check)
        {
            // 初回レイアウト後、保存した開閉状態が適用されてから測る。
            for (int i = 0; !_paneReady && i < 100; i++) await Task.Delay(50);
            check(_paneReady, "pane initialized");
            bool open = args.Contains("--initial-open");
            async Task Bounds(string step)
            {
                // アニメーションが終わってから、安定した位置で判定する。
                await Task.Delay(800);
                var left = Pages.TransformToVisual(Root).TransformPoint(default).X;
                var right = left + Pages.ActualWidth;
                var expected = open ? Nav.OpenPaneLength : Nav.CompactPaneLength;
                check(Nav.IsPaneOpen == open && Pages.ActualWidth > 0 &&
                    Math.Abs(left - expected) < 2 && Math.Abs(right - Root.ActualWidth) < 2,
                    $"{step}: open={Nav.IsPaneOpen} left={left:F1}/{expected} right={right:F1}/{Root.ActualWidth:F1}");
            }

            await Bounds("startup");
            foreach (var page in new[] { "home", "engine", "display" })
            {
                Go(page);
                Nav.IsPaneOpen = open = !open;
                await Bounds(page);
            }
            // 幅が狭いときのメニューは本文に重なる。広げると直前の状態に戻る。
            var size = AppWindow.Size;
            var scale = Root.XamlRoot.RasterizationScale;
            var saved = open;
            AppWindow.Resize(new((int)(620 * scale), size.Height));
            open = false;
            await Bounds("narrow");
            AppWindow.Resize(size);
            open = saved;
            await Bounds("restore");
            Nav.IsPaneOpen = !open; // 開閉中に終了
        }
    }

    public sealed partial class MainWindow
    {
        internal async Task CheckLanguages(Action<bool, string> check)
        {
            Services.ReadLanguages.Check(check);
            Go("recognition");
            await Task.Delay(500);
            await RecognitionPage.CheckLanguages(check);

            // 確認の窓を出したまま、窓を狭めても、文が右で切れない
            var root = Content.XamlRoot;
            var asked = Controls.ModelDialogs.InstallPack(root, "ロシア語", "ロシア語を読むには、Windows の文字認識（OCR）の言語パックが要ります。", "");
            await Task.Delay(600);
            AppWindow.Resize(new((int)(420 * root.RasterizationScale), (int)(640 * root.RasterizationScale)));
            await Task.Delay(400);
            var dialog = Microsoft.UI.Xaml.Media.VisualTreeHelper.GetOpenPopupsForXamlRoot(root).Select(p => p.Child).OfType<Microsoft.UI.Xaml.Controls.ContentDialog>().First();
            var body = (FrameworkElement)dialog.Content;
            var right = body.TransformToVisual(Content).TransformPoint(new(body.ActualWidth, 0)).X;
            check(right <= root.Size.Width - 24, $"dialog in a narrow window: right {right:F0} of {root.Size.Width:F0}");
            dialog.Hide();
            await asked;
        }
    }

    public sealed partial class MainWindow
    {
        /// <summary>表示の頁の見本を、手で引くのと同じ道筋で動かす（撮って見比べるため）。</summary>
        internal async Task PlaySample(string path, string? dir)
        {
            await Task.Delay(1500);
            await DisplayPage.PlaySample(path, dir);
        }

        internal async Task CheckSamples(Action<bool, string> check)
        {
            Go("display");
            await Task.Delay(500);
            await DisplayPage.CheckSamples(check);
            DeveloperPage.CheckMotion(check);
        }

        /// <summary>頁の縁と、タブの横の説明の場所。</summary>
        internal async Task CheckLooks(Action<bool, string> check)
        {
            SampleLayout.Check(check);
            Controls.Melt.Check(check);
            // 頁の読み込みが終わるまで待つ（忙しい PC では、決めた時間だけでは足りず、親の無いボタンを調べて落ちた。2027-01-02）
            async Task Open(string tag, FrameworkElement page)
            {
                Go(tag);
                for (var i = 0; i < 400 && !page.IsLoaded; i++) await Task.Delay(50);
                await Task.Delay(500);
            }
            await Open("home", HomePage);
            await HomePage.CheckRequests(check);
            await Open("engine", EnginePage);
            await EnginePage.CheckLead(check);
            await Open("display", DisplayPage);
            await DisplayPage.CheckEdge(check);
            // 外観は、スタイルと明るさのどの組にも、開いたまま変えられる
            var (style, mode) = (Look.Style, Look.Mode);
            foreach (var (next, name) in Look.Styles)
                foreach (var light in new[] { LookMode.Dark, LookMode.Light, LookMode.Dark })
                {
                    Look.Set(next);
                    Look.Set(light);
                    await Task.Delay(150);
                    check(Look.Style == next && Look.Dark == (light == LookMode.Dark), $"look: {name} {light}");
                }
            Look.Set(style);
            Look.Set(mode);
        }
    }

    public sealed partial class NeoWindow
    {
        internal Task CheckHome(Action<bool, string> check) => _page.CheckHome(check);
    }
}

namespace Kasane.Panel.Pages
{
    public sealed partial class RecognitionPage
    {
        internal async Task CheckLanguages(Action<bool, string> check)
        {
            string Saved() => Live.Str(Live.Settings, "source_lang", "en");
            string Chips() => string.Join(' ', SubLangs.Children.OfType<Microsoft.UI.Xaml.Controls.Border>().Select(c => (string)c.Tag));
            void Press(Microsoft.UI.Xaml.Controls.Button button) =>
                ((Microsoft.UI.Xaml.Automation.Provider.IInvokeProvider)new Microsoft.UI.Xaml.Automation.Peers.ButtonAutomationPeer(button)).Invoke();
            void State(string step, string saved, string chips, bool more)
            {
                check(Saved() == saved && Chips() == chips && AddSub.IsEnabled == more && SourceLang.SelectedIndex == Array.IndexOf(ReadLanguages.Mains, ReadLanguages.Of(saved).Main),
                    $"{step}: saved '{Saved()}' chips '{Chips()}' add {AddSub.IsEnabled} main {SourceLang.SelectedIndex}");
            }
            async Task Add(string id)
            {
                FillSubs();
                var item = SubMenu.Items.OfType<Microsoft.UI.Xaml.Controls.MenuFlyoutItem>().FirstOrDefault(i => (string)i.Tag == id);
                check(item is not null, $"menu has {id}");
                if (item is not null) ChooseSub(id);
                await Task.Delay(150);
            }
            async Task<bool> Until(Func<bool> done)
            {
                for (var i = 0; i < 60 && !done(); i++) await Task.Delay(50);
                return done();
            }
            // この PC に入っている OCR に左右されないように、入っている言語を決めておく
            OcrPacks.Pretend("en-US", "ko", "zh-Hans-CN");
            Live.Set("source_lang", "en");
            await Until(() => MainRow.ActualHeight > 0);
            UpdateLayout();
            State("start", "en", "", true);
            var (main, subs) = (MainRow.ActualHeight, SubRow.ActualHeight);
            void Still(string step)
            {
                UpdateLayout();
                check(MainRow.ActualHeight == main && SubRow.ActualHeight == subs, $"{step}: heights {MainRow.ActualHeight}/{main} {SubRow.ActualHeight}/{subs}");
            }
            await Add("ko");
            State("add ko", "en+ko", "ko", true);
            Still("add ko");
            await Add("zh-Hans");
            State("add zh-Hans", "en+ko+zh-Hans", "ko zh-Hans", false);
            Still("add zh-Hans");
            SourceLang.SelectedIndex = Array.IndexOf(ReadLanguages.Mains, "de");
            await Task.Delay(150);
            State("main de", "de+ko+zh-Hans", "ko zh-Hans", false);
            Still("main de");
            SourceLang.SelectedIndex = Array.IndexOf(ReadLanguages.Mains, "ko");
            await Task.Delay(150);
            State("main ko", "ko+zh-Hans", "zh-Hans", false);
            Press(SubLangs.Children.OfType<Microsoft.UI.Xaml.Controls.Border>().Select(c => ((Microsoft.UI.Xaml.Controls.StackPanel)c.Child).Children.OfType<Microsoft.UI.Xaml.Controls.Button>().First()).First());
            await Task.Delay(150);
            State("remove", "ko", "", true);
            SourceLang.SelectedIndex = Array.IndexOf(ReadLanguages.Mains, "auto");
            await Task.Delay(150);
            State("auto", "auto", "", false);
            Still("auto");
            // いちばん狭い窓でも、操作は行からはみ出さず、状態で高さも変わらない
            Live.Set("source_lang", "en");
            Width = 320;
            await Task.Delay(300);
            (main, subs) = (MainRow.ActualHeight, SubRow.ActualHeight);
            foreach (var value in new[] { "en", "en+ko", "en+ko+zh-Hans", "de+ko+zh-Hans", "auto" })
            {
                Live.Set("source_lang", value);
                await Task.Delay(150);
                foreach (var (part, row) in new (FrameworkElement, Controls.SettingRow)[] { (SourceLang, MainRow), (SubLangs, SubRow) })
                {
                    var right = part.TransformToVisual(row).TransformPoint(new(part.ActualWidth, 0)).X;
                    check(right <= row.ActualWidth - row.Padding.Right + 0.5, $"narrow {value}: right {right:F1} of {row.ActualWidth:F1}");
                }
                Still("narrow " + value);
            }
            Width = double.NaN;
            await Task.Delay(300);
            (main, subs) = (MainRow.ActualHeight, SubRow.ActualHeight);
            check(SourceLang.Width == 300 && SubLangs.Width == 300, $"wide again {SourceLang.Width} {SubLangs.Width}");

            // 知らない値は英語として見せるだけで、書き換えない
            Live.Set("source_lang", "xx");
            await Task.Delay(150);
            check(Saved() == "xx" && SourceLang.SelectedIndex == 0, $"unknown stays: '{Saved()}' {SourceLang.SelectedIndex}");

            // ラテン文字の言語は、英語の OCR も無いときだけ、言語パックが要る
            foreach (var (have, needed) in new[] { ("en-GB", "ko zh-Hans zh-Hant ru"), ("ko", "en zh-Hans zh-Hant de fr es it pt ru"), ("de-DE", "en ko zh-Hans zh-Hant fr es it pt ru") })
            {
                OcrPacks.Pretend(have);
                var found = string.Join(' ', ReadLanguages.Mains.Where(OcrPacks.Needed));
                check(found == needed, $"with {have} needed '{found}'");
            }
            OcrPacks.Pretend("en-US", "ko", "zh-Hans-CN");

            // 言語パックが要る言語は、名前にそう添える。入ったら、閉じた選択欄の表示からも消える
            string Shown() => string.Join(' ', Texts(SourceLang));
            static IEnumerable<string> Texts(DependencyObject at)
            {
                for (var i = 0; i < Microsoft.UI.Xaml.Media.VisualTreeHelper.GetChildrenCount(at); i++)
                {
                    var child = Microsoft.UI.Xaml.Media.VisualTreeHelper.GetChild(at, i);
                    if (child is Microsoft.UI.Xaml.Controls.TextBlock { Visibility: Visibility.Visible, Text.Length: > 1 } text) yield return text.Text;
                    foreach (var more in Texts(child)) yield return more;
                }
            }
            foreach (var (have, value, shown) in new[]
            {
                ("ko", "ru", "ロシア語（言語パックが必要）"), ("ru-RU", "ru", "ロシア語"), ("ko", "zh-Hant", "中国語（繁体字、言語パックが必要）"),
                ("zh-TW", "zh-Hant", "中国語（繁体字）"), ("ko", "en", "英語（標準、言語パックが必要）"), ("en-US", "en", "英語（標準）"),
            })
            {
                OcrPacks.Pretend(have);
                Live.Set("source_lang", value);
                ShowLanguages();
                await Task.Delay(100);
                check(Shown() == shown, $"with {have} shown '{Shown()}'");
            }
            OcrPacks.Pretend("en-US", "ko", "zh-Hans-CN");

            // 言語パックを入れる代わりに動かす物: code を返す。0 なら、入っている言語が after になる
            string? ran = null;
            var (code, during) = (1223, "");
            string[] had = ["en-US", "ko", "zh-Hans-CN"], after = had;
            OcrPacks.Run = async capability =>
            {
                ran = capability;
                await Task.Delay(100);
                during = $"{MainRow.Description} {SourceLang.IsEnabled} {AddSub.IsEnabled} {PackLink.IsEnabled} {MainRow.ActualHeight == main}";
                if (code == 0) OcrPacks.Pretend(after);
                return code;
            };
            Microsoft.UI.Xaml.Controls.ContentDialog? Open() => Microsoft.UI.Xaml.Media.VisualTreeHelper.GetOpenPopupsForXamlRoot(XamlRoot)
                .Select(p => p.Child).OfType<Microsoft.UI.Xaml.Controls.ContentDialog>().FirstOrDefault();
            async Task Answer(string name, string part)
            {
                await Until(() => Open() is not null);
                var dialog = Open();
                check(dialog is { DefaultButton: Microsoft.UI.Xaml.Controls.ContentDialogButton.None } && (string)dialog.Title == $"{name}の言語パックをインストールしますか", $"asked: {dialog?.Title}");
                if (dialog is null) return;
                await Task.Delay(300);
                Press((Microsoft.UI.Xaml.Controls.Button)Find(dialog, part)!);
                check(await Until(() => Open() is null && !_asking && !_installing), "closed");
                await Task.Delay(100);
            }
            static FrameworkElement? Find(DependencyObject at, string name)
            {
                for (var i = 0; i < Microsoft.UI.Xaml.Media.VisualTreeHelper.GetChildrenCount(at); i++)
                {
                    var child = Microsoft.UI.Xaml.Media.VisualTreeHelper.GetChild(at, i);
                    if (child is FrameworkElement e && e.Name == name) return e;
                    if (Find(child, name) is { } found) return found;
                }
                return null;
            }

            // 言語パックの要る言語を選ぶ: 聞くだけで、入るまで設定は変えない
            Live.Set("source_lang", "en");
            void Pick() => SourceLang.SelectedIndex = Array.IndexOf(ReadLanguages.Mains, "ru");
            Pick();
            await Task.Delay(100);
            State("ask", "en", "", true);
            await Answer("ロシア語", "CloseButton");
            check(ran is null, "cancel: nothing ran");
            State("cancel", "en", "", true);
            Pick();
            await Answer("ロシア語", "PrimaryButton");
            check(ran == "Language.OCR~~~ru-RU~0.0.1.0", $"ran {ran}");
            State("refused by Windows", "en", "", true);
            (code, after) = (0, [.. had, "ru-RU"]);
            Pick();
            await Answer("ロシア語", "PrimaryButton");
            State("installed", "ru", "", true);

            // 知らせはどれも取ってある 2 行に収まり、出ても下の行は動かない。いちばん狭い窓と、横に並ぶいちばん狭い幅で
            var command = Path.Combine(Environment.GetEnvironmentVariable("KASANE_HOME")!, "command.json");
            foreach (var row in new[] { 0, 597 })
            {
                Width = row == 0 ? 320 : 700;
                await Task.Delay(200);
                if (row != 0) Width += row - MainRow.ActualWidth;
                OcrPacks.Pretend(had);
                Live.SetMany(("engine", "deepl"), ("source_lang", "en"));
                await Task.Delay(200);
                (main, subs) = (MainRow.ActualHeight, SubRow.ActualHeight);
                var beside = SourceLang.TransformToVisual(MainRow).TransformPoint(default).X > 240;
                check(beside == (row != 0), $"row {MainRow.ActualWidth:F0}: beside {beside}");
                foreach (var (engine, value, about, note) in new[]
                {
                    ("deepl", "de", MainRow, "英語の OCR で読みます"), ("deepl", "ru", MainRow, "まだ読めません"), ("deepl", "auto", MainRow, "言語パックのある"),
                    ("sarashina", "ko", MainRow, "Sarashina"), ("local-light", "ko", MainRow, "英語しか訳せません"), ("local-light", "en", MainRow, "いちばん多い"),
                    ("local-light", "en+ko", SubRow, "英語しか訳せません"), ("deepl", "en+zh-Hant", SubRow, "まだ読めません"), ("deepl", "auto", SubRow, "選べません"),
                })
                {
                    Live.SetMany(("engine", engine), ("source_lang", value));
                    await Task.Delay(100);
                    check(about.Description.Contains(note), $"note {engine} {value}: {about.Description}");
                    Still($"row {row} {engine} {value}");
                }

                // 使っている言語の言語パックは、見出しの右のリンクから入れる。入ったら、本体に読み直させる（2 つ目の幅では、いちばん長い知らせだけ）
                foreach (var (result, found, told) in new[]
                {
                    (1223, false, "英語の OCR で読みます"), (unchecked((int)0x800F0954), false, "0x800F0954"), (3010, false, "再起動"), (0, false, "開き直す"), (0, true, "いちばん多い"),
                })
                {
                    if (row != 0 && told != "0x800F0954") continue;
                    OcrPacks.Pretend(had);
                    Live.SetMany(("engine", "deepl"), ("source_lang", "de+ko"));
                    await Task.Delay(100);
                    check(PackLink.Visibility == Visibility.Visible && PackLink.Content as string == "ドイツ語の言語パックをインストール…", $"link: {PackLink.Visibility} {PackLink.Content}");
                    (ran, code, after) = (null, result, found ? [.. had, "de-DE"] : had);
                    File.Delete(command);
                    ((Microsoft.UI.Xaml.Automation.Provider.IInvokeProvider)new Microsoft.UI.Xaml.Automation.Peers.HyperlinkButtonAutomationPeer(PackLink)).Invoke();
                    await Answer("ドイツ語", "PrimaryButton");
                    check(ran == "Language.OCR~~~de-DE~0.0.1.0" && during == "言語パックをインストールしています。数分かかることがあります。 False False False True", $"ran {ran}, during: {during}");
                    check(MainRow.Description.Contains(told), $"told {result:X}: {MainRow.Description}");
                    Still($"row {row} link {result:X}");
                    check(Saved() == "de+ko" && PackLink.Visibility == (found ? Visibility.Collapsed : Visibility.Visible), $"after {result:X}: {Saved()} link {PackLink.Visibility}");
                    var sent = await Until(() => File.Exists(command) || !found);
                    check(sent && File.Exists(command) == found && (!found || File.ReadAllText(command).Contains("\"refresh\"")), $"asked to read again: {File.Exists(command)}");
                }
            }
            Width = double.NaN;
        }
    }

    public sealed partial class HomePage
    {
        /// <summary>再認識・再翻訳・消去のボタンは、いちばん狭い窓でも収まり、押した物だけを本体に頼む。</summary>
        internal async Task CheckRequests(Action<bool, string> check)
        {
            Microsoft.UI.Xaml.Controls.Button[] buttons = [Refresh, Retranslate, ClearMemory];
            check(buttons.All(one => !one.IsEnabled), "requests wait for kasane");
            foreach (var (width, lines) in new[] { (356.0, 2), (560, 1), (900, 1) })
            {
                Width = width;
                UpdateLayout();
                await Task.Delay(50);
                var row = (FrameworkElement)Refresh.Parent;
                var at = buttons.Select(one => one.TransformToVisual(row).TransformBounds(new(0, 0, one.ActualWidth, one.ActualHeight))).ToArray();
                check(at.All(one => one.Right <= row.ActualWidth + 0.5) && row.ActualWidth <= width && at.Select(one => one.Y).Distinct().Count() == lines,
                    $"requests at {width}: {string.Join(" ", at.Select(one => $"{one.X:F0}-{one.Right:F0},{one.Y:F0}"))} of {row.ActualWidth:F0}");
            }
            Width = double.NaN;
            var command = Path.Combine(Environment.GetEnvironmentVariable("KASANE_HOME")!, "command.json");
            foreach (var (button, asked) in new[] { (Refresh, "refresh"), (Retranslate, "retranslate") })
            {
                File.Delete(command);
                button.IsEnabled = true;
                ((Microsoft.UI.Xaml.Automation.Provider.IInvokeProvider)new Microsoft.UI.Xaml.Automation.Peers.ButtonAutomationPeer(button)).Invoke();
                for (var i = 0; !File.Exists(command) && i < 40; i++) await Task.Delay(50);
                var sent = File.Exists(command) ? File.ReadAllText(command) : "";
                check(sent.Contains($"\"{asked}\""), $"{button.Content}: {sent}");
                button.IsEnabled = false;
            }
        }
    }

    public sealed partial class DeveloperPage
    {
        /// <summary>見本のアニメーションの選択肢: 上が小（標準）、下が大。</summary>
        internal void CheckMotion(Action<bool, string> check)
        {
            List<string> found = [];
            foreach (var i in new[] { 1, 0 })
            {
                SampleMotion.SelectedIndex = i;
                found.Add($"{((string)SampleMotion.Items[i])[..1]} {Prefs.SampleMotion}");
            }
            check(string.Join(", ", found) == "大 water, 小 film", $"the choices on the developer page: {string.Join(", ", found)}");
        }
    }

    public sealed partial class EnginePage
    {
        /// <summary>タブの横の説明は、細い線で区切る。横に入らない幅では、線を出さずにタブの下へ移す。</summary>
        internal async Task CheckLead(Action<bool, string> check)
        {
            Windows.Foundation.Rect Of(FrameworkElement one) => one.TransformToVisual(TabRow).TransformBounds(new(0, 0, one.ActualWidth, one.ActualHeight));
            static IEnumerable<DependencyObject> Inside(DependencyObject top)
            {
                for (var i = 0; i < Microsoft.UI.Xaml.Media.VisualTreeHelper.GetChildrenCount(top); i++)
                {
                    var child = Microsoft.UI.Xaml.Media.VisualTreeHelper.GetChild(top, i);
                    yield return child;
                    foreach (var one in Inside(child)) yield return one;
                }
            }
            for (var i = 0; i < 100 && !Inside(NetTab).OfType<Microsoft.UI.Xaml.Controls.TextBlock>().Any(); i++) await Task.Delay(50);
            var label = Inside(NetTab).OfType<Microsoft.UI.Xaml.Controls.TextBlock>().First();
            foreach (var (width, beside) in new[] { (900.0, true), (360.0, false), (900.0, true) })
            {
                Width = width;
                await Task.Delay(300);
                UpdateLayout();
                var line = FindName("LeadLine") as Microsoft.UI.Xaml.Controls.Border;
                var (tab, note) = (Of(label), Of(Lead));
                var shown = line?.BorderThickness.Left > 0;
                if (beside)
                    check(shown && Math.Abs(Of(line!).Left - tab.Right - 32) < 1 && Math.Abs(note.Left - Of(line!).Left - 13) < 1 && note.Top < tab.Bottom,
                        $"width {width}: tab {tab.Right:F0}, line {(shown ? Of(line!).Left : -1):F0}, note {note.Left:F0}");
                else check(!shown && note.Top > tab.Bottom && Math.Abs(note.Left - Of(LocalTab).Left - 12) < 1, $"width {width}: below {note.Top:F0} > {tab.Bottom:F0}, line {shown}");
            }
            check(Lead.FontSize == 12, $"note {Lead.FontSize}px");
            Width = double.NaN;
        }
    }

    public sealed partial class DisplayPage
    {
        /// <summary>見本の帯の下に段が無く、送った設定の行は、上の縁で少しずつ消える。</summary>
        internal async Task CheckEdge(Action<bool, string> check)
        {
            async Task<double> Step()
            {
                // 見本も行も無い、右の余白の 1 列で、上下に隣り合う画素の差をみる
                var page = Look.ContentColor();
                var picture = new Microsoft.UI.Xaml.Media.Imaging.RenderTargetBitmap();
                await picture.RenderAsync(PageFrame);
                var data = System.Runtime.InteropServices.WindowsRuntime.WindowsRuntimeBufferExtensions.ToArray(await picture.GetPixelsAsync());
                var k = XamlRoot.RasterizationScale;
                var (top, end) = ((int)((NameRow.ActualHeight + 4) * k), (int)((NameRow.ActualHeight + Stage.ActualHeight + 30) * k));
                var x = (int)((PageFrame.ActualWidth - 24) * k);
                double Light(int y)
                {
                    var i = (y * picture.PixelWidth + x) * 4;
                    var clear = 1 - data[i + 3] / 255.0;
                    return (data[i] + page.B * clear + data[i + 1] + page.G * clear + data[i + 2] + page.R * clear) / 3;
                }
                var most = 0.0;
                for (var y = top; y < end; y++) most = Math.Max(most, Math.Abs(Light(y + 1) - Light(y)));
                check(Math.Abs(Light(top) - Light(end)) > 4, $"the band is still there: {Light(top):F0} {Light(end):F0}");
                return most;
            }
            foreach (var (style, mode) in new[] { (LookStyle.Paper, LookMode.Dark), (LookStyle.Paper, LookMode.Light), (LookStyle.Standard, LookMode.Dark) })
            {
                Look.Set(style);
                Look.Set(mode);
                await Task.Delay(400);
                var step = await Step();
                check(step < 3, $"{style} {mode}: largest step under the samples {step:F1}");
            }
            var fade = FindName("ScrollFade") as FrameworkElement;
            async Task At(double offset, double opacity)
            {
                PageScroller.ChangeView(null, offset, null, true);
                await Task.Delay(300);
                check(fade is { IsHitTestVisible: false } && Math.Abs(fade.Opacity - opacity) < 0.02, $"scrolled {PageScroller.VerticalOffset:F0}: fade {fade?.Opacity ?? -1:F2} (expected {opacity})");
            }
            await At(0, 0);
            await At(8, 0.5);
            await At(120, 1);
            await At(0, 0);
        }

        /// <summary>
        /// 見本を、手で引くのと同じ道筋で動かし、コマごとの時刻・状態・かかった時間を書き出す。path は "ミリ秒:dx,dy;…" で、最後の点で手を放す。
        /// 先頭が "tall " なら縦長の見本。
        /// </summary>
        internal async Task PlaySample(string path, string? dir)
        {
            var tall = path.StartsWith("tall ");
            var one = tall ? _tall : _left;
            var points = path[(tall ? 5 : 0)..].Split(';').Select(at => at.Split(':', ',')).Select(p => (At: double.Parse(p[0]), X: double.Parse(p[1]), Y: double.Parse(p[2]))).ToArray();
            var log = new List<string>();
            PreviewGrab(tall);
            if (dir is not null) File.WriteAllText(Path.Combine(dir, "path-start"), "");
            await Task.Delay(200); // 撮る側が気づくまで
            var clock = System.Diagnostics.Stopwatch.StartNew();
            var (held, ended) = (true, new TaskCompletionSource());
            void Step(object? sender, object e)
            {
                var now = clock.Elapsed.TotalMilliseconds;
                log.Add($"{System.Diagnostics.Stopwatch.GetTimestamp()} {now:F1} {one.Pull.Mode} {one.Echoes.Count}");
                var next = Array.FindIndex(points, p => p.At > now);
                if (held && next > 0)
                {
                    var (a, b) = (points[next - 1], points[next]);
                    var part = (now - a.At) / (b.At - a.At);
                    PreviewMove(a.X + (b.X - a.X) * part, a.Y + (b.Y - a.Y) * part, tall);
                }
                else if (held)
                {
                    held = false;
                    PreviewRelease(tall);
                }
                else if (!_running) ended.TrySetResult();
            }
            void Took(object? sender, Microsoft.UI.Xaml.Media.RenderedEventArgs e)
            {
                if (log.Count > 0) log[^1] += $" {e.FrameDuration.TotalMilliseconds:F1}";
            }
            Microsoft.UI.Xaml.Media.CompositionTarget.Rendering += Step;
            Microsoft.UI.Xaml.Media.CompositionTarget.Rendered += Took;
            await Task.WhenAny(ended.Task, Task.Delay(9000));
            Microsoft.UI.Xaml.Media.CompositionTarget.Rendering -= Step;
            Microsoft.UI.Xaml.Media.CompositionTarget.Rendered -= Took;
            if (dir is not null) File.WriteAllLines(Path.Combine(dir, "path-frames.txt"), log);
        }

        /// <summary>見本の横の一言と、背景の桟橋。狭いとき（いまの頁）と、広いときで。</summary>
        async Task CheckNote(Action<bool, string> check)
        {
            async Task Still()
            {
                for (var i = 0; i < 60; i++)
                {
                    await Task.Delay(50);
                    if (!_running) break;
                }
                UpdateLayout();
            }
            double Top(FrameworkElement one) => one.TransformToVisual(Front).TransformPoint(default).Y;
            double Low(FrameworkElement one) => Top(one) + one.ActualHeight;
            void Fold() => ((Microsoft.UI.Xaml.Automation.Provider.IInvokeProvider)new Microsoft.UI.Xaml.Automation.Peers.ButtonAutomationPeer((Microsoft.UI.Xaml.Controls.Button)WindowMarks.Children[0])).Invoke();
            var part = _part;
            foreach (var wide in new[] { false, true })
            {
                var name = wide ? "wide page" : "usual page";
                if (wide) (Width, Height) = (1300, 860);
                await Still();
                // どの行の説明も、切れずに入る。下の端は横長の見本にそろったまま
                var (cut, off, tallest) = ("", "", 0.0);
                foreach (var tab in new[] { "how", "look", "fit" })
                {
                    ShowPart(tab);
                    await Still();
                    foreach (var row in Rows(Body).Where(r => r.Description is { Length: > 0 } && Shown(r)))
                    {
                        Say(row.Description);
                        await Still();
                        if (SideText.IsTextTrimmed) cut += $" {row.Description.Length}";
                        if (Math.Abs(Low(SideCard) - Low(LeftFrame)) > 1.5 || Top(SideText) < Top(SideCard) + 6) off += $" {row.Description.Length}({Low(SideCard) - Low(LeftFrame):F1} {Top(SideText) - Top(SideCard):F1})";
                        tallest = Math.Max(tallest, SideCard.ActualHeight);
                    }
                }
                check(cut == "", $"{name}: every description fits beside the sample ({SideNote.Width:F0} wide, up to {tallest:F0} high), cut:{cut}");
                check(off == "", $"{name}: the note ends where the sample ends{off}");
                ShowPart("how");
                Say(null);
                await Still();
                check((Scene.Seen is not null) == wide, $"{name}: pier {Scene.Seen}");
                if (!wide) continue;
                var s = XamlRoot.RasterizationScale;
                for (var i = 0; i < 40 && Scene.Seen is null; i++) await Task.Delay(50);
                check(Scene.Seen is { } seen && seen.Width == (int)Math.Ceiling(Controls.Pier.Across * s) && seen.Height == (int)Math.Ceiling(Controls.Pier.Down * s), $"the pier is drawn in the screen's pixels: {Scene.Seen} at {s}");
                check(Scene.Seen is { } low && low.Low < Top(SideCard) - 1 && low.Low > Top(SideCard) - 24, $"the water ends above the note: {Scene.Seen?.Low:F1}, note from {Top(SideCard):F1}");
                // 天井に返った光は、名前の段の下から始まり、灯りのかさまでに消える
                check(Scene.Ceiling is { } roof && roof.Top is >= 0 and < 14 && roof.Bottom > roof.Top + 20 && roof.Bottom < _at.Pier!.Value.Y - 50, $"the light on the ceiling: {Scene.Ceiling}, water {_at.Pier?.Y:F0}");
                // 説明が長いときも、ボタンのあるタブでも、桟橋は動かず、矩形の上の端が水面になる。よく行う操作なので、途中の動きは付けない
                var (rest, water, at) = (SideCard.ActualHeight, Scene.Seen?.Low, Microsoft.UI.Xaml.Controls.Canvas.GetTop(Scene));
                foreach (var (what, turn) in new (string, Action)[] { ("a long note", () => Say(new string('あ', 90))), ("the tab with buttons", () => { Say(null); ShowPart("look"); }) })
                {
                    turn();
                    UpdateLayout();
                    var (first, level) = (SideCard.ActualHeight, Scene.Seen?.Low);
                    await Still();
                    check(first == SideCard.ActualHeight && level == Scene.Seen?.Low && first > rest + 15 && level < Top(SideCard) - 1 && Microsoft.UI.Xaml.Controls.Canvas.GetTop(Scene) == at, $"{what}: the note {rest:F0} -> {first:F0} at once, water {water:F0} -> {level:F0}, the pier stays");
                }
                ShowPart("how");
                Say(null);
                await Still();
                check(SideCard.ActualHeight == rest && Scene.Seen?.Low == water && Microsoft.UI.Xaml.Controls.Canvas.GetTop(Scene) == at, $"a short note again: {SideCard.ActualHeight:F0}, water {Scene.Seen?.Low:F0}");
                // しまうと、水面が上がって沈む。出せば、元の所に戻る
                Fold();
                await Still();
                check(Scene.Seen is null && SideNote.Visibility == Visibility.Collapsed, $"folded: no pier {Scene.Seen}");
                Fold();
                await Still();
                check(Scene.Seen?.Low == water && SideNote.Opacity == 1, $"unfolded: the pier is back {Scene.Seen?.Low:F0}, note {SideNote.Opacity:F2}");
            }
            (Width, Height) = (double.NaN, double.NaN);
            ShowPart(part);
            await Still();
        }

        static bool Shown(DependencyObject one)
        {
            for (DependencyObject? at = one; at is not null; at = Microsoft.UI.Xaml.Media.VisualTreeHelper.GetParent(at))
                if (at is UIElement { Visibility: Visibility.Collapsed }) return false;
            return true;
        }

        /// <summary>
        /// 見本 2 枚の、しまう・切り離す・戻すを、順番を変えて確かめる。2 枚とも元の所にあれば、縦長だけが開いていることは無い。
        /// 動き終われば描く繰り返しは止まり、元の所にある見本の窓は画面に残らない。
        /// </summary>
        internal async Task CheckSamples(Action<bool, string> check)
        {
            static void Press(FrameworkElement button) =>
                ((Microsoft.UI.Xaml.Automation.Provider.IInvokeProvider)new Microsoft.UI.Xaml.Automation.Peers.ButtonAutomationPeer((Microsoft.UI.Xaml.Controls.Button)button)).Invoke();
            string State(FrameworkElement contents, FrameworkElement slot, double full) =>
                contents.XamlRoot != XamlRoot ? "out" : slot.Visibility == Visibility.Collapsed ? "bar" : Math.Abs(slot.ActualHeight - Reach - full) < 1 ? "open" : "moving";
            string Now() => $"{State(Contents, Slot, _at.Wide.Full + _at.Wide.Note)} {State(TallBox, TallSlot, _at.Tall.Full)}";
            async Task Expect(string step, string state)
            {
                for (var i = 0; i < 60 && (Now() != state || _running); i++) await Task.Delay(50);
                await Task.Delay(150); // 一度なってから、変わってしまわないか
                UpdateLayout();
                var windows = _left.WindowShown == state.StartsWith("out") && _tall.WindowShown == state.EndsWith("out");
                check(Now() == state && !_running && windows, $"{step}: {Now()} (expected {state}), still {!_running}, windows {_left.WindowShown} {_tall.WindowShown}");
            }
            void Named(string step, Microsoft.UI.Xaml.Controls.Panel marks, int at, string name)
            {
                var found = Microsoft.UI.Xaml.Automation.AutomationProperties.GetName(marks.Children[at]);
                check(found == name, $"{step}: '{found}'");
            }
            // 読み上げの道具から、別の窓のボタンに届くか
            async Task Reads(string step, Stand one, params string[] names)
            {
                var window = WinRT.Interop.WindowNative.GetWindowHandle(one.Window!);
                var found = await Task.Run(() => Reader.Buttons(window));
                check(names.All(found.Contains), $"{step}, read from outside: {string.Join(" / ", found)}");
            }
            const int Fold = 0, Apart = 1, Shut = 2, TallApart = 0, TallShut = 1;
            var (left, tall) = (WindowMarks.Children, TallMarks.Children);
            static FrameworkElement Of(Microsoft.UI.Xaml.Controls.UIElementCollection marks, int at) => (FrameworkElement)marks[at];
            await Expect("start", "open open");
            // 読み上げの道具は、切り離す前からこの頁を読んでいる
            var page = Microsoft.UI.Win32Interop.GetWindowFromWindowId(XamlRoot.ContentIslandEnvironment.AppWindowId);
            var inside = await Task.Run(() => Reader.Buttons(page));
            check(inside.Contains("縦長の見本をしまう"), $"the page, read from outside: {inside.Count} buttons");
            check(Prefs.SampleMotion == "film", $"the small motion, unless the other is chosen: {Prefs.SampleMotion}");
            Prefs.SampleMotion = "water";
            check(_at.Shape == SampleLayout.Kind.Pillar && TallSlot.Visibility == Visibility.Visible, "the tall sample stands beside the settings");
            // 帯と絵の枠は、窓の幅がどうでも、同じ画素から始まり、同じ画素で終わる
            var (usual, apart) = (ActualWidth, "");
            for (var less = 0; less < 8; less++)
            {
                Width = usual - less * 0.8;
                await Task.Delay(60);
                UpdateLayout();
                foreach (var (name, body, frame) in new (string, Microsoft.UI.Xaml.Shapes.Path, FrameworkElement)[] { ("left", LeftBody, LeftFrame), ("tall", TallBody, TallFrame) })
                {
                    var (bar, at) = (body.Data.Bounds, frame.TransformToVisual(Front).TransformPoint(default).X);
                    if (Math.Abs(bar.Left - at) + Math.Abs(bar.Right - at - frame.ActualWidth) > 0.1) apart += $" {name}-{less}: {bar.Left:F2}..{bar.Right:F2} / {at:F2}..{at + frame.ActualWidth:F2}";
                }
            }
            Width = double.NaN;
            await Task.Delay(100);
            check(apart == "", $"the bar and the picture's frame line up at every width{apart}");
            var settings = PageScroller.ActualHeight;
            await CheckNote(check);

            // 両方しまい、縦長だけ切り離して戻す（題の帯をつかんで・「戻す」で）
            Press(Of(left, Fold));
            await Expect("fold both", "bar bar");
            check(Prefs.SampleFolded && !Prefs.TallFolded && PageScroller.ActualHeight > settings + 100, $"fold both: remembered, settings {settings:F0} -> {PageScroller.ActualHeight:F0}");
            PreviewDrag(300, 300, tall: true);
            await Expect("fold both, tall out", "bar out");
            PreviewDrag(-300, -300, tall: true);
            await Expect("fold both, tall out, dragged home", "open open");
            check(!Prefs.SampleFolded && !Prefs.TallFolded, "dragged home: remembered");
            Named("dragged home", WindowMarks, Fold, "見本を両方しまう");
            Press(Of(left, Fold));
            await Expect("fold both again", "bar bar");
            PreviewDrag(300, 300, tall: true);
            await Expect("fold both again, tall out", "bar out");
            Press(TallBack);
            await Expect("fold both, tall out, sent home", "open open");
            Press(Of(tall, TallApart));
            await Expect("tall out", "open out");
            await Reads("tall out", _tall, "縦長の見本をしまう", "縦長の見本を元の所へ戻す", "元の所へ戻して、しまう");
            Press(Of(left, Fold));
            await Expect("tall out, fold", "bar out");
            PreviewHome(tall: true);
            await Expect("tall out, fold, brought home", "open open");

            // × で閉じた縦長は、左だけを出しても閉じたまま。縦長の ⌄ なら、左も一緒に出る
            Press(Of(tall, TallShut));
            await Expect("close tall", "open bar");
            Press(Of(left, Fold));
            await Expect("close tall, fold", "bar bar");
            Named("close tall, fold: left", WindowMarks, Fold, "見本を出す");
            Press(Of(left, Fold));
            await Expect("close tall, fold, unfold", "open bar");
            Press(Of(left, Fold));
            await Expect("close tall, fold again", "bar bar");
            Named("close tall, fold again: tall", TallMarks, TallShut, "見本を両方出す");
            Press(Of(tall, TallShut));
            await Expect("close tall, fold, open from tall", "open open");
            check(!Prefs.SampleFolded && !Prefs.TallFolded, "open from tall: remembered");

            // 左を切り離しても、縦長はそのまま。縦長だけをしまう・出すこともできる
            PreviewDrag(200, 300);
            await Expect("left out", "out open");
            check(TitleBack.Visibility == Visibility.Visible && WindowMarks.Visibility == Visibility.Collapsed && PageScroller.ActualHeight > settings + 100, "left out: the bar offers to bring it back, and the settings move up");
            check(NoteBox.ActualHeight > 40 && SideNote.Visibility == Visibility.Collapsed, "left out: the note goes with the window");
            Press(Of(tall, TallShut));
            await Expect("left out, close tall", "out bar");
            Press(Of(tall, TallShut));
            await Expect("left out, open tall", "out open");
            PreviewDrag(-200, -300);
            await Expect("left out, open tall, dragged home", "open open");
            check(NoteBox.Visibility == Visibility.Collapsed && SideNote.Visibility == Visibility.Visible && Math.Abs(PageScroller.ActualHeight - settings) < 1, $"dragged home: the note is beside again {NoteBox.Visibility} {SideNote.Visibility} {PageScroller.ActualHeight - settings:F1}");
            Press(Of(left, Fold));
            await Expect("fold both for left", "bar bar");
            PreviewDrag(200, 300);
            await Expect("fold both, left out", "out bar");
            Press(TitleBack);
            await Expect("fold both, left out, sent home", "open open");
            // 別の窓の × は、元の所へ戻してしまう。2 枚とも元の所にあるので、縦長も一緒に
            Press(Of(left, Apart));
            await Expect("left apart", "out open");
            await Reads("left apart", _left, "見本をしまう", "見本を元の所へ戻す", "元の所へ戻して、しまう");
            Press(Of(_left.WindowMarks.Children, Shut));
            await Expect("left apart, closed there", "bar bar");
            Press(Of(left, Fold));
            await Expect("unfold both", "open open");

            // 引いている間は頁の中にあり、帯とつながっている。離れると別の窓になり、近づけるとまたつながる
            async Task<string> Held(double x, double y)
            {
                PreviewMove(x, y);
                await Task.Delay(500);
                var figures = (LeftBody.Data as Microsoft.UI.Xaml.Media.PathGeometry)?.Figures.Count;
                return $"{_left.Pull.Mode} {(Contents.XamlRoot == XamlRoot ? "page" : "window")} {figures}";
            }
            // 窓は、押す前に作っておける（作っただけでは見えない）
            Make();
            check(_left.Window is not null && !_left.WindowShown && Now() == "open open", "made before it is needed, and not shown");
            void Make()
            {
                _left.Make();
                _tall.Make();
            }
            // 窓の下地に描く写しは、写した中身と同じ大きさ（枠からはみ出した分は入れない）
            foreach (var (name, one, contents, pillar) in new (string, Stand, FrameworkElement, bool)[] { ("left", _left, Contents, false), ("tall", _tall, TallContents, true) })
            {
                PreviewGrab(pillar);
                await Task.Delay(400);
                var copy = one.Window!.Still.Source as Microsoft.UI.Xaml.Media.Imaging.RenderTargetBitmap;
                var (wide, high) = (contents.ActualWidth * XamlRoot.RasterizationScale, contents.ActualHeight * XamlRoot.RasterizationScale);
                check(copy is not null && Math.Abs(copy.PixelWidth - wide) < 1.5 && Math.Abs(copy.PixelHeight - high) < 1.5, $"{name}: the copy is {copy?.PixelWidth}x{copy?.PixelHeight} of {wide:F0}x{high:F0}");
                PreviewRelease(pillar);
            }
            await Expect("pressed each without moving", "open open");
            PreviewGrab();
            var near = await Held(4, 50);
            check(near == "Held page 1" && !WindowMarks.IsHitTestVisible && !_left.WindowShown, $"pulled a little: {near}");
            var (step, slowest) = (System.Diagnostics.Stopwatch.StartNew(), 0.0);
            for (var i = 0; i < 60; i++)
            {
                var from = step.Elapsed.TotalMilliseconds;
                PreviewMove(4 + i / 10.0, 50 + i / 10.0);
                Move(1 / 60.0);
                slowest = Math.Max(slowest, step.Elapsed.TotalMilliseconds - from);
            }
            check(step.Elapsed.TotalMilliseconds / 60 < 8, $"pulled a little: one step takes {step.Elapsed.TotalMilliseconds / 60:F1} ms, {slowest:F1} ms at most");
            await Held(4, 50);
            // 影を落とす板が、引っ込んだ縁からはみ出さない
            var (shade, edge) = (Microsoft.UI.Xaml.Controls.Canvas.GetTop(LeftBarShade) + LeftBarShade.Height, Microsoft.UI.Xaml.Controls.Canvas.GetTop(TitleRow) + Services.SampleLayout.Bar + _left.Lower!(Microsoft.UI.Xaml.Controls.Canvas.GetLeft(TitleRow) + 2));
            check(shade <= edge + 0.5, $"pulled a little: shadow {shade:F1} inside the edge {edge:F1}");
            var away = await Held(20, 140);
            check(away == "Free window 1" && _left.WindowShown, $"pulled away: {away}");
            // Windows のアニメーション効果がオフなら（GitHub の Windows がそう）、縁は波立たず、帯に付いた見本も元の所から動かない
            var moves = Motion.AnimationsEnabled;
            check(_left.Echoes.Count == (moves ? 2 : 0) && (_left.Lower is not null) == moves, $"pulled away: the bar ripples {_left.Echoes.Count}, edge moving {_left.Lower is not null}, animations {moves}");
            var back = await Held(4, 30);
            check(back == "Held page 1" && !_left.WindowShown, $"brought near: {back}");
            PreviewRelease();
            await Expect("let go near home", "open open");
            // 中身を移した（戻した）コマから、窓が見える（消える）までのコマ数。中身が画面に出るのは 2 コマ目（長引けば 3 コマ目）なので、
            // 窓の下地に写しがあれば、窓は早く見せて遅く隠す。無ければ、中身と同時にする
            var aside = ""; // 窓と頁の側が両方見えるコマで、2 つの場所か大きさが違っていたとき
            var bare = ""; // 窓の中身が、窓より小さかったとき（下に、何も描いていない帯が見える）
            async Task<(int Frames, bool Copied)> Turn(Action act, bool outside)
            {
                var (frame, moved, turned, copied) = (0, -1, -1, false);
                var done = new TaskCompletionSource();
                var (last, before) = (_left.Drawn, "");
                (aside, bare) = ("", "");
                void Watch(object? sender, object e)
                {
                    frame++;
                    if (moved < 0 && Contents.XamlRoot != XamlRoot == outside) (moved, copied) = (frame, _left.Copied);
                    // 窓の場所は次の合成で、頁の中身はその 1 つ後の合成で画面に出る: 今の窓の場所と、1 コマ前に頁に描いた場所が、並んで見える
                    if (moved >= 0 && frame > moved && !outside && _left.WindowShown && _left.Window!.Place is var at && at != last) aside += $" {frame - moved}: {at.X - last.X} {at.Y - last.Y} {at.Width - last.Width}x{at.Height - last.Height}";
                    last = _left.Drawn;
                    if (moved >= 0 && turned < 0 && _left.WindowShown == outside) turned = frame;
                    if (outside && turned == frame && _left.Window!.Place is var first && first != last) before = $" shown {first.X - last.X} {first.Y - last.Y} {first.Width - last.Width}x{first.Height - last.Height}";
                    aside += before;
                    before = "";
                    if (_left.WindowShown && _left.Window is { } window && window.AppWindow.ClientSize.Height / XamlRoot.RasterizationScale - window.Root.ActualHeight is > 0.6 and var gap) bare += $" {frame - moved}: {gap:F0}";
                    if (_left.WindowShown && _left.Window is { } own && (Services.SampleLayout.Bar + _at.Wide.Full + Services.SampleLayout.NoteHeight) * XamlRoot.RasterizationScale - own.Depth is > 1 and var shallow) bare += $" {frame - moved}: inside {shallow:F0} px shallow";
                    if (turned >= 0 && frame >= turned + (outside ? 12 : 0)) done.TrySetResult();
                }
                Microsoft.UI.Xaml.Media.CompositionTarget.Rendering += Watch;
                act();
                await Task.WhenAny(done.Task, Task.Delay(1500));
                Microsoft.UI.Xaml.Media.CompositionTarget.Rendering -= Watch;
                return (turned - moved, copied);
            }
            PreviewGrab();
            await Held(4, 50);
            var shows = await Turn(() => PreviewMove(20, 140), true);
            check(shows == (1, true), $"pulled away: frames until the window shows, over a copy of the picture {shows}");
            check(aside == "", $"pulled away: the window shows where the page drew the sample{aside}");
            check(bare == "", $"pulled away: the window is covered while it grows{bare}");
            await Task.Delay(100);
            var follows = (_left.Window!.Place.Y - _left.Drawn.Y) / XamlRoot.RasterizationScale;
            check(follows > 40, $"pulled away: then it goes to the hand, {follows:F0} lower");
            var hides = await Turn(() => PreviewMove(4, 30), false);
            check(hides == (3, true), $"brought near: frames until the window goes, over a copy of the picture {hides}");
            check(aside == "", $"brought near: the window stays on the sample in the page{aside}");
            PreviewRelease();
            await Expect("let go after counting", "open open");
            check(!_left.Copied, "let go after counting: the copy is not kept");
            // 近くに置いた窓を元の所へ戻すと、中身を写し直すより早く着く。そのときも、窓の下地には絵がある
            PreviewGrab();
            await Held(20, 140);
            PreviewRelease();
            await Task.Delay(300);
            check(_left.Pull.Apart && _left.Copied, $"left near home: {_left.Pull.Mode}, over a copy of the picture {_left.Copied}");
            var quickly = await Turn(() => PreviewHome(), false);
            check(quickly == (3, true), $"sent home from near: frames until the window goes, over a copy of the picture {quickly}");
            await Expect("sent home from near", "open open");
            PreviewGrab();
            PreviewMove(4, 50);
            var quick = await Turn(() => PreviewMove(20, 140), true);
            check(quick == (quick.Copied ? 1 : 2, quick.Copied), $"pulled away at once: {quick}");
            await Held(4, 30);
            PreviewRelease();
            await Expect("pulled away at once, let go near home", "open open");
            // パネルが動いたあと（頁は置き直さない）に □ を押しても、窓は見本の上に出る
            var panel = Microsoft.UI.Windowing.AppWindow.GetFromWindowId(XamlRoot.ContentIslandEnvironment.AppWindowId);
            panel.Move(new(panel.Position.X + 60, panel.Position.Y + 24));
            await Task.Delay(120);
            var head = TitleRow.TransformToVisual(null).TransformPoint(default);
            var corner = new Windows.Graphics.PointInt32(0, 0);
            ClientToScreen(Microsoft.UI.Win32Interop.GetWindowFromWindowId(panel.Id), ref corner);
            var place = (X: corner.X + (int)Math.Round(head.X * XamlRoot.RasterizationScale), Y: corner.Y + (int)Math.Round(head.Y * XamlRoot.RasterizationScale));
            var shown = default(Windows.Graphics.RectInt32);
            void First(object? sender, object e)
            {
                if (shown.Width == 0 && _left.WindowShown) shown = _left.Window!.Place;
            }
            Microsoft.UI.Xaml.Media.CompositionTarget.Rendering += First;
            await Turn(() => Press(Of(left, Apart)), true);
            Microsoft.UI.Xaml.Media.CompositionTarget.Rendering -= First;
            check(Math.Abs(shown.X - place.X) <= 1 && Math.Abs(shown.Y - place.Y) <= 1, $"left apart after the panel moved: shown {shown.X - place.X} {shown.Y - place.Y} from the sample");
            check(bare == "", $"left apart after the panel moved: the window is covered while it grows{bare}");
            await Expect("left apart after the panel moved", "out open");
            Press(TitleBack);
            await Expect("left apart after the panel moved, sent home", "open open");
            panel.Move(new(panel.Position.X - 60, panel.Position.Y - 24));
            Prefs.SampleMotion = "film";
            PreviewGrab();
            var film = await Held(20, 140);
            for (var i = 0; i < 20 && _left.Echoes.Count > 0; i++) await Task.Delay(50); // コマが遅い PC でも、終わるまで
            check(film == "Free window 1" && _left.Echoes.Count == 0, $"film only: {film}, nothing left in the end");
            var held = await Held(4, 30);
            check(held == "Held page 1" && _left.Echoes.Count == 0, $"film only: {held}, no ripple when it touches");
            PreviewRelease();
            await Expect("film only, let go near home", "open open");
            Prefs.SampleMotion = "water";
            PreviewGrab();
            await Task.Delay(100);
            PreviewRelease();
            await Expect("pressed without moving", "open open");

            // 帯のどこに重ねても付き、放すと元の所へ戻る。帯のすぐ下に置いただけなら、そこに留まる
            PreviewGrab();
            await Held(160, 140);
            var under = await Held(160, 60);
            check(under == "Free window 1", $"just under the bar: {under}");
            var on = await Held(160, 14);
            check(on == "Held page 1" && Math.Abs(_left.Pull.X - _left.HomeNow.X - (moves ? 160 : 0)) < 12, $"on the bar, beside home: {on} {_left.Pull.X - _left.HomeNow.X:F0}, animations {moves}");
            PreviewRelease();
            await Expect("let go on the bar, beside home", "open open");
            // 縦長も、帯に重ねて放すと自分の所へ戻る
            PreviewDrag(300, 300, tall: true);
            await Expect("tall out again", "open out");
            PreviewDrag((int)(_at.BarX + 120 - _tall.Pull.X), (int)(_at.Wide.Y + 10 - _tall.Pull.Y), tall: true);
            await Expect("tall, let go on the bar", "open open");
        }
    }

    public sealed partial class StagePage
    {
        internal async Task CheckHome(Action<bool, string> check)
        {
            Controls.DotMark.CheckLayers(check);
            _learned = true;
            Teach(false);
            foreach (int targets in new[] { 0, 1, 0 })
            {
                _pretend = Pretend(targets);
                Say();
                foreach (var (mode, away, over) in new[] {
                    ("always", true, true), ("hover", false, true),
                    ("replace", true, false), ("off", false, false) })
                {
                    Live.Set("mode", mode);
                    foreach (var (pointed, expected) in new[] { (false, away), (true, over), (false, away) })
                    {
                        Read(pointed);
                        await Task.Delay(pointed ? 520 : 180);
                        check(_world.Told == expected && _reading == pointed,
                            $"targets={targets} mode={mode} hover={pointed} translated={_world.Told}/{expected}");
                    }
                }
            }
            Live.Set("mode", "always");
            // 案内が「原文」を見せている途中で中断しても、普段の設定に戻る。
            Teach(true);
            Hand(true);
            Speak();
            check(!_world.Told, "lesson: original");
            Teach(false);
            check(_world.Told, "lesson: restore always");
            _pretend = null;
            Say();
            check(!_world.Told, "stopped");
        }
    }
}

namespace Kasane.Panel.Services
{
    public static partial class OcrPacks
    {
        /// <summary>入っている OCR の言語を決めておく（この PC に左右されないように）。</summary>
        internal static void Pretend(params string[] tags) => _have = (_look = () => tags.ToHashSet(StringComparer.OrdinalIgnoreCase))();

        /// <summary>言語パックを入れる代わりに動かす物。</summary>
        internal static Func<string, Task<int>> Run { set => _run = value; }
    }

    public sealed partial record SampleLayout
    {
        /// <summary>頁の大きさと、見本のしまい方ごとの並び。</summary>
        internal static void Check(Action<bool, string> check)
        {
            static Ask Of(double w, double h, Kind? was = null) => new(w - 62, h - 47, 70, 2.4, was);
            void Same(string name, double got, double want, double by = 1.5) => check(Math.Abs(got - want) <= by, $"{name}: {got:F1} (expected {want:F0})");
            double Settings(Ask ask, SampleLayout at) => ask.Height - ask.Top - at.Cut;

            // 大きさごとの形と、設定に残る高さ・縦長の幅
            foreach (var (w, h, kind, settings, tall) in new[]
            {
                (420.0, 640.0, Kind.Band, 0.0, 0.0), (760, 640, Kind.Pillar, 275, 156), (1006, 669, Kind.Pillar, 350, 217),
                (1280, 800, Kind.Pillar, 458, 286), (1536, 912, Kind.Stage, 723, 262),
            })
            {
                var ask = Of(w, h);
                var at = Solve(ask);
                check(at.Shape == kind && at.HasTall == tall > 0, $"{w}x{h}: {at.Shape}");
                if (tall == 0) continue;
                Same($"{w}x{h} settings", Settings(ask, at), settings);
                Same($"{w}x{h} tall", at.Tall.Width, tall);
                Same($"{w}x{h} right ends", at.Tall.X + at.Tall.Width, ask.Width - at.Right);
                check(at.Tall.Y + SampleLayout.Bar + at.Tall.Height <= ask.Height - ask.Top, $"{w}x{h}: the tall sample ends on the page");
            }

            // 設定の列は、どの様子でも見本と重ならない（帯の下に並ぶだけ）。右の端からもはみ出さない
            foreach (var (w, h) in new[] { (560.0, 560.0), (700, 600), (760, 640), (900, 620), (1006, 669), (1180, 700), (1280, 800), (1440, 860), (1536, 912), (1920, 1040), (2560, 1400) })
                for (var bits = 0; bits < 16; bits++)
                {
                    var ask = Of(w, h) with { Folded = (bits & 1) > 0, TallShut = (bits & 2) > 0, Out = (bits & 4) > 0, TallOut = (bits & 8) > 0 };
                    var at = Solve(ask);
                    var (left, right) = (at.ListX, at.ListX + at.ListWidth);
                    bool Hits(Spot s) => s.Height > 0 && s.X < right - 0.5 && s.X + s.Width > left + 0.5 && s.Y + Bar + s.Height + s.Note > at.Cut - 0.5;
                    var side = at.Side is { } n && n.X < right - 0.5 && n.X + n.Width > left + 0.5 && n.Y + n.Height > at.Cut;
                    var inside = new[] { at.BarX + at.BarWidth, at.Wide.X + at.Wide.Width, at.HasTall ? at.Tall.X + at.Tall.Width : 0, right }.Max() <= ask.Width - at.Right + 0.5;
                    if (Hits(at.Wide) || at.HasTall && Hits(at.Tall) || side || !inside || at.Wide.X < at.BarX - 0.5)
                        check(false, $"{w}x{h} bits={bits}: overlaps {Hits(at.Wide)} {Hits(at.Tall)} {side}, inside {inside}");
                }
            check(true, "no sample covers the settings");

            // しまうと帯だけになり、縦長が下がっていなければ設定は元の幅いっぱい
            var folded = Solve(Of(1006, 669) with { Folded = true });
            check(folded.Wide.Height == 0 && folded.Tall.Height == 0 && folded.Side is null, "folded: only the bars");
            Same("folded: settings", folded.ListWidth, 868);
            var torn = Solve(Of(1006, 669) with { Out = true });
            check(torn.Wide.Height == 0 && torn.Tall.Height > 0, "wide one out: the tall one stays");
            // 帯は、見本をしまっても切り離しても、元の場所と幅のまま（動くのは見本だけ）
            var moved = "";
            foreach (var (w, h) in new[] { (420.0, 640.0), (560, 560), (700, 600), (760, 640), (1006, 669), (1280, 800), (1440, 860), (1536, 912), (1920, 1040) })
                for (var bits = 1; bits < 16; bits++)
                {
                    var (rest, gone) = (Solve(Of(w, h)), Solve(Of(w, h) with { Folded = (bits & 1) > 0, TallShut = (bits & 2) > 0, Out = (bits & 4) > 0, TallOut = (bits & 8) > 0 }));
                    if (rest.BarX != gone.BarX || rest.BarWidth != gone.BarWidth) moved += $" {w}x{h} bits={bits}: {rest.BarWidth:F0} -> {gone.BarWidth:F0}";
                }
            check(moved == "", $"the bar stays as it was when a sample goes{moved}");

            // 広い窓では帯が左端から右端まで通り、横長はその右の端から下がる。とても広い窓では、横長を大きくしすぎない
            var stage = Solve(Of(1536, 912));
            Same("stage: bar", stage.BarWidth, 1474 - 76);
            Same("stage: wide one hangs from the right end", stage.Wide.X + stage.Wide.Width, stage.BarX + stage.BarWidth);
            check(Solve(Of(2560, 1400)).Wide.Width <= 680, "very wide window: the sample stays moderate");

            // 境目の大きさで、行ったり来たりしない
            check(Solve(Of(1470, 900)).Shape == Kind.Pillar && Solve(Of(1470, 900, Kind.Stage)).Shape == Kind.Stage, "the edge of stage holds");
            check(Solve(Of(604, 640)).Shape == Kind.Band && Solve(Of(604, 640, Kind.Pillar)).Shape == Kind.Pillar, "the edge of pillar holds");

            // 横の一言は、下の端が横長の見本に、右の端が設定の列にそろう。桟橋を置くのは、幅と高さのある頁だけで、先は一言の上、根元は縦長の後ろ
            foreach (var (w, h, pier) in new[] { (1006.0, 669.0, false), (1160, 801, true), (1280, 800, true), (1440, 860, true), (1280, 560, true), (1536, 912, false) })
            {
                var at = Solve(Of(w, h));
                check(at.Pier is not null == pier, $"{w}x{h}: pier {at.Pier} (expected {pier}), beside {at.Side?.Width:F0}, picture {at.Wide.Height:F0}");
                if (at.Shape != Kind.Pillar || at.Side is not { } note) continue;
                Same($"{w}x{h} note: bottom", note.Y + note.Height, at.Wide.Y + Bar + at.Wide.Height, 0.1);
                Same($"{w}x{h} note: right end", note.X + note.Width, at.ListX + at.ListWidth, 0.1);
                if (at.Pier is not { } end) continue;
                check(end.X > note.X + 60 && end.X + Controls.Pier.ToTall == at.Tall.X && end.Y <= note.Y + note.Height - 108, $"{w}x{h}: the pier stands over the note, from behind the tall sample ({end.X - note.X:F0}, {note.Y + note.Height - end.Y:F0})");
            }

            // 字を大きくしている人には、横の狭い段ではなく、絵の下に説明を出す。タブが入らない幅にはしない
            check(Solve(Of(1006, 669)).Side is not null && Solve(Of(1006, 669)).Wide.Note == 0, "note beside");
            var large = Solve(Of(1006, 669) with { Text = 1.5, Tabs = 560 });
            check(large.Side is null && large.Wide.Note > 0 && large.BarWidth >= 560, $"large text: note below, bar {large.BarWidth:F0}");
        }
    }

    public sealed partial record ReadLanguages
    {
        /// <summary>本体の src/lang.rs と同じ組だけを選べるか。</summary>
        internal static void Check(Action<bool, string> check)
        {
            foreach (var (value, text, more) in new[]
            {
                ("en", "en", "ko zh-Hans zh-Hant"), ("en+ko", "en+ko", "zh-Hans zh-Hant"), ("en+zh-Hans", "en+zh-Hans", "ko"),
                ("en+ko+zh-Hans", "en+ko+zh-Hans", ""), ("ko", "ko", "zh-Hans zh-Hant"), ("ko+zh-Hant", "ko+zh-Hant", ""),
                ("zh-Hant", "zh-Hant", "ko"), ("de", "de", "ko zh-Hans zh-Hant"), ("auto", "auto", ""),
                // 本体が読めない値は、本体と同じく英語
                ("xx", "en", "ko zh-Hans zh-Hant"), ("en+de", "en", "ko zh-Hans zh-Hant"), ("en+zh-Hans+zh-Hant", "en", "ko zh-Hans zh-Hant"),
                ("auto+ko", "en", "ko zh-Hans zh-Hant"), ("", "en", "ko zh-Hans zh-Hant"),
            })
            {
                var one = Of(value);
                check(one.Text == text && string.Join(' ', one.CanAdd) == more, $"read '{value}' -> '{one.Text}' add '{string.Join(' ', one.CanAdd)}'");
            }
            foreach (var (made, text) in new[]
            {
                (Of("en").Add("ko"), "en+ko"), (Of("en+ko").Add("zh-Hant"), "en+ko+zh-Hant"), (Of("en+zh-Hans").Add("zh-Hant"), "en+zh-Hans"),
                (Of("en+ko+zh-Hans").Without("ko"), "en+zh-Hans"), (Of("en+ko").Without("ko"), "en"),
                // メインを替えても、一緒に選べるサブは残す
                (Of("en+ko+zh-Hans").With("de"), "de+ko+zh-Hans"), (Of("en+ko+zh-Hans").With("ko"), "ko+zh-Hans"),
                (Of("en+ko+zh-Hans").With("zh-Hant"), "zh-Hant+ko"), (Of("en+ko").With("auto"), "auto"),
            })
                check(made.Text == text, $"made '{made.Text}' / '{text}'");
            check(Mains.All(id => Name(id) != id) && Mains.Select(Name).Distinct().Count() == Mains.Length, "names");
        }
    }
}

namespace Kasane.Panel.Controls
{
    public static partial class Melt
    {
        /// <summary>帯と見本をつなぐ膜の形。</summary>
        internal static void Check(Action<bool, string> check)
        {
            const double Bar0 = SampleLayout.Bar;
            static bool Inside(List<Outline> shape, double x, double y)
            {
                var n = 0;
                foreach (var one in shape)
                {
                    var p = one.Polygon();
                    for (int i = 0, j = p.Count - 1; i < p.Count; j = i++)
                        if (p[i].Y > y != p[j].Y > y && x < (p[j].X - p[i].X) * (y - p[i].Y) / (p[j].Y - p[i].Y) + p[i].X) n++;
                }
                return n % 2 == 1;
            }
            double Across(List<Outline> shape, double y) => Enumerable.Range(-40, 1700).Count(x => Inside(shape, x, y));

            // 元の所では、帯そのもの
            var home = new Strip(36, 16, 440);
            var still = Film(home, home, 1, 200, null);
            check(still.Count == 1 && Inside(still, 60, 30) && !Inside(still, 60, 16 + Bar0 + 30) && !Inside(still, 30, 30), "still: one bar");

            // 引くと、帯と見本の題の帯が 1 本の首でつながる。首は、つかんだ所にある
            var pulled = new Strip(44, 70, 440);
            var film = Film(home, pulled, 1, 300, null);
            var gap = (home.Y + Bar0 + pulled.Y) / 2;
            check(film.Count == 1 && Inside(film, 300, gap) && !Inside(film, 60, gap) && !Inside(film, 460, gap), $"pulled: one neck where it is held ({film.Count})");
            var wide = Across(film, gap);
            var further = Across(Film(home, pulled with { Y = 73 }, 1, 300, null), (home.Y + Bar0 + 73) / 2);
            check(wide > further && further > 0, $"pulled further: the neck gets thinner {wide:F0} > {further:F0}");
            check(Inside(film, 60, 30) && Inside(film, 60, 70 + 20), "pulled: both bars are still there");

            // つながりを切ると、2 つに分かれる
            var apart = Film(home, pulled with { Y = 110 }, 0, 300, null);
            check(apart.Count == 2, $"let go: two shapes ({apart.Count})");

            // 広い窓の長い帯では、見本のある所だけが伸びる
            var long_ = new Strip(36, 16, 1398);
            var far = Film(long_, new Strip(860, 66, 574), 1, 1100, null);
            check(far.Count == 1 && Inside(far, 400, 16 + Bar0 - 2) && !Inside(far, 400, 16 + Bar0 + 4) && Inside(far, 1100, 60), "long bar: only the sample's part stretches");

            // 長い帯の途中に付いた見本: 左右どちらにも、帯と見本の間に余分な形が出ない。帯は端まで残る
            foreach (var (x, y) in new[] { (500.0, 30.0), (500, 66), (60, 60), (110, 60), (1000, 60) })
            {
                var on = new Strip(x, y, 400);
                var mid = Film(long_, on, 1, x + 200, null);
                // 見本の題の帯の上の方（帯より下にあるときだけ）と、下の方で、左右を見る
                var lows = new[] { y + 12, y + Bar0 + 9 }.Where(at => at > 16 + Bar0 + 6).ToArray();
                var extra = new[] { x - 60, x - 20, x + 420, x + 460 }.Where(at => at > 20 && at < 1450 && lows.Any(low => Inside(mid, at, low))).ToArray();
                var bulge = Enumerable.Range(0, 40).Count(i => Inside(mid, x + i * 10, 14));
                check(mid.Count == 1 && extra.Length == 0 && bulge == 0 && Inside(mid, x + 200, lows[^1]) && Inside(mid, 46, 30) && Inside(mid, 1424, 30),
                    $"on the long bar at {x},{y}: the bar and the sample only ({mid.Count}) {string.Join(' ', extra)}, top edge flat {bulge == 0}");
            }
            // 元の所へ滑り込むとき、帯の端の角は欠けない
            foreach (var left in new[] { 90.0, 60, 30, 18 })
            {
                var (atRight, atLeft) = (Film(long_, new Strip(1434 - 400 - left, 16, 400), 1, 1434 - 200 - left, null), Film(home, new Strip(36 + left, 18, 440), 1, 300, null));
                check(Inside(atRight, 1434 - 10, 16 + 31) && Inside(atLeft, 36 + 10, 16 + 31), $"{left} from home: the end of the bar is whole {Inside(atRight, 1424, 47)} {Inside(atLeft, 46, 47)}");
            }
            // ばねが行き過ぎて、少しだけずれたときも、帯の端はまっすぐ
            foreach (var left in new[] { 12.0, 8 })
            {
                var (atRight, atLeft) = (Film(long_, new Strip(1434 - 400 - left, 16, 400), 1, 1434 - 200 - left, null), Film(home, new Strip(36 + left, 17, 440), 1, 300, null));
                check(Inside(atRight, 1434 - 3, 16 + 26) && Inside(atLeft, 36 + 3, 16 + 26), $"{left} from home: the edge of the bar stays upright {Inside(atRight, 1431, 42)} {Inside(atLeft, 39, 42)}");
            }
            // 同じ幅の帯に、横へずれて付いたときも同じ
            foreach (var shift in new[] { -150.0, 150, 220 })
            {
                var mid = Film(home, new Strip(36 + shift, 44, 440), 1, 256 + shift / 2, null);
                var (beside, under) = (shift > 0 ? 60 : 460, shift > 0 ? 600 : 36 + shift + 24);
                check(mid.Count == 1 && Inside(mid, beside, 46) && !Inside(mid, beside, 16 + Bar0 + 12) && Inside(mid, shift > 0 ? 36 + shift + 420 : under, 44 + 12),
                    $"beside the short bar by {shift}: both keep their shape ({mid.Count})");
            }

            // 上へ引いても、形は壊れない
            var up = Film(home, pulled with { Y = -20 }, 1, 300, null);
            check(up.Count >= 1 && Inside(up, 300, 0) && Inside(up, 300, 40), "pulled up");

            // 動き: 引いて切れ、近づけて付き、離すと収まる
            var one = new Pull();
            var did = new List<string>();
            void Run(double seconds, (double, double)? hand)
            {
                for (var t = 0.0; t < seconds; t += 1 / 120.0)
                    if (one.Step(100, 100, hand, 1 / 120.0) is { } what) did.Add($"{what}");
            }
            one.Begin(100, 100, home: true);
            Run(0.3, (100, 150));
            check(one.Mode == Hold.Held && one.Y > 110 && one.Y < 150, $"held: follows behind the hand {one.Y:F0}");
            Run(0.3, (100, 190));
            check(one.Mode == Hold.Free && Math.Abs(one.Y - 190) < 0.5, $"free: at the hand {one.Y:F0}");
            Run(0.3, (100, 170));
            check(one.Mode == Hold.Free, "free: does not stick at once");
            Run(0.3, (100, 140));
            check(one.Mode == Hold.Held, "held again near home");
            one.GoHome(100, 100);
            Run(1.5, null);
            check(one.Mode == Hold.Home && one.Y == 100 && one.X == 100, $"home {one.X:F1},{one.Y:F1}");
            check(string.Join(' ', did) == "Tear Touch Join", $"events: {string.Join(' ', did)}");
            one.Begin(600, 500, home: false);
            one.GoHome(100, 100);
            did.Clear();
            Run(2, null);
            check(one.Mode == Hold.Home && string.Join(' ', did) == "Touch Join", $"sent home from afar: {string.Join(' ', did)}");

            // 長い帯には、どこに重ねても付く。付いたまま帯に沿って動き、離すと元の所まで滑る
            var slid = new Pull();
            did.Clear();
            var peak = 0.0;
            void Slide(double seconds, (double, double)? hand)
            {
                for (var t = 0.0; t < seconds; t += 1 / 120.0)
                {
                    if (slid.Step(1000, 100, hand, 1 / 120.0, new(40, 1030)) is { } what) did.Add($"{what}");
                    peak = Math.Max(peak, slid.X);
                }
            }
            slid.Begin(400, 300, home: false);
            Slide(0.3, (400, 145));
            check(slid.Mode == Hold.Free && slid.Lean > 0.5, $"just under the long bar: free, and the bar leans {slid.Mode} {slid.Lean:F2}");
            Slide(0.3, (400, 120));
            check(slid.Mode == Hold.Held && Math.Abs(slid.X - 400) < 2 && slid.Y > 100 && slid.Y < 112, $"on the long bar: held there {slid.Mode} {slid.X:F0},{slid.Y:F0}");
            Slide(0.3, (700, 110));
            check(slid.Mode == Hold.Held && Math.Abs(slid.X - 700) < 2, $"along the long bar: still held {slid.Mode} {slid.X:F0}");
            slid.GoHome(1000, 100);
            Slide(0.1, null);
            check(!slid.Apart && slid.X > 705 && slid.X < 900, $"let go on the long bar: glides, still attached {slid.X:F0}");
            Slide(1.5, null);
            check(slid.Mode == Hold.Home && peak < 1004 && string.Join(' ', did) == "Touch Join", $"let go on the long bar: home {slid.Mode}, {peak:F1} at most, {string.Join(' ', did)}");
            slid.Begin(1000, 100, home: true);
            Slide(0.3, (600, 110));
            check(slid.Mode == Hold.Held, $"pulled along the long bar: does not tear {slid.Mode}");
            Slide(0.3, (600, 190));
            check(slid.Mode == Hold.Free, $"pulled down from there: tears {slid.Mode}");
            slid.Begin(1000, 100, home: true);
            Slide(0.3, (1120, 100));
            check(slid.Mode == Hold.Free, $"pulled past the end: tears {slid.Mode}");

            // 触れてすぐ離しても、つながりは途切れない（中身を頁と窓の間で行き来させない）
            one.Begin(100, 200, home: false);
            one.Step(100, 100, (100, 130), 1 / 120.0);
            one.GoHome(100, 100);
            check(!one.Apart, "let go right after touching: stays in the page");

            // 動きを付けない設定: 離れるまで動かず、離れたらすぐ手の所、離すとすぐ元の所
            var plain = new Pull { Still = true };
            plain.Begin(100, 100, home: true);
            plain.Step(100, 100, (100, 150), 1 / 60.0);
            var near = plain.Y;
            plain.Step(100, 100, (100, 190), 1 / 60.0);
            var away = plain.Y;
            plain.GoHome(100, 100);
            plain.Step(100, 100, null, 1 / 60.0);
            check(near == 100 && away == 190 && plain.Mode == Hold.Home, $"without motion: {near} {away} {plain.Mode}");

            // 帯だけの形: 見本が下がっている間は、下の角を丸めず、そこに線を引かない
            var bare = Bar(home, null, 0);
            var open = Bar(home, null, 1);
            check(bare.Line[0].Closed && !open.Line[0].Closed && !Inside([bare.Fill], 37, 16 + Bar0 - 1) && Inside([open.Fill], 37, 16 + Bar0 - 1), "the bar: round when alone, square above a sample");
            var hung = Bar(new(36, 16, 1398), null, 1, root: 860);
            check(Inside([hung.Fill], 400, 16 + Bar0 - 2) && Inside([hung.Fill], 857, 16 + Bar0 + 1) && !Inside([hung.Fill], 840, 16 + Bar0 + 1), "the long bar: a small curve where the sample hangs");

            // 塗りは帯の端まで、線はその内側の 1 画素に載る（125% の画面で、にじまないように）
            static (double L, double T, double R, double B) Box(Outline one)
            {
                var at = one.Polygon();
                return (at.Min(p => p.X), at.Min(p => p.Y), at.Max(p => p.X), at.Max(p => p.Y));
            }
            var fine = Bar(home, null, 0, null, 38.4, 0.8);
            var (solid, thread) = (Box(fine.Fill), Box(fine.Line[0]));
            check(Math.Abs(solid.L - home.X) + Math.Abs(solid.B - home.Y - 38.4) < 0.01 && Math.Abs(thread.L - home.X - 0.4) + Math.Abs(thread.T - home.Y - 0.4) + Math.Abs(thread.B - home.Y - 38) < 0.01,
                $"the bar: the line sits on whole pixels {solid.L:F2} {thread.L:F2} {thread.B:F2}");

            // 大: 触れた所から左右へ広がり、やがて止まる
            var wave = new Wave(440, x => 7 * Math.Exp(-(x - 220) * (x - 220) / (2 * 18 * 18)), null);
            check(Math.Abs(wave.At(0, 220) - 7) < 0.5 && Math.Abs(wave.At(0, 60)) < 0.3, $"wave: starts where it was touched {wave.At(0, 220):F1} {wave.At(0, 60):F1}");
            var later = Enumerable.Range(0, 30).Max(i => Math.Abs(wave.At(0.05 + i * 0.01, 60)));
            check(later > 0.5, $"wave: reaches the far side {later:F1}");
            check(Enumerable.Range(0, 441).Max(x => Math.Abs(wave.At(Wave.Lasts, x))) < 0.35, $"wave: settles {Enumerable.Range(0, 441).Max(x => Math.Abs(wave.At(Wave.Lasts, x))):F2}");
            foreach (var what in new[] { Did.Tear, Did.Touch, Did.Join })
            {
                var made = Wave.Of(what, home, pulled, 300);
                var most = Enumerable.Range(0, 180).Max(i => Enumerable.Range(0, 111).Max(x => Math.Abs(made.At(0.016 + i / 100.0, x * 4))));
                var slosh = Enumerable.Range(0, 40).Max(i => Enumerable.Range(0, 111).Max(x => Math.Abs(made.At(0.9 + i / 50.0, x * 4))));
                check(most is > 1.5 and < SampleLayout.Reach && slosh < 1, $"wave {what}: {most:F1} px at most, {slosh:F1} px after 0.9 s");
            }
            check(Math.Abs(wave.At(0.3, 470) - wave.At(0.3, 410)) < 0.01, "wave: a longer bar sees it come back from the end");

            // 小は切れたときだけ縁が残り、すぐ引っ込む。大は、しずくが戻ってもう一度揺れる
            check(Echo.Of("film", Did.Join, home, pulled, 300) is null && Echo.Of("film", Did.Touch, home, pulled, 300) is null, "film only: nothing when it comes back");
            var short1 = Echo.Of("film", Did.Tear, home, pulled, 300)!;
            var (hangs, bead) = (short1.At(300 - home.X), short1.Drop(home));
            short1.Step(0.2);
            check(hangs > 4 && bead is null && short1.At(300 - home.X) < 0.5, $"film only: the edge springs back {hangs:F1} {short1.At(300 - home.X):F2}");
            short1.Step(0.25);
            check(short1.Over, "film only: over in less than half a second");
            var water = Echo.Of("water", Did.Tear, home, pulled, 300)!;
            check(Math.Abs(water.At(300 - home.X) - hangs) < 0.6 && water.Drop(home) is { } falls && Inside([falls], 300, home.Y + Bar0 + (pulled.Y - home.Y - Bar0) * 0.6) && !Inside([falls], 300, home.Y + Bar0), $"water: starts from the same edge {water.At(300 - home.X):F1}/{hangs:F1}, with a drop below it");
            check(water.Step(0.1) is null && water.Step(0.15) is { } again && Math.Abs(again.At(300 - home.X) - 6.5) < 0.6 && water.Drop(home) is null, "water: the drop falls back and stirs the edge once more");
        }
    }

    public sealed partial class DotMark
    {
        internal static void CheckLayers(Action<bool, string> check)
        {
            var mark = Layers();
            // 物理演算による微小な揺れは許し、2 枚の形自体が開閉しないことを全フレームで確認する。
            bool KeepsShape(bool open)
            {
                mark.Show(open, animate: false);
                mark.Point(true);
                for (var i = 0; i < 120; i++)
                {
                    if (i == 80) mark.Point(false);
                    mark.Step(1f / 60);
                    var shape = open ? mark._to : mark._from;
                    for (int j = 0; j < shape.Length; j++)
                        if (System.Numerics.Vector2.Distance(mark._beads.Home[j], shape[j]) > 0.01f)
                            return false;
                }
                return true;
            }
            check(KeepsShape(false), "closed hover");
            check(KeepsShape(true), "open hover");
            mark.PressLayers(true);
            mark.Step(1f / 60);
            check(mark._beads.Home[0].X > mark._to[0].X, "press to close");
            mark.PressLayers(false);
            mark.Show(false, animate: false);
            mark.Step(1f / 60);
            check(mark._beads.Home[0] == mark._from[0], "release to home");
        }
    }
}

namespace Kasane.Panel
{
    using System.Runtime.InteropServices;

    // 読み上げの道具と同じ口（UI Automation）で、窓の中のボタンの名前を読む。窓のスレッドとは別の所から呼ぶ
    static class Reader
    {
        [ComImport, Guid("ff48dba4-60ef-4201-aa87-54103eef594e")]
        class Client { }

        // 使わない口も、並びを合わせるために書く
        [ComImport, Guid("30cbe57d-d9d0-452a-ab13-7ac5ac4825ee"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
        interface IClient
        {
            void CompareElements();
            void CompareRuntimeIds();
            void GetRootElement();
            IElement ElementFromHandle(IntPtr window);
            void ElementFromPoint();
            void GetFocusedElement();
            void GetRootElementBuildCache();
            void ElementFromHandleBuildCache();
            void ElementFromPointBuildCache();
            void GetFocusedElementBuildCache();
            void CreateTreeWalker();
            IWalker GetControlViewWalker();
        }

        [ComImport, Guid("4042c624-389c-4afc-a630-9df854a541fc"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
        interface IWalker
        {
            void GetParentElement();
            IElement? GetFirstChildElement(IElement element);
            void GetLastChildElement();
            IElement? GetNextSiblingElement(IElement element);
        }

        [ComImport, Guid("d22108aa-8ac5-49a5-837b-37bbb3d7591e"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
        interface IElement
        {
            void SetFocus();
            void GetRuntimeId();
            void FindFirst();
            void FindAll();
            void FindFirstBuildCache();
            void FindAllBuildCache();
            void BuildUpdatedCache();
            object GetCurrentPropertyValue(int property);
        }

        internal static List<string> Buttons(IntPtr window)
        {
            const int Type = 30003, Name = 30005, Button = 50000;
            var client = (IClient)new Client();
            var (walker, found) = (client.GetControlViewWalker(), new List<string>());
            void Walk(IElement? one, int depth)
            {
                for (; one is not null && depth < 24 && found.Count < 200; one = walker.GetNextSiblingElement(one))
                {
                    if (one.GetCurrentPropertyValue(Type) is Button) found.Add(one.GetCurrentPropertyValue(Name) as string ?? "");
                    Walk(walker.GetFirstChildElement(one), depth + 1);
                }
            }
            Walk(walker.GetFirstChildElement(client.ElementFromHandle(window)), 0);
            return found;
        }
    }
}
