//! Streaming parse of the translator's `{"t":[{...},{...}]}` output.
//! Each entry is returned as soon as its closing `}` arrives, so the overlay can paint block by block.
//! JSON structural characters are ASCII and UTF-8 continuation bytes are >= 0x80, so scanning bytes is safe.

use serde::Deserialize;

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct Entry {
    pub ids: Vec<u32>,
    #[serde(default)]
    pub src: Option<String>,
    pub ja: String,
    #[serde(default)]
    pub short: Option<String>,
    #[serde(default)]
    pub unsure: bool,
}

#[derive(Default)]
pub struct EntryScanner {
    buf: Vec<u8>,
    pos: usize,
    depth: u32,
    in_str: bool,
    esc: bool,
    start: Option<usize>,
}

impl EntryScanner {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed the next text delta; returns the entries completed by it.
    pub fn feed(&mut self, chunk: &str) -> Vec<Entry> {
        self.buf.extend_from_slice(chunk.as_bytes());
        let mut out = Vec::new();
        while self.pos < self.buf.len() {
            let c = self.buf[self.pos];
            if self.in_str {
                if self.esc {
                    self.esc = false;
                } else if c == b'\\' {
                    self.esc = true;
                } else if c == b'"' {
                    self.in_str = false;
                }
            } else {
                match c {
                    b'"' => self.in_str = true,
                    b'{' | b'[' => {
                        self.depth += 1;
                        // depth 1 = root object, 2 = the "t" array, 3 = one entry
                        if c == b'{' && self.depth == 3 {
                            self.start = Some(self.pos);
                        }
                    }
                    b'}' | b']' => {
                        if c == b'}' && self.depth == 3 {
                            if let Some(s) = self.start.take() {
                                if let Ok(e) = serde_json::from_slice::<Entry>(&self.buf[s..=self.pos]) {
                                    out.push(e);
                                }
                            }
                        }
                        self.depth = self.depth.saturating_sub(1);
                    }
                    _ => {}
                }
            }
            self.pos += 1;
        }
        // drop consumed bytes when no entry is open
        if self.start.is_none() && self.pos > 4096 {
            self.buf.drain(..self.pos);
            self.pos = 0;
        }
        out
    }
}

/// Text delta from one SSE `data:` payload of the Anthropic Messages API (`content_block_delta` / `text_delta`).
pub fn anthropic_text_delta(data: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(data).ok()?;
    if v["type"] == "content_block_delta" && v["delta"]["type"] == "text_delta" {
        return v["delta"]["text"].as_str().map(str::to_owned);
    }
    None
}

/// Text delta from one SSE `data:` payload of llama-server's OpenAI-compatible endpoint.
pub fn openai_text_delta(data: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(data).ok()?;
    v["choices"][0]["delta"]["content"].as_str().map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entries_arrive_one_by_one_across_odd_chunk_boundaries() {
        let full = r#"{"t":[{"ids":[1],"ja":"保存しない"},{"ids":[2,3],"src":"Quest {up}dated","ja":"クエスト \"更新\"","unsure":true},{"ids":[4],"ja":""}]}"#;
        let mut sc = EntryScanner::new();
        let mut got = Vec::new();
        // split inside multi-byte characters' neighbours, inside strings and between braces
        let bytes = full.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            let mut j = (i + 7).min(bytes.len());
            while !full.is_char_boundary(j) {
                j += 1;
            }
            got.extend(sc.feed(&full[i..j]));
            i = j;
        }
        assert_eq!(got.len(), 3);
        assert_eq!(got[0].ja, "保存しない");
        assert_eq!(got[1].ids, vec![2, 3]);
        assert_eq!(got[1].src.as_deref(), Some("Quest {up}dated"));
        assert!(got[1].unsure);
        assert_eq!(got[2].ja, "");
    }

    #[test]
    fn sse_payloads() {
        let a = r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"{\"t\":["}}"#;
        assert_eq!(anthropic_text_delta(a).as_deref(), Some("{\"t\":["));
        let o = r#"{"choices":[{"index":0,"delta":{"content":"保存"}}]}"#;
        assert_eq!(openai_text_delta(o).as_deref(), Some("保存"));
    }
}
