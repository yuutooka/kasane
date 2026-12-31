using System.Runtime.InteropServices;

namespace Kasane.Panel.Services;

/// <summary>
/// 確かめる用の窓を、前に出さない。中の部品へ焦点を移すと、Windows は窓ごと前に出すので、
/// 試しの画面（KASANE_TEST_AT）で動かしている間に、ユーザーが打っている字の行き先を奪ってしまう。ふだんの窓では使わない。
/// </summary>
static class Quiet
{
    delegate nint Hook(int code, nint w, nint l);
    static Hook? _hook;

    /// <summary>このスレッドの窓が前に出るのを、断り続ける。</summary>
    public static void Keep()
    {
        if (_hook is not null) return;
        const int cbt = 5, activate = 5; // WH_CBT、HCBT_ACTIVATE。1 を返すと、前に出るのをやめる
        _hook = (code, w, l) => code == activate ? 1 : CallNextHookEx(0, code, w, l);
        var set = SetWindowsHookEx(cbt, _hook, 0, GetCurrentThreadId());
        // 終わる前に外す。残しておくと、.NET が片付いた後に Windows の文字入力の部品（msctf）が自分の窓を消すときに呼ばれて、
        // 閉じるたびに落ちる（2026-12-31、GitHub の Windows Server で毎回。手元の Windows 11 では起きなかった）
        AppDomain.CurrentDomain.ProcessExit += (_, _) => UnhookWindowsHookEx(set);
    }

    [DllImport("user32.dll", EntryPoint = "SetWindowsHookExW")]
    static extern nint SetWindowsHookEx(int kind, Hook hook, nint module, uint thread);
    [DllImport("user32.dll")]
    static extern bool UnhookWindowsHookEx(nint hook);
    [DllImport("user32.dll")]
    static extern nint CallNextHookEx(nint hook, int code, nint w, nint l);
    [DllImport("kernel32.dll")]
    static extern uint GetCurrentThreadId();
}
