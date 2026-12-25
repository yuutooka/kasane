using System.Numerics;
using Kasane.Panel.Services;
using Microsoft.UI.Composition;
using Microsoft.UI.Xaml.Controls;

namespace Kasane.Panel.Controls;

/// <summary>
/// 訳し始めの、点から色への替わり方。色そのものは World の T が流し、ここは、その前に起きることを升ごとに動かす（動いている間だけ計算する）。
/// bloom は、字の所の点が 1 つずつ、その升の色の大きな点になり、そのまま絵に替わる。hollow は、字の後ろの点が内から外へ引いて一度暗くなり、そこへ色が流れる。
/// </summary>
sealed class Onset
{
    /// <summary>選べる始まり方と、選ぶ所に出す名前。はじめの 1 つが初期値。</summary>
    public static readonly (string Name, string Label)[] Ways = [("bloom", "点が色に変わる"), ("hollow", "点が引いてから、色が流れる")];
    /// <summary>確かめる用: 設定によらず、この始まり方にする。</summary>
    static readonly string? Given = Environment.GetEnvironmentVariable("KASANE_STAGE_START") is { Length: > 0 } given ? given : null;

    /// <summary>点が色の点になってから絵に替わるまで・字の後ろの点が引ききるまで・引き始めてから色が流れ出すまで（秒）。</summary>
    const float Lead = 0.24f, Draw = 0.76f, Gap = 0.62f;

    readonly StageSet _set;
    readonly Water.Film _colour = new(), _dark = new();
    readonly float[] _buds, _cover, _luck;
    readonly byte[] _into;
    float _time, _pour;
    bool _hollow, _back;

    /// <summary>升の色の点・字の後ろの点を隠す地の色（どちらも、絵の左上が原点）。</summary>
    public SpriteVisual Buds { get; }
    public SpriteVisual Cover { get; }
    /// <summary>型を写す元（見えない所に置く）。</summary>
    public IEnumerable<Image> Pictures => [_colour.Picture, _dark.Picture];

    public Onset(StageSet set, Cells cells)
    {
        _set = set;
        var count = cells.Across * cells.Rows;
        (_buds, _cover, _luck, _into) = (new float[count], new float[count], new float[count], new byte[count]);
        for (var i = 0; i < count; i++) _luck[i] = Cells.Scatter(i % cells.Across, i / cells.Across);
        var grid = new Vector2(cells.Across, cells.Rows) * cells.Size;
        var dots = set.Brush("glow");
        dots.Scale = new Vector2((float)set.Screen.Width, (float)set.Screen.Height) / grid;
        (Buds, Cover) = (Layer(dots, _colour), Layer(Tilt.Compositor.CreateColorBrush(Neo.GroundColor), _dark));

        SpriteVisual Layer(CompositionBrush source, Water.Film film)
        {
            var (sprite, brush) = (Tilt.Compositor.CreateSpriteVisual(), Tilt.Compositor.CreateMaskBrush());
            film.Size(cells.Across, cells.Rows);
            (brush.Source, brush.Mask) = (source, film.Brush(grid, default, cells.Size));
            (sprite.Brush, sprite.Size, sprite.IsVisible) = (brush, grid, false);
            return sprite;
        }
    }

    /// <summary>始める。色は、返した長さ（ms）だけ待ってから、pour（ms）で流しきる。</summary>
    public double Go(double pour)
    {
        Clear();
        (_time, _pour, _back) = (0, (float)pour / 1000, false);
        _hollow = (Given ?? Prefs.NeoStart) == "hollow" && _set.Hollow.Length == _cover.Length;
        if (!_hollow && _set.Turns.Length != _buds.Length) return 40; // 型を読み終わる前や、型の無い見本
        Frames.Run(Step);
        return (_hollow ? Gap : Lead) * 1000;
    }

    /// <summary>流れきる前に止めた: いまの所から元の点に戻す。</summary>
    public void Back() => _back = true;

    /// <summary>すぐに、何も無い所へ戻す。</summary>
    public void Clear()
    {
        Array.Clear(_buds);
        Array.Clear(_cover);
        (Buds.IsVisible, Cover.IsVisible, _back, _time) = (false, false, true, 0);
    }

    bool Step(float seconds)
    {
        _time += seconds;
        var live = _back ? Fade(_buds, seconds) | Fade(_cover, seconds) : _hollow ? Hide() : Bloom();
        if (!live)
        {
            Clear();
            return false;
        }
        Write(_colour, Buds, _buds);
        Write(_dark, Cover, _cover);
        return true;
    }

    /// <summary>色が届く少し前から、升の点がその升の色になる。</summary>
    bool Bloom()
    {
        for (var i = 0; i < _buds.Length; i++)
        {
            var arrive = Lead + _pour * Math.Max(0, _set.Turns[i] - 2.5f) / Cells.Last; // World は、絵より 2 段先に升の色を出す
            _buds[i] = (_time - arrive + Lead * (0.7f + 0.3f * _luck[i])) / (Lead * 0.75f);
        }
        return _time < Lead + _pour + 0.1f;
    }

    /// <summary>字に近い点から順に隠れる。色が覆ったら、その下で元に戻しておく（止めたときは、もう点がある）。</summary>
    bool Hide()
    {
        for (var i = 0; i < _cover.Length; i++)
        {
            var (gone, apart) = _set.Hollow[i];
            _cover[i] = gone * Math.Clamp((_time - Draw * (0.5f * Math.Min(1, apart / 9) + 0.26f * _luck[i])) / (Draw * 0.24f), 0, 1);
        }
        return _time < Gap + _pour + 0.1f;
    }

    static bool Fade(float[] all, float seconds)
    {
        var left = false;
        for (var i = 0; i < all.Length; i++) left |= (all[i] = Math.Max(0, Math.Min(1, all[i]) - seconds / 0.36f)) > 0;
        return left;
    }

    void Write(Water.Film film, SpriteVisual layer, float[] all)
    {
        var any = false;
        for (var i = 0; i < all.Length; i++)
        {
            var v = Math.Clamp(all[i], 0, 1);
            any |= v > 0;
            _into[i] = (byte)MathF.Round(v * v * (3 - 2 * v) * 255);
        }
        if (any || layer.IsVisible) film.Write(_into);
        layer.IsVisible = any;
    }
}
