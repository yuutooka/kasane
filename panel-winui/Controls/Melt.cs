using Kasane.Panel.Services;
using Microsoft.UI.Xaml.Media;
using Windows.Foundation;

namespace Kasane.Panel.Controls;

/// <summary>帯の左上と幅（高さは <see cref="SampleLayout.Bar"/>）。</summary>
public readonly record struct Strip(double X, double Y, double Width);

/// <summary>輪郭 1 本: 始まりと、2 次のベジェの制御点・終点の並び（まっすぐな所は、制御点を終点に置く）。</summary>
public sealed class Outline
{
    public Point Start { get; private set; }
    public List<Point> Points { get; } = [];
    public bool Closed { get; set; } = true;

    public Outline From(double x, double y)
    {
        Start = new(x, y);
        return this;
    }

    public Outline Line(double x, double y)
    {
        Points.Add(new(x, y));
        Points.Add(new(x, y));
        return this;
    }

    public Outline Bend(double cx, double cy, double x, double y)
    {
        Points.Add(new(cx, cy));
        Points.Add(new(x, y));
        return this;
    }

    /// <summary>折れ線にした頂点。</summary>
    public List<Point> Polygon()
    {
        List<Point> made = [Start];
        for (var i = 0; i < Points.Count; i += 2)
        {
            var (a, b, c) = (made[^1], Points[i], Points[i + 1]);
            if (b != c)
                foreach (var t in new[] { 0.25, 0.5, 0.75 })
                    made.Add(new((1 - t) * (1 - t) * a.X + 2 * (1 - t) * t * b.X + t * t * c.X, (1 - t) * (1 - t) * a.Y + 2 * (1 - t) * t * b.Y + t * t * c.Y));
            made.Add(c);
        }
        return made;
    }
}

/// <summary>見本の居所。</summary>
public enum Hold
{
    /// <summary>元の所。</summary>
    Home,
    /// <summary>つかまれていて、帯とまだつながっている。</summary>
    Held,
    /// <summary>離れている（別の窓）。</summary>
    Free,
    /// <summary>元の所へ戻る途中。</summary>
    Homing,
}

/// <summary>帯に付いていられる、見本の左端の範囲。</summary>
public readonly record struct Rail(double From, double To);

/// <summary>起きたこと: 帯から切れた・帯に触れた・元の所に収まった。</summary>
public enum Did { Tear, Touch, Join }

/// <summary>
/// 見本 1 枚の動き（2027-01-01）。つかんで引くと、はじめは重く、帯とつながったまま付いてくる。<see cref="Out"/> より離れると切れて手に付き、
/// <see cref="In"/> まで近づけると、またつながる。元の所から離れていても、帯（<see cref="Rail"/>）に <see cref="On"/> まで重ねればつながり、帯に沿って動く。
/// 離すと、ばねで元の所に収まる。場所は見本の左上。
/// </summary>
public sealed class Pull
{
    public const double In = 52, Out = 78, Sense = 116, On = SampleLayout.Bar;

    double _rx, _ry, _vx, _vy, _toX, _toY, _far;
    bool _near, _hit;

    /// <summary>動きを付けない（Windows の「アニメーション効果」がオフ）。離れるまでは動かず、離れる・戻るは一度に済ませる。</summary>
    public bool Still { get; set; }
    public Hold Mode { get; private set; }
    public double X { get; private set; }
    public double Y { get; private set; }
    /// <summary>つながりの強さ（0〜1）。</summary>
    public double Bond { get; private set; }
    /// <summary>離れている見本を近づけたとき、帯の縁がそちらへ寄る強さ（0〜1）。もうすぐ付くことを伝える。</summary>
    public double Lean { get; private set; }
    /// <summary>帯から離れているか（中身は別の窓にある）。戻る途中でも、帯に触れるまでは離れている。</summary>
    public bool Apart => Mode == Hold.Free || Mode == Hold.Homing && !_near;

    /// <summary>つながったまま、どれだけ手に付いてくるか。離れるほど付いてくる。</summary>
    static double Follow(double distance) => 0.34 + 0.4 * Math.Clamp(distance / Out, 0, 1);

    public void Begin(double x, double y, bool home)
    {
        (X, Y) = (x, y);
        _rx = _ry = _vx = _vy = 0;
        _near = _hit = false;
        Mode = home ? Hold.Held : Hold.Free;
        Bond = home ? 1 : 0;
    }

    /// <summary>元の所へ戻し始める。</summary>
    public void GoHome(double homeX, double homeY)
    {
        _near = Mode == Hold.Held;
        _hit = false;
        _vx = _vy = 0;
        (_rx, _ry) = (X - homeX, Y - homeY);
        // 帯に付いたまま遠くから戻るときは、行き過ぎずに、ゆっくり滑る
        _far = _near ? Melt.Smooth(80, 500, Math.Abs(_rx)) : 0;
        Mode = Hold.Homing;
    }

    /// <summary>つかむ所を横へずらす（長い帯の、見本より外をつかんで離したとき。急には動かさない）。</summary>
    public void Shift(double by) => _rx += by;

    /// <summary>離れたまま (x, y) へ動かす。</summary>
    public void GoTo(double x, double y)
    {
        (_toX, _toY) = (x, y);
        (_rx, _ry) = (X - x, Y - y);
        Mode = Hold.Free;
    }

    /// <summary>離れたまま、手を離した。</summary>
    public void Rest() => GoTo(X - _rx, Y - _ry);

    public void StayHome(double x, double y)
    {
        (X, Y) = (x, y);
        _rx = _ry = _vx = _vy = Bond = Lean = 0;
        Mode = Hold.Home;
    }

    /// <summary>まだ動いているか（手が無いとき）。</summary>
    public bool Moving => Mode is Hold.Held or Hold.Homing || Bond > 0 || Lean > 0 || _rx != 0 || _ry != 0;

    /// <summary>1 歩進める。hand は、手の行きたい所（見本の左上。つかんでいなければ null）。rail は、帯に付いていられる範囲（無ければ元の所だけ）。</summary>
    public Did? Step(double homeX, double homeY, (double X, double Y)? hand, double dt, Rail? rail = null)
    {
        Did? did = null;
        if (Mode == Hold.Home)
        {
            (X, Y) = (homeX, homeY);
            return null;
        }
        var lean = 0.0;
        if (Mode == Hold.Homing && Still)
        {
            StayHome(homeX, homeY);
            return Did.Join;
        }
        if (Mode == Hold.Homing)
        {
            Spring(ref _rx, ref _vx, 17 - 5 * _far, 0.8 + 0.2 * _far, dt);
            Spring(ref _ry, ref _vy, 17, 0.8, dt);
            (X, Y) = (homeX + _rx, homeY + _ry);
            var left = Math.Sqrt(_rx * _rx + _ry * _ry);
            if (!_near && left < In)
            {
                _near = true;
                if (Bond < 0.5) did = Did.Touch;
            }
            else if (!_hit && left < 4)
            {
                _hit = true;
                did = Did.Join;
            }
            else if (_hit && left < 0.4 && Math.Sqrt(_vx * _vx + _vy * _vy) < 6) StayHome(homeX, homeY);
        }
        else if (hand is { } at)
        {
            var (dx, dy) = (at.X - homeX, at.Y - homeY);
            // 帯からの離れ（付いていられる範囲の中なら、縦だけ）と、付くまでの近さ
            var past = rail is { } on ? Math.Max(0, Math.Max(on.From - at.X, at.X - on.To)) : Math.Abs(dx);
            var away = Math.Sqrt(past * past + dy * dy);
            var near = Math.Min(Math.Sqrt(dx * dx + dy * dy), away + In - On);
            var follow = Still ? 0 : Follow(away);
            // 帯に沿って離れるほど、横は手にそのまま付いていく
            var along = Still || rail is null ? follow : follow + (1 - follow) * Melt.Smooth(20, 160, Math.Abs(dx));
            if (Mode == Hold.Held && away > Out)
            {
                Mode = Hold.Free;
                (_rx, _ry) = (X - at.X, Y - at.Y);
                did = Did.Tear;
            }
            else if (Mode == Hold.Free && near < In)
            {
                Mode = Hold.Held;
                (_rx, _ry) = (X - homeX - dx * along, Y - homeY - dy * follow);
                did = Did.Touch;
            }
            var held = Mode == Hold.Held;
            var keep = Still ? 0 : Math.Exp(-dt / (held ? 0.055 : 0.045));
            if (!held) lean = Math.Clamp((Sense - near) / (Sense - In), 0, 1);
            (_rx, _ry) = (_rx * keep, _ry * keep);
            (X, Y) = held ? (homeX + dx * along + _rx, homeY + dy * follow + _ry) : (at.X + _rx, at.Y + _ry);
        }
        else if (_rx != 0 || _ry != 0)
        {
            Spring(ref _rx, ref _vx, 13, 1, dt);
            Spring(ref _ry, ref _vy, 13, 1, dt);
            if (Still || Math.Abs(_rx) + Math.Abs(_ry) < 0.3) _rx = _ry = _vx = _vy = 0;
            (X, Y) = (_toX + _rx, _toY + _ry);
        }
        var to = Mode == Hold.Held || Mode == Hold.Homing && _near ? 1 : 0;
        if (Mode != Hold.Home)
        {
            Bond += (to - Bond) * (1 - Math.Exp(-dt / (to == 1 ? 0.05 : 0.03)));
            if (Still || Math.Abs(to - Bond) < 0.01) Bond = to;
            Lean += (lean - Lean) * (1 - Math.Exp(-dt / 0.06));
            if (Still || Math.Abs(lean - Lean) < 0.01) Lean = Still ? 0 : lean;
        }
        return did;
    }

    /// <summary>ばねで 0 へ戻す（w が速さ、z が止まり方）。</summary>
    public static void Spring(ref double at, ref double speed, double w, double z, double dt)
    {
        var steps = Math.Max(1, (int)Math.Ceiling(dt / 0.004));
        var h = dt / steps;
        for (var i = 0; i < steps; i++)
        {
            speed += (-w * w * at - 2 * z * w * speed) * h;
            at += speed * h;
        }
    }
}

/// <summary>
/// 帯の下の縁を伝わる波（アニメーションが大のとき）。はじめの形と勢いを波長ごとに分け、それぞれ別の速さで進めて弱める（短い波ほど早く消える）。
/// 秒数だけで決まるので、コマが飛んでも同じ所に来る。x は帯の左端から。
/// </summary>
public sealed class Wave
{
    /// <summary>これだけ経てば、もう見えない（秒）。</summary>
    public const double Lasts = 1.6;

    /// <summary>長い波・短い波の進む速さと、弱まる速さ。</summary>
    const double Heavy = 5200, Tight = 1.15e6, Calm = 3.4, Rub = 230, Cell = 4;
    const int Most = 100;

    readonly double _width;
    readonly int _cells;
    readonly double[]? _height, _speed;
    double[] _now = [];
    double _at = -1;

    /// <summary>height ははじめの形（下が正）、speed ははじめの勢い（DIP／秒）。</summary>
    public Wave(double width, Func<double, double>? height, Func<double, double>? speed)
    {
        (_width, _cells) = (width, Math.Max(12, (int)Math.Round(width / Cell)) + 1);
        (_height, _speed) = (Split(height), Split(speed));
    }

    /// <summary>起きたことに合わせた波。s は帯、b はそのときの見本の題の帯、grip はつかんだ所。</summary>
    public static Wave Of(Did what, Strip s, Strip b, double grip)
    {
        var at = Math.Clamp(grip - s.X, 10, s.Width - 10);
        return what switch
        {
            // 垂れていた縁が、戻ろうとする
            Did.Tear => new(s.Width, x => Melt.Torn(s, b, grip, x + s.X), null),
            Did.Touch => new(s.Width, x => 7 * Melt.Bell(x, at, 18), null),
            // 収まったときは、下から押される
            _ => new(s.Width, null, x => -430 * Melt.Bell(x, at, 30) + 161 * Melt.Bell(x, at, 80)),
        };
    }

    double Mode(int k, int i) => Math.Cos(k * Math.PI * i / (_cells - 1));

    double[]? Split(Func<double, double>? shape)
    {
        if (shape is null) return null;
        var values = new double[_cells];
        for (var i = 0; i < _cells; i++) values[i] = shape(i * _width / (_cells - 1)) * (i > 0 && i < _cells - 1 ? 1 : 0.5);
        var parts = new double[Math.Min(_cells - 1, Most)];
        for (var k = 0; k < parts.Length; k++)
        {
            for (var i = 0; i < _cells; i++) parts[k] += values[i] * Mode(k, i);
            parts[k] *= (k > 0 ? 2.0 : 1) / (_cells - 1);
        }
        return parts;
    }

    /// <summary>t 秒後の、x での縁のずれ（下が正）。帯が伸びて端を越えた所では、端で跳ね返った形。</summary>
    public double At(double t, double x)
    {
        if (t != _at) (_now, _at) = (Shape(t), t);
        var place = Math.Abs(x / _width) % 2 * (_cells - 1);
        if (place > _cells - 1) place = 2 * (_cells - 1) - place;
        var i = Math.Min(_cells - 2, (int)place);
        return _now[i] + (_now[i + 1] - _now[i]) * (place - i);
    }

    double[] Shape(double t)
    {
        var made = new double[_cells];
        for (var k = 0; k < Math.Min(_cells - 1, Most); k++)
        {
            var q = k * Math.PI / _width;
            var turn = k > 0 ? Math.Sqrt(Heavy * q + Tight * q * q * q) : 24;
            var size = Math.Exp(-(k > 0 ? Calm + Rub * q * q : 13) * t)
                * ((_height?[k] ?? 0) * Math.Cos(turn * t) + (_speed?[k] ?? 0) / turn * Math.Sin(turn * t));
            if (Math.Abs(size) < 0.004) continue;
            // cos(kθ) を、前の 2 つから順に作る
            var (step, was, now) = (2 * Math.Cos(k * Math.PI / (_cells - 1)), Math.Cos(k * Math.PI / (_cells - 1)), 1.0);
            for (var i = 0; i < _cells; i++)
            {
                made[i] += size * now;
                (was, now) = (now, step * now - was);
            }
        }
        return made;
    }
}

/// <summary>
/// 切れた・触れた・収まったあとに、帯の下の縁に残る動き（2027-01-01）。
/// 小（film）は、切れたときに垂れた縁が引っ込むだけ。大（water）は縁が波立ち、切れたときは、しずくが戻ってもう一度小さく揺れる。
/// </summary>
public sealed class Echo
{
    /// <summary>しずくが帯へ戻るまでの秒数。</summary>
    const double Fall = 0.2;

    readonly Func<double, double, double> _shape;
    readonly double _lasts;
    /// <summary>しずくの場所（帯の左端から）と、落ち始めの高さ（帯の上端から）。</summary>
    readonly (double X, double From)? _drop;
    readonly double _width;

    public double Age { get; private set; }
    public bool Over => Age >= _lasts;

    Echo(Func<double, double, double> shape, double lasts, double width, (double, double)? drop = null) =>
        (_shape, _lasts, _width, _drop) = (shape, lasts, width, drop);

    /// <summary>how は "film" か "water"。s は帯、b はそのときの見本の題の帯、grip はつかんだ所。何も残らないなら null。</summary>
    public static Echo? Of(string how, Did what, Strip s, Strip b, double grip)
    {
        var torn = what == Did.Tear;
        if (how == "film") return torn ? new((t, x) => Melt.Torn(s, b, grip, x + s.X) * Math.Exp(-t / 0.05), 0.4, s.Width) : null;
        var wave = Wave.Of(what, s, b, grip);
        var gap = b.Y - s.Y - SampleLayout.Bar;
        return new(wave.At, Wave.Lasts, s.Width, torn && gap > 0 ? (Math.Clamp(grip - s.X, 10, s.Width - 10), SampleLayout.Bar + gap * 0.6) : null);
    }

    /// <summary>いまの縁のずれ（x は帯の左端から、下が正）。</summary>
    public double At(double x) => Over ? 0 : _shape(Age, x);

    /// <summary>しずくの今の形（帯の左上が s）。戻ったあとは null。</summary>
    public Outline? Drop(Strip s)
    {
        if (_drop is not { } drop || Age >= Fall) return null;
        var q = Age / Fall;
        var (y, size) = (drop.From + (SampleLayout.Bar - drop.From) * q * q, 3.4 - q * 0.7);
        return Melt.Bead(s.X + drop.X, s.Y + y, size * (1 - 0.18 * (1 - q)), size * (1 + 0.35 * (1 - q)));
    }

    /// <summary>時間を進める。しずくが戻ったら、そこから立つ波を返す。</summary>
    public Echo? Step(double dt)
    {
        var was = Age;
        Age += dt;
        if (_drop is not { } drop || was >= Fall || Age < Fall) return null;
        return new(new Wave(_width, x => 6.5 * Melt.Bell(x, drop.X, 7), null).At, Wave.Lasts, _width);
    }
}

/// <summary>
/// 帯と見本をつなぐ膜（2027-01-01）: 引くと、1 本の帯が伸びて 2 本に分かれる。両脇からはがれ、つかんだ所が最後に切れる。戻すときは、その逆。
/// 形は距離の式で決め、0 の線をなぞって輪郭にする。
/// </summary>
public static partial class Melt
{
    const double Height = SampleLayout.Bar;

    internal static double Smooth(double from, double to, double v)
    {
        var t = Math.Clamp((v - from) / (to - from), 0, 1);
        return t * t * (3 - 2 * t);
    }

    static double Mix(double a, double b, double t) => a + (b - a) * t;
    internal static double Bell(double x, double center, double size) => Math.Exp(-(x - center) * (x - center) / (2 * size * size));

    /// <summary>角を丸めた「どちらか」「両方」。k は丸める広さ。</summary>
    static double Or(double p, double q, double k)
    {
        var h = (k - Math.Abs(p - q)) / k;
        var m = Math.Min(p, q);
        return h > 0 ? m - h * h * k / 4 : m;
    }

    static double And(double p, double q, double k) => -Or(-p, -q, k);

    /// <summary>伸びるにつれて、つかんだ所のほかの縁が引っ込む深さ。</summary>
    static double Thin(Strip s, Strip b, double bond) => b.Y > s.Y ? 9 * Smooth(0, 34, b.Y - s.Y) * bond : 0;

    /// <summary>つかんだ所のまわりの、引っ込まない広さ。</summary>
    static double Spread(Strip s, Strip b) => 0.25 * Math.Min(s.Width, b.Width);

    /// <summary>帯と見本の端が横に gap だけずれているとき、伸びた 1 枚（0）と、重なった 2 枚（1）のどちらに見せるか。高さがそろっていれば、少しのずれでも 2 枚。</summary>
    static double Parted(Strip s, Strip b, double gap) =>
        Math.Max(Smooth(24, 90, Math.Abs(gap)), Smooth(0, 6, Math.Abs(gap)) * (1 - Smooth(6, 30, b.Y - s.Y)));

    /// <summary>端が離れている側では、帯と見本が重なっている所だけが伸びる。</summary>
    static double Along(Strip s, Strip b, double x)
    {
        var (sr, br) = (s.X + s.Width, b.X + b.Width);
        var (left, right) = (Math.Max(s.X, b.X), Math.Min(sr, br));
        return Mix(1, Smooth(left - 100, left - 8, x), Parted(s, b, b.X - s.X)) * Mix(1, 1 - Smooth(right + 8, right + 100, x), Parted(s, b, sr - br));
    }

    /// <summary>伸びている間の、帯の下の縁のずれ（下が正。x は頁の座標）。</summary>
    public static double Edge(Strip s, Strip b, double bond, double grip, double x) =>
        -Thin(s, b, bond) * Along(s, b, x) * (1 - Bell(x, grip, Spread(s, b)));

    /// <summary>切れる直前の、帯の下の縁のずれ。つかんだ所が垂れている。</summary>
    public static double Torn(Strip s, Strip b, double grip, double x) =>
        Edge(s, b, 1, grip, x) + (4 + Math.Max(0, b.Y - s.Y - Height) * 0.55) * Bell(x, grip, 13);

    /// <summary>帯だけの形: 塗る輪郭と、縁の線（見本が下がっている所には引かない）。</summary>
    public readonly record struct Shape(Outline Fill, List<Outline> Line);

    /// <summary>
    /// 帯だけの形。open（0〜1）は、帯の下に見本が出ている割合で、出ているほど下の角を丸めない。root は、長い帯から見本が下がる左の付け根で、そこに小さな丸みを付ける。
    /// edge は下の縁のずれ（無ければ平ら）。tall は帯の高さ、line は線の太さで、線は帯の内側に引く（画素に合わせた大きさを渡せば、にじまない）。
    /// </summary>
    public static Shape Bar(Strip s, Func<double, double>? edge, double open, double? root = null, double tall = SampleLayout.Bar, double line = 0)
    {
        const double Step = 4;
        var half = line / 2;
        var fill = Ring(0);
        return new(fill, [line <= 0 && open <= 0.5 ? fill : Ring(half, open > 0.5)]);

        // inset だけ内側の輪郭。cut なら、見本が下がっている所の縁を引かない
        Outline Ring(double inset, bool cut = false)
        {
            var round = 8 - inset;
            var (x, y, r) = (s.X + inset, s.Y + inset, s.X + s.Width - inset);
            // 見本が下がっていれば、塗りも線もその境まで
            var b = s.Y + tall - (root is null && open > 0.5 ? 0 : inset);
            var turn = round * (1 - open);
            double Low(double at) => b + (edge?.Invoke(Math.Clamp(at, x, r)) ?? 0);
            Outline Along(Outline one, double from, double to)
            {
                if (edge is not null)
                    for (var at = from - Step; at > to; at -= Step) one.Line(at, Low(at));
                return one.Line(to, Low(to));
            }
            // 左の下の角から、上を回って右へ
            Outline Over(Outline one, double left)
            {
                if (left > 0.1) one.Bend(x, Low(x), x, Low(x) - left);
                return one.Line(x, y + round).Bend(x, y, x + round, y).Line(r - round, y).Bend(r, y, r, y + round);
            }
            var curve = 11 * open;
            var hang = root is { } place ? place + inset : 0;
            if (cut)
            {
                var hung = new Outline { Closed = false };
                if (root is null) return Over(hung.From(x, b), 0).Line(r, b);
                // 長い帯の左の角は、見本が出ていても丸いまま
                hung.From(hang, Low(hang) + curve).Bend(hang, Low(hang), hang - curve, Low(hang - curve));
                return Over(Along(hung, hang - curve, x + round), round).Line(r, s.Y + tall);
            }
            var one = new Outline().From(r, y + round);
            if (turn > 0.1) one.Line(r, Low(r) - turn).Bend(r, Low(r), r - turn, Low(r - turn));
            else one.Line(r, Low(r));
            if (root is null) return Over(Along(one, r - turn, x + turn), turn);
            Along(one, r - turn, hang);
            one.Line(hang, Low(hang) + curve).Bend(hang, Low(hang), hang - curve, Low(hang - curve));
            return Over(Along(one, hang - curve, x + round), round);
        }
    }

    /// <summary>引いている間に、両方の帯の縁がいちばん引っ込む深さ。</summary>
    public static double Thinned(Strip s, Strip b, double bond) => Thin(s, b, bond);

    /// <summary>しずく。</summary>
    public static Outline Bead(double x, double y, double wide, double tall)
    {
        const int Parts = 12;
        // 円に外から接する点を、2 次の曲線の曲げる点にする
        Point On(double turn, double out1) => new(x + wide * out1 * Math.Cos(turn), y + tall * out1 * Math.Sin(turn));
        var one = new Outline().From(x + wide, y);
        for (var i = 0; i < Parts; i++)
        {
            var (bend, end) = (On((i + 0.5) * 2 * Math.PI / Parts, 1 / Math.Cos(Math.PI / Parts)), On((i + 1) * 2 * Math.PI / Parts, 1));
            one.Bend(bend.X, bend.Y, end.X, end.Y);
        }
        return one;
    }

    /// <summary>輪郭を、描く形にする。</summary>
    public static PathGeometry Draw(IEnumerable<Outline> shape)
    {
        var made = new PathGeometry();
        foreach (var one in shape)
        {
            var points = new PointCollection();
            foreach (var point in one.Points) points.Add(point);
            made.Figures.Add(new PathFigure { StartPoint = one.Start, IsClosed = one.Closed, Segments = { new PolyQuadraticBezierSegment { Points = points } } });
        }
        return made;
    }

    /// <summary>
    /// 帯 s と、見本の題の帯 b を合わせた形。bond はつながりの強さ、grip はつかんだ所。edge は帯の下の縁のずれ（無ければ平ら）。
    /// b の下は、絵の後ろへ少し入れておく。
    /// </summary>
    public static List<Outline> Film(Strip s, Strip b, double bond, double grip, Func<double, double>? edge)
    {
        const double Cell = 4, Corner = 11;
        var up = b.Y < s.Y - 1;
        var (sr, br, foot) = (s.X + s.Width, b.X + b.Width, b.Y + Height + (up ? 0 : 18));
        var (x0, y0) = (Math.Min(s.X, b.X) - 12, Math.Min(s.Y, b.Y) - 12);
        var nx = (int)Math.Ceiling((Math.Max(sr, br) + 12 - x0) / Cell) + 1;
        var ny = (int)Math.Ceiling((Math.Max(s.Y + Height, foot) + 12 - y0) / Cell) + 1;
        var field = new double[nx * ny];
        var (spread, melt) = (Spread(s, b), 40 * bond);
        var (partedLeft, partedRight) = (Parted(s, b, b.X - s.X), Parted(s, b, sr - br));
        var (low, high, soft) = (new double[nx], new double[nx], new double[nx]);
        for (var i = 0; i < nx; i++)
        {
            var x = x0 + i * Cell;
            var near = Bell(x, grip, spread);
            var pull = Thin(s, b, bond) * Along(s, b, x) * (1 - near);
            low[i] = s.Y + Height + (edge?.Invoke(Math.Clamp(x, s.X, sr)) ?? 0) - pull;
            high[i] = b.Y + pull;
            soft[i] = Math.Max(0.01, melt * near);
        }
        double Box(double x, double y, double top, double bottom, double left, double right) =>
            And(And(And(y - bottom, top - y, Corner), x - right, Corner), left - x, Corner);
        for (var j = 0; j < ny; j++)
        {
            var y = y0 + j * Cell;
            // 左右の端は、帯の端から見本の端へ、なだらかに移る
            var t = Smooth(Math.Min(s.Y + 12, b.Y + 14), Math.Max(b.Y + 24, s.Y + 26), y);
            var (right, left) = (Mix(sr, br, t), Mix(s.X, b.X, t));
            for (var i = 0; i < nx; i++)
            {
                var x = x0 + i * Cell;
                double v;
                if (up) v = Math.Min(Box(x, y, s.Y, low[i], s.X, sr), Box(x, y, b.Y, foot, b.X, br));
                else
                {
                    v = Or(y - low[i], high[i] - y, soft[i]);
                    v = And(And(And(v, x - right, Corner), left - x, Corner), s.Y - y, Corner);
                    v = Math.Max(v, y - foot);
                    var parted = x < grip ? partedLeft : partedRight;
                    // 溶けるのは帯と見本の間だけで、帯の上の縁と見本の下の縁は膨らませない
                    if (parted > 0) v = Mix(v, Math.Max(Or(Box(x, y, s.Y, low[i], s.X, sr), Box(x, y, high[i], foot, b.X, br), soft[i]), Math.Max(s.Y - y, y - foot)), parted);
                }
                field[j * nx + i] = -v;
            }
        }
        return Trace(field, nx, ny, x0, y0, Cell);
    }

    // 升目の 4 つの角の内外から、輪郭の通る辺の組（0 上・1 右・2 下・3 左）
    static readonly int[][] Crossings = [[], [3, 0], [0, 1], [3, 1], [1, 2], [3, 0, 1, 2], [0, 2], [3, 2], [2, 3], [2, 0], [0, 1, 2, 3], [2, 1], [1, 3], [1, 0], [0, 3], []];

    /// <summary>0 の線をなぞり、点の中ほどを通るなめらかな輪郭にする（field は中が正）。</summary>
    static List<Outline> Trace(double[] field, int nx, int ny, double x0, double y0, double cell)
    {
        var count = nx * ny;
        var (one, two, points) = (new int[count * 2], new int[count * 2], new Point[count * 2]);
        Array.Fill(one, -1);
        Array.Fill(two, -1);
        var seen = new List<int>();
        int At(int i, int j, int side)
        {
            var (ai, aj, bi, bj) = side switch { 0 => (i, j, i + 1, j), 1 => (i + 1, j, i + 1, j + 1), 2 => (i, j + 1, i + 1, j + 1), _ => (i, j, i, j + 1) };
            var id = (side % 2 == 1 ? count : 0) + aj * nx + ai;
            if (one[id] < 0)
            {
                var (p, q) = (field[aj * nx + ai], field[bj * nx + bi]);
                var t = p / (p - q);
                points[id] = new(x0 + (ai + (bi - ai) * t) * cell, y0 + (aj + (bj - aj) * t) * cell);
            }
            return id;
        }
        void Join(int a, int b)
        {
            if (one[a] < 0)
            {
                one[a] = b;
                seen.Add(a);
            }
            else two[a] = b;
        }
        for (var j = 0; j < ny - 1; j++)
            for (var i = 0; i < nx - 1; i++)
            {
                var o = j * nx + i;
                var inside = (field[o] > 0 ? 1 : 0) | (field[o + 1] > 0 ? 2 : 0) | (field[o + nx + 1] > 0 ? 4 : 0) | (field[o + nx] > 0 ? 8 : 0);
                var sides = Crossings[inside];
                for (var k = 0; k < sides.Length; k += 2)
                {
                    var (a, b) = (At(i, j, sides[k]), At(i, j, sides[k + 1]));
                    Join(a, b);
                    Join(b, a);
                }
            }
        static Point Half(Point a, Point b) => new((a.X + b.X) / 2, (a.Y + b.Y) / 2);
        var made = new List<Outline>();
        var done = new HashSet<int>();
        foreach (var start in seen)
        {
            if (done.Contains(start)) continue;
            var loop = new List<Point>();
            for (var at = start; at >= 0 && done.Add(at);)
            {
                loop.Add(points[at]);
                at = one[at] >= 0 && !done.Contains(one[at]) ? one[at] : two[at] >= 0 && !done.Contains(two[at]) ? two[at] : -1;
            }
            if (loop.Count < 4) continue;
            var first = Half(loop[^1], loop[0]);
            var outline = new Outline().From(first.X, first.Y);
            for (var i = 0; i < loop.Count; i++)
            {
                var half = Half(loop[i], loop[(i + 1) % loop.Count]);
                outline.Bend(loop[i].X, loop[i].Y, half.X, half.Y);
            }
            made.Add(outline);
        }
        return made;
    }
}
