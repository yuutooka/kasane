namespace Kasane.Panel.Services;

/// <summary>
/// 表示の頁の並び（2027-01-01 の B 案）: 見本 2 枚・設定の切り替えが載る帯・一言・設定の列の場所を、頁の大きさと、見本のしまい方だけから決める。
/// - 狭い頁（Band）: 横長の見本だけを、設定の上に置く。
/// - 普段（Pillar）: 縦長の見本は右に立て、設定の横を使う。横長の見本と一言は、設定の列の上。
/// - 広い頁（Stage）: 2 枚とも右の列に置く。帯は左端から右端まで通り、横長の見本はその右の端から下がる。
/// 場所はどれも、名前の段のすぐ下を 0 とした DIP。
/// </summary>
public sealed partial record SampleLayout
{
    public enum Kind { Band, Pillar, Stage }

    /// <summary>帯・一言の高さ、設定の列の幅の上限と、絵を帯の後ろへ入れておく深さ（帯の縁が動いても、すき間が見えないように）。</summary>
    public const double Bar = 38, NoteHeight = 46, Column = 924, Reach = 14;

    /// <summary>頁の大きさ（Top は名前の段の高さ）と、横長の絵の比。Was はいまの形（境目の大きさで、行ったり来たりしないように）。</summary>
    public readonly record struct Ask(double Width, double Height, double Top, double Ratio, Kind? Was = null)
    {
        /// <summary>横長をしまってある・縦長だけをしまってある・別の窓へ切り離してある。</summary>
        public bool Folded { get; init; }
        public bool TallShut { get; init; }
        public bool Out { get; init; }
        public bool TallOut { get; init; }
        /// <summary>印と 3 つのタブと窓の印が、並んで入る帯の幅。</summary>
        public double Tabs { get; init; }
        /// <summary>Windows の字の大きさ（1 が 100%。0 は決めていないのと同じ）。</summary>
        public double Text { get; init; }
    }

    /// <summary>見本 1 枚の左上・幅と、帯の下に出ている絵・一言の高さ。Full は、しまっていても変わらない絵の高さ。</summary>
    public readonly record struct Spot(double X, double Y, double Width, double Height, double Full, double Note = 0);

    public readonly record struct Area(double X, double Y, double Width, double Height);

    public Kind Shape { get; init; }
    public double Left { get; init; }
    public double Right { get; init; }
    public double BarX { get; init; }
    public double BarWidth { get; init; }
    public Spot Wide { get; init; }
    public Spot Tall { get; init; }
    public bool HasTall { get; init; }
    /// <summary>見本の横か下に出す一言（null なら、絵のすぐ下の段に出す）。横のときの下の端は横長の見本に、右の端は設定の列にそろう。</summary>
    public Area? Side { get; init; }
    /// <summary>背景の桟橋の先と、脚が水に入る高さ（null なら置かない。狭い所や低い所には置かない）。</summary>
    public (double X, double Y)? Pier { get; init; }
    /// <summary>設定の列の左と幅、列の始まる高さ。</summary>
    public double ListX { get; init; }
    public double ListWidth { get; init; }
    public double Cut { get; init; }
    /// <summary>見本の後ろの地: 高さ・どこから薄れ始めるか（0〜1）・濃さ。</summary>
    public double Ground { get; init; }
    public double GroundFrom { get; init; }
    public double GroundStrength { get; init; } = 1;
    /// <summary>切り離した縦長の、元の所を点線で見せるか。</summary>
    public bool Keeps { get; init; }

    static double Mix(double a, double b, double t) => a + (b - a) * t;

    static double Smooth(double from, double to, double v)
    {
        var t = Math.Clamp((v - from) / (to - from), 0, 1);
        return t * t * (3 - 2 * t);
    }

    public static SampleLayout Solve(Ask ask)
    {
        var small = ask.Width < 600;
        var (left, right, top) = small ? (16.0, 16.0, 12.0) : (36.0, 40.0, 16.0);
        var (room, below) = (ask.Width - left - right, ask.Height - ask.Top);
        var column = Math.Min(room, Column);
        var gone = ask.Folded || ask.Out;
        var shut = ask.Folded || ask.TallShut;
        var tallGone = shut || ask.TallOut;
        var text = ask.Text > 0 ? ask.Text : 1;

        if (ask.Width >= (ask.Was == Kind.Stage ? 1390 : 1420))
        {
            var x = left + Column + 52;
            var width = Math.Min(ask.Width - right - x, 680);
            var end = x + width;
            var picture = Math.Round(width / ask.Ratio);
            // 縦長は、横長の右下に 32 だけ重ねる
            var y = top + (ask.Folded ? 58 : ask.Out ? Bar + 20 : Bar + picture + (tallGone ? 14 : -32));
            var tall = Math.Round(Math.Min(Math.Min(width * 0.62, 278), (below - y - 24) / 2));
            return new()
            {
                Shape = Kind.Stage, Left = left, Right = ask.Width - end,
                BarX = left, BarWidth = end - left,
                Wide = new(x, top, width, gone ? 0 : picture, picture),
                Tall = new(end - tall, y, tall, tallGone ? 0 : tall * 2 - Bar, tall * 2 - Bar), HasTall = true,
                Side = gone ? null : new(x, top + Bar + picture + 16, width - tall - 16, tall * 2 - 48),
                ListX = left, ListWidth = Column, Cut = top + Bar + 18,
                Ground = 250, GroundStrength = 0.55, Keeps = ask.TallOut && !shut,
            };
        }

        if (room >= (ask.Was == Kind.Pillar ? 506 : 514))
        {
            var tall = Math.Round(Math.Clamp(Math.Min(room * 0.25, (below - top - 24) / 2), 150, 360));
            var list = Math.Min(Column, room - tall - Mix(20, 32, Smooth(560, 800, room)));
            var width = Math.Min(list, Math.Max(Math.Max(440, ask.Tabs), Math.Min(560, list * 0.62)));
            var natural = width / ask.Ratio;
            var picture = Math.Round(Math.Clamp(ask.Height * 0.2, natural * 0.7, natural * 0.94));
            // 一言は、横に読める幅があれば横長の見本の右へ。字を大きくしているほど、広い幅が要る
            var beside = list - width - 16;
            var side = beside >= 136 * text * text;
            var note = side ? 0 : NoteHeight;
            var cut = top + Bar + (gone ? 0 : picture + note) + 20;
            // 桟橋は、縦長の見本の後ろから横長の見本のほうへ伸びる。水に入る高さは、説明の矩形（ボタンのあるタブでは高い）の上に水面が残る所。
            // 低い頁では、灯りが帯の上の端に届く所まで
            var water = Math.Max(top + Bar + picture - 130, top - 6 + Controls.Pier.Tall);
            var pier = side && !gone && beside >= 236 && top + Bar + picture - water >= 108;
            return new()
            {
                Shape = Kind.Pillar, Left = left, Right = right,
                BarX = left, BarWidth = width,
                Wide = new(left, top, width, gone ? 0 : picture, picture, gone ? 0 : note),
                Tall = new(left + room - tall, top, tall, tallGone ? 0 : tall * 2 - Bar, tall * 2 - Bar), HasTall = true,
                Side = gone || !side ? null : new(left + width + 16, top, beside, Bar + picture),
                Pier = pier ? (left + room - tall - Controls.Pier.ToTall, water) : null,
                // 縦長が下がっていなければ、設定は右の端まで使う
                ListX = left, ListWidth = tallGone ? column : list, Cut = cut,
                Ground = cut + 30, GroundFrom = 0.12,
            };
        }

        {
            var aim = Math.Clamp(ask.Height * 0.24, 90, 230);
            var width = Math.Min(column, Math.Max(480, Math.Round(aim * ask.Ratio)));
            var natural = (width - 2) / ask.Ratio;
            var picture = Math.Round(Math.Clamp(aim, natural * 0.7, natural));
            var note = small ? 62 : NoteHeight;
            var cut = top + Bar + (gone ? 0 : picture + note) + (small ? 18 : 22);
            return new()
            {
                Shape = Kind.Band, Left = left, Right = right,
                BarX = left, BarWidth = width,
                Wide = new(left, top, width, gone ? 0 : picture, picture, gone ? 0 : note),
                ListX = left, ListWidth = column, Cut = cut,
                Ground = cut, GroundFrom = 0.3,
            };
        }
    }

    /// <summary>つないで動かす値（<see cref="Flow"/> の順）。</summary>
    public double[] Values() =>
    [
        BarX, BarWidth, Wide.X, Wide.Y, Wide.Width, Wide.Height, Wide.Note, Tall.X, Tall.Y, Tall.Width, Tall.Height,
        ListWidth, Cut, Ground, Side is null ? 0 : 1,
    ];

    public enum Flow { BarX, BarWidth, WideX, WideY, WideWidth, WideHeight, WideNote, TallX, TallY, TallWidth, TallHeight, ListWidth, Cut, Ground, Side }
}
