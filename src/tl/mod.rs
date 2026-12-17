//! 翻訳の道具: 1 画面ぶんのリクエスト（request）、逐次の受け取り（stream）、翻訳メモリのキー（tmkey）、
//! 和文の表記の統一（jastyle）。調査（docs/handoff/translate）の kasane_tl を取り込んだもの。

pub mod jastyle;
pub mod request;
pub mod stream;
pub mod terms;
pub mod tmkey;
