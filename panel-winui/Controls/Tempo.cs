namespace Kasane.Panel.Controls;

/// <summary>
/// 指したときの間合い（秒）: 手元から端まで広がる Spread、色のまま留まる Hold、色が抜ける Fade、離してから元に戻る Leave。
/// Tide は、停止の印を指したときに色が引く速さ。2 通りを見くらべている（窓では H で替わる。KASANE_STAGE_TEMPO でも選べる）。
/// </summary>
sealed record Tempo(string Name, string Label, float Spread, float Hold, float Fade, float Leave, float Tide)
{
    public static readonly Tempo[] All =
    [
        new("light", "軽く", 0.8f, 0.3f, 0.95f, 0.8f, 5.2f),
        new("calm", "ゆったり", 1.35f, 0.55f, 1.5f, 1.3f, 3.1f),
    ];

    public static Tempo Now { get; set; } =
        All.FirstOrDefault(t => t.Name == Environment.GetEnvironmentVariable("KASANE_STAGE_TEMPO")) ?? All[0];

    /// <summary>広がる波が、端までの割合 x（0〜1）の所に届く時刻の割合。はじめは速く、だんだんゆっくり。</summary>
    public static float Reach(float x) => 1 - MathF.Pow(1 - Math.Clamp(x, 0, 1), 0.62f);
}
