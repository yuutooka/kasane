using System.Runtime.InteropServices.WindowsRuntime;
using System.Text.Json.Nodes;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Controls.Primitives;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml.Media.Imaging;
using Windows.Graphics.Imaging;

namespace Kasane.Panel.Services;

/// <summary>
/// 状態を切り替えても、ほかの要素が動かないかを確かめる（kasane-panel --layout-check 出力フォルダ）。
/// 頁ごとに状態を順に変え、変える前と後で、見えている要素の左上の位置（と、文字以外の高さ）を比べる。
/// 本物の設定を変えないよう、KASANE_HOME を一時フォルダーにして起動すること（README）。
/// 各状態の絵（頁だけ、窓の地は写らない）と、動いた要素の一覧（layout.txt）を出力フォルダーに書く。
/// </summary>
public static class LayoutCheck
{
    sealed record Step(string Name, Func<Task> Act);

    public static async void Run(MainWindow window, string outDir)
    {
        Directory.CreateDirectory(outDir);
        var report = new List<string>();
        try
        {
            await Task.Delay(1500);
            // KASANE_LAYOUT_PAGE=engine のように、1 つの頁だけにもできる
            var only = Environment.GetEnvironmentVariable("KASANE_LAYOUT_PAGE");
            foreach (var (page, steps) in Plan(window).Where(p => string.IsNullOrEmpty(only) || p.Item1 == only))
            {
                window.Go(page);
                await Settle();
                var pageRoot = window.PageElements.First(p => (string)p.Tag == page);
                // 頁の中身（スクロールの中）を基準に比べる。スクロールの位置の変化は、別に数える。
                // 表示の頁のように、スクロールの外に見出し・タブ・見本がある頁は、その外側も比べる
                var page0 = (UserControl)pageRoot;
                var scroller = page0.Content as ScrollViewer ?? (ScrollViewer)page0.FindName("PageScroller");
                var root = (FrameworkElement)scroller.Content;
                var frame = page0.Content == scroller ? null : (FrameworkElement)page0.Content;
                Dictionary<string, Box> Take()
                {
                    var boxes = Snapshot(root);
                    if (frame is not null)
                        foreach (var (path, box) in Snapshot(frame)) boxes["frame" + path] = box;
                    return boxes;
                }
                var offset = scroller.VerticalOffset;
                var before = Take();
                await Shot(pageRoot, Path.Combine(outDir, $"{page}-00-start.png"));
                var n = 1;
                foreach (var step in steps)
                {
                    // 操作そのものに UI のスレッドがかかった時間（ファイルを待っていないかを見る）
                    var clock = System.Diagnostics.Stopwatch.StartNew();
                    await step.Act();
                    var busy = clock.Elapsed.TotalMilliseconds;
                    await Settle();
                    var after = Take();
                    var moved = Compare(before, after);
                    if (Math.Abs(scroller.VerticalOffset - offset) > 0.5) moved.Insert(0, $"スクロール位置 {offset:0}→{scroller.VerticalOffset:0}");
                    offset = scroller.VerticalOffset;
                    report.Add($"{page} / {step.Name}: {(moved.Count == 0 ? "動いた要素なし" : $"{moved.Count} 個が動いた: " + string.Join("; ", moved.Take(6)))}（操作 {busy:0.0} ms）");
                    // 「タブ: …」の : は NTFS では別ストリームになる。全操作を通常の画像に残す。
                    var fileName = string.Join("_", step.Name.Split(Path.GetInvalidFileNameChars()));
                    await Shot(pageRoot, Path.Combine(outDir, $"{page}-{n++:00}-{fileName}.png"));
                    before = after;
                }
            }
        }
        catch (Exception e)
        {
            report.Add("失敗: " + e);
        }
        File.WriteAllLines(Path.Combine(outDir, "layout.txt"), report);
        Application.Current.Exit();
    }

    /// <summary>
    /// 頁ぜんぶ（スクロールの先まで）を、中身の地の色の上に描いて保存する（kasane-panel --full-shots 出力フォルダー）。
    /// kasane は動いていて 3 つのウィンドウを訳している、という状態で撮る。見た目の見直し用。
    /// </summary>
    public static async void FullShots(MainWindow window, string outDir)
    {
        Directory.CreateDirectory(outDir);
        try
        {
            await Task.Delay(1500);
            Running = RunningStatus("local", ["main.rs — kasane — Visual Studio Code", "Steam — Library", "Settings — Display"]);
            // タブのある頁は、タブごとに 1 枚（名前は display-look.png のように「頁-タブ」）
            (string Page, string[] Parts)[] pages =
            [
                ("home", [""]), ("engine", [""]), ("display", ["how", "look", "fit"]), ("reader", [""]), ("recognition", [""]),
                ("learning", [""]), ("developer", Prefs.Trials ? ["kasane", "panel", "neo"] : ["kasane", "panel"]),
            ];
            foreach (var (page, parts) in pages)
            {
                if (parts.Length == 0) continue; // 試作中の頁を出していない
                window.Go(page);
                var pageRoot = window.PageElements.First(p => (string)p.Tag == page);
                foreach (var part in parts)
                {
                    if (pageRoot is Kasane.Panel.Pages.DisplayPage display) display.ShowPart(part);
                    if (pageRoot is Kasane.Panel.Pages.DeveloperPage developer) developer.ShowPart(part);
                    await Settle();
                    await Task.Delay(400);
                    var name = part == "" ? page : $"{page}-{part}";
                    File.AppendAllText(Path.Combine(outDir, "sizes.txt"),
                        $"{name}: window {window.Content.XamlRoot.Size.Width:0} page {pageRoot.ActualWidth:0} {window.PaneState}\n");
                    await FullShot(pageRoot, Path.Combine(outDir, $"{name}.png"), Look.ContentColor());
                }
            }
        }
        catch (Exception e)
        {
            File.WriteAllText(Path.Combine(outDir, "error.txt"), e.ToString());
        }
        Application.Current.Exit();
    }

    static async Task Settle()
    {
        Status(Running);
        await Task.Delay(900);
        Live.Poll(force: true);
        await Task.Delay(250);
    }

    // ---- 本体の状態のまね（一時フォルダーの status.json） ----

    static JsonObject Running = new();

    static void Status(JsonObject s)
    {
        if (s.Count == 0) return;
        var copy = s.DeepClone().AsObject();
        copy["updated"] = KasaneFiles.Now();
        KasaneFiles.Write("status.json", copy);
    }

    static JsonObject RunningStatus(string engine, string[] windows, string state = "ready", string? loading = null, string message = "") => new()
    {
        ["running"] = true,
        ["pid"] = 4242,
        ["exe"] = @"C:\kasane\kasane.exe",
        ["engine"] = engine,
        ["state"] = state,
        ["loading"] = loading,
        ["mode"] = "replace",
        ["message"] = message,
        ["windows"] = new JsonArray(windows.Select(w => (JsonNode)w).ToArray()),
        ["tm"] = 31208,
    };

    static Func<Task> Set(JsonObject status) => () =>
    {
        Running = status;
        if (status.Count == 0) KasaneFiles.Write("status.json", new JsonObject { ["running"] = false, ["updated"] = KasaneFiles.Now() });
        return Task.CompletedTask;
    };

    static Func<Task> Do(Action a) => () =>
    {
        a();
        return Task.CompletedTask;
    };

    static IEnumerable<(string Page, Step[] Steps)> Plan(MainWindow w)
    {
        T Find<T>(string page, string name) where T : FrameworkElement =>
            (T)(w.PageElements.First(p => (string)p.Tag == page).FindName(name)
                ?? throw new InvalidOperationException($"{page}.{name} が見つからない"));
        IEnumerable<T> All<T>(string page) where T : DependencyObject => Descendants(w.PageElements.First(p => (string)p.Tag == page)).OfType<T>();

        string[] three = ["main.rs — kasane — Visual Studio Code", "Steam — Library", "Settings — Display"];
        yield return ("home",
        [
            new("停止中", Set(new JsonObject())),
            new("実行中", Set(RunningStatus("local", []))),
            new("ウィンドウ3つ", Set(RunningStatus("local", three))),
            new("ウィンドウ8つ", Set(RunningStatus("local", Enumerable.Range(1, 8).Select(i => $"Window {i}").ToArray()))),
            new("読み込み中", Set(RunningStatus("local", three, "loading", "deepl"))),
            new("表示モード", Do(() => Find<ComboBox>("home", "Mode").SelectedIndex = 2)),
            new("起動の失敗", Do(() => { })),
        ]);
        var engines = (Kasane.Panel.Pages.EnginePage)w.PageElements.First(p => (string)p.Tag == "engine");
        yield return ("engine", Engines.All.Select((e, i) => new Step($"エンジン{i + 1}", Do(() => engines.Choose(e.Id))))
            .Append(new Step("読み込み中", Set(RunningStatus("local", three, "loading", "deepl"))))
            .Append(new Step("失敗", Set(RunningStatus("local", three, "error", null, "DEEPL_API_KEY がありません"))))
            .Append(new Step("停止中", Set(new JsonObject())))
            .Append(new Step("文脈オフ", Do(() => Find<ToggleSwitch>("engine", "ContextSwitch").IsOn = false)))
            .ToArray());
        // 表示の頁は 3 つのタブに分かれているので、タブを開いてからそのタブの状態を変える（タブを切り替えた段は、動いて当然）
        Kasane.Panel.Pages.DisplayPage Display() => (Kasane.Panel.Pages.DisplayPage)w.PageElements.First(p => (string)p.Tag == "display");
        yield return ("display",
        [
            new("タブ: 収まらないとき", Do(() => Display().ShowPart("fit"))),
            new("縮小オフ", Do(() => Find<ToggleSwitch>("display", "Shrink").IsOn = false)),
            new("縮小オン", Do(() => Find<ToggleSwitch>("display", "Shrink").IsOn = true)),
            new("収まらない場合", Do(() => Find<ComboBox>("display", "Fallback").SelectedIndex = 3)),
            new("タブ: 訳文の見た目", Do(() => Display().ShowPart("look"))),
            new("形2", Do(() => Find<RadioButton>("display", "ShapeRect").IsChecked = true)),
            new("形3", Do(() => Find<RadioButton>("display", "ShapeBrush").IsChecked = true)),
            new("大きさ150", Do(() => Find<Slider>("display", "Scale").Value = 150)),
            new("大きさ60", Do(() => Find<Slider>("display", "Scale").Value = 60)),
            new("英字に合わせる", Do(() => Find<ToggleSwitch>("display", "MatchSize").IsOn = true)),
            new("タブ: 表示のしかた", Do(() => Display().ShowPart("how"))),
            new("モード2", Do(() => All<RadioButton>("display").Where(r => r.GroupName == "mode").ElementAt(1).IsChecked = true)),
            new("M切り替え", Do(() => All<CheckBox>("display").First().IsChecked = false)),
            new("スタイル", Do(() => Find<ComboBox>("display", "StyleChoice").SelectedIndex = 1)),
            new("小さな動き", Do(() => Find<ToggleSwitch>("display", "FineMotion").IsOn = false)),
            new("追従2", Do(() => Find<ComboBox>("display", "MotionChoice").SelectedIndex = 1)),
            new("追従3", Do(() => Find<ComboBox>("display", "MotionChoice").SelectedIndex = 2)),
            new("追従4", Do(() => Find<ComboBox>("display", "MotionChoice").SelectedIndex = 3)),
            new("追従5", Do(() => Find<ComboBox>("display", "MotionChoice").SelectedIndex = 4)),
            new("透かす", Do(() => Find<ToggleSwitch>("display", "Peek").IsOn = true)),
            new("待ち時間", Do(() => Find<Slider>("display", "PeekWait").Value = 1500)),
        ]);
        // 頁が隠れている間は部品が木に無いので、名前で引く（切り替えるときに引く）
        yield return ("recognition", new[] { "Uia", "K2", "Prefetch", "Capture" }
            .Select(name => new Step(name, Do(() =>
            {
                var t = Find<ToggleSwitch>("recognition", name);
                t.IsOn = !t.IsOn;
            })))
            .Append(new Step("サブ1つ", Do(() => Live.Set("source_lang", "en+ko"))))
            .Append(new Step("サブ2つ", Do(() => Live.Set("source_lang", "en+ko+zh-Hans"))))
            .Append(new Step("メインはドイツ語", Do(() => Live.Set("source_lang", "de+ko+zh-Hans"))))
            .Append(new Step("言語は自動", Do(() => Live.Set("source_lang", "auto"))))
            .Append(new Step("英語に戻す", Do(() => Live.Set("source_lang", "en"))))
            .Append(new Step("低遅延", Do(() => Find<ComboBox>("recognition", "Speed").SelectedIndex = 2)))
            .Append(new Step("背景の動き", Do(() => Find<ComboBox>("recognition", "W1Veto").SelectedIndex = 1)))
            .Append(new Step("飛ばす1つ", Do(() => Live.Set("pick_skip", new JsonArray("obs64.exe")))))
            .Append(new Step("飛ばす6つ", Do(() => Live.Set("pick_skip", new JsonArray("a.exe", "b.exe", "c.exe", "d.exe", "e.exe", "f.exe")))))
            .ToArray());
        yield return ("learning",
        [
            new("保存オン", Do(() => Find<ToggleSwitch>("learning", "Learn").IsOn = true)),
            new("除外1つ", Do(() => Live.Set("learn_exclude", new JsonArray("keepass.exe")))),
            new("除外6つ", Do(() => Live.Set("learn_exclude", new JsonArray("a.exe", "b.exe", "c.exe", "d.exe", "e.exe", "f.exe")))),
            new("上限", Do(() => Find<NumberBox>("learning", "Cap").Value = 4096)),
            new("動きの材料", Do(() => Find<ToggleSwitch>("learning", "W1Collect").IsOn = true)),
        ]);
        yield return ("developer",
        [
            new("自己チェック", Do(() => Find<ToggleSwitch>("developer", "Judge").IsOn = true)),
            new("実行中", Set(RunningStatus("local", three))),
            new("停止中", Set(new JsonObject())),
        ]);
    }

    // ---- 位置を比べる ----

    sealed record Box(string Name, double X, double Y, double H, bool IsText);

    static IEnumerable<DependencyObject> Descendants(DependencyObject root)
    {
        var count = VisualTreeHelper.GetChildrenCount(root);
        for (var i = 0; i < count; i++)
        {
            var child = VisualTreeHelper.GetChild(root, i);
            yield return child;
            foreach (var d in Descendants(child)) yield return d;
        }
    }

    /// <summary>見えている要素の位置。木の中の道順を名前にする（同じ要素を前後で突き合わせる）。</summary>
    static Dictionary<string, Box> Snapshot(FrameworkElement root)
    {
        var boxes = new Dictionary<string, Box>();
        void Walk(DependencyObject node, string path)
        {
            var count = VisualTreeHelper.GetChildrenCount(node);
            for (var i = 0; i < count; i++)
            {
                var child = VisualTreeHelper.GetChild(node, i);
                var p = $"{path}/{i}";
                if (child is FrameworkElement fe)
                {
                    if (fe.Visibility != Visibility.Visible || fe.ActualWidth <= 0) continue;
                    // 吹き出し（Flyout）や、項目の一覧の中身は比べない（顔ぶれが変わるのは想定どおり）
                    if (fe is Popup) continue;
                    var name = string.IsNullOrEmpty(fe.Name) ? fe.GetType().Name : $"{fe.GetType().Name}#{fe.Name}";
                    try
                    {
                        var r = fe.TransformToVisual(root).TransformBounds(new Windows.Foundation.Rect(0, 0, fe.ActualWidth, fe.ActualHeight));
                        boxes[p] = new Box(name, r.X, r.Y, r.Height, fe is TextBlock);
                    }
                    catch (ArgumentException)
                    {
                        continue;
                    }
                    // 部品の中の動き（スイッチの丸・つまみ）と、高さの決まった枠の中の一覧は、比べない
                    if (fe is ToggleSwitch or Slider or ComboBox or NumberBox or TextBox or CheckBox or RadioButton or Button) continue;
                    if (fe is ScrollViewer) continue;
                }
                Walk(child, p);
            }
        }
        Walk(root, "");
        return boxes;
    }

    static List<string> Compare(Dictionary<string, Box> before, Dictionary<string, Box> after)
    {
        var moved = new List<string>();
        foreach (var (path, a) in before)
        {
            if (!after.TryGetValue(path, out var b) || a.Name != b.Name) continue;
            var shifted = Math.Abs(a.X - b.X) > 0.5 || Math.Abs(a.Y - b.Y) > 0.5;
            var resized = !a.IsText && Math.Abs(a.H - b.H) > 0.5;
            if (shifted || resized) moved.Add($"{a.Name} ({a.X:0},{a.Y:0},h{a.H:0}→{b.X:0},{b.Y:0},h{b.H:0})");
        }
        return moved;
    }

    static async Task Shot(FrameworkElement root, string path, Windows.UI.Color? background = null)
    {
        var target = root is UserControl { Content: ScrollViewer { Content: FrameworkElement content } } ? content : root;
        var (data, width, height) = await Render(target, background);
        await Save(path, data, width, height);
    }

    /// <summary>
    /// 頁ぜんぶの絵。見出しとタブがスクロールの外にある頁（表示の頁）は、外の部分（Head）と中身を縦につなぐ
    /// （頁をそのまま描くと、窓の高さで切れる）。
    /// </summary>
    static async Task FullShot(FrameworkElement root, string path, Windows.UI.Color background)
    {
        if (root is UserControl { Content: not ScrollViewer } page
            && page.FindName("Head") is StackPanel head
            && page.FindName("PageScroller") is ScrollViewer { Content: StackPanel body })
        {
            // 描く物の無い余白は絵に入らず、2 枚の幅と左端がずれるので、撮る間だけ地を塗る
            var (headFill, bodyFill) = (head.Background, body.Background);
            head.Background = body.Background = new SolidColorBrush(background);
            await Task.Delay(50);
            var top = await Render(head, background);
            var rest = await Render(body, background);
            (head.Background, body.Background) = (headFill, bodyFill);
            if (top.Width == rest.Width)
            {
                await Save(path, [.. top.Data, .. rest.Data], top.Width, top.Height + rest.Height);
                return;
            }
        }
        await Shot(root, path, background);
    }

    static async Task<(byte[] Data, int Width, int Height)> Render(FrameworkElement target, Windows.UI.Color? background)
    {
        var bitmap = new RenderTargetBitmap();
        await bitmap.RenderAsync(target);
        var data = (await bitmap.GetPixelsAsync()).ToArray();
        if (background is { } bg)
        {
            // 透けている所を、中身の地の色で埋める（画素は前乗算の BGRA）
            for (var i = 0; i < data.Length; i += 4)
            {
                var a = data[i + 3] / 255.0;
                data[i] = (byte)(data[i] + bg.B * (1 - a));
                data[i + 1] = (byte)(data[i + 1] + bg.G * (1 - a));
                data[i + 2] = (byte)(data[i + 2] + bg.R * (1 - a));
                data[i + 3] = 255;
            }
        }
        return (data, bitmap.PixelWidth, bitmap.PixelHeight);
    }

    static async Task Save(string path, byte[] data, int width, int height)
    {
        using var stream = new Windows.Storage.Streams.InMemoryRandomAccessStream();
        var encoder = await BitmapEncoder.CreateAsync(BitmapEncoder.PngEncoderId, stream);
        encoder.SetPixelData(BitmapPixelFormat.Bgra8, BitmapAlphaMode.Premultiplied, (uint)width, (uint)height, 96, 96, data);
        await encoder.FlushAsync();
        stream.Seek(0);
        var bytes = new byte[stream.Size];
        await stream.AsStreamForRead().ReadExactlyAsync(bytes);
        await File.WriteAllBytesAsync(path, bytes);
    }
}
