using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Automation.Peers;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Hosting;

namespace Kasane.Panel.Controls;

/// <summary>飛ぶ点の集まり（Swarm）を、画面の部品として置く物。</summary>
public sealed partial class Dust : UserControl
{
    readonly Swarm _swarm = new();

    public Dust()
    {
        IsTabStop = false;
        IsHitTestVisible = false;
        AutomationProperties.SetAccessibilityView(this, AccessibilityView.Raw);
        ElementCompositionPreview.SetElementChildVisual(this, _swarm.All);
    }

    public void Fly(IReadOnlyList<Mote> motes, double ms, double hold = 0, float size = 2.7f, int bend = 0) => _swarm.Fly(motes, ms, hold, size, bend);
}
