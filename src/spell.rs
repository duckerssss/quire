//! Spellcheck with the `spellbook` crate (Hunspell .aff/.dic). Off by default; loaded on a
//! thread only when turned on. Dictionaries: $XDG_DATA_HOME/hunspell, /usr/share/hunspell,
//! /usr/share/myspell/dicts (Linux paths behind cfg(target_os = "linux")). No dictionary
//! means spellcheck reports itself unavailable; nothing panics. Owned by the `helpers`
//! builder.

use crate::api::{Waker, WordCheck};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::Receiver;

pub struct Spell {
    dict: spellbook::Dictionary,
}

fn dirs() -> Vec<PathBuf> {
    let mut v = Vec::new();
    let data = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")));
    if let Some(d) = data {
        v.push(d.join("hunspell"));
    }
    v.push(PathBuf::from("/usr/share/hunspell"));
    v.push(PathBuf::from("/usr/share/myspell/dicts"));
    v.push(PathBuf::from("/usr/share/myspell"));
    v
}

/// Installed dictionary names ("en_US", "de_DE", ...), sorted.
pub fn available() -> Vec<String> {
    let mut out = Vec::new();
    for d in dirs() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            if p.extension().is_some_and(|x| x == "dic") && p.with_extension("aff").exists() {
                if let Some(n) = p.file_stem().and_then(|n| n.to_str()) {
                    out.push(n.to_string());
                }
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

fn find(lang: &str) -> Option<(PathBuf, PathBuf)> {
    dirs().into_iter().find_map(|d| {
        let dic = d.join(format!("{lang}.dic"));
        let aff = d.join(format!("{lang}.aff"));
        (dic.exists() && aff.exists()).then_some((aff, dic))
    })
}

fn pick(lang: &str) -> Option<(PathBuf, PathBuf)> {
    if !lang.is_empty() {
        return find(lang);
    }
    let env = std::env::var("LANG").unwrap_or_default();
    let base = env.split(['.', '@']).next().unwrap_or("");
    if !base.is_empty() {
        if let Some(f) = find(base) {
            return Some(f);
        }
    }
    find("en_US").or_else(|| available().first().and_then(|n| find(n)))
}

/// Load `lang` ("" = from $LANG, then en_US) on a new thread; the result arrives on the
/// receiver and `waker` is woken. Err(message) when no dictionary is installed.
pub fn load_async(lang: &str, waker: Arc<dyn Waker>) -> Receiver<Result<Arc<Spell>, String>> {
    let (tx, rx) = std::sync::mpsc::channel();
    let lang = lang.to_string();
    std::thread::spawn(move || {
        let r = match pick(&lang) {
            None => Err("no hunspell dictionary installed (e.g. hunspell-en_us)".to_string()),
            Some((aff, dic)) => {
                let a = std::fs::read_to_string(&aff).map_err(|e| e.to_string());
                let d = std::fs::read_to_string(&dic).map_err(|e| e.to_string());
                match (a, d) {
                    (Ok(a), Ok(d)) => spellbook::Dictionary::new(&a, &d)
                        .map(|dict| Arc::new(Spell { dict }))
                        .map_err(|e| format!("dictionary: {e}")),
                    (Err(e), _) | (_, Err(e)) => Err(e),
                }
            }
        };
        if tx.send(r).is_ok() {
            waker.wake();
        }
    });
    rx
}

impl WordCheck for Spell {
    fn check(&self, word: &str) -> bool {
        // Skip words with digits, all-caps acronyms and very short words.
        if word.chars().count() < 2 || word.chars().any(|c| c.is_ascii_digit()) {
            return true;
        }
        if word.chars().all(|c| !c.is_lowercase()) {
            return true;
        }
        self.dict.check(word)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tiny_dictionary() {
        let dict = spellbook::Dictionary::new("SET UTF-8\n", "2\nhello\nworld\n").unwrap();
        let s = Spell { dict };
        assert!(s.check("hello"));
        assert!(!s.check("helo"));
        assert!(s.check("NASA"));
        assert!(s.check("x2"));
    }
}
