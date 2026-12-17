//! 訳文 1 ブロックの見た目: 元の文字を消し（erase）、書式を推し量り（style）、和文を箱に詰め（typeset, budoux）、
//! DComp の surface に描く（block）。調査（docs/handoff/look）の試作を取り込んだもの。

pub mod block;
pub mod budoux;
pub mod erase;
pub mod ground;
#[cfg(test)]
mod inkbench;
pub mod oriented;
pub mod outline;
pub mod render;
pub mod style;
pub mod temporal;
pub mod typeset;
pub mod veil;
