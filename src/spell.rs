//! 英語の辞書: Windows の綴りの確かめ（ISpellChecker、en-US か en-GB）。辞書の語の表は同梱しない。
//! R1 だけが読んだ語を受け入れるかの決め手に使う（設計 docs/model-design-wave3-2026-11-13.md §5.2: R1 だけが読めた升で、
//! 読みが英語の語なら正しい 28 に対して字でない物 1。辞書にない英字の並びは、ほとんどがロシア語の字・アイコンを読んだ物）。
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use windows::core::HSTRING;
use windows::Win32::Foundation::S_OK;
use windows::Win32::Globalization::{ISpellChecker, ISpellCheckerFactory, SpellCheckerFactory};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};

thread_local! {
    /// スレッドごとの綴りの確かめ（COM の物はスレッドをまたがない）
    static CHECKER: Option<ISpellChecker> = make();
}

fn make() -> Option<ISpellChecker> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let f: ISpellCheckerFactory = CoCreateInstance(&SpellCheckerFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        for tag in ["en-US", "en-GB"] {
            let tag = HSTRING::from(tag);
            if f.IsSupported(&tag).ok()?.as_bool() {
                return f.CreateSpellChecker(&tag).ok();
            }
        }
        None
    }
}

/// 確かめた語（スレッドをまたいで使い回す。多くなりすぎたら捨てる）
static CACHE: OnceLock<Mutex<HashMap<String, bool>>> = OnceLock::new();

/// `word`（英字だけの 1 語）が英語の辞書にあるか。辞書が使えなければ None。全部大文字の語は小文字にして確かめる
/// （綴りの確かめは、全部大文字の語を確かめずに正しいとみなすことがある: ロシア語の字を読んだ「BIIBHKOC」が通ってしまう）。
pub fn known(word: &str) -> Option<bool> {
    if word.chars().any(|c| c.is_lowercase()) { known_as_is(word) } else { known_as_is(&word.to_lowercase()) }
}

/// `known` と同じだが、全部大文字の語もそのまま確かめる（判定器 `k2::choose` の特徴。学習のときと同じ引き方）。
pub fn known_as_is(word: &str) -> Option<bool> {
    let cache = CACHE.get_or_init(Default::default);
    if let Some(&k) = cache.lock().ok()?.get(word) {
        return Some(k);
    }
    let k = CHECKER.with(|c| {
        let c = c.as_ref()?;
        unsafe {
            let errors = c.Check(&HSTRING::from(word)).ok()?;
            let mut first = None;
            // 誤りがあれば S_OK と 1 件、無ければ S_FALSE
            Some(!(errors.Next(&mut first) == S_OK && first.is_some()))
        }
    })?;
    if let Ok(mut m) = cache.lock() {
        if m.len() > 50_000 {
            m.clear();
        }
        m.insert(word.to_string(), k);
    }
    Some(k)
}

/// R1 だけが読んだ文を、英語の語として受け入れてよいか: かな・漢字（〓）と数字が無く、2 字以上の英字の並びが全部辞書の語で、
/// 辞書の語の英字が合わせて 4 字以上（「TO」「Ace」1 語だけでは決めない: ロシア語の字を短い英語の語に読むことがある）。
/// 辞書が使えなければ false。
pub fn english_words(text: &str) -> bool {
    if text.chars().any(|c| c.is_ascii_digit() || crate::look::typeset::is_ja(c) || c == '\u{3013}') {
        return false;
    }
    let runs: Vec<&str> = text.split(|c: char| !c.is_ascii_alphabetic()).filter(|w| w.len() >= 2).collect();
    let letters: usize = runs.iter().map(|w| w.len()).sum();
    letters >= 4 && runs.iter().all(|w| known(w) == Some(true))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn english_words_pass_and_letters_read_from_other_scripts_do_not() {
        // 辞書が入っていない環境では確かめない
        if known("hello").is_none() {
            return;
        }
        assert!(english_words("Unrestricted"));
        assert!(english_words("(slowed)"));
        assert!(english_words("KILL YOUR"));
        assert!(english_words("she's here"));
        assert!(!english_words("BIIBHKOC"));
        assert!(!english_words("Bopofloca"));
        assert!(!english_words("TO"));
        assert!(!english_words("Ace"));
        assert!(!english_words("150"));
        assert!(!english_words("a\u{3013}\u{3013}e"));
    }
}

#[cfg(test)]
mod probe {
    #[test]
    #[ignore = "辞書が使えるかを見るだけ"]
    fn dictionary_is_there() {
        eprintln!("hello={:?} unrestricted={:?} biibhkoc={:?}", super::known("hello"), super::known("Unrestricted"), super::known("BIIBHKOC"));
    }
}
