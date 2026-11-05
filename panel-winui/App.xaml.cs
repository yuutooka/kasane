using Microsoft.UI.Xaml;

namespace Kasane.Panel;

public partial class App : Application
{
    MainWindow? _window;

    public App()
    {
        InitializeComponent();
    }

    protected override void OnLaunched(LaunchActivatedEventArgs args)
    {
        _window = new MainWindow(Environment.GetCommandLineArgs().Skip(1).ToArray());
        _window.Activate();
    }
}
