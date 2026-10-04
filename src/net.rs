//! HTTP(S) の POST・GET（WinHTTP。TLS とプロキシは Windows に任せる）と、キーの読み出し。

use std::ffi::c_void;

use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Networking::WinHttp::*;
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_SZ};

/// WinHTTP のハンドル。drop で閉じる。
struct Handle(*mut c_void);

impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

fn check(h: *mut c_void, what: &str) -> Result<Handle, String> {
    if h.is_null() {
        Err(format!("{what}: {}", windows::core::Error::from_win32()))
    } else {
        Ok(Handle(h))
    }
}

/// `https://{host}{path}` に JSON を POST して、(状態コード, 本文) を返す。
pub fn post_json(host: &str, path: &str, headers: &[(&str, &str)], body: &str) -> Result<(u32, String), String> {
    request("POST", host, INTERNET_DEFAULT_HTTPS_PORT, true, path, headers, Some(body), 30_000)
}

/// このパソコンの中のサーバー（`http://127.0.0.1:{port}{path}`）に JSON を POST する（ローカルの翻訳モデル）。
pub fn post_local(port: u16, path: &str, body: &str) -> Result<(u32, String), String> {
    request("POST", "127.0.0.1", port, false, path, &[], Some(body), 120_000)
}

/// このパソコンの中のサーバーに GET する。
pub fn get_local(port: u16, path: &str) -> Result<(u32, String), String> {
    request("GET", "127.0.0.1", port, false, path, &[], None, 2_000)
}

#[allow(clippy::too_many_arguments)]
fn request(
    method: &str,
    host: &str,
    port: u16,
    secure: bool,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<&str>,
    receive_ms: i32,
) -> Result<(u32, String), String> {
    unsafe {
        // ローカルのサーバーにはプロキシを通さない
        let access = if secure { WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY } else { WINHTTP_ACCESS_TYPE_NO_PROXY };
        let session = check(WinHttpOpen(w!("kasane/0.1"), access, PCWSTR::null(), PCWSTR::null(), 0), "WinHttpOpen")?;
        // 名前解決・接続・送信・受信（ms）
        let _ = WinHttpSetTimeouts(session.0, 5000, 5000, 10000, receive_ms);
        let connect = check(WinHttpConnect(session.0, &HSTRING::from(host), port, 0), "WinHttpConnect")?;
        let request = check(
            WinHttpOpenRequest(
                connect.0,
                &HSTRING::from(method),
                &HSTRING::from(path),
                PCWSTR::null(),
                PCWSTR::null(),
                std::ptr::null(),
                if secure { WINHTTP_FLAG_SECURE } else { WINHTTP_OPEN_REQUEST_FLAGS(0) },
            ),
            "WinHttpOpenRequest",
        )?;
        let body = body.unwrap_or("");
        let mut head = String::from("Content-Type: application/json; charset=utf-8\r\n");
        for (k, v) in headers {
            head.push_str(&format!("{k}: {v}\r\n"));
        }
        let head: Vec<u16> = head.encode_utf16().collect();
        let bytes = body.as_bytes();
        WinHttpSendRequest(
            request.0,
            Some(&head),
            Some(bytes.as_ptr() as *const c_void),
            bytes.len() as u32,
            bytes.len() as u32,
            0,
        )
        .map_err(|e| format!("送信できません: {e}"))?;
        WinHttpReceiveResponse(request.0, std::ptr::null_mut()).map_err(|e| format!("応答がありません: {e}"))?;

        let mut status = 0u32;
        let mut size = std::mem::size_of::<u32>() as u32;
        let mut index = 0u32;
        let _ = WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut status as *mut u32 as *mut c_void),
            &mut size,
            &mut index,
        );
        let mut out = Vec::new();
        loop {
            let mut avail = 0u32;
            WinHttpQueryDataAvailable(request.0, &mut avail).map_err(|e| format!("受信できません: {e}"))?;
            if avail == 0 {
                break;
            }
            let start = out.len();
            out.resize(start + avail as usize, 0);
            let mut read = 0u32;
            WinHttpReadData(request.0, out[start..].as_mut_ptr() as *mut c_void, avail, &mut read)
                .map_err(|e| format!("受信できません: {e}"))?;
            out.truncate(start + read as usize);
        }
        Ok((status, String::from_utf8_lossy(&out).into_owned()))
    }
}

/// 環境変数を読む。このプロセスに無ければ、ユーザーの環境変数（HKCU\Environment）から読む
/// （設定したあとに起動し直していないアプリから起動された場合に備える）。値はどこにも書き出さない。
pub fn user_env(name: &str) -> Option<String> {
    if let Ok(v) = std::env::var(name) {
        if !v.is_empty() {
            return Some(v);
        }
    }
    unsafe {
        let mut size = 0u32;
        let key = w!("Environment");
        let value = HSTRING::from(name);
        if RegGetValueW(HKEY_CURRENT_USER, key, &value, RRF_RT_REG_SZ, None, None, Some(&mut size)).is_err() {
            return None;
        }
        let mut buf = vec![0u16; (size as usize).div_ceil(2)];
        if RegGetValueW(
            HKEY_CURRENT_USER,
            key,
            &value,
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr() as *mut c_void),
            Some(&mut size),
        )
        .is_err()
        {
            return None;
        }
        let s = String::from_utf16_lossy(&buf);
        let s = s.trim_end_matches('\0').to_string();
        (!s.is_empty()).then_some(s)
    }
}
