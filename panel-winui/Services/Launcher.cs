using System.ComponentModel;
using System.Diagnostics;
using System.Runtime.InteropServices;
using Microsoft.Win32.SafeHandles;

namespace Kasane.Panel.Services;

/// <summary>
/// kasane 本体を起動する。Godot のパネルと同じく、status.json に残っている本体の場所（無ければ置き場所の kasane.exe）を、
/// 窓を出さずに起動し、標準出力と標準エラーを kasane.log に回す（起動のたびに作り直す）。
/// ファイルの持ち手を直接渡すので、パネルを閉じても本体はそのまま動き、書き出しも途切れない。
/// </summary>
public static class Launcher
{
    /// <summary>起動する本体の場所。</summary>
    public static string ExePath() => Live.Exe;

    /// <summary>本体を起動する。失敗したら理由を返す。</summary>
    public static string? Start(string args = "", string log = "kasane.log") => Start(out _, args, log);

    /// <summary>本体を起動し、起動したプロセスの id を返す（失敗したら 0 と理由）。</summary>
    public static string? Start(out int pid, string args = "", string log = "kasane.log")
    {
        pid = 0;
        var exe = ExePath();
        if (!File.Exists(exe)) return $"本体が見つかりません（{exe}）";
        try
        {
            Directory.CreateDirectory(KasaneFiles.Dir);
            using var output = new FileStream(KasaneFiles.PathOf(log), FileMode.Create, FileAccess.Write,
                FileShare.ReadWrite | FileShare.Delete);
            var handle = output.SafeFileHandle;
            if (!SetHandleInformation(handle, HandleFlagInherit, HandleFlagInherit)) throw new Win32Exception();
            pid = Spawn(exe, args, handle);
            return null;
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException or Win32Exception)
        {
            return $"起動できません（{exe}）: {e.Message}";
        }
    }

    /// <summary>エクスプローラーや既定のアプリで開く（フォルダ・ログ）。</summary>
    public static void Open(string path)
    {
        try
        {
            Process.Start(new ProcessStartInfo(path) { UseShellExecute = true });
        }
        catch (Exception e) when (e is Win32Exception or InvalidOperationException)
        {
            // 開けなくても、パネルは続ける
        }
    }

    static int Spawn(string exe, string args, SafeFileHandle output)
    {
        var startup = new StartupInfo
        {
            cb = Marshal.SizeOf<StartupInfo>(),
            dwFlags = StartfUseStdHandles,
            hStdInput = IntPtr.Zero,
            hStdOutput = output.DangerousGetHandle(),
            hStdError = output.DangerousGetHandle(),
        };
        // CreateProcessW は引数の文字列を書き換えることがあるので、書ける入れ物で渡す
        var commandLine = new System.Text.StringBuilder($"\"{exe}\"" + (string.IsNullOrEmpty(args) ? "" : " " + args));
        var dir = Path.GetDirectoryName(exe);
        if (!CreateProcessW(null, commandLine, IntPtr.Zero, IntPtr.Zero, true,
                CreateNoWindow | CreateUnicodeEnvironment, IntPtr.Zero, dir, ref startup, out var info))
            throw new Win32Exception();
        CloseHandle(info.hProcess);
        CloseHandle(info.hThread);
        return info.dwProcessId;
    }

    const uint HandleFlagInherit = 0x1;
    const int StartfUseStdHandles = 0x100;
    const uint CreateNoWindow = 0x0800_0000;
    const uint CreateUnicodeEnvironment = 0x0000_0400;

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    struct StartupInfo
    {
        public int cb;
        public string? lpReserved;
        public string? lpDesktop;
        public string? lpTitle;
        public int dwX, dwY, dwXSize, dwYSize, dwXCountChars, dwYCountChars, dwFillAttribute, dwFlags;
        public short wShowWindow, cbReserved2;
        public IntPtr lpReserved2, hStdInput, hStdOutput, hStdError;
    }

    [StructLayout(LayoutKind.Sequential)]
    struct ProcessInformation
    {
        public IntPtr hProcess, hThread;
        public int dwProcessId, dwThreadId;
    }

    [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    static extern bool CreateProcessW(string? app, System.Text.StringBuilder commandLine, IntPtr processAttributes,
        IntPtr threadAttributes, bool inheritHandles, uint flags, IntPtr environment, string? currentDirectory,
        ref StartupInfo startupInfo, out ProcessInformation processInformation);

    [DllImport("kernel32.dll", SetLastError = true)]
    static extern bool SetHandleInformation(SafeHandle handle, uint mask, uint flags);

    [DllImport("kernel32.dll", SetLastError = true)]
    static extern bool CloseHandle(IntPtr handle);
}
