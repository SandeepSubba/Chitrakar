//! Where a word may be broken at the end of a line, by the rules of the
//! language it is written in (`TextSpec::hyphens`): the patterns are the
//! hyphenation community's, as `hypher` packs them (MIT or Apache-2.0).

use hypher::Lang;

/// The languages words are broken in, by the two letters they are known by
/// (ISO 639-1). Only those a hyphen is shown in: Hindi and its neighbours
/// break theirs without one, which is not laid out here.
pub const LANGUAGES: &[&str] = &[
    "be", "bg", "ca", "cs", "da", "de", "el", "en", "es", "et", "fi", "fr", "gl", "hr", "is", "it",
    "ka", "ku", "la", "lt", "mn", "nl", "pl", "pt", "ru", "sk", "sl", "sq", "sr", "sv", "tk", "tr",
    "uk",
];

fn language(code: &str) -> Option<Lang> {
    let two: [u8; 2] = code.as_bytes().try_into().ok()?;
    let lang = Lang::from_iso(two)?;
    lang.hyphenation_character().map(|_| lang)
}

/// Whether words are broken at all in what `code` names.
pub fn known(code: &str) -> bool {
    !code.is_empty() && language(code).is_some()
}

/// The longest word looked at: a run of letters longer is no word.
const LONGEST: usize = 200;

/// Where `word` (what stands between two spaces) may be broken, in bytes:
/// inside each of its runs of letters, two at least left before the break and
/// three after. An address, a file's name or one with figures in it is left
/// whole, where a hyphen put in would be read as part of it.
pub fn places(word: &str, code: &str) -> Vec<usize> {
    let Some(lang) = language(code) else {
        return Vec::new();
    };
    let inner_stop = word
        .char_indices()
        .any(|(i, c)| c == '.' && word[i + 1..].starts_with(char::is_alphanumeric));
    if word.len() > LONGEST * 4 || inner_stop || word.contains(['@', '/', '\\', '_', '\u{AD}']) {
        return Vec::new();
    }
    let mut out = Vec::new();
    let letter = |c: char| c.is_alphabetic() || ('\u{300}'..='\u{36F}').contains(&c);
    let mut from = 0;
    while let Some(start) = word[from..].find(letter).map(|i| from + i) {
        let end = word[start..]
            .find(|c| !letter(c))
            .map_or(word.len(), |i| start + i);
        from = end;
        let run = &word[start..end];
        let figure = |c: Option<char>| c.is_some_and(char::is_numeric);
        if run.chars().count() < 5
            || run.len() > LONGEST
            || figure(word[..start].chars().next_back())
            || figure(word[end..].chars().next())
        {
            continue;
        }
        let (before, after) = lang.bounds();
        let mut at = start;
        for piece in hypher::hyphenate_bounded(run, lang, before.max(2), after.max(3)) {
            at += piece.len();
            // (Not between a letter and the accent typed after it.)
            if at < end && word[at..].starts_with(char::is_alphabetic) {
                out.push(at);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn broken(word: &str, code: &str) -> String {
        let mut out = String::new();
        let mut from = 0;
        for at in places(word, code) {
            out.push_str(&word[from..at]);
            out.push('-');
            from = at;
        }
        out + &word[from..]
    }

    #[test]
    fn words_break_by_their_own_language() {
        assert_eq!(broken("extensive", "en"), "ex-ten-sive");
        assert_eq!(broken("(Hyphenation),", "en"), "(Hy-phen-ation),");
        assert_eq!(
            broken("Donaudampfschifffahrt", "de"),
            "Do-nau-dampf-schiff-fahrt"
        );
        assert_eq!(broken("extraordinaire", "fr"), "ex-tra-or-di-naire");
        for code in LANGUAGES {
            assert!(known(code), "{code}");
        }
        assert!(!known("") && !known("xx") && !known("hi") && !known("english"));
    }

    #[test]
    fn what_is_no_word_is_left_whole() {
        for whole in [
            "information@example.com",
            "https://example.com/information",
            "photographs.information",
            "1234information",
            "word",
            "",
            "—",
        ] {
            assert_eq!(broken(whole, "en"), whole);
        }
    }
}
