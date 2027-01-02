//! Name matching for the searches: case-folded substrings, `*`/`?` globs and `ext:` words. Plain Rust, so the Linux build
//! uses this very file for its own walk (crates/rf-linux/src/search.rs) and both find the same names.

/// Case-folded for matching, through the shared search folding: dotless ı counts as i, the other
/// Turkish letters as their plain ones ("sarki" finds "Şarkı"), and Arabic vocalization, Tatweel
/// and decomposed names fold the way the folder filter folds them, so a name found there is found
/// here too.
pub(crate) fn fold(s: &str) -> Vec<char> {
    rf_core::entry::fold_search_chars(s)
}

pub enum Matcher {
    All,
    Substr {
        chars: Vec<char>,
        ascii: Option<Vec<u8>>,
    },
    Glob {
        chars: Vec<char>,
        ascii: Option<Vec<u8>>,
    },
    /// Two or more patterns separated by `;` ("*.pdf;*.docx"): any of them finds the name.
    Any(Vec<Matcher>),
    /// `ext:pdf` words in the text: the extension is one of those, and the name matches what the other words ask.
    Ext(Box<Matcher>, rf_core::namefilter::NameFilter),
}

impl Matcher {
    pub fn new(pattern: &str) -> Self {
        if rf_core::namefilter::has_ext_word(pattern) {
            let f = rf_core::namefilter::parse(pattern);
            return Matcher::Ext(Box::new(Matcher::new(&f.name)), f);
        }
        // The folder filter reads "*.pdf;*.docx" as two patterns. This search read it as one
        // pattern with a `;` in it and found nothing, so the same text emptied on Enter. A `;`
        // without a `*` or `?` beside it stays part of the text, as it does there.
        if pattern.contains(';') && pattern.contains(['*', '?']) {
            let parts: Vec<Matcher> = pattern
                .split(';')
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .map(|p| Matcher::one(p, true))
                .collect();
            return match parts.len() {
                0 => Matcher::All,
                1 => parts.into_iter().next().unwrap(),
                _ => Matcher::Any(parts),
            };
        }
        Matcher::one(pattern, false)
    }

    /// One pattern. `pattern_only`: it came from a `;` list, so it is a pattern even when it
    /// holds no `*` or `?`, the way the folder filter reads the parts of such a list.
    fn one(pattern: &str, pattern_only: bool) -> Self {
        let chars = fold(pattern.trim());
        // Like the folder filter, keep names without a dot when Enter searches subfolders.
        if chars.is_empty() || chars == ['*', '.', '*'] {
            Matcher::All
        } else {
            // Every ASCII char produced by `fold` is already lowercase, so an ASCII filename can
            // be matched directly against raw bytes without allocating a `Vec<char>`.
            let ascii = chars.iter().all(|c| c.is_ascii()).then(|| chars.iter().map(|&c| c as u8).collect());
            if pattern_only || chars.iter().any(|&c| c == '*' || c == '?') {
                Matcher::Glob { chars, ascii }
            } else {
                Matcher::Substr { chars, ascii }
            }
        }
    }

    pub fn is_match(&self, name: &str) -> bool {
        // `All`, and an `ext:` word that already says no, need no folded name.
        let m = match self {
            Matcher::All => return true,
            Matcher::Ext(m, f) => {
                if !f.ext_ok(name) {
                    return false;
                }
                &**m
            }
            _ => self,
        };
        if matches!(m, Matcher::All) {
            return true;
        }
        if name.is_ascii() {
            return m.match_ascii(name);
        }
        // A name that is not plain ASCII is folded once, into a buffer kept per thread, and every
        // part of a `;` list is matched against that one folding: before, each part folded the
        // name again into a new `Vec<char>`. The buffer is borrowed only here, at the top:
        // `match_folded` walks the parts on the slice and nothing in it (the substring and glob
        // checks, `ext_ok`) calls back into `is_match`, so the borrow is never re-entered, and
        // each search thread folds into its own buffer.
        thread_local! {
            static FOLDED: std::cell::RefCell<Vec<char>> = const { std::cell::RefCell::new(Vec::new()) };
        }
        FOLDED.with(|folded| {
            let mut folded = folded.borrow_mut();
            rf_core::entry::fold_search_chars_into(name, &mut folded);
            m.match_folded(name, &folded)
        })
    }

    /// An ASCII `name` against the raw bytes, as before: no folding, nothing made for the name.
    fn match_ascii(&self, name: &str) -> bool {
        match self {
            Matcher::All => true,
            Matcher::Substr { ascii, .. } => match ascii {
                Some(p) => contains_ascii_lower(name.as_bytes(), p),
                None => false,
            },
            Matcher::Glob { ascii, .. } => match ascii {
                Some(p) => glob_match_ascii(p, name.as_bytes()),
                None => false,
            },
            Matcher::Any(parts) => parts.iter().any(|p| p.match_ascii(name)),
            Matcher::Ext(m, f) => f.ext_ok(name) && m.match_ascii(name),
        }
    }

    /// A name that is not plain ASCII, folded once by [`is_match`](Self::is_match): the parts of a
    /// `;` list and what an `ext:` word left beside it are all matched against the same slice.
    fn match_folded(&self, name: &str, folded: &[char]) -> bool {
        match self {
            Matcher::All => true,
            Matcher::Substr { chars, .. } => {
                folded.len() >= chars.len() && folded.windows(chars.len()).any(|w| w == chars.as_slice())
            }
            Matcher::Glob { chars, .. } => glob_match(chars, folded),
            Matcher::Any(parts) => parts.iter().any(|p| p.match_folded(name, folded)),
            Matcher::Ext(m, f) => f.ext_ok(name) && m.match_folded(name, folded),
        }
    }
}

/// Case-insensitive substring check for an ASCII `haystack` against a lowercase ASCII `needle`.
/// The name index runs this over every different name it holds, so it is shared from here.
pub(crate) fn contains_ascii_lower(haystack: &[u8], needle: &[u8]) -> bool {
    let Some((&first, rest)) = needle.split_first() else {
        return true;
    };
    if haystack.len() < needle.len() {
        return false;
    }
    let first_upper = first.to_ascii_uppercase();
    // the last byte rejects most first-byte hits (a name full of the needle's first letter,
    // a year search in names full of digits) before the whole rest is compared
    let last = needle[needle.len() - 1];
    let end = haystack.len() - rest.len();
    for i in 0..end {
        let b = haystack[i];
        if (b == first || b == first_upper)
            && haystack[i + needle.len() - 1].to_ascii_lowercase() == last
            && haystack[i + 1..i + 1 + rest.len()].eq_ignore_ascii_case(rest)
        {
            return true;
        }
    }
    false
}

/// `*` = any run (including empty), `?` = exactly one byte. Case-insensitive for an ASCII `n`
/// against a lowercase ASCII `p`.
fn glob_match_ascii(p: &[u8], n: &[u8]) -> bool {
    // a leading star followed by literal bytes only ("*.txt", the commonest pattern of all)
    // needs one suffix comparison, not the backtracking walk over the whole name
    if let Some(suffix) = p.strip_prefix(b"*")
        && !suffix.iter().any(|&b| b == b'*' || b == b'?' || b.is_ascii_uppercase())
    {
        return n.len() >= suffix.len() && n[n.len() - suffix.len()..].eq_ignore_ascii_case(suffix);
    }
    let (mut pi, mut ni) = (0, 0);
    let (mut star, mut mark) = (usize::MAX, 0);
    while ni < n.len() {
        if pi < p.len() && p[pi] == b'*' {
            star = pi;
            mark = ni;
            pi += 1;
        } else if pi < p.len() && (p[pi] == b'?' || p[pi] == n[ni].to_ascii_lowercase()) {
            pi += 1;
            ni += 1;
        } else if star != usize::MAX {
            pi = star + 1;
            mark += 1;
            ni = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == b'*' {
        pi += 1;
    }
    pi == p.len()
}

/// `*` = any run (including empty), `?` = exactly one char. Iterative with backtracking.
pub(crate) fn glob_match(p: &[char], n: &[char]) -> bool {
    let (mut pi, mut ni) = (0, 0);
    let (mut star, mut mark) = (usize::MAX, 0);
    while ni < n.len() {
        if pi < p.len() && p[pi] == '*' {
            star = pi;
            mark = ni;
            pi += 1;
        } else if pi < p.len() && (p[pi] == '?' || p[pi] == n[ni]) {
            pi += 1;
            ni += 1;
        } else if star != usize::MAX {
            pi = star + 1;
            mark += 1;
            ni = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Pre-change reference matcher (always allocates `Vec<char>` via `fold`).
    fn reference_is_match(pattern: &str, name: &str) -> bool {
        if rf_core::namefilter::has_ext_word(pattern) {
            let f = rf_core::namefilter::parse(pattern);
            return f.ext_ok(name) && reference_is_match(&f.name, name);
        }
        let p = fold(pattern.trim());
        if p.is_empty() {
            return true;
        }
        let n = fold(name);
        if p.iter().any(|&c| c == '*' || c == '?') {
            glob_match(&p, &n)
        } else {
            n.len() >= p.len() && n.windows(p.len()).any(|w| w == p.as_slice())
        }
    }

    #[test]
    fn a_literal_suffix_pattern_matches_the_general_glob() {
        for pattern in ["*", "*.txt", "*report.pdf", "*.tar.gz", "*x", "*?", "**.txt", "a*.txt", "*x*y"] {
            let chars: Vec<char> = pattern.chars().collect();
            for name in ["", "X", "README", "a.TxT", ".txt", "txt", "report.PDF", "a.tar.gz", "x*y", "a.txt.txt", "long-long-long-name.txt"] {
                let folded: Vec<char> = name.to_ascii_lowercase().chars().collect();
                assert_eq!(glob_match_ascii(pattern.as_bytes(), name.as_bytes()), glob_match(&chars, &folded), "{pattern:?} {name:?}");
            }
        }
    }

    #[test]
    fn star_dot_star_includes_names_without_an_extension() {
        let all = Matcher::new("*.*");
        assert!(all.is_match("README"));
        assert!(all.is_match("Отчёт"));
        assert!(!Matcher::new("*.txt").is_match("README"));
        let without_txt = Matcher::new("*.* -ext:txt");
        assert!(without_txt.is_match("README"));
        assert!(!without_txt.is_match("notes.txt"));
    }

    #[test]
    fn two_patterns_separated_by_a_semicolon_find_either() {
        let m = Matcher::new("*.pdf;*.docx");
        assert!(m.is_match("a.pdf") && m.is_match("a.docx") && !m.is_match("a.txt"));
        assert!(Matcher::new("*.pdf; *.docx").is_match("a.docx"));
        assert!(Matcher::new("*;*.txt").is_match("README"));
        assert!(Matcher::new("*.pdf;").is_match("a.pdf"));
        // the same list over names that are not plain ASCII, and beside an `ext:` word
        assert!(m.is_match("Şarkı.pdf") && m.is_match("Öğrenci.docx") && !m.is_match("Şarkı.txt"));
        let beside_ext = Matcher::new("*.pdf;*.docx ext:pdf");
        assert!(beside_ext.is_match("Şarkı.pdf") && !beside_ext.is_match("Öğrenci.docx"));
        // a `;` with no pattern beside it is still text to find, as in the folder filter
        assert!(Matcher::new("a;b").is_match("a;b.txt") && !Matcher::new("a;b").is_match("a.txt"));
    }

    #[test]
    fn fast_ascii_path_matches_unicode_reference_across_all_scripts() {
        let patterns = [
            "",
            "   ",
            "\u{200C}",
            "r",
            "report",
            "REPORT",
            "quarterly-report-0999",
            "[draft]",
            "*.txt",
            "*report*.pdf",
            "report?.txt",
            "a*b*c",
            "*",
            "?",
            "???",
            "istanbul",
            "İSTANBUL",
            "sarki",
            "ÖĞRENCİ",
            "*cocuk*",
            "IŞIK",
            "ılık",
            "احمد",
            "أحمد",
            "تقرير 2026",
            "اح*.txt",
            "الكتاب",
            "مومن",
            "فاتوره",
            "میخواهم",
            "می\u{200C}خواهم",
            "می*م.txt",
            "کتابها",
            "report 2026",
            "cafe",
            "café",
            "ext:pdf",
            "-ext:lnk",
            "report ext:pdf,docx",
            "*.pdf ext:pdf",
            "sarki ext:mp3",
            "میخواهم ext:txt",
            "احمد ext:pdf,txt",
            "第1章",
            "２０２６",
            "ＡＢＣ",
            "ａｂｃ*",
        ];
        let names = [
            "",
            "x",
            "abc",
            "aXXbYYc",
            "aXXbYY",
            "Report.TXT",
            "report2.txt",
            "invoice-quarterly-report-099900.pdf",
            "[DRAFT]_notes.docx",
            "{draft}_notes.docx",
            "Chrome.LNK",
            "İstanbul.txt",
            "Şarkı listesi.mp3",
            "ogrenci.xlsx",
            "Çocuk.jpg",
            "saray.txt",
            "isik.txt",
            "IŞIK.txt",
            "ILIK.txt",
            "أحمد.txt",
            "احمد.pdf",
            "تقرير ٢٠٢٦.txt",
            "ٱلْكِتَاب.pdf",
            "مؤمن.pdf",
            "فاتورة.pdf",
            "می\u{200C}خواهم.txt",
            "میخواهم.txt",
            "کتاب\u{200C}ها",
            "\u{200F}report\u{200E} 2026.pdf",
            "cafe\u{0301}.pdf",
            "第１章.txt",
            "ＡＢＣ报告.pdf",
            "report 2026.pdf",
        ];
        for pat in patterns {
            let m = Matcher::new(pat);
            for name in names {
                assert_eq!(
                    m.is_match(name),
                    reference_is_match(pat, name),
                    "mismatch for pattern={pat:?} name={name:?}",
                );
            }
        }
    }

    #[test]
    fn fullwidth_digits_and_latin_letters_match_either_way() {
        for (pat, name) in [
            ("第1章", "第１章.txt"),
            ("2026", "报告２０２６.pdf"),
            ("abc", "ＡＢＣ报告.pdf"),
            ("ＡＢＣ", "abc.txt"),
            ("ａｂｃ*", "ABC.txt"),
            ("２０２６", "report 2026.pdf"),
        ] {
            assert!(Matcher::new(pat).is_match(name), "{pat:?} should match {name:?}");
        }
        assert!(!Matcher::new("ＡＢＣ").is_match("abd.txt"));
    }
}
