//! Extraction preflight for names that collide on the destination (issue 5103).
//!
//! A ZIP or RAR made on Linux or macOS can hold two files whose names differ only by case
//! (`icons/appimage.ico` and `icons/Appimage.ico`). Windows compares those names without case, so
//! extracting both into one folder gives the second entry a numbered name unless the user chose a
//! policy. Nothing here touches the disk: `plan` groups the listed members and `CollisionFilter`
//! leaves out the entries a chosen policy does not extract.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::{ArchiveEntry, sanitize};

/// One member taking part in a name collision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConflictEntry {
    /// The member name as the archive stores it.
    pub path: String,
    /// The relative path it would be written under, `/`-separated.
    pub dest: String,
    pub size: u64,
    pub is_dir: bool,
    pub modified_ms: i64,
    /// Exact relative path for the filter (separators of the current platform).
    rel: PathBuf,
    /// Position in the archive's listing; the first or last entry of a collision is chosen by it.
    order: usize,
}

impl ConflictEntry {
    fn key(&self) -> MemberKey {
        (self.dest.clone(), self.is_dir)
    }
}

/// The members that share one folded name, in archive order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaseConflict {
    /// The folded, `/`-separated name the destination compares by.
    pub name: String,
    pub entries: Vec<ConflictEntry>,
}

/// What the user chose for every collision in the archive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CollisionChoice {
    /// Extract all of them; a later duplicate gets a number, as extraction did before. When a file
    /// meets a folder at the same name, the folder keeps the bare name and the file gets the number.
    #[default]
    KeepBoth,
    /// Extract only the first entry of each collision.
    KeepFirst,
    /// Extract only the last entry of each collision.
    KeepLast,
}

type MemberKey = (String, bool);

/// Groups `entries` whose destination paths collide.
///
/// `case_insensitive` is the target file system's rule (Windows here). Even on a case-sensitive
/// file system exact duplicate member names collide; differing case alone does not. Symbolic links
/// are left to extraction's link handling. Directories that only differ by case merge and are not
/// reported; a file against a directory (explicit or needed by a child entry) is a collision.
pub fn plan(entries: &[ArchiveEntry], case_insensitive: bool) -> Vec<CaseConflict> {
    let ordered: Vec<(usize, &ArchiveEntry)> = entries.iter().enumerate().collect();
    plan_ordered(&ordered, case_insensitive)
}

/// [`plan`] with each member's position in the archive's full listing. Extraction passes the
/// original index so `KeepFirst` / `KeepLast` can leave out identical-name duplicates by archive
/// order, however parallel decoder workers schedule them.
pub(crate) fn plan_ordered(entries: &[(usize, &ArchiveEntry)], case_insensitive: bool) -> Vec<CaseConflict> {
    // Count destinations first. Most archives have no clash, so a ConflictEntry, with its cloned
    // member name, destination and relative path, is built only for a member of a real collision.
    struct Count {
        n: u32,
        first: usize,
        seq: u32,
        file: bool,
        dir: bool,
    }
    let mut counts: HashMap<String, Count> = HashMap::with_capacity(entries.len());
    let mut next_seq = 0u32;
    // Members after the first at one destination, in listing order: (position, destination number)
    let mut repeats: Vec<(usize, u32)> = Vec::new();
    // Folded ancestor -> the earliest child that needs it as a folder, as (archive order, position,
    // ancestor length in that child's destination). The folder itself is rebuilt from that child,
    // and only if a file actually meets it.
    let mut implicit_dir: HashMap<String, (usize, usize, usize)> = HashMap::new();
    // Ancestors already recorded, as spelled: a folder shared by many members is folded once.
    let mut seen_ancestors: HashSet<String> = HashSet::new();

    for (pos, &(ix, e)) in entries.iter().enumerate() {
        if e.is_link {
            continue;
        }
        let Some((dest, _rel)) = destination(e) else { continue };
        // every strict ancestor of a member is a directory the extraction needs
        for (slash, _) in dest.match_indices('/') {
            let anc = &dest[..slash];
            if seen_ancestors.contains(anc) {
                continue;
            }
            seen_ancestors.insert(anc.to_owned());
            implicit_dir.entry(fold(anc, case_insensitive)).or_insert((ix, pos, slash));
        }
        let key = fold_owned(dest, case_insensitive);
        match counts.entry(key) {
            Entry::Occupied(mut slot) => {
                let count = slot.get_mut();
                count.n += 1;
                count.file |= !e.is_dir;
                count.dir |= e.is_dir;
                repeats.push((pos, count.seq));
            }
            Entry::Vacant(slot) => {
                slot.insert(Count { n: 1, first: pos, seq: next_seq, file: !e.is_dir, dir: e.is_dir });
                next_seq += 1;
            }
        }
    }

    // A destination clashes when a file shares it with another member, or with a folder a child
    // needs. Folders alone merge, and one member alone is no collision.
    struct Bucket {
        seq: u32,
        key: String,
        dir: bool,
        positions: Vec<usize>,
    }
    let mut buckets: Vec<Bucket> = Vec::new();
    for (key, count) in counts {
        if count.file && (count.n > 1 || implicit_dir.contains_key(&key)) {
            buckets.push(Bucket { seq: count.seq, key, dir: count.dir, positions: vec![count.first] });
        }
    }
    if buckets.is_empty() {
        return Vec::new();
    }
    // the order destinations were first listed in, as the groups were built before
    buckets.sort_by_key(|b| b.seq);
    let at: HashMap<u32, usize> = buckets.iter().enumerate().map(|(i, b)| (b.seq, i)).collect();
    for (pos, seq) in repeats {
        if let Some(&i) = at.get(&seq) {
            buckets[i].positions.push(pos);
        }
    }

    let mut out = Vec::with_capacity(buckets.len());
    for bucket in buckets {
        let mut members: Vec<ConflictEntry> = bucket.positions.iter().filter_map(|&pos| member(entries[pos])).collect();
        if !bucket.dir
            && let Some(&(order, pos, len)) = implicit_dir.get(&bucket.key)
            && let Some((dest, _rel)) = destination(entries[pos].1)
        {
            let anc = &dest[..len];
            members.push(ConflictEntry {
                path: format!("{anc}/"),
                dest: anc.to_owned(),
                size: 0,
                is_dir: true,
                modified_ms: 0,
                rel: anc.split('/').collect(),
                order,
            });
        }
        members.sort_by_key(|m| m.order);
        out.push(CaseConflict { name: bucket.key, entries: members });
    }
    // archive-like order: the first member listed decides where a group appears
    out.sort_by_key(|c| c.entries.iter().map(|e| e.order).min().unwrap_or(usize::MAX));
    out
}

/// Where a member is written, `/`-separated, with its relative path. `None` for a name extraction
/// refuses or the archive root.
fn destination(e: &ArchiveEntry) -> Option<(String, PathBuf)> {
    let Ok(Some(rel)) = sanitize(&e.path) else { return None };
    let mut dest = String::with_capacity(rel.as_os_str().len());
    for (i, comp) in rel.components().enumerate() {
        if i > 0 {
            dest.push('/');
        }
        dest.push_str(&comp.as_os_str().to_string_lossy());
    }
    if dest.is_empty() {
        return None;
    }
    Some((dest, rel))
}

fn member((order, e): (usize, &ArchiveEntry)) -> Option<ConflictEntry> {
    let (dest, rel) = destination(e)?;
    Some(ConflictEntry { path: e.path.clone(), dest, size: e.size, is_dir: e.is_dir, modified_ms: e.modified_ms, rel, order })
}

/// The name the destination compares by. A plain lower-case ASCII name is already that name, so it
/// is not folded into a second string.
fn fold(name: &str, case_insensitive: bool) -> String {
    if case_insensitive && !name.bytes().all(|b| b.is_ascii() && !b.is_ascii_uppercase()) {
        name.to_lowercase()
    } else {
        name.to_owned()
    }
}

fn fold_owned(name: String, case_insensitive: bool) -> String {
    if case_insensitive && !name.bytes().all(|b| b.is_ascii() && !b.is_ascii_uppercase()) {
        name.to_lowercase()
    } else {
        name
    }
}

/// The entries extraction leaves out for `choice`.
///
/// Kept apart from the public options so existing callers (including the macOS crate) keep the
/// same `Options` shape and behavior. Cheap to clone; the choice is fixed when the filter is
/// built, so the extraction workers never race over which duplicate "arrived first".
#[derive(Debug, Clone, Default)]
pub(crate) struct CollisionFilter {
    /// Exact `(relative path, is directory)` entries to leave out entirely.
    skip: Arc<HashSet<MemberKey>>,
    /// Directory keys (folded on case-insensitive destinations, exact spelling on case-sensitive
    /// ones) that lost to a file: every child below them is left out too.
    skip_dirs: Arc<HashSet<String>>,
    /// Archive positions left out among identical `(path, is directory)` duplicates; the kept
    /// position is the first or last by archive order, never by worker arrival.
    skip_orders: Arc<HashSet<usize>>,
    /// The destination's case rule, the same one `plan` used to build `skip_dirs`.
    case_insensitive: bool,
    /// Files that meet a folder at the same name under KeepBoth: the folder keeps the bare name,
    /// so extraction gives each such file a numbered name instead of colliding with the folder.
    rename_files: Arc<HashSet<MemberKey>>,
}

impl CollisionFilter {
    pub(crate) fn for_choice(conflicts: &[CaseConflict], choice: CollisionChoice, case_insensitive: bool) -> Self {
        if choice == CollisionChoice::KeepBoth {
            let mut rename_files = HashSet::new();
            for c in conflicts {
                if c.entries.iter().any(|e| e.is_dir) {
                    for e in c.entries.iter().filter(|e| !e.is_dir) {
                        rename_files.insert(e.key());
                    }
                }
            }
            return Self { case_insensitive, rename_files: Arc::new(rename_files), ..Self::default() };
        }
        let mut skip = HashSet::new();
        let mut skip_dirs = HashSet::new();
        let mut skip_orders = HashSet::new();
        for c in conflicts {
            let entries = &c.entries;
            let Some(winner) = (match choice {
                CollisionChoice::KeepFirst => entries.first(),
                CollisionChoice::KeepLast => entries.last(),
                CollisionChoice::KeepBoth => None,
            }) else {
                continue;
            };
            if winner.is_dir {
                // Folders merge. A file that has the folder's name leaves; the folders stay.
                for e in entries.iter().filter(|e| !e.is_dir) {
                    skip.insert(e.key());
                }
                continue;
            }
            let winner_key = winner.key();
            for e in entries {
                if e.is_dir {
                    skip.insert(e.key());
                    // Folded: a child may spell the folder with another case.
                    skip_dirs.insert(c.name.clone());
                } else if e.key() == winner_key {
                    // Identical names: keep exactly the chosen archive position. Different
                    // spellings are handled by `skip` above and need no arrival state.
                    if e.order != winner.order {
                        skip_orders.insert(e.order);
                    }
                } else {
                    skip.insert(e.key());
                }
            }
        }
        Self {
            skip: Arc::new(skip),
            skip_dirs: Arc::new(skip_dirs),
            skip_orders: Arc::new(skip_orders),
            case_insensitive,
            rename_files: Arc::new(HashSet::new()),
        }
    }

    /// Whether a file at `rel` meets a folder at its name and so takes a numbered name under
    /// KeepBoth (the folder keeps the bare name, as it did before issue 5103).
    pub(crate) fn file_yields_name(&self, rel: &Path) -> bool {
        if self.rename_files.is_empty() {
            return false;
        }
        self.rename_files.contains(&member_key(rel, false))
    }

    /// Whether extraction writes the member at `rel` (`is_dir` for a directory entry).
    /// `order` is its position in the archive listing (needed for identical-name duplicates);
    /// formats that are not preflighted pass `None` and only use the name-based sets.
    pub(crate) fn admits(&self, rel: &Path, is_dir: bool, order: Option<usize>) -> bool {
        // The common extraction skips nothing, so no member needs a key built for it.
        if self.skip.is_empty() && self.skip_dirs.is_empty() && self.skip_orders.is_empty() {
            return true;
        }
        if order.is_some_and(|o| self.skip_orders.contains(&o)) {
            return false;
        }
        if !self.skip_dirs.is_empty() {
            // strict ancestors only; the entry's own key is checked below
            let mut parts = rel.components().peekable();
            let mut anc = String::with_capacity(rel.as_os_str().len());
            while let Some(part) = parts.next() {
                if parts.peek().is_none() {
                    break;
                }
                if !anc.is_empty() {
                    anc.push('/');
                }
                let name = part.as_os_str().to_string_lossy();
                // `skip_dirs` holds the same keys `plan` made: folded on a case-insensitive
                // destination, exact spelling on a case-sensitive one (issue 5103). Folding
                // each folder once as it is added gives the same key as folding the whole
                // ancestor path again at every level.
                if self.case_insensitive && name.is_ascii() {
                    anc.extend(name.bytes().map(|b| b.to_ascii_lowercase() as char));
                } else if self.case_insensitive {
                    anc.push_str(&name.to_lowercase());
                } else {
                    anc.push_str(&name);
                }
                if self.skip_dirs.contains(anc.as_str()) {
                    return false;
                }
            }
        }
        self.skip.is_empty() || !self.skip.contains(&member_key(rel, is_dir))
    }
}

fn member_key(rel: &Path, is_dir: bool) -> MemberKey {
    let mut key = String::with_capacity(rel.as_os_str().len());
    for part in rel.components() {
        if !key.is_empty() {
            key.push('/');
        }
        key.push_str(&part.as_os_str().to_string_lossy());
    }
    (key, is_dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ent(path: &str, is_dir: bool) -> ArchiveEntry {
        ArchiveEntry { path: path.into(), size: if is_dir { 0 } else { 4 }, packed: 0, is_dir, modified_ms: 0, encrypted: false, is_link: false }
    }

    fn paths(c: &CaseConflict) -> Vec<&str> {
        c.entries.iter().map(|e| e.path.as_str()).collect()
    }

    fn admits(f: &CollisionFilter, p: &str, dir: bool) -> bool {
        f.admits(Path::new(p), dir, None)
    }

    fn admits_at(f: &CollisionFilter, order: usize, p: &str, dir: bool) -> bool {
        f.admits(Path::new(p), dir, Some(order))
    }

    #[test]
    fn case_only_files_collide_and_each_choice_leaves_the_chosen_one() {
        let entries = [ent("icons/appimage.ico", false), ent("icons/Appimage.ico", false)];
        let plan = plan(&entries, true);
        assert_eq!(plan.len(), 1);
        assert_eq!(paths(&plan[0]), ["icons/appimage.ico", "icons/Appimage.ico"]);
        assert_eq!(plan[0].name, "icons/appimage.ico");

        let both = CollisionFilter::for_choice(&plan, CollisionChoice::KeepBoth, true);
        assert!(admits(&both, "icons/appimage.ico", false) && admits(&both, "icons/Appimage.ico", false));

        let first = CollisionFilter::for_choice(&plan, CollisionChoice::KeepFirst, true);
        assert!(admits(&first, "icons/appimage.ico", false));
        assert!(!admits(&first, "icons/Appimage.ico", false));

        let last = CollisionFilter::for_choice(&plan, CollisionChoice::KeepLast, true);
        assert!(!admits(&last, "icons/appimage.ico", false));
        assert!(admits(&last, "icons/Appimage.ico", false));
    }

    #[test]
    fn separators_trailing_characters_and_unicode_case_fold_like_extraction() {
        let entries = [
            ent(r"icons\appimage.ico", false),
            ent("icons/Appimage.ico", false),
            ent("rapor.", false),
            ent("RAPOR_", false),
            ent("Café/CAFÉ.TXT", false),
            ent("café/café.txt", false),
        ];
        let plan = plan(&entries, true);
        let names: Vec<Vec<&str>> = plan.iter().map(paths).collect();
        assert!(names.contains(&vec!["Café/CAFÉ.TXT", "café/café.txt"]), "{names:?}");
        // (a backslash parts folders on every system: archives made on Windows are written that way)
        assert!(names.contains(&vec![r"icons\appimage.ico", "icons/Appimage.ico"]), "{names:?}");
        // (only Windows drops a dot at the end of a name)
        #[cfg(windows)]
        assert!(names.contains(&vec!["rapor.", "RAPOR_"]), "{names:?}");
        assert_eq!(plan.len(), if cfg!(windows) { 3 } else { 2 });
    }

    #[test]
    fn a_file_against_a_folder_or_its_child_is_a_collision() {
        let entries = [
            ent("icons/Appimage.ico", false),
            ent("icons/Appimage.ico/", true),
            ent("icons/Appimage.ico/x.txt", false),
        ];
        let plan = plan(&entries, true);
        let group = plan.iter().find(|c| c.name == "icons/appimage.ico").expect("file and folder collide");
        assert_eq!(paths(group), ["icons/Appimage.ico", "icons/Appimage.ico/"]);

        let first = CollisionFilter::for_choice(&plan, CollisionChoice::KeepFirst, true);
        assert!(admits(&first, "icons/Appimage.ico", false));
        assert!(!admits(&first, "icons/Appimage.ico", true));
        assert!(!admits(&first, "icons/Appimage.ico/x.txt", false), "children cannot live under the kept file");

        let last = CollisionFilter::for_choice(&plan, CollisionChoice::KeepLast, true);
        assert!(!admits(&last, "icons/Appimage.ico", false));
        assert!(admits(&last, "icons/Appimage.ico", true));
        assert!(admits(&last, "icons/Appimage.ico/x.txt", false));
    }

    #[test]
    fn an_implicit_folder_from_a_child_collides_with_a_file_of_that_name() {
        // ZIPs often omit folder entries: foo/bar.txt needs foo to be a folder
        let entries = [ent("foo", false), ent("foo/bar.txt", false)];
        let conflicts = plan(&entries, true);
        assert_eq!(conflicts.len(), 1);
        assert_eq!(paths(&conflicts[0]), ["foo", "foo/"]);
        let first = CollisionFilter::for_choice(&conflicts, CollisionChoice::KeepFirst, true);
        assert!(admits(&first, "foo", false));
        assert!(!admits(&first, "foo/bar.txt", false));
        let last = CollisionFilter::for_choice(&conflicts, CollisionChoice::KeepLast, true);
        assert!(!admits(&last, "foo", false));
        assert!(admits(&last, "foo/bar.txt", false));
        // differing case on the child still lies under the kept folder, or below the dropped one
        let mixed = [ent("FOO", false), ent("foo/bar.txt", false)];
        let mixed_plan = plan(&mixed, true);
        let keep_file = CollisionFilter::for_choice(&mixed_plan, CollisionChoice::KeepFirst, true);
        assert!(admits(&keep_file, "FOO", false));
        assert!(!admits(&keep_file, "foo/bar.txt", false));
        let keep_dir = CollisionFilter::for_choice(&mixed_plan, CollisionChoice::KeepLast, true);
        assert!(!admits(&keep_dir, "FOO", false));
        assert!(admits(&keep_dir, "foo/bar.txt", false));
    }

    #[test]
    fn exact_duplicates_collide_and_one_copy_stays_when_one_is_chosen() {
        let entries = [ent("same.txt", false), ent("same.txt", false), ent("a.txt", false)];
        let plan = plan(&entries, true);
        assert_eq!(plan.len(), 1);
        assert_eq!(paths(&plan[0]), ["same.txt", "same.txt"]);

        let both = CollisionFilter::for_choice(&plan, CollisionChoice::KeepBoth, true);
        assert!(admits(&both, "same.txt", false) && admits(&both, "same.txt", false));
        assert!(admits(&both, "a.txt", false));

        let first = CollisionFilter::for_choice(&plan, CollisionChoice::KeepFirst, true);
        assert!(admits_at(&first, 0, "same.txt", false));
        assert!(!admits_at(&first, 1, "same.txt", false));
        assert!(admits(&first, "a.txt", false));

        let last = CollisionFilter::for_choice(&plan, CollisionChoice::KeepLast, true);
        // Arrival order must not matter: the filter decides by archive order before extraction.
        assert!(!admits_at(&last, 0, "same.txt", false));
        assert!(admits_at(&last, 1, "same.txt", false));
        assert!(admits(&last, "a.txt", false));
    }

    #[test]
    fn identical_duplicates_choose_first_or_last_by_archive_order_not_arrival() {
        let entries = [ent("same.txt", false), ent("same.txt", false), ent("same.txt", false), ent("other.txt", false)];
        let conflicts = plan(&entries, true);
        assert_eq!(conflicts[0].entries.iter().map(|e| e.order).collect::<Vec<_>>(), [0, 1, 2]);

        let first = CollisionFilter::for_choice(&conflicts, CollisionChoice::KeepFirst, true);
        for order in [2, 0, 1] {
            assert_eq!(admits_at(&first, order, "same.txt", false), order == 0, "arrival {order}");
        }
        assert!(admits_at(&first, 3, "other.txt", false));

        let last = CollisionFilter::for_choice(&conflicts, CollisionChoice::KeepLast, true);
        for order in [0, 2, 1] {
            assert_eq!(admits_at(&last, order, "same.txt", false), order == 2, "arrival {order}");
        }
        assert!(admits_at(&last, 3, "other.txt", false));

        // Collisions share a folded name; each keeps its own archive position.
        let mixed = [ent("Same.txt", false), ent("same.txt", false), ent("SAME.TXT", false)];
        let plan = plan(&mixed, true);
        let first = CollisionFilter::for_choice(&plan, CollisionChoice::KeepFirst, true);
        assert_eq!([0, 1, 2].map(|order| admits_at(&first, order, &mixed[order].path, false)), [true, false, false]);
        let last = CollisionFilter::for_choice(&plan, CollisionChoice::KeepLast, true);
        assert_eq!([2, 0, 1].map(|order| admits_at(&last, order, &mixed[order].path, false)), [true, false, false]);
    }

    #[test]
    fn unique_names_and_plain_folders_keep_extracting_everything() {
        let entries = [ent("icons/appimage.ico", false), ent("photos/", true), ent("Photos/", true), ent("photos/a.jpg", false), ent("Photos/b.jpg", false), ent("readme.txt", false)];
        let plan = plan(&entries, true);
        assert!(plan.is_empty(), "{plan:?}");
        for choice in [CollisionChoice::KeepBoth, CollisionChoice::KeepFirst, CollisionChoice::KeepLast] {
            let f = CollisionFilter::for_choice(&plan, choice, true);
            for e in &entries {
                assert!(admits(&f, &e.path, e.is_dir), "{choice:?} {}", e.path);
            }
        }
    }

    #[test]
    fn deep_shared_folders_plan_nothing_until_a_file_meets_one_of_them() {
        let mut entries: Vec<ArchiveEntry> = (0..100).map(|i| ent(&format!("a/b/c/file{i}.txt"), false)).collect();
        entries.push(ent("a/b/", true));
        entries.push(ent("A/B/", true));
        assert!(plan(&entries, true).is_empty(), "shared folders and folders that only differ by case merge");

        // Both files meet a folder the first child needs, so both groups start at that child;
        // the file listed first keeps its group first.
        let entries = [ent("a/b/c/file.txt", false), ent("a/b", false), ent("a", false)];
        let conflicts = plan(&entries, true);
        assert_eq!(conflicts.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["a/b", "a"]);
        assert_eq!(paths(&conflicts[0]), ["a/b/", "a/b"]);
        assert_eq!(paths(&conflicts[1]), ["a/", "a"]);

        // A folder name folds on its own, not as the start of the child's whole path: the last
        // letter of this Greek name folds one way at the end of a name and another way inside one.
        let entries = [ent("ΟΣ", false), ent("ΟΣ/x.txt", false)];
        let conflicts = plan(&entries, true);
        assert_eq!(conflicts.len(), 1, "{conflicts:?}");
        assert_eq!(paths(&conflicts[0]), ["ΟΣ", "ΟΣ/"]);
    }

    #[test]
    fn parallel_rar_decoder_keeps_the_chosen_identical_duplicate_by_archive_order() {
        use crate::rar::fixture::{Item, volume};
        let base = std::env::temp_dir().join(format!("rf-collision-rar-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let path = base.join("dupes.rar");
        let bytes = volume(&[Item::File("same.txt", b"FIRST"), Item::File("same.txt", b"SECOND")], 0, false);
        std::fs::write(&path, bytes).unwrap();
        let entries = crate::list_with(&path, &crate::Options::default()).unwrap();
        assert_eq!(entries.iter().filter(|e| e.path == "same.txt").count(), 2, "{entries:?}");
        let conflicts = plan(&entries, true);
        assert_eq!(conflicts.len(), 1, "{conflicts:?}");
        assert_eq!(conflicts[0].entries.iter().map(|e| e.order).collect::<Vec<_>>(), [0, 1]);

        for (i, (choice, want)) in [
            (CollisionChoice::KeepFirst, &b"FIRST"[..]),
            (CollisionChoice::KeepLast, &b"SECOND"[..]),
        ]
        .into_iter()
        .enumerate()
        {
            let filter = CollisionFilter::for_choice(&conflicts, choice, true);
            let out = base.join(format!("out{i}"));
            let mut progress = |_| {};
            let never = || false;
            crate::extract_with_plan(&path, &out, &crate::Options::default(), &filter, &mut progress, &never).unwrap();
            assert_eq!(std::fs::read(out.join("same.txt")).unwrap(), want, "{choice:?}");
            assert_eq!(std::fs::read_dir(&out).unwrap().count(), 1, "{choice:?}: one copy only");
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_case_sensitive_destination_keeps_case_only_names_but_not_exact_duplicates() {
        let entries = [ent("icons/appimage.ico", false), ent("icons/Appimage.ico", false), ent("same.txt", false), ent("same.txt", false)];
        let plan = plan(&entries, false);
        assert_eq!(plan.len(), 1);
        assert_eq!(plan[0].name, "same.txt");
        let both = CollisionFilter::for_choice(&plan, CollisionChoice::KeepBoth, false);
        for p in ["icons/appimage.ico", "icons/Appimage.ico", "same.txt"] {
            assert!(admits(&both, p, false), "{p}");
        }
    }

    #[test]
    fn a_dropped_folder_filters_children_with_the_destination_case_rule() {
        // Case-sensitive: `skip_dirs` keeps the planner's exact spelling. A mixed-case folder
        // that loses to its file drops its own children, while a differently cased folder stays.
        let entries = [ent("Foo", false), ent("Foo/child.txt", false), ent("foo/other.txt", false)];
        let conflicts = plan(&entries, false);
        assert_eq!(conflicts.len(), 1, "{conflicts:?}");
        assert_eq!(conflicts[0].name, "Foo");
        assert_eq!(paths(&conflicts[0]), ["Foo", "Foo/"]);

        let first = CollisionFilter::for_choice(&conflicts, CollisionChoice::KeepFirst, false);
        assert!(admits_at(&first, 0, "Foo", false));
        assert!(!admits_at(&first, 1, "Foo/child.txt", false), "child must leave with the dropped mixed-case folder");
        assert!(admits_at(&first, 2, "foo/other.txt", false), "a different-case folder is not folded on a case-sensitive host");
        let last = CollisionFilter::for_choice(&conflicts, CollisionChoice::KeepLast, false);
        assert!(!admits_at(&last, 0, "Foo", false));
        assert!(admits_at(&last, 1, "Foo/child.txt", false));
        assert!(admits_at(&last, 2, "foo/other.txt", false));

        // Case-insensitive: both child spellings fold to the same dropped folder.
        let conflicts = plan(&entries, true);
        assert_eq!(conflicts.len(), 1, "{conflicts:?}");
        let first = CollisionFilter::for_choice(&conflicts, CollisionChoice::KeepFirst, true);
        assert!(admits_at(&first, 0, "Foo", false));
        assert!(!admits_at(&first, 1, "Foo/child.txt", false));
        assert!(!admits_at(&first, 2, "foo/other.txt", false));
        let last = CollisionFilter::for_choice(&conflicts, CollisionChoice::KeepLast, true);
        assert!(!admits_at(&last, 0, "Foo", false));
        assert!(admits_at(&last, 1, "Foo/child.txt", false));
        assert!(admits_at(&last, 2, "foo/other.txt", false));
    }

    #[test]
    fn symlink_entries_are_not_part_of_name_collisions() {
        let mut link = ent("icons/Appimage.ico", false);
        link.is_link = true;
        let entries = [ent("icons/appimage.ico", false), link];
        let plan = plan(&entries, true);
        assert!(plan.is_empty(), "{plan:?}");
    }

    #[test]
    fn keep_both_gives_a_file_that_meets_a_folder_the_numbered_name() {
        // Explicit folder whose name folds with the file's.
        let entries = [
            ent("icons/Appimage.ico", false),
            ent("icons/appimage.ico/", true),
            ent("icons/appimage.ico/child.txt", false),
        ];
        let conflicts = plan(&entries, true);
        assert_eq!(conflicts.len(), 1, "{conflicts:?}");
        let both = CollisionFilter::for_choice(&conflicts, CollisionChoice::KeepBoth, true);
        assert!(admits(&both, "icons/Appimage.ico", false));
        assert!(admits(&both, "icons/appimage.ico", true));
        assert!(admits(&both, "icons/appimage.ico/child.txt", false));
        assert!(both.file_yields_name(Path::new("icons/Appimage.ico")));
        assert!(!both.file_yields_name(Path::new("icons/appimage.ico/child.txt")));

        // Implicit folder made by a child: the file also yields the bare name.
        let entries = [ent("Foo", false), ent("foo/bar.txt", false), ent("other.txt", false)];
        let conflicts = plan(&entries, true);
        assert_eq!(conflicts.len(), 1, "{conflicts:?}");
        let both = CollisionFilter::for_choice(&conflicts, CollisionChoice::KeepBoth, true);
        assert!(both.file_yields_name(Path::new("Foo")));
        assert!(!both.file_yields_name(Path::new("foo/bar.txt")));
        assert!(!both.file_yields_name(Path::new("other.txt")));

        // Choosing a side still drops the other; only KeepBoth has to number the file.
        for choice in [CollisionChoice::KeepFirst, CollisionChoice::KeepLast] {
            let filter = CollisionFilter::for_choice(&conflicts, choice, true);
            assert!(!filter.file_yields_name(Path::new("Foo")), "{choice:?}");
        }
    }

    #[test]
    fn a_filter_that_skips_nothing_admits_every_member_and_a_skipped_folder_still_skips_its_files() {
        let empty = CollisionFilter::default();
        for (order, p, dir) in [(0, "photos/a.jpg", false), (1, "photos/", true), (2, "readme.txt", false)] {
            assert!(admits_at(&empty, order, p, dir), "{p}");
        }

        // Identical names skip by archive order alone, with no name or folder sets to consult.
        let entries = [ent("same.txt", false), ent("same.txt", false)];
        let conflicts = plan(&entries, true);
        let first = CollisionFilter::for_choice(&conflicts, CollisionChoice::KeepFirst, true);
        assert!(admits_at(&first, 0, "same.txt", false));
        assert!(!admits_at(&first, 1, "same.txt", false));

        // Every file under the dropped folder leaves, however it spells the folder; the
        // folder beside it keeps its files. The Greek folder pins the folded ancestor key:
        // its last letter folds differently at the end of a name than inside one.
        let entries = [ent("Archive/Dropped", false), ent("Archive/Dropped/a.txt", false), ent("ΟΣ", false), ent("ΟΣ/b.txt", false)];
        let conflicts = plan(&entries, true);
        let keep_files = CollisionFilter::for_choice(&conflicts, CollisionChoice::KeepFirst, true);
        for i in 0..100 {
            assert!(!admits(&keep_files, &format!("archive/DROPPED/deep/file{i}.txt"), false), "file{i}");
            assert!(admits(&keep_files, &format!("archive/kept/file{i}.txt"), false), "file{i}");
        }
        assert!(!admits(&keep_files, "ΟΣ/deep/b.txt", false));
        assert!(admits(&keep_files, "ΟΣΑ/b.txt", false));
    }
}
