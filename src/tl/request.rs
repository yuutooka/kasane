//! Request bodies for one screen: Claude Messages API (raw HTTP, kasane has no official Rust SDK) and llama-server.

use serde::Serialize;
use serde_json::{json, Value};

#[derive(Serialize, Clone, Debug)]
pub struct Block<'a> {
    pub id: u32,
    pub role: &'a str,
    pub text: &'a str,
    /// width budget in full-width characters = box_width_px * lines / font_px
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max: Option<u32>,
    /// context only (already translated, or not to be translated)
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub ctx: bool,
    /// earlier translation of a context block (keeps wording consistent)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ja: Option<&'a str>,
    /// OCR lines: top-left in window px
    #[serde(skip_serializing_if = "Option::is_none")]
    pub xy: Option<[i32; 2]>,
}

pub fn screen_json(process: &str, title: &str, kind: &str, blocks: &[Block]) -> String {
    serde_json::to_string(&json!({ "app": { "process": process, "title": title, "kind": kind }, "blocks": blocks }))
        .unwrap()
}

pub fn out_schema() -> Value {
    json!({
      "type": "object",
      "properties": { "t": { "type": "array", "items": {
        "type": "object",
        "properties": {
          "ids": { "type": "array", "items": { "type": "integer" } },
          "src": { "type": "string" },
          "ja": { "type": "string" },
          "short": { "type": "string" },
          "unsure": { "type": "boolean" } },
        "required": ["ids", "ja"],
        "additionalProperties": false } } },
      "required": ["t"],
      "additionalProperties": false
    })
}

pub enum ClaudeRoute {
    /// claude-haiku-4-5: live overlay. No thinking parameter (off by default), no effort (Haiku 4.5 rejects it).
    Live,
    /// claude-sonnet-5-5: Lens mode. Thinking off via between_tools (accepted at effort <= high, no other thinking field).
    Lens,
}

/// Returns (extra headers, body). Send to POST https://api.anthropic.com/v1/messages with
/// x-api-key, anthropic-version: 2023-06-01, content-type: application/json, plus the extra headers.
///
/// `system_static` = rules + examples + standard glossary. It is byte-identical for every request and carries the
/// cache breakpoint. Haiku 4.5 only caches prefixes of >= 4096 tokens (Sonnet 5.5: 512), so the static part is
/// deliberately grown past 4096 tokens with useful content (glossary, more examples) rather than padding.
/// `app_terms` = per-app glossary / earlier translations (changes per app, second breakpoint).
pub fn anthropic_body(
    route: ClaudeRoute,
    system_static: &str,
    app_terms: Option<&str>,
    screen: &str,
) -> (Vec<(&'static str, &'static str)>, Value) {
    let mut content = Vec::new();
    if let Some(t) = app_terms {
        content.push(json!({ "type": "text", "text": t, "cache_control": { "type": "ephemeral" } }));
    }
    content.push(json!({ "type": "text", "text": screen }));
    let mut body = json!({
        "max_tokens": 8192,
        "stream": true,
        "system": [ { "type": "text", "text": system_static, "cache_control": { "type": "ephemeral" } } ],
        "messages": [ { "role": "user", "content": content } ],
        "output_config": { "format": { "type": "json_schema", "schema": out_schema() } }
    });
    match route {
        ClaudeRoute::Live => {
            body["model"] = json!("claude-haiku-4-5");
            body["temperature"] = json!(0);
            (vec![], body)
        }
        ClaudeRoute::Lens => {
            body["model"] = json!("claude-sonnet-5-5");
            body["thinking"] = json!({ "type": "between_tools" });
            body["output_config"]["effort"] = json!("medium");
            // server-side refusal fallback (Claude API only). A between_tools request that falls back to Claude Sonnet 5
            // runs there with thinking disabled. Branch on stop_reason == "refusal" before reading content.
            body["fallbacks"] = json!("default");
            (vec![("anthropic-beta", "server-side-fallback-2026-07-01")], body)
        }
    }
}

/// llama-server /v1/chat/completions (OpenAI-compatible). The system prompt and examples come first and never change,
/// so llama-server's per-slot prefix cache (`cache_prompt`, on by default) skips them after the first request.
/// `json_schema` is turned into a grammar, so small models cannot emit broken JSON.
pub fn llama_body(system: &str, examples: &[(String, String)], screen: &str, qwen3: bool) -> Value {
    let mut msgs = vec![json!({ "role": "system", "content": system })];
    for (u, a) in examples {
        msgs.push(json!({ "role": "user", "content": u }));
        msgs.push(json!({ "role": "assistant", "content": a }));
    }
    msgs.push(json!({ "role": "user", "content": screen }));
    let mut body = json!({
        "messages": msgs, "stream": true, "max_tokens": 4000, "temperature": 0.3, "top_p": 0.8, "top_k": 20,
        "repeat_penalty": 1.05, "cache_prompt": true,
        "response_format": { "type": "json_schema", "json_schema": { "name": "t", "schema": out_schema() } }
    });
    if qwen3 {
        body["chat_template_kwargs"] = json!({ "enable_thinking": false });
    }
    body
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bodies() {
        let b = [
            Block { id: 1, role: "button", text: "Don't Save", max: Some(6), ctx: false, ja: None, xy: None },
            Block { id: 2, role: "button", text: "Save", max: None, ctx: true, ja: Some("保存"), xy: None },
        ];
        let s = screen_json("Scribe.exe", "Untitled - Scribe", "desktop", &b);
        assert_eq!(
            s,
            r#"{"app":{"kind":"desktop","process":"Scribe.exe","title":"Untitled - Scribe"},"blocks":[{"id":1,"max":6,"role":"button","text":"Don't Save"},{"ctx":true,"id":2,"ja":"保存","role":"button","text":"Save"}]}"#
        );
        let (h, live) = anthropic_body(ClaudeRoute::Live, "RULES", None, &s);
        assert!(h.is_empty() && live.get("thinking").is_none() && live["model"] == "claude-haiku-4-5");
        let (h, lens) = anthropic_body(ClaudeRoute::Lens, "RULES", Some("TERMS"), &s);
        assert_eq!(h[0].1, "server-side-fallback-2026-07-01");
        assert_eq!(lens["thinking"]["type"], "between_tools");
        assert!(lens.get("temperature").is_none());
        assert_eq!(lens["messages"][0]["content"].as_array().unwrap().len(), 2);
        let l = llama_body("SYS", &[("u".into(), "a".into())], &s, true);
        assert_eq!(l["messages"].as_array().unwrap().len(), 4);
    }
}
