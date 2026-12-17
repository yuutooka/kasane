
use std::ffi::c_void;

use windows::core::HSTRING;
use windows::Win32::Security::Credentials::{CredFree, CredReadW, CREDENTIALW, CRED_TYPE_GENERIC};

use crate::net;

/// キーを読んだ所。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// 資格情報マネージャー
    Credential,
    /// 環境変数（このプロセスかユーザーの環境変数）
    Env,
}

impl Source {
    /// 画面に出す名前。
    pub fn label(self) -> &'static str {
        match self {
            Source::Credential => "資格情報マネージャー",
            Source::Env => "環境変数",
        }
    }
}

/// 資格情報マネージャーでの名前（操作パネルの Services/Credentials.cs と同じ）。
pub fn target(name: &str) -> String {
    format!("kasane:{name}")
}

/// キーの値（資格情報マネージャー、無ければ環境変数）。
pub fn get(name: &str) -> Option<String> {
    find(name).map(|(value, _)| value)
}

/// キーの値。無ければ、操作パネルに出す理由。
pub fn require(name: &str) -> Result<String, String> {
    get(name).ok_or_else(|| format!("{name} がありません（資格情報マネージャーにも環境変数にも）"))
}

/// キーがある所（値は返さない。`kasane check` 用）。
pub fn source(name: &str) -> Option<Source> {
    find(name).map(|(_, source)| source)
}

fn find(name: &str) -> Option<(String, Source)> {
    credential(name)
        .map(|v| (v, Source::Credential))
        .or_else(|| net::user_env(name).map(|v| (v, Source::Env)))
}

/// 資格情報マネージャーの汎用資格情報 `kasane:<名前>` の値。無い・空なら None。
fn credential(name: &str) -> Option<String> {
    unsafe {
        let mut cred: *mut CREDENTIALW = std::ptr::null_mut();
        CredReadW(&HSTRING::from(target(name)), CRED_TYPE_GENERIC, None, &mut cred).ok()?;
        let c = &*cred;
        let value = if c.CredentialBlob.is_null() || c.CredentialBlobSize == 0 {
            None
        } else {
            decode(std::slice::from_raw_parts(c.CredentialBlob, c.CredentialBlobSize as usize))
        };
        CredFree(cred as *const c_void);
        value
    }
}

/// 資格情報の中身を文字列にする。パネル・cmdkey は UTF-16LE で書く。ほかの道具が UTF-8 で書いた物も読めるよう、
/// 偶数の長さで上位のバイトに 0 がある物だけ UTF-16LE と読む（UTF-8 には 0 のバイトが無い。キーは ASCII）。
/// 前後の空白と末尾の NUL は落とす（貼ったときに付いた改行で、キーが合わなくならないように）。
fn decode(blob: &[u8]) -> Option<String> {
    let utf16 = blob.len().is_multiple_of(2) && blob.iter().skip(1).step_by(2).any(|&b| b == 0);
    let s = if utf16 {
        let units: Vec<u16> = blob.chunks_exact(2).map(|b| u16::from_le_bytes([b[0], b[1]])).collect();
        String::from_utf16_lossy(&units)
    } else {
        String::from_utf8_lossy(blob).into_owned()
    };
    let s = s.trim_end_matches('\0').trim();
    (!s.is_empty()).then(|| s.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utf16(s: &str) -> Vec<u8> {
        s.encode_utf16().flat_map(|u| u.to_le_bytes()).collect()
    }

    #[test]
    fn decode_reads_utf16_as_written_by_panel_and_cmdkey() {
        assert_eq!(decode(&utf16("abc-123:fx")).as_deref(), Some("abc-123:fx"));
    }

    #[test]
    fn decode_drops_trailing_nul_and_whitespace() {
        assert_eq!(decode(&utf16("key\r\n\0")).as_deref(), Some("key"));
    }

    #[test]
    fn decode_reads_utf8_of_any_length() {
        assert_eq!(decode(b"abcde").as_deref(), Some("abcde"));
        assert_eq!(decode(b"abcd").as_deref(), Some("abcd"));
    }

    #[test]
    fn decode_empty_is_none() {
        assert_eq!(decode(&[]), None);
        assert_eq!(decode(&utf16("  ")), None);
    }

    #[test]
    fn target_has_kasane_prefix() {
        assert_eq!(target("DEEPL_API_KEY"), "kasane:DEEPL_API_KEY");
    }
}
