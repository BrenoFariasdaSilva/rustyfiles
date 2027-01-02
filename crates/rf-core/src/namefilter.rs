//! What a search text asks of a file's name: a part of the name (or a `*`/`?` pattern), and, with `ext:`, its extension.
//!
//! `ext:pdf`, `ext:.pdf`, `ext:jpg,png` and `ext:jpg;png` name extensions; the words beside it are the name part as before
//! (`rapor ext:pdf,docx`). A text may hold several `ext:` words: their extensions add up. `-ext:lnk` leaves those extensions
//! out (issue 1068: the Desktop folder without its shortcuts); it goes with `ext:` and with a name part alike. The filter of the open folder, the search
//! of the subfolders on the disk and the one in the name index all read a text through this, so the three agree. (`kind:video` is
//! turned into such a list by the app before it gets here: which extensions a kind has is the app's table.)

/// The parts of a search text (see the module).
#[derive(Clone, Debug, Default, Eq)]
pub struct NameFilter {
    /// What is left for the name, trimmed: a substring, or a pattern when it holds `*` or `?`. Empty: every name.
    pub name: String,
    /// The extensions asked for, lower case, without the dot. Empty: any.
    pub exts: Vec<String>,
    /// The extensions left out (`-ext:` words), the same way.
    pub not_exts: Vec<String>,
    /// `exts` and `not_exts` as [`ExtList`]s, made by [`parse`] for [`NameFilter::ext_ok`]: a `kind:` word asks for
    /// dozens of extensions and every name of a folder is tested against them. `None` in a filter built by hand;
    /// `ext_ok` then reads the lists themselves, as it did before.
    ext_list: Option<ExtList>,
    not_ext_list: Option<ExtList>,
}

/// Two filters are the same when they ask the same, however their lists were made ready.
impl PartialEq for NameFilter {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name && self.exts == other.exts && self.not_exts == other.not_exts
    }
}

/// One extension list made ready for [`NameFilter::ext_ok`]. A simple extension that is ASCII and at most seven
/// bytes (every one a `kind:` word asks for) is packed into a `u64` key, its length in the top byte and its bytes
/// below, and the keys are sorted: finding one is a binary search over integers in one vec, where a binary search
/// over the strings themselves, each in its own allocation, measured slower than the old scan. A longer or
/// non-ASCII simple extension stays a string, sorted with its kind for a binary search by string. An extension of
/// two parts (`tar.gz`) keeps the count of its dots, so it is not recounted for every name.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct ExtList {
    packed: Vec<u64>,
    other: Vec<String>,
    compound: Vec<(String, usize)>,
}

/// The key of a simple extension of at most seven ASCII bytes, lower case.
fn pack(bytes: &[u8]) -> u64 {
    debug_assert!(bytes.len() <= 7);
    let mut key = (bytes.len() as u64) << 56;
    for (i, &b) in bytes.iter().enumerate() {
        key |= (b as u64) << (8 * i);
    }
    key
}

impl ExtList {
    fn of(list: &[String]) -> Self {
        let (mut packed, mut other, mut compound) = (Vec::new(), Vec::new(), Vec::new());
        for e in list {
            let dots = e.bytes().filter(|&b| b == b'.').count();
            if dots > 0 {
                compound.push((e.clone(), dots));
            } else if e.is_ascii() && e.len() <= 7 {
                packed.push(pack(e.as_bytes()));
            } else {
                other.push(e.clone());
            }
        }
        packed.sort_unstable();
        other.sort_unstable();
        ExtList { packed, other, compound }
    }

    fn len(&self) -> usize {
        self.packed.len() + self.other.len() + self.compound.len()
    }
}

/// Does `text` hold an `ext:` word? (The cheap question, asked before [`parse`] where every name of a folder is tested.)
pub fn has_ext_word(text: &str) -> bool {
    text.split_whitespace().any(|w| ext_list(w).is_some())
}

/// The list of an `ext:` word and whether it leaves them out (`-ext:`); `None` for any other word, and for `ext:` with nothing
/// after it: that is a name being typed.
fn ext_list(word: &str) -> Option<(bool, &str)> {
    let (out, word) = match word.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, word),
    };
    let head = word.get(..4)?;
    let rest = &word[4..];
    (head.eq_ignore_ascii_case("ext:") && !rest.trim_matches(['.', ',', ';', '=']).is_empty()).then_some((out, rest))
}

pub fn parse(text: &str) -> NameFilter {
    let (mut exts, mut not_exts): (Vec<String>, Vec<String>) = (Vec::new(), Vec::new());
    let mut name: Vec<&str> = Vec::new();
    for word in text.split_whitespace() {
        match ext_list(word) {
            Some((out, list)) => {
                let exts = if out { &mut not_exts } else { &mut exts };
                // ("ext:=pdf" too: Windows' own search writes its filters with "=")
                for e in list.trim_start_matches('=').split([',', ';']) {
                    use unicode_normalization::UnicodeNormalization as _;
                    let e: String = e.trim().trim_start_matches(['*', '.']).nfc().flat_map(char::to_lowercase).collect();
                    if !e.is_empty() && !exts.contains(&e) {
                        exts.push(e);
                    }
                }
            }
            None => name.push(word),
        }
    }
    let (ext_list, not_ext_list) = (Some(ExtList::of(&exts)), Some(ExtList::of(&not_exts)));
    NameFilter { name: name.join(" "), exts, not_exts, ext_list, not_ext_list }
}

/// Does `name` end in `.` and `ext` (lower case, with `dots` dots of its own), and is there a name before that?
fn ends_with_ext(name: &str, ext: &str, dots: usize) -> bool {
    use unicode_normalization::UnicodeNormalization as _;
    // Count dots from the end: normalization can change byte lengths, and the stem need not be normalized.
    let Some((at, _)) = name.rmatch_indices('.').nth(dots) else { return false };
    if at == 0 {
        return false;
    }
    let suffix = &name[at + 1..];
    if suffix.is_ascii() {
        suffix.eq_ignore_ascii_case(ext)
    } else {
        suffix.nfc().flat_map(char::to_lowercase).eq(ext.chars())
    }
}

impl NameFilter {
    /// Is the extension of `name` one of those asked for (any, when none was)? A name with no extension, and one that is only an
    /// extension (`.gitignore`), has none.
    /// And not one of those left out.
    pub fn ext_ok(&self, name: &str) -> bool {
        if self.exts.is_empty() && self.not_exts.is_empty() {
            return true;
        }
        let ext = match name.rsplit_once('.') {
            Some((stem, ext)) if !stem.is_empty() => ext,
            // no extension: not one asked for, and not one left out
            _ => return self.exts.is_empty(),
        };
        let lower = (!ext.is_ascii()).then(|| {
            use unicode_normalization::UnicodeNormalization as _;
            ext.nfc().flat_map(char::to_lowercase).collect::<String>()
        });
        !self.one_of(&self.not_exts, self.not_ext_list.as_ref(), name, ext, &lower)
            && (self.exts.is_empty() || self.one_of(&self.exts, self.ext_list.as_ref(), name, ext, &lower))
    }

    /// Is the extension of `name` (its last part, `ext`, and that part lower case and normalized when it is not
    /// ASCII, in `lower`) one of `list`? `cached` is `list` as [`parse`] made it ready; without it, or when the
    /// list has been changed since, the list itself is read.
    fn one_of(&self, list: &[String], cached: Option<&ExtList>, name: &str, ext: &str, lower: &Option<String>) -> bool {
        let Some(cached) = cached.filter(|c| c.len() == list.len()) else {
            return list.iter().any(|e| match lower {
                // ("tar.gz": the end of the name, with something before it)
                _ if e.contains('.') => ends_with_ext(name, e, e.bytes().filter(|&b| b == b'.').count()),
                None => e.eq_ignore_ascii_case(ext),
                Some(l) => e == l,
            });
        };
        // The extension asked about, lower case, with nothing made for it: packed into a key when only a packed
        // entry can be it, lowercased into a stack buffer when only a string entry can. A non-ASCII extension
        // lowercases to `lower`; only when that comes out ASCII and short, as the Kelvin sign does, can it be a
        // packed entry. (An ASCII extension, nearly every one: this runs for every name in the list.)
        let simple = match lower {
            None if ext.len() <= 7 => {
                let mut buf = [0u8; 7];
                for (b, c) in buf.iter_mut().zip(ext.bytes()) {
                    *b = c.to_ascii_lowercase();
                }
                cached.packed.binary_search(&pack(&buf[..ext.len()])).is_ok()
            }
            None if ext.len() <= 32 => {
                let mut buf = [0u8; 32];
                for (b, c) in buf.iter_mut().zip(ext.bytes()) {
                    *b = c.to_ascii_lowercase();
                }
                // (ASCII lowercased is ASCII)
                let cand = std::str::from_utf8(&buf[..ext.len()]).unwrap_or_default();
                cached.other.binary_search_by(|e| e.as_str().cmp(cand)).is_ok()
            }
            None => cached.other.iter().any(|e| e.eq_ignore_ascii_case(ext)),
            Some(l) if l.is_ascii() && l.len() <= 7 => cached.packed.binary_search(&pack(l.as_bytes())).is_ok(),
            Some(l) => cached.other.binary_search_by(|e| e.as_str().cmp(l)).is_ok(),
        };
        simple || cached.compound.iter().any(|(e, dots)| ends_with_ext(name, e, *dots))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ext_words_are_taken_out_of_the_text() {
        assert_eq!(parse("rapor ext:pdf"), NameFilter { name: "rapor".into(), exts: vec!["pdf".into()], not_exts: vec![], ..Default::default() });
        assert_eq!(parse("ext:.JPG,png;*.gif  yaz tatili"), NameFilter { name: "yaz tatili".into(), exts: vec!["jpg".into(), "png".into(), "gif".into()], not_exts: vec![], ..Default::default() });
        assert_eq!(parse("EXT:=mp4 ext:mov ext:mp4").exts, ["mp4", "mov"], "several words add up, each extension once");
        // nothing to take out
        assert_eq!(parse("  my text.txt "), NameFilter { name: "my text.txt".into(), exts: vec![], not_exts: vec![], ..Default::default() });
        assert_eq!(parse("ext:"), NameFilter { name: "ext:".into(), exts: vec![], not_exts: vec![], ..Default::default() }, "still being typed: a name");
        assert_eq!(parse("next:pdf").exts, Vec::<String>::new());
        assert!(has_ext_word("a ext:pdf") && !has_ext_word("a.ext b") && !has_ext_word("ext:") && !has_ext_word("ext:."));
    }

    #[test]
    fn the_extension_of_a_name_is_compared_without_case() {
        let f = parse("ext:pdf,jpeg");
        assert!(f.ext_ok("Rapor.PDF") && f.ext_ok("a.b.Jpeg"));
        assert!(!f.ext_ok("rapor.pdf.txt") && !f.ext_ok("pdf") && !f.ext_ok(".pdf") && !f.ext_ok("rapor.pd"));
        assert!(parse("rapor").ext_ok("anything"), "no extension asked for: any");
        let tr = parse("ext:İŞ");
        assert!(tr.ext_ok("a.i̇ş"));
    }

    /// An extension of two parts was compared with the last part alone, so it found nothing.
    #[test]
    fn an_extension_of_two_parts_is_found() {
        let f = parse("ext:tar.gz,zip");
        assert!(f.ext_ok("backup.tar.gz") && f.ext_ok("Backup.TAR.GZ") && f.ext_ok("a.zip"));
        assert!(!f.ext_ok("notes.gz") && !f.ext_ok("mytar.gz") && !f.ext_ok(".tar.gz") && !f.ext_ok("a.tar"));
        let without = parse("-ext:min.js");
        assert!(!without.ext_ok("app.min.js") && without.ext_ok("app.js"));
    }

    #[test]
    fn compound_extensions_ignore_the_stem_and_normalize_the_whole_suffix() {
        let f = parse("ext:tar.gz,café.İ.gz -ext:old.tar.gz");
        assert!(f.ext_ok("문서.TAR.GZ") && f.ext_ok("a.CAFE\u{301}.i\u{307}.GZ"));
        assert!(!f.ext_ok("문서.OLD.tar.gz") && !f.ext_ok(".café.İ.gz"));
        assert!(!f.ext_ok("a.xcafé.İ.gz") && !f.ext_ok("İ.gz"));
    }

    /// Issue 1068: `-ext:lnk` shows the Desktop without its shortcuts.
    #[test]
    fn a_minus_ext_word_leaves_those_extensions_out() {
        let f = parse("-ext:lnk,url");
        assert_eq!(f, NameFilter { name: String::new(), exts: vec![], not_exts: vec!["lnk".into(), "url".into()], ..Default::default() });
        assert!(has_ext_word("-ext:lnk") && !has_ext_word("-ext:") && !has_ext_word("-lnk"));
        assert!(!f.ext_ok("Chrome.LNK") && !f.ext_ok("site.url"));
        assert!(f.ext_ok("rapor.pdf") && f.ext_ok("README") && f.ext_ok(".lnk"), "anything else stays, a name with no extension too");
        // with a list asked for and a name part
        let g = parse("rapor ext:pdf,docx -ext:docx");
        assert_eq!(g.name, "rapor");
        assert!(g.ext_ok("a.pdf") && !g.ext_ok("a.docx") && !g.ext_ok("a.txt"));
    }

    /// The lists are made ready by `parse` (packed keys, sorted strings, compound parts apart); a filter built by
    /// hand, and one whose list was changed after parsing, are read as they stand.
    #[test]
    fn every_kind_of_extension_is_found_the_same_way() {
        let f = parse("ext:jpg,verylongextension,İŞ,tar.gz -ext:old.tar.gz");
        assert!(f.ext_ok("a.JPG") && f.ext_ok("a.VeryLongExtension") && f.ext_ok("a.i̇ş") && f.ext_ok("a.tar.gz"));
        assert!(!f.ext_ok("a.png") && !f.ext_ok("a.verylongextensio") && !f.ext_ok("a.old.tar.gz") && !f.ext_ok("a."));
        assert!(parse("ext:k").ext_ok("a.\u{212a}"), "the Kelvin sign lowercases to k");
        let by_hand = NameFilter { exts: vec!["JPG".into(), "tar.gz".into()], ..Default::default() };
        assert!(by_hand.ext_ok("a.jpg") && by_hand.ext_ok("a.tar.gz") && !by_hand.ext_ok("a.png"));
        let mut changed = parse("ext:jpg");
        changed.exts.push("png".into());
        assert!(changed.ext_ok("a.png") && changed.ext_ok("a.jpg"));
    }
}
