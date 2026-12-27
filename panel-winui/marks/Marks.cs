#nullable enable
using System;
using System.Collections.Generic;
using System.IO;
using System.Linq;
using System.Text;
using System.Text.RegularExpressions;
using System.Xml;
using System.Xml.Linq;

namespace Kasane.Marks
{
    // 新しい項目の新芽（Controls/RowMark.cs）を、組み立てのときに管理する。使い方は Marks.targets の頭。
    //   1. 頁の XAML と一覧のコードから、今ある項目を数え上げる（Scan）
    //   2. 記録（items.txt）と比べて、何版前に増えた項目かを出す（Ages）
    //   3. パネルが読む表（FreshTable）を書き、付け忘れを知らせる（Check）
    // 組み立ての道具（MSBuild）が、このファイル 1 つをその場で組み立てて使う。試しは tests/。

    /// <summary>見つけた項目 1 つ。</summary>
    public sealed class Found
    {
        public string Id = "", Label = "", File = "";
        public int Line, Column;
        /// <summary>新芽を自動で置ける所か（設定の行と、コードで並べる一覧）。違えば、RowMark を手で置く。</summary>
        public bool Auto;
        /// <summary>RowMark の Item で、これか、これの入った囲みが指されているか。</summary>
        public bool Placed;
        internal XElement? Part;
        /// <summary>新芽を付けない理由。書いていなければ null。</summary>
        public string? Skip;
        /// <summary>行に前の書き方の Marks="new" がある。</summary>
        public bool ByHand;
    }

    /// <summary>知らせ 1 つ（どのファイルの何行目か）。</summary>
    public sealed class Notice
    {
        public string Code = "", Text = "", File = "";
        public int Line, Column;
        public override string ToString() => $"{File}({Line},{Column}): {Code}: {Text}";
    }

    /// <summary>項目がどの版で増えたかの記録。新しい版が上、いちばん下が「前から」（記録を始める前からある物）。</summary>
    public sealed class Ledger
    {
        public const string Before = "前から";
        public readonly List<(string Version, List<(string Id, string Label)> Items)> Sections = new();

        public string? Newest => Sections.Count > 0 && Sections[0].Version != Before ? Sections[0].Version : null;

        public static Ledger Parse(string text)
        {
            var ledger = new Ledger();
            foreach (var raw in text.Replace("\r", "").Split('\n'))
            {
                var line = raw.TrimEnd();
                if (line.Length == 0 || line[0] == '#') continue;
                if (line[0] == '[' && line[line.Length - 1] == ']') ledger.Sections.Add((line.Substring(1, line.Length - 2), new()));
                else if (ledger.Sections.Count == 0) throw new FormatException("記録の項目の前に、版の見出し（[0.2.0] など）がありません: " + line);
                else
                {
                    var at = line.IndexOf('\t');
                    ledger.Sections[ledger.Sections.Count - 1].Items.Add(at < 0 ? (line, "") : (line.Substring(0, at), line.Substring(at + 1)));
                }
            }
            return ledger;
        }

        public string Write()
        {
            var text = new StringBuilder(
                "# 操作パネルの項目が、どの版で増えたか（新しい項目の新芽の元）。新しい版が上。\n" +
                "# 項目を足したときは、書かなくてよい。公開する版を作る前に、次の 1 行で書き足す:\n" +
                "#   dotnet msbuild panel-winui -t:RecordMarks\n");
            foreach (var (version, items) in Sections)
            {
                text.Append($"\n[{version}]\n");
                foreach (var (id, label) in items) text.Append(label.Length > 0 ? $"{id}\t{label}\n" : id + "\n");
            }
            return text.ToString();
        }
    }

    public static class Work
    {
        static readonly XNamespace X = "http://schemas.microsoft.com/winfx/2006/xaml";

        /// <summary>設定の行の外にあっても、項目として数える部品。</summary>
        static readonly HashSet<string> Controls = new()
        {
            "ToggleSwitch", "ToggleButton", "CheckBox", "RadioButton", "ComboBox", "Slider", "NumberBox", "TextBox", "PasswordBox",
            "Button", "HyperlinkButton", "DropDownButton", "SplitButton", "SelectorBarItem", "NavigationViewItem",
        };

        // ---- 1. 数え上げる ----

        /// <summary>パネルのフォルダーから、今ある項目を全部。</summary>
        public static List<Found> Scan(string panel, List<Notice> notices)
        {
            var found = new List<Found>();
            var pages = Directory.GetFiles(Path.Combine(panel, "Pages"), "*.xaml").OrderBy(f => f, StringComparer.Ordinal).ToList();
            pages.Insert(0, Path.Combine(panel, "MainWindow.xaml"));
            foreach (var page in pages.Where(File.Exists)) Xaml(page, File.ReadAllText(page), found, notices);
            var engines = Path.Combine(panel, "Services", "Engines.cs");
            List(engines, "engine", @"\bnew\(""([\w-]+)"",\s*""([^""]+)"",\s*(?:true|false)\b", found, notices);
            List(engines, "mode", @"^\s*\(""([\w-]+)"",\s*""([^""]+)""\)", found, notices);
            List(Path.Combine(panel, "Services", "Schema.cs"), "settings", @"\bnew\(""([\w-]+)"",\s*Kind\.", found, notices);
            foreach (var same in found.GroupBy(f => f.Id).Where(g => g.Count() > 1))
                Tell(notices, "SPROUT06", same.Last(), $"「{same.Key}」という項目が 2 つあり、見分けられません。中の操作に x:Name を付けてください");
            return found;
        }

        /// <summary>頁 1 つ。</summary>
        public static void Xaml(string file, string text, List<Found> found, List<Notice> notices)
        {
            var page = Path.GetFileNameWithoutExtension(file);
            var root = XDocument.Parse(text, LoadOptions.SetLineInfo).Root!;
            var here = new List<Found>();
            var marks = new List<XElement>();
            Walk(root, null, false);
            foreach (var mark in marks)
            {
                var item = (string?)mark.Attribute("Item");
                var target = item is null ? null : here.FirstOrDefault(f => f.Id == page + "." + item);
                // 操作でない物（いくつかをまとめた囲みなど）を指したら、それを項目 1 つとして数える
                if (target is null && item is not null && root.Descendants().FirstOrDefault(e => Text(e, X + "Name") == item) is { } part)
                    here.Add(target = At(new Found { Id = page + "." + item, File = file }, part));
                if (target is not null)
                {
                    target.Placed = true;
                    foreach (var inner in here.Where(f => f.Part!.Ancestors().Contains(target.Part))) inner.Placed = true;
                }
                else if (item is not null) Tell(notices, "SPROUT05", At(new Found { File = file }, mark), $"新芽の Item=\"{item}\" が指す項目が、この頁にありません");
                else if ((string?)mark.Attribute("Kind") is null or "new")
                    Tell(notices, "SPROUT03", At(new Found { File = file }, mark), "この新芽には期限がありません。Item=\"項目の x:Name\" で、どの項目の物かを書いてください");
            }
            found.AddRange(here);

            void Walk(XElement e, string? skip, bool row)
            {
                var kind = e.Name.LocalName;
                var reason = e.Attributes().FirstOrDefault(a => a.Name.LocalName == "RowMark.Skip");
                if (reason is not null)
                {
                    if (reason.Value.Trim().Length > 0) skip = reason.Value.Trim();
                    else Tell(notices, "SPROUT02", At(new Found { File = file }, e), "新芽を付けない理由が空です。RowMark.Skip に理由を書いてください");
                }
                if (kind == "RowMark") marks.Add(e);
                else if (kind == "SettingRow")
                {
                    var name = Named(e.Elements()) ?? Text(e, X + "Name") ?? Text(e, "Header") ?? "";
                    here.Add(At(new Found
                    {
                        Id = page + "." + name, Label = Text(e, "Header") ?? "", File = file, Skip = skip, Auto = true,
                        ByHand = (Text(e, "Marks") ?? "").Split(' ').Contains("new"),
                    }, e));
                    row = true;
                }
                else if (!row && Controls.Contains(kind))
                {
                    var label = Text(e, "Content") ?? Text(e, "Text") ?? Text(e, "Header") ?? Text(e, "AutomationProperties.Name");
                    if ((Text(e, X + "Name") ?? Text(e, "Tag") ?? label) is { } name)
                        here.Add(At(new Found { Id = page + "." + name, Label = label ?? "", File = file, Skip = skip }, e));
                }
                foreach (var child in Inside(e)) Walk(child, skip, row);
            }
        }

        /// <summary>
        /// 中に並ぶ部品（吹き出し・資源・雛形の中は見ない）。パネルの側の Services/Fresh.cs も同じようにたどる。
        /// </summary>
        static IEnumerable<XElement> Inside(XElement e) => e.Name.LocalName == "TextBlock" ? Enumerable.Empty<XElement>()
            : e.Elements().SelectMany(c =>
            {
                var dot = c.Name.LocalName.IndexOf('.');
                if (dot < 0) return new[] { c };
                return c.Name.LocalName.Substring(dot + 1) is "Content" or "Child" or "Children" or "Items" or "MenuItems" or "FooterMenuItems" ? c.Elements() : Enumerable.Empty<XElement>();
            });

        /// <summary>行の中で、はじめに出てくる名前（x:Name）。</summary>
        static string? Named(IEnumerable<XElement> parts)
        {
            foreach (var part in parts)
            {
                if (part.Name.LocalName.Contains('.') && !part.Name.LocalName.EndsWith(".Content")) continue;
                if ((part.Name.LocalName.Contains('.') ? Named(part.Elements()) : Text(part, X + "Name") ?? Named(Inside(part))) is { } name) return name;
            }
            return null;
        }

        static string? Text(XElement e, XName name) => e.Attribute(name)?.Value is { Length: > 0 } v ? v : null;

        static Found At(Found f, XElement e)
        {
            var info = (IXmlLineInfo)e;
            (f.Line, f.Column, f.Part) = (info.LineNumber, info.LinePosition, e);
            return f;
        }

        /// <summary>コードで並べる一覧。1 行に 1 つ。付けないときは、その行の終わりに「// 新芽なし: 理由」。</summary>
        static void List(string file, string group, string pattern, List<Found> found, List<Notice> notices)
        {
            if (!File.Exists(file)) return;
            var (lines, before) = (File.ReadAllLines(file), found.Count);
            for (var i = 0; i < lines.Length; i++)
            {
                var m = Regex.Match(lines[i], pattern);
                if (!m.Success) continue;
                var item = new Found { Id = group + "." + m.Groups[1].Value, Label = m.Groups[2].Value, File = file, Line = i + 1, Column = m.Index + 1, Auto = true };
                var skip = Regex.Match(lines[i], @"//.*新芽なし[:：]?\s*(.*)$");
                if (skip.Success && skip.Groups[1].Value.Trim().Length > 0) item.Skip = skip.Groups[1].Value.Trim();
                else if (skip.Success) Tell(notices, "SPROUT02", item, "新芽を付けない理由が空です。「新芽なし:」の後ろに理由を書いてください");
                found.Add(item);
            }
            if (found.Count == before)
                Tell(notices, "SPROUT07", new Found { File = file, Line = 1, Column = 1 }, $"「{group}」の一覧を読み取れません。書き方が変わったら、marks/Marks.cs の形も合わせてください");
        }

        // ---- 2. 何版前か ----

        public static Dictionary<string, (int Section, string Id)> Match(List<Found> found, Ledger ledger)
        {
            var rows = ledger.Sections.SelectMany((s, i) => s.Items.Select(x => (Section: i, x.Id, x.Label))).ToList();
            var matched = new Dictionary<string, (int, string)>();
            var now = new HashSet<string>(found.Select(f => f.Id));
            foreach (var r in rows.Where(r => now.Contains(r.Id))) matched[r.Id] = (r.Section, r.Id);
            var gone = rows.Where(r => !now.Contains(r.Id)).ToList();
            foreach (var same in new Func<Found, (int Section, string Id, string Label), bool>[]
            {
                (f, r) => f.Label == r.Label && Tail(f.Id) == Tail(r.Id),
                (f, r) => f.Label.Length > 0 && f.Label == r.Label && Head(f.Id) == Head(r.Id),
            })
            {
                foreach (var f in found.Where(f => !matched.ContainsKey(f.Id)))
                {
                    var at = gone.FindIndex(r => same(f, r));
                    if (at < 0) continue;
                    matched[f.Id] = (gone[at].Section, gone[at].Id);
                    gone.RemoveAt(at);
                }
            }
            return matched;
            static string Head(string id) => id.Substring(0, id.IndexOf('.'));
            static string Tail(string id) => id.Substring(id.IndexOf('.') + 1);
        }

        /// <summary>
        /// 項目ごとに、何版前に増えたか（0 = 今の版）。「前から」の物は入らない。
        /// まだ記録に無い項目があるか、版の番号が記録より進んでいれば、作っているのは次の版なので、記録の版は 1 つずつ古くなる。
        /// </summary>
        public static Dictionary<string, int> Ages(List<Found> found, Ledger ledger, string version)
        {
            var matched = Match(found, ledger);
            var next = version != ledger.Newest || found.Any(f => !matched.ContainsKey(f.Id)) ? 1 : 0;
            var ages = new Dictionary<string, int>();
            foreach (var f in found)
            {
                if (!matched.TryGetValue(f.Id, out var row)) ages[f.Id] = 0;
                else if (ledger.Sections[row.Section].Version != Ledger.Before) ages[f.Id] = row.Section + next;
            }
            return ages;
        }

        // ---- 3. 表と知らせ ----

        /// <summary>パネルに出す新芽（項目 → 何版前か）。keep は、枯れていく新芽を残す版の数。</summary>
        public static SortedDictionary<string, int> Check(List<Found> found, Ledger ledger, string version, int keep, List<Notice> notices)
        {
            var ages = Ages(found, ledger, version);
            var shown = new SortedDictionary<string, int>(StringComparer.Ordinal);
            foreach (var f in found)
            {
                var fresh = ages.TryGetValue(f.Id, out var age) && age <= keep;
                if (f.ByHand && (!fresh || age > 0) && f.Skip is null)
                    Tell(notices, "SPROUT04", f, $"「{f.Label}」の Marks=\"new\" は、もう要りません（新芽は自動で付き、期限で消えます）。消してください");
                if (!fresh || f.Skip is not null) continue;
                shown[f.Id] = age;
                if (age == 0 && !f.Auto && !f.Placed)
                    Tell(notices, "SPROUT01", f, $"新しい項目「{(f.Label.Length > 0 ? f.Label : f.Id)}」に新芽が付いていません。そばに <c:RowMark Item=\"{f.Id.Substring(f.Id.IndexOf('.') + 1)}\" /> を置くか、付けない理由を c:RowMark.Skip=\"…\" に書いてください");
            }
            return shown;
        }

        /// <summary>公開する前に、記録が済んでいるか。</summary>
        public static void Recorded(List<Found> found, Ledger ledger, string version, string file, List<Notice> notices)
        {
            var matched = Match(found, ledger);
            var fresh = found.Where(f => !matched.ContainsKey(f.Id)).ToList();
            if (version == ledger.Newest && fresh.Count == 0) return;
            var why = version != ledger.Newest ? $"この版（{version}）の見出し" : $"増えた項目 {fresh.Count} 個（{string.Join("、", fresh.Take(3).Select(f => f.Label.Length > 0 ? f.Label : f.Id))}{(fresh.Count > 3 ? " など" : "")}）";
            Tell(notices, "SPROUT08", new Found { File = file, Line = 1, Column = 1 }, $"記録に、{why}がありません。dotnet msbuild panel-winui -t:RecordMarks で書き足してください");
        }

        /// <summary>今ある項目を、この版の物として書き足す。無くなった項目は消し、名前の替わった項目は書き直す。</summary>
        public static Ledger Record(List<Found> found, Ledger ledger, string version)
        {
            var matched = Match(found, ledger);
            var next = new Ledger();
            if (ledger.Sections.All(s => s.Version != version)) next.Sections.Add((version, new()));
            foreach (var (name, _) in ledger.Sections) next.Sections.Add((name, new()));
            if (next.Sections.All(s => s.Version != Ledger.Before)) next.Sections.Add((Ledger.Before, new()));
            foreach (var f in found.GroupBy(f => f.Id).Select(g => g.First()))
            {
                var section = matched.TryGetValue(f.Id, out var row) ? ledger.Sections[row.Section].Version : version;
                next.Sections.First(s => s.Version == section).Items.Add((f.Id, Regex.Replace(f.Label, @"\s+", " ")));
            }
            return next;
        }

        /// <summary>パネルに入れる表（C#）。</summary>
        public static string Table(IEnumerable<KeyValuePair<string, int>> shown)
        {
            var text = new StringBuilder("// marks/Marks.cs が組み立てのたびに書く。手で直さない\nnamespace Kasane.Panel.Services;\n\nstatic class FreshTable\n{\n    /// <summary>新芽を出す項目 → 何版前に増えたか。</summary>\n    public static readonly System.Collections.Generic.Dictionary<string, int> Ages = new()\n    {\n");
            foreach (var one in shown) text.Append($"        [@\"{one.Key.Replace("\"", "\"\"")}\"] = {one.Value},\n");
            return text.Append("    };\n}\n").ToString();
        }

        /// <summary>Cargo.toml の版（kasane とパネルで同じ物を使う）。</summary>
        public static string Version(string cargo) =>
            Regex.Match(cargo, @"^version\s*=\s*""([^""]+)""", RegexOptions.Multiline) is { Success: true } m ? m.Groups[1].Value : throw new FormatException("Cargo.toml に版がありません");

        static void Tell(List<Notice> notices, string code, Found at, string text) =>
            notices.Add(new Notice { Code = code, Text = text, File = at.File, Line = at.Line, Column = at.Column });
    }

#if !MARKS_TESTS
    /// <summary>MSBuild から呼ぶ入口（Marks.targets）。</summary>
    public sealed class PanelMarks : Microsoft.Build.Utilities.Task
    {
        [Microsoft.Build.Framework.Required] public string Panel { get; set; } = "";
        [Microsoft.Build.Framework.Required] public string Items { get; set; } = "";
        [Microsoft.Build.Framework.Required] public string Cargo { get; set; } = "";
        public int Keep { get; set; }
        /// <summary>空でなければ、パネルに入れる表をここに書く。</summary>
        public string Table { get; set; } = "";
        /// <summary>記録に書き足す。</summary>
        public bool Record { get; set; }
        /// <summary>知らせを失敗にし、記録が済んでいるかも見る（公開する版）。</summary>
        public bool Strict { get; set; }

        public override bool Execute()
        {
            var notices = new List<Notice>();
            var found = Work.Scan(Panel, notices);
            var ledger = Ledger.Parse(File.ReadAllText(Items));
            var version = Work.Version(File.ReadAllText(Cargo));
            if (Record)
            {
                ledger = Work.Record(found, ledger, version);
                Write(Items, ledger.Write());
                var added = ledger.Sections.First(s => s.Version == version).Items;
                Log.LogMessage(Microsoft.Build.Framework.MessageImportance.High, $"{version} で増えた項目: {added.Count} 個{string.Concat(added.Select(i => $"\n  {i.Label}（{i.Id}）"))}");
            }
            var shown = Work.Check(found, ledger, version, Keep, notices);
            if (Strict) Work.Recorded(found, ledger, version, Items, notices);
            if (Table.Length > 0) Write(Table, Work.Table(shown));
            foreach (var n in notices)
            {
                if (Strict) Log.LogError(null, n.Code, null, n.File, n.Line, n.Column, 0, 0, "{0}", n.Text);
                else Log.LogWarning(null, n.Code, null, n.File, n.Line, n.Column, 0, 0, "{0}", n.Text);
            }
            return !Log.HasLoggedErrors;
        }

        /// <summary>中身が同じなら書かない（変わっていない物を組み立て直さないように）。</summary>
        static void Write(string file, string text)
        {
            if (File.Exists(file) && File.ReadAllText(file).Replace("\r", "") == text) return;
            Directory.CreateDirectory(Path.GetDirectoryName(Path.GetFullPath(file))!);
            File.WriteAllText(file, text);
        }
    }
#endif
}
