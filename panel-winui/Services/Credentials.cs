using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Security.Cryptography;
using System.Text;

namespace Kasane.Panel.Services;

/// <summary>
/// Windows の資格情報マネージャー（汎用資格情報 <c>kasane:&lt;名前&gt;</c>）に API キーを書く・あるか確かめる。
/// 本体（src/keys.rs）はここを環境変数より先に読む。値は UTF-16LE で書く（cmdkey と同じ。本体は UTF-8 で書いた物も読める）。
/// パネルは値を読まない（あるかどうかだけ見る）。
/// </summary>
public static class Credentials
{
    /// <summary>資格情報マネージャーでの名前（本体の keys::target と同じ）。</summary>
    public static string Target(string name) => $"kasane:{name}";

    /// <summary>空でない値が入っているか（値は取り出さない）。裏のスレッドで呼ぶ。</summary>
    public static bool Exists(string name)
    {
        if (!CredReadW(Target(name), CredTypeGeneric, 0, out var p)) return false;
        try
        {
            var c = Marshal.PtrToStructure<Credential>(p);
            return c.CredentialBlobSize > 0 && c.CredentialBlob != IntPtr.Zero;
        }
        finally
        {
            CredFree(p);
        }
    }

    /// <summary>
    /// 値を書く（あれば置き換える）。この PC のこのユーザーだけが読め、ほかの PC には移らない（LOCAL_MACHINE）。
    /// 書けなければ Win32Exception。
    /// </summary>
    public static void Write(string name, string value)
    {
        var blob = Encoding.Unicode.GetBytes(value);
        var target = Marshal.StringToHGlobalUni(Target(name));
        var user = Marshal.StringToHGlobalUni("kasane");
        var comment = Marshal.StringToHGlobalUni("kasane の翻訳エンジンの API キー（操作パネルで入力）");
        var data = Marshal.AllocHGlobal(Math.Max(blob.Length, 1));
        try
        {
            Marshal.Copy(blob, 0, data, blob.Length);
            var c = new Credential
            {
                Type = CredTypeGeneric,
                TargetName = target,
                Comment = comment,
                CredentialBlobSize = (uint)blob.Length,
                CredentialBlob = data,
                Persist = CredPersistLocalMachine,
                UserName = user,
            };
            if (!CredWriteW(ref c, 0)) throw new Win32Exception(Marshal.GetLastWin32Error());
        }
        finally
        {
            // 写しを残さない（キーの入った本体のメモリを 0 で埋めてから返す）
            Marshal.Copy(new byte[blob.Length], 0, data, blob.Length);
            CryptographicOperations.ZeroMemory(blob);
            Marshal.FreeHGlobal(data);
            Marshal.FreeHGlobal(comment);
            Marshal.FreeHGlobal(user);
            Marshal.FreeHGlobal(target);
        }
    }

    const uint CredTypeGeneric = 1;
    const uint CredPersistLocalMachine = 2;

    /// <summary>CREDENTIALW（wincred.h）。</summary>
    [StructLayout(LayoutKind.Sequential)]
    struct Credential
    {
        public uint Flags;
        public uint Type;
        public IntPtr TargetName;
        public IntPtr Comment;
        public System.Runtime.InteropServices.ComTypes.FILETIME LastWritten;
        public uint CredentialBlobSize;
        public IntPtr CredentialBlob;
        public uint Persist;
        public uint AttributeCount;
        public IntPtr Attributes;
        public IntPtr TargetAlias;
        public IntPtr UserName;
    }

    [DllImport("advapi32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    static extern bool CredReadW(string target, uint type, uint flags, out IntPtr credential);

    [DllImport("advapi32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    static extern bool CredWriteW(ref Credential credential, uint flags);

    [DllImport("advapi32.dll")]
    static extern void CredFree(IntPtr buffer);
}
