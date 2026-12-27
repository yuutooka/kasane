using System;
using System.Collections.Generic;
using System.IO;
using System.Linq;
using System.Runtime.CompilerServices;
using Kasane.Marks;

// 新芽の道具の試し。小さな頁と記録をその場で作り、付く・古くなる・消える・付け忘れ・理由つきで外す、を 1 つずつ見る。
// 最後に、このリポジトリの本物の頁と記録も見る。使い方: dotnet run --project panel-winui/marks/tests

const int Keep = 2;
var failed = 0;

var pageA = """
    <UserControl xmlns="p" xmlns:x="http://schemas.microsoft.com/winfx/2006/xaml" xmlns:c="using:c">
      <StackPanel>
        <c:SettingRow Header="前からの行"><ToggleSwitch x:Name="Old" /></c:SettingRow>
        <c:SettingRow Header="足した行"><StackPanel><Slider x:Name="Added" /><TextBlock x:Name="AddedText" /></StackPanel></c:SettingRow>
      </StackPanel>
    </UserControl>
    """.Replace("\r", ""); // Windows では改行が CRLF で入る
const string Before = "[0.2.0]\n\n[前から]\nA.Old\t前からの行\n";

Test("足した行には、書かなくても新芽が付き、知らせは出ない", () =>
{
    var (shown, notices) = Run(pageA, Before, "0.2.0");
    Same("A.Added=0", shown);
    Same("", notices);
});

Test("版が進むと 1 → 2 と古くなり、三つ前で消える", () =>
{
    var ledger = Ledger.Parse(Before);
    foreach (var (version, want) in new[] { ("0.2.1", "A.Added=0"), ("0.2.2", "A.Added=1"), ("0.3.0", "A.Added=2"), ("0.3.1", "") })
    {
        // 公開の前に記録する。まだ記録していなくても、版の番号が進んでいれば同じに見える
        Same(want, Run(pageA, ledger.Write(), version).Shown);
        ledger = Work.Record(Scan(pageA), ledger, version);
        Same(want, Run(pageA, ledger.Write(), version).Shown);
    }
    Same("0.3.1 0.3.0 0.2.2 0.2.1 0.2.0 前から", string.Join(" ", ledger.Sections.Select(s => s.Version)));
});

Test("公開したあとに項目を足すと、番号を上げる前でも、前の版の新芽は 1 つ古くなる", () =>
{
    var ledger = Work.Record(Scan(pageA), Ledger.Parse(Before), "0.2.1");
    var more = pageA.Replace("</StackPanel>\n</UserControl>", "<c:SettingRow Header=\"次の行\"><ComboBox x:Name=\"Next\" /></c:SettingRow></StackPanel>\n</UserControl>");
    Same("A.Added=1 A.Next=0", Run(more, ledger.Write(), "0.2.1").Shown);
});

Test("残す版の数は、1 つの数字で変わる", () =>
{
    var ledger = "[0.5.0]\n[0.4.0]\n[0.3.0]\n[0.2.0]\nA.Added\t足した行\n[前から]\nA.Old\t前からの行\n";
    Same("", Run(pageA, ledger, "0.5.0", keep: 2).Shown);
    Same("A.Added=3", Run(pageA, ledger, "0.5.0", keep: 3).Shown);
    Same("", Run(pageA, "[0.2.0]\n[前から]\nA.Old\nA.Added\n", "0.2.0", keep: 9).Shown); // 「前から」は、版が少なくても出ない
});

Test("行の外に足した操作は、付け忘れを知らせる（ファイルと行の番号つき）", () =>
{
    var (shown, notices) = Run(pageA.Replace("<c:SettingRow Header=\"足した行\">", "<ToggleSwitch x:Name=\"Loose\" />\n<c:SettingRow Header=\"足した行\">"), Before, "0.2.0");
    Same("A.Added=0 A.Loose=0", shown);
    Same("SPROUT01:4", notices);
});

Test("RowMark を手で置けば、知らせは止まる", () =>
{
    var page = pageA.Replace("<c:SettingRow Header=\"足した行\">", "<ToggleSwitch x:Name=\"Loose\" /><c:RowMark Item=\"Loose\" />\n<c:SettingRow Header=\"足した行\">");
    Same("", Run(page, Before, "0.2.0").Notices);
    Same("SPROUT05:4", Run(page.Replace("Item=\"Loose\"", "Item=\"Lose\"").Replace("<ToggleSwitch x:Name=\"Loose\" />", ""), Before, "0.2.0").Notices); // 名前の書き間違い
    Same("SPROUT03:4", Run(page.Replace("Item=\"Loose\"", "Kind=\"new\"").Replace("<ToggleSwitch x:Name=\"Loose\" />", ""), Before, "0.2.0").Notices); // 期限の無い新芽
    Same("", Run(page.Replace("Item=\"Loose\"", "Kind=\"move\"").Replace("<ToggleSwitch x:Name=\"Loose\" />", ""), Before, "0.2.0").Notices);
});

Test("囲みを指せば、中の操作もまとめて 1 つの新芽で足りる。囲みも、版が進めば古くなる", () =>
{
    var page = pageA.Replace("<c:SettingRow Header=\"足した行\">", "<StackPanel x:Name=\"Box\"><c:RowMark Item=\"Box\" /><Button x:Name=\"In\" /><Button x:Name=\"Out\" /></StackPanel>\n<c:SettingRow Header=\"足した行\">");
    Same("A.Added=0 A.Box=0 A.In=0 A.Out=0", All(Run(page, Before, "0.2.0")));
    var ledger = Work.Record(Scan(page), Ledger.Parse(Before), "0.2.1").Write();
    Same("A.Added=1 A.Box=1 A.In=1 A.Out=1", All(Run(page, ledger, "0.2.2")));
});

Test("理由を書けば、付けずに済む。囲みに書けば、中の全部に効く。空の理由は通さない", () =>
{
    Same("", All(Run(pageA.Replace("Header=\"足した行\"", "Header=\"足した行\" c:RowMark.Skip=\"見出しを分けただけ\""), Before, "0.2.0")));
    Same("", All(Run(pageA.Replace("<StackPanel>\n", "<StackPanel c:RowMark.Skip=\"頁ごと試作\"><Button x:Name=\"Loose\" />\n"), Before, "0.2.0")));
    Same("A.Added=0 | SPROUT02:4", All(Run(pageA.Replace("Header=\"足した行\"", "Header=\"足した行\" c:RowMark.Skip=\" \""), Before, "0.2.0")));
});

Test("見出しの書き直し・操作の名前の変更・頁の引っ越しでは、新しい項目にならない", () =>
{
    Same("A.Added=0", Run(pageA.Replace("前からの行", "言い直した行"), Before, "0.2.0").Shown);
    Same("A.Added=0", Run(pageA.Replace("x:Name=\"Old\"", "x:Name=\"Renamed\""), Before, "0.2.0").Shown);
    Same("A.Added=0", Run(pageA, Before.Replace("A.Old", "B.Old"), "0.2.0").Shown);
    var ledger = Work.Record(Scan(pageA.Replace("x:Name=\"Old\"", "x:Name=\"Renamed\"")), Ledger.Parse(Before), "0.2.1");
    Same("A.Renamed", string.Join(" ", ledger.Sections.Last().Items.Select(i => i.Id)));
});

Test("前の書き方の Marks=\"new\" は、新しい間はそのままでよく、古くなったら消すように知らせる", () =>
{
    var page = pageA.Replace("Header=\"足した行\"", "Header=\"足した行\" Marks=\"new\"");
    Same("A.Added=0", All(Run(page, Before, "0.2.0")));
    Same("A.Added=1 | SPROUT04:4", All(Run(page, "[0.2.1]\nA.Added\t足した行\n[前から]\nA.Old\n", "0.2.2")));
});

Test("公開する版では、記録の忘れを止める", () =>
{
    Same("SPROUT08", Recorded(pageA, Before, "0.2.0")); // 増えた項目を書いていない
    Same("SPROUT08", Recorded(pageA, "[0.2.0]\n[前から]\nA.Old\nA.Added\n", "0.2.1")); // 版の見出しが無い
    Same("", Recorded(pageA, Work.Record(Scan(pageA), Ledger.Parse(Before), "0.2.1").Write(), "0.2.1"));
});

Test("コードで並べる一覧（エンジン・表示モード・settings.json）も数える", () =>
{
    var dir = Directory.CreateTempSubdirectory("marks").FullName;
    Directory.CreateDirectory(Path.Combine(dir, "Pages"));
    Directory.CreateDirectory(Path.Combine(dir, "Services"));
    File.WriteAllText(Path.Combine(dir, "Services", "Engines.cs"), "new(\"deepl\", \"DeepL\", true, \"1 秒\",\nnew(\"tiny\", \"小さい\", false, \"0.1 秒\", // 新芽なし: 試しの物\n    (\"always\", \"常に翻訳\"),\n");
    File.WriteAllText(Path.Combine(dir, "Services", "Schema.cs"), "new(\"scale\", Kind.Number, 1.0, \"表示\"),\n");
    var notices = new List<Notice>();
    var found = Work.Scan(dir, notices);
    Same("engine.deepl engine.tiny mode.always settings.scale", string.Join(" ", found.Select(f => f.Id)));
    Same("engine.deepl=0 mode.always=0 settings.scale=0", Text(Work.Check(found, Ledger.Parse("[0.2.0]\n[前から]\n"), "0.2.0", Keep, notices)));
    Same("", Text(notices));
    File.WriteAllText(Path.Combine(dir, "Services", "Schema.cs"), "書き方が変わった\n");
    Work.Scan(dir, notices);
    Same("SPROUT07:1", Text(notices));
    Directory.Delete(dir, true);
});

Test("本物の頁: 同じ名前の項目が無く、知らせも出ない", () =>
{
    var panel = Path.GetFullPath(Path.Combine(Path.GetDirectoryName(Here())!, "..", ".."));
    var notices = new List<Notice>();
    var found = Work.Scan(panel, notices);
    var text = File.ReadAllText(Path.Combine(panel, "marks", "items.txt"));
    Work.Check(found, Ledger.Parse(text), Work.Version(File.ReadAllText(Path.Combine(panel, "..", "Cargo.toml"))), Keep, notices);
    Same("", string.Join("\n", notices));
    Same(text.Replace("\r", ""), Ledger.Parse(text).Write()); // 読んで書いても変わらない
    if (found.Count < 150) throw new Exception($"見つけた項目が少なすぎます: {found.Count}");
});

Console.WriteLine(failed == 0 ? "すべて通りました" : $"{failed} 件、通りません");
return failed == 0 ? 0 : 1;

void Test(string name, Action run)
{
    try { run(); Console.WriteLine("ok    " + name); }
    catch (Exception e) { failed++; Console.WriteLine($"失敗  {name}\n      {e.Message}"); }
}

static void Same(string want, string got)
{
    if (want != got) throw new Exception($"「{want}」のはずが「{got}」");
}

static List<Found> Scan(string page, List<Notice>? notices = null)
{
    var found = new List<Found>();
    Work.Xaml("A.xaml", page, found, notices ?? []);
    return found;
}

static (string Shown, string Notices) Run(string page, string ledger, string version, int keep = Keep)
{
    var notices = new List<Notice>();
    var found = Scan(page, notices);
    return (Text(Work.Check(found, Ledger.Parse(ledger), version, keep, notices)), Text(notices));
}

static string All((string Shown, string Notices) r) => r.Notices.Length > 0 ? r.Shown + " | " + r.Notices : r.Shown;

static string Recorded(string page, string ledger, string version)
{
    var notices = new List<Notice>();
    Work.Recorded(Scan(page), Ledger.Parse(ledger), version, "items.txt", notices);
    return string.Join(" ", notices.Select(n => n.Code));
}

static string Text(object o) => o is List<Notice> n ? string.Join(" ", n.Select(x => $"{x.Code}:{x.Line}")) : string.Join(" ", ((IEnumerable<KeyValuePair<string, int>>)o).Select(x => $"{x.Key}={x.Value}"));
static string Here([CallerFilePath] string path = "") => path;
