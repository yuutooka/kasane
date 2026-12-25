using Kasane.Panel.Controls;
using Kasane.Panel.Services;
using Windows.Foundation;
using Lane = Kasane.Panel.Controls.World.Lane;

namespace Kasane.Panel.Pages;

/// <summary>
/// 中を見る場面の、段の名前の札の場所。上下は段の縁で決まり、左右は矢印に少し遅れて付いてくる（斜めの縁に沿って滑る）。
/// 設定で、段ごとに決まった場所にもできる。キーで選んでいるときと、はじめの案内では、いつも決まった場所。
/// </summary>
public sealed partial class StagePage
{
    /// <summary>矢印に追いつくまでと、別の段の縁へ移るまでの、遅れ（秒）。</summary>
    const double Behind = 0.085, Hop = 0.055;

    /// <summary>矢印の横の位置（矢印で指していないときは null）。</summary>
    double? _aim;
    /// <summary>札のいまの場所と、段の縁からのずれ（別の段へ移る途中）。</summary>
    double _tagX, _tagY, _off;

    static bool Follows => Environment.GetEnvironmentVariable("KASANE_STAGE_TAG") is { Length: > 0 } given ? given == "follow" : Prefs.NeoFollow;

    /// <summary>矢印が、中を見る場面のその位置にいる。</summary>
    void Aim(Point at)
    {
        _aim = at.X;
        if (_world.At(at) is not { } lane || lane != _pointed) Point(_world.At(at));
        else if (Follows) Frames.Run(Trail);
    }

    /// <summary>札を、指した段に置く。glide なら、いまの場所から滑って移る。</summary>
    void Seat(Lane lane, bool glide)
    {
        var x = Goal(lane);
        if (!glide || !Motion.On) (_tagX, _off) = (x, 0);
        else _off = _tagY - Brow(lane, _tagX);
        Put(lane);
        if (glide && Motion.On) Frames.Run(Trail);
    }

    bool Trail(float seconds)
    {
        if (_scene != Scene.Inside || _pointed is not { } lane || !_laneTip.Shown) return false;
        var goal = Goal(lane);
        _tagX += (goal - _tagX) * (Motion.On ? 1 - Math.Exp(-seconds / Behind) : 1);
        _off *= Math.Exp(-seconds / Hop);
        var there = Math.Abs(goal - _tagX) < 0.3 && Math.Abs(_off) < 0.3;
        if (there) (_tagX, _off) = (goal, 0);
        Put(lane);
        return !there;
    }

    void Put(Lane lane)
    {
        _tagY = Brow(lane, _tagX) + _off;
        _laneTip.Move(Snap(_tagX, _tagY), false);
    }

    /// <summary>札の左の端が行く所。糸が矢印の真上に立つ。窓の端と、縁の上に札が入らなくなる所では、そこで止まる。</summary>
    double Goal(Lane lane)
    {
        var (least, most) = (14.0, Math.Max(14, _stage.ActualWidth - _laneTip.Width - 14));
        if (!Follows || _aim is not { } aim) return Math.Clamp(Start(lane), least, most);
        var to = Math.Clamp(aim - _laneTip.Cell / 2, least, most);
        if (Fits(to)) return to;
        var fits = Math.Clamp(Start(lane), least, most);
        for (var i = 0; i < 12; i++)
        {
            var middle = (fits + to) / 2;
            if (Fits(middle)) fits = middle;
            else to = middle;
        }
        return fits;

        bool Fits(double x) => Low(lane) ? Brow(lane, x) >= 44 : _world.Span(lane, x).Top - _laneTip.Height - 2 >= 40;
    }

    /// <summary>札の左の端が x のときの、札の上の高さ（段の上の縁に載せるか、下の縁の下に出す）。</summary>
    double Brow(Lane lane, double x) => Low(lane) ? _world.Span(lane, x + _laneTip.Width / 2).Bottom + 12 : Math.Max(40, _world.Span(lane, x).Top - _laneTip.Height - 2);
}
