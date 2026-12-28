//! Undo (Ctrl+Z) and redo (Ctrl+Y) for operations done in rustyfiles. The shell's own undo
//! stack is not scriptable, so we record what each operation did and run the inverse.

use crate::t;
use crate::status_center::DeleteHistory;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use gpui::*;
use parking_lot::Mutex;
use rf_win::fileops::{Names, Transfer};

#[derive(Debug, Clone)]
pub enum UndoOp {
    Renamed { from: PathBuf, to: PathBuf },
    /// Several items of `dir` renamed by one command, as (old, new) names. One record: undone one by one, a new name could still be
    /// taken by the next item, and a large batch pushed everything else off the stack (issue 5265).
    RenamedAll { dir: PathBuf, pairs: Vec<(String, String)> },
    Created { path: PathBuf },
    /// Several items made by one command (the shortcuts of "Paste shortcut" or "Create shortcut"): one Ctrl+Z takes them all away.
    CreatedAll { paths: Vec<PathBuf> },
    /// (source, result) pairs reported by the shell.
    Transferred { kind: Transfer, pairs: Vec<(PathBuf, PathBuf)> },
    /// (original path, path inside the Recycle Bin)
    Recycled { pairs: Vec<(PathBuf, PathBuf)> },
    /// "Flatten folder" on `dir`.
    Flattened { dir: PathBuf, rec: crate::ops::Flattened },
    /// One run of the folder organizer (all its moves, renames and recycled files).
    Organized { rec: crate::organizer::Record },
}

static HISTORY: Mutex<History> = Mutex::new(History { undo: Vec::new(), redo: Vec::new(), pending: None, begun: Drives(None), asking: false, changes: 0 });
const MAX: usize = 50;

/// An operation as it stands in the history.
#[derive(Clone)]
struct Entry {
    op: UndoOp,
    drives: Drives,
}

impl From<UndoOp> for Entry {
    fn from(op: UndoOp) -> Self {
        Entry { op, drives: Drives(None) }
    }
}

#[derive(Default)]
struct History {
    undo: Vec<Entry>,
    redo: Vec<Entry>,
    pending: Option<Replay>,
    /// The drives of the operation `pending` is about.
    begun: Drives,
    /// The drives of the next operation are being asked ([`replay`]); no other Undo or Redo begins meanwhile.
    asking: bool,
    /// Counts what was recorded or taken off, so that [`replay`] sees that the history is another one than when it asked.
    changes: usize,
}

#[derive(Clone, Copy)]
enum Replay {
    Undo,
    Redo,
    Superseded,
}

impl History {
    fn push_undo(&mut self, entry: Entry) {
        self.undo.push(entry);
        if self.undo.len() > MAX {
            self.undo.remove(0);
        }
    }

    fn push(&mut self, entry: impl Into<Entry>) {
        self.changes += 1;
        self.redo.clear();
        // An undo finishing later must not bring back redo after a new edit.
        if matches!(self.pending, Some(Replay::Undo)) {
            self.pending = Some(Replay::Superseded);
        }
        self.push_undo(entry.into());
    }

    fn begin(&mut self, action: Replay) -> Option<UndoOp> {
        if self.pending.is_some() {
            return None;
        }
        let entry = match action {
            Replay::Undo => self.undo.pop()?,
            Replay::Redo => self.redo.pop()?,
            Replay::Superseded => return None,
        };
        if matches!(entry.op, UndoOp::Recycled { .. } | UndoOp::Renamed { .. } | UndoOp::RenamedAll { .. } | UndoOp::Flattened { .. }) {
            self.pending = Some(action);
            self.begun = entry.drives;
        } else if matches!(action, Replay::Redo) {
            self.push_undo(entry.clone());
        } else if !matches!(entry.op, UndoOp::Created { .. } | UndoOp::CreatedAll { .. }) {
            self.redo.push(entry.clone());
        }
        Some(entry.op)
    }

    /// The operation an Undo or a Redo would begin now, with the drives it needs. It stays where it is.
    fn next(&self, action: Replay) -> Option<(&UndoOp, Vec<Drive>)> {
        if self.pending.is_some() || self.asking {
            return None;
        }
        let entry = match action {
            Replay::Undo => self.undo.last()?,
            Replay::Redo => self.redo.last()?,
            Replay::Superseded => return None,
        };
        Some((&entry.op, entry.drives.needed(&entry.op, action)))
    }

    fn finish(&mut self, pairs: Vec<(PathBuf, PathBuf)>) {
        self.publish((!pairs.is_empty()).then_some(UndoOp::Recycled { pairs }));
    }

    fn publish(&mut self, op: Option<UndoOp>) {
        let action = self.pending.take();
        let drives = std::mem::take(&mut self.begun);
        let Some(mut op) = op else { return };
        match action {
            Some(Replay::Undo) => {
                // Renames report the direction they ran. Redo needs the opposite direction,
                // and only for the names Undo really restored (issue 5265).
                match &mut op {
                    UndoOp::Renamed { from, to } => std::mem::swap(from, to),
                    UndoOp::RenamedAll { pairs, .. } => {
                        for (from, to) in pairs {
                            std::mem::swap(from, to);
                        }
                    }
                    _ => {}
                }
                self.redo.push(Entry { op, drives });
            }
            Some(Replay::Redo) => self.push_undo(Entry { op, drives }),
            _ => {}
        }
    }
}

/// The drives an operation's items were on, as they were then. `None` inside: nothing to ask about.
///
/// WHY: Undo and Redo go by paths alone, and another memory stick gets the letter of the one before it. Undo of a copy then deleted
/// the files of the same names on that stick, and Undo of a move put the files on it. With no stick at all the record was spent on an
/// Undo that could do nothing, and the next Ctrl+Z, with the stick back, undid what had been done before it.
#[derive(Clone, Default)]
struct Drives(Option<Arc<OnceLock<Vec<Drive>>>>);

#[derive(Debug, Clone)]
struct Drive {
    root: PathBuf,
    /// What the operation made is here. (Undo of a copy needs only this drive: the one it was copied from may be gone.)
    made: bool,
    label: String,
    /// 0: unknown, or a network drive, whose server may give it another number.
    serial: u32,
}

/// How long the drives may take to answer. A dead share can keep a call waiting for minutes.
const ANSWER: Duration = Duration::from_secs(10);

/// `E:\` or `\\server\share\`. None for what is on no drive: a phone, a server, a cloud.
fn drive_of(p: &Path) -> Option<PathBuf> {
    use std::path::{Component, Prefix};
    let Some(Component::Prefix(prefix)) = p.components().next() else { return None };
    match prefix.kind() {
        Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) if p.is_absolute() => Some(format!("{}:\\", letter.to_ascii_uppercase() as char).into()),
        Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => Some(format!("\\\\{}\\{}\\", server.display(), share.display()).into()),
        _ => None,
    }
}

impl Drives {
    /// Asked on a thread of its own: some operations are recorded on the interface thread.
    fn of(op: &UndoOp) -> Drives {
        let mut roots: Vec<(PathBuf, bool)> = Vec::new();
        let mut add = |p: &Path, made: bool| {
            let Some(root) = drive_of(p) else { return };
            match roots.iter_mut().find(|(r, _)| *r == root) {
                Some((_, m)) => *m |= made,
                None => roots.push((root, made)),
            }
        };
        match op {
            UndoOp::Renamed { from: p, .. } | UndoOp::RenamedAll { dir: p, .. } | UndoOp::Created { path: p } | UndoOp::Flattened { dir: p, .. } => add(p, true),
            UndoOp::CreatedAll { paths } => paths.iter().for_each(|p| add(p, true)),
            UndoOp::Transferred { pairs, .. } => pairs.iter().for_each(|(from, to)| {
                add(from, false);
                add(to, true);
            }),
            UndoOp::Recycled { pairs } => pairs.iter().for_each(|(from, _)| add(from, true)),
            UndoOp::Organized { rec } => {
                rec.moves.iter().for_each(|(from, to)| {
                    add(from, true);
                    add(to, true);
                });
                rec.recycled.iter().for_each(|(from, _)| add(from, true));
            }
        }
        if roots.is_empty() {
            return Drives(None);
        }
        let known = Arc::new(OnceLock::new());
        let found = known.clone();
        std::thread::spawn(move || found.set(roots.into_iter().map(|(root, made)| Drive::at(root, made)).collect()));
        Drives(Some(known))
    }

    fn needed(&self, op: &UndoOp, action: Replay) -> Vec<Drive> {
        let made_only = matches!((op, action), (UndoOp::Transferred { kind: Transfer::Copy, .. }, Replay::Undo));
        let known = self.0.as_ref().and_then(|d| d.get());
        known.into_iter().flatten().filter(|d| d.made || !made_only).cloned().collect()
    }
}

impl Drive {
    fn at(root: PathBuf, made: bool) -> Drive {
        let info = (!rf_win::drives::is_network_path(&root)).then(|| rf_win::volume::volume_info(&root).ok()).flatten();
        let (label, serial) = info.map(|i| (i.label, i.serial)).unwrap_or_default();
        Drive { root, made, label, serial }
    }

    /// Why nothing can be done on this drive now.
    fn trouble(&self) -> Option<String> {
        // (no right to read it still means that it is there)
        if std::fs::metadata(&self.root).is_err_and(|e| e.kind() != std::io::ErrorKind::PermissionDenied) {
            return Some(self.say(t!("{drive} bağlı değil. Hiçbir şey değiştirilmedi. Sürücüyü bağlayıp yeniden deneyin."), true));
        }
        let now = if self.serial == 0 { 0 } else { Drive::at(self.root.clone(), self.made).serial };
        let other = now != 0 && now != self.serial;
        // (by its letter: the name is the one of the drive that is not there)
        other.then(|| self.say(t!("{drive} artık başka bir sürücü. Hiçbir şey değiştirilmedi. Önceki sürücüyü takıp yeniden deneyin."), false))
    }

    fn say(&self, text: &str, by_name: bool) -> String {
        let root = self.root.to_string_lossy();
        let root = root.trim_end_matches('\\');
        let name = if by_name && !self.label.is_empty() { format!("{} ({root})", self.label) } else { root.to_string() };
        text.replace("{drive}", &name)
    }
}

/// Why `drives` cannot be worked on now: one of them is away, or is another one. None: go on.
fn trouble(drives: Vec<Drive>) -> Option<String> {
    let (tx, rx) = std::sync::mpsc::channel();
    let asked = drives.clone();
    std::thread::spawn(move || asked.iter().try_for_each(|d| tx.send(d.trouble())));
    let end = Instant::now() + ANSWER;
    drives.iter().find_map(|d| {
        let silent = |_| Some(d.say(t!("{drive} yanıt vermiyor. Hiçbir şey değiştirilmedi. Biraz sonra yeniden deneyin."), true));
        rx.recv_timeout(end.saturating_duration_since(Instant::now())).unwrap_or_else(silent)
    })
}

// The worker can return early or be dropped before it starts. Either way, release
// the history and publish only the items it actually moved.
#[derive(Default)]
pub(crate) struct RecycleReplay {
    pairs: Vec<(PathBuf, PathBuf)>,
}

impl RecycleReplay {
    pub(crate) fn moved(&mut self, pairs: Vec<(PathBuf, PathBuf)>) {
        self.pairs = pairs;
    }
}

impl Drop for RecycleReplay {
    fn drop(&mut self) {
        HISTORY.lock().finish(std::mem::take(&mut self.pairs));
    }
}

#[derive(Default)]
struct RenameReplay(Option<UndoOp>);

impl RenameReplay {
    fn renamed(&mut self, op: UndoOp) {
        self.0 = Some(op);
    }
}

impl Drop for RenameReplay {
    fn drop(&mut self) {
        HISTORY.lock().publish(self.0.take());
    }
}

pub fn push(op: UndoOp) {
    let drives = Drives::of(&op);
    HISTORY.lock().push(Entry { op, drives });
}

/// A short name for what an operation did, for a menu entry that says what it would undo ("Geri al: Silme").
fn label(op: &UndoOp) -> &'static str {
    match op {
        UndoOp::Renamed { .. } | UndoOp::RenamedAll { .. } => t!("Yeniden adlandırma"),
        UndoOp::Created { .. } | UndoOp::CreatedAll { .. } => t!("Oluşturma"),
        UndoOp::Transferred { kind: Transfer::Copy, .. } => t!("Kopyalama"),
        UndoOp::Transferred { kind: Transfer::Move, .. } => t!("Taşıma"),
        UndoOp::Recycled { .. } => t!("Silme"),
        UndoOp::Flattened { .. } => t!("Klasörü düzleştirme"),
        UndoOp::Organized { .. } => t!("Düzenleme"),
    }
}

/// What Ctrl+Z would undo now and what Ctrl+Y would redo (`None`: nothing).
pub fn next_labels() -> (Option<&'static str>, Option<&'static str>) {
    let h = HISTORY.lock();
    if h.pending.is_some() { return (None, None); }
    (h.undo.last().map(|e| label(&e.op)), h.redo.last().map(|e| label(&e.op)))
}

/// Reverses the most recent operation (in the background, through the Status Center).
pub fn undo(cx: &mut App) {
    replay(Replay::Undo, cx);
}

/// Repeats the last undone operation.
pub fn redo(cx: &mut App) {
    replay(Replay::Redo, cx);
}

/// Begins the next Undo or Redo once the drives it needs are known to be there. Until then the history is not touched: what cannot be
/// done now is still the next one when its drive is back.
fn replay(action: Replay, cx: &mut App) {
    let (drives, title, changes) = {
        let mut h = HISTORY.lock();
        let Some((op, drives)) = h.next(action) else { return };
        let title = format!("{}: {}", if matches!(action, Replay::Undo) { t!("Geri al") } else { t!("Yinele") }, label(op));
        h.asking = !drives.is_empty();
        (drives, title, h.changes)
    };
    if drives.is_empty() {
        return begin(action, cx);
    }
    cx.spawn(async move |cx| {
        let trouble = cx.background_executor().spawn(async move { trouble(drives) }).await;
        cx.update(|cx| {
            let same = {
                let mut h = HISTORY.lock();
                h.asking = false;
                h.changes == changes
            };
            match trouble {
                Some(why) => crate::status_center::start_with(cx, title, move |_| Err(anyhow::anyhow!(why)), None),
                // (something was done meanwhile: the next one is no longer the one that was asked for)
                None if same => begin(action, cx),
                None => {}
            }
        });
    })
    .detach();
}

fn begin(action: Replay, cx: &mut App) {
    let Some(op) = HISTORY.lock().begin(action) else { return };
    match action {
        Replay::Undo => undo_op(op, cx),
        _ => redo_op(op, cx),
    }
}

/// Whether the most recent operation is a copy, move or recycle that made `path` (a copy or
/// move's new item, or the item's place in the Recycle Bin). The cards that offer "Geri al" ask
/// this: the button undoes the top of the stack, so it must be their own operation's record.
pub fn last_made(path: &std::path::Path) -> bool {
    let h = HISTORY.lock();
    h.pending.is_none() && h.undo.last().is_some_and(|e| top_made(std::slice::from_ref(&e.op), path))
}

fn top_made(stack: &[UndoOp], path: &std::path::Path) -> bool {
    match stack.last() {
        Some(UndoOp::Transferred { pairs, .. } | UndoOp::Recycled { pairs }) => pairs.iter().any(|(_, made)| made == path),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    // (not `use super::*`: the toolkit's glob brings an attribute named `test` that shadows the real one)
    use super::{History, PathBuf, Replay, Transfer, UndoOp, by_folder, top_made};
    #[cfg(windows)]
    use super::{Drive, Drives, Entry, Path, trouble};

    fn recycled(name: &str, bin: &str) -> (PathBuf, PathBuf) {
        (name.into(), bin.into())
    }

    #[test]
    fn a_second_undo_uses_the_new_bin_entry_and_only_items_actually_moved() {
        let mut h = History::default();
        let a = recycled("one", "$RA");
        let b = recycled("two", "$RB");
        let c = recycled("one", "$RC");
        h.push(UndoOp::Recycled { pairs: vec![a.clone(), b] });
        h.begin(Replay::Undo).unwrap();
        assert!(h.begin(Replay::Redo).is_none());
        // The second path was occupied. The shell cannot tell us where it went.
        h.finish(vec![a.clone()]);
        let Some(UndoOp::Recycled { pairs }) = h.begin(Replay::Redo) else { panic!() };
        assert_eq!(pairs, vec![a]);
        assert!(h.begin(Replay::Undo).is_none());
        h.finish(vec![c.clone()]);
        let Some(UndoOp::Recycled { pairs }) = h.begin(Replay::Undo) else { panic!() };
        assert_eq!(pairs, vec![c]);
        h.finish(Vec::new());
        assert!(h.begin(Replay::Redo).is_none(), "a failed restore cannot delete a replacement");
    }

    #[test]
    fn a_failed_redelete_does_not_undo_a_consumed_bin_entry() {
        let mut h = History::default();
        let a = recycled("one", "$RA");
        h.push(UndoOp::Recycled { pairs: vec![a.clone()] });
        h.begin(Replay::Undo).unwrap();
        h.finish(vec![a]);
        h.begin(Replay::Redo).unwrap();
        h.finish(Vec::new());
        assert!(h.begin(Replay::Undo).is_none());
    }

    #[test]
    fn a_new_edit_during_restore_still_clears_redo() {
        let mut h = History::default();
        let a = recycled("one", "$RA");
        h.push(UndoOp::Recycled { pairs: vec![a.clone()] });
        h.begin(Replay::Undo).unwrap();
        h.push(UndoOp::Created { path: "another".into() });
        h.finish(vec![a]);
        assert!(h.begin(Replay::Redo).is_none());
        assert!(matches!(h.begin(Replay::Undo), Some(UndoOp::Created { .. })));
    }

    #[test]
    fn redo_leaves_a_replacement_alone_after_a_partial_rename_undo() {
        let mut h = History::default();
        let batch = |pairs| UndoOp::RenamedAll { dir: "folder".into(), pairs };
        let a = ("a.txt".to_string(), "1.txt".to_string());
        let b = ("b.txt".to_string(), "2.txt".to_string());
        h.push(batch(vec![a.clone(), b]));
        h.begin(Replay::Undo).unwrap();
        assert!(h.begin(Replay::Redo).is_none());
        // 2.txt was moved elsewhere and a different file now has the name b.txt.
        h.publish(Some(batch(vec![("1.txt".into(), "a.txt".into())])));
        let Some(UndoOp::RenamedAll { pairs, .. }) = h.begin(Replay::Redo) else { panic!() };
        assert_eq!(pairs, vec![a.clone()]);
        h.publish(Some(batch(pairs)));
        let Some(UndoOp::RenamedAll { pairs, .. }) = h.begin(Replay::Undo) else { panic!() };
        assert_eq!(pairs, vec![a]);
        h.publish(None);
        assert!(h.begin(Replay::Redo).is_none());
    }

    #[test]
    fn flatten_history_waits_for_the_files_and_folders_that_came_back() {
        let mut h = History::default();
        let mut rec = crate::ops::Flattened::default();
        rec.removed.push("sub".into());
        h.push(UndoOp::Flattened { dir: "root".into(), rec });
        let op = h.begin(Replay::Undo).unwrap();
        assert!(h.begin(Replay::Redo).is_none());
        h.publish(Some(op));
        assert!(matches!(h.begin(Replay::Redo), Some(UndoOp::Flattened { .. })));
        h.publish(None);
        assert!(h.begin(Replay::Undo).is_none());
    }

    #[test]
    fn a_failed_single_rename_does_not_offer_the_inverse() {
        let mut h = History::default();
        h.push(UndoOp::Renamed { from: "a".into(), to: "b".into() });
        h.begin(Replay::Undo).unwrap();
        h.publish(Some(UndoOp::Renamed { from: "b".into(), to: "a".into() }));
        let Some(UndoOp::Renamed { from, to }) = h.begin(Replay::Redo) else { panic!() };
        assert_eq!((from, to), ("a".into(), "b".into()));
        h.publish(None);
        assert!(h.begin(Replay::Undo).is_none());
    }

    /// `op` as recorded when its drives were these.
    #[cfg(windows)]
    fn with_drives(op: UndoOp, drives: Vec<Drive>) -> Entry {
        Entry { op, drives: Drives(Some(std::sync::Arc::new(drives.into()))) }
    }

    /// Another stick at the letter of the first one, with a file of the same name: Undo of a copy deleted that file.
    #[cfg(windows)]
    #[test]
    fn undo_asks_whether_it_is_the_same_drive() {
        let here = super::drive_of(&std::env::temp_dir()).unwrap();
        let this = Drive::at(here.clone(), true);
        assert!(this.serial != 0);
        let first = Drive { serial: this.serial ^ 1, label: "STICK".into(), ..this.clone() };
        let copy = |from: &str| UndoOp::Transferred { kind: Transfer::Copy, pairs: vec![(from.into(), here.join("a.jpg"))] };
        let mut h = History::default();
        h.push(UndoOp::Created { path: here.join("earlier") });
        h.push(with_drives(copy(r"C:\a.jpg"), vec![first]));
        let why = trouble(h.next(Replay::Undo).unwrap().1).expect("it is another drive");
        let letter = here.to_str().unwrap().trim_end_matches('\\');
        assert!(why.starts_with(letter) && !why.contains("STICK") && !why.contains('{'), "{why}");
        // nothing was taken off: with the first stick back it is still the copy that is undone
        assert!(matches!(h.next(Replay::Undo), Some((UndoOp::Transferred { .. }, _))) && h.redo.is_empty());
        h.undo.pop();
        h.push(with_drives(copy(r"C:\a.jpg"), vec![this]));
        assert_eq!(trouble(h.next(Replay::Undo).unwrap().1), None);
    }

    #[cfg(windows)]
    #[test]
    fn a_drive_that_is_away_is_named_and_only_asked_when_needed() {
        let free = ('D'..='Z').rev().map(|l| PathBuf::from(format!("{l}:\\"))).find(|r| std::fs::metadata(r).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound));
        let Some(free) = free else { return };
        let away = Drive { root: free.clone(), made: false, label: "STICK".into(), serial: 7 };
        let here = Drive::at(super::drive_of(&std::env::temp_dir()).unwrap(), true);
        let op = |kind| UndoOp::Transferred { kind, pairs: vec![(free.join("a"), here.root.join("a"))] };
        let asked = |kind, action| {
            let mut h = History::default();
            h.push(with_drives(op(kind), vec![away.clone(), here.clone()]));
            h.redo = h.undo.clone();
            trouble(h.next(action).unwrap().1)
        };
        // copied from a stick that is gone: the copies can still be taken away
        assert_eq!(asked(Transfer::Copy, Replay::Undo), None);
        for (kind, action) in [(Transfer::Move, Replay::Undo), (Transfer::Move, Replay::Redo), (Transfer::Copy, Replay::Redo)] {
            let why = asked(kind, action).expect("the stick is away");
            assert!(why.starts_with(&format!("STICK ({}) ", free.to_str().unwrap().trim_end_matches('\\'))), "{why}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn an_operation_knows_the_drives_of_its_items() {
        let root = |p: &str| super::drive_of(Path::new(p)).map(|r| r.display().to_string());
        assert_eq!(root(r"e:\Photos\1.jpg").as_deref(), Some(r"E:\"));
        assert_eq!(root(r"\\?\E:\Photos").as_deref(), Some(r"E:\"));
        assert_eq!(root(r"\\nas\photos\2026").as_deref(), Some(r"\\nas\photos\"));
        for none in [r"::{20D04FE0-3AEA-1069-A2D8-08002B30309D}\x", "ftp://host/x", "x", "E:x"] {
            assert_eq!(root(none), None, "{none}");
        }
        let here = std::env::temp_dir();
        let made = Drives::of(&UndoOp::CreatedAll { paths: vec![here.join("a"), here.join("b")] });
        let list = made.0.unwrap().wait().clone();
        assert!(list.len() == 1 && list[0].made && list[0].serial != 0, "{list:?}");
        assert!(Drives::of(&UndoOp::Created { path: "x".into() }).0.is_none());
        // the drives go along when Undo turns the record into the one for Redo
        let mut h = History::default();
        h.push(with_drives(UndoOp::Renamed { from: here.join("a"), to: here.join("b") }, list));
        h.begin(Replay::Undo).unwrap();
        h.publish(Some(UndoOp::Renamed { from: here.join("b"), to: here.join("a") }));
        assert_eq!(h.next(Replay::Redo).unwrap().1.len(), 1);
    }

    #[test]
    fn a_moved_item_goes_back_under_its_own_name() {
        let p = |s: &str| PathBuf::from(s);
        let pairs = [("a/photo.jpg", "b/photo (2).jpg"), ("a/kept.jpg", "b/kept.jpg"), ("c/note.txt", "b/note as asked.txt"), ("::{phone}/id1", "b/IMG.jpg")];
        let groups = by_folder(pairs.iter().map(|(was, is)| (p(is), p(was))));
        let (items, names) = &groups[&p("a")];
        assert_eq!(*items, vec![p("b/photo (2).jpg"), p("b/kept.jpg")]);
        assert_eq!(names.len(), 1, "only an item whose name changed gets one");
        assert_eq!(names[&p("b/photo (2).jpg")], "photo.jpg");
        assert_eq!(groups[&p("c")].1[&p("b/note as asked.txt")], "note.txt");
        assert!(groups[&p("::{phone}")].1.is_empty(), "a phone's id is not a name");
        // and Redo takes it to the name it was given there
        let again = by_folder(pairs.iter().map(|(was, is)| (p(was), p(is))));
        assert_eq!(again[&p("b")].1[&p("a/photo.jpg")], "photo (2).jpg");
        assert_eq!(again[&p("b")].1.len(), 2);
    }

    #[test]
    fn only_items_that_moved_take_their_tags_along() {
        let dir = std::env::temp_dir().join(format!("rf-undo-arrived-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let pair = |a: &str, b: &str| (dir.join(a), dir.join(b));
        for name in ["moved to", "stayed", "taken", "taken to"] {
            std::fs::write(dir.join(name), name).unwrap();
        }
        let pairs = vec![pair("moved", "moved to"), pair("stayed", "stayed to"), pair("taken", "taken to"), pair("gone", "gone to")];
        assert_eq!(super::arrived(pairs), [pair("moved", "moved to")]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_undo_button_of_a_card_needs_its_own_record_on_top_of_the_stack() {
        let made = PathBuf::from(r"C:\rf-test-card\made.bin");
        let copy = UndoOp::Transferred { kind: Transfer::Copy, pairs: vec![(PathBuf::from(r"C:\rf-test-card\src.bin"), made.clone())] };
        let bin = UndoOp::Recycled { pairs: vec![(PathBuf::from(r"C:\rf-test-card\gone.bin"), PathBuf::from(r"C:\$Recycle.Bin\S-1\$R123.bin"))] };
        assert!(!top_made(&[], &made), "an empty stack");
        assert!(top_made(&[copy.clone()], &made));
        assert!(!top_made(&[copy.clone()], std::path::Path::new(r"C:\rf-test-card\src.bin")), "the source is not what the copy made");
        assert!(top_made(std::slice::from_ref(&bin), std::path::Path::new(r"C:\$Recycle.Bin\S-1\$R123.bin")));
        // a newer operation on top: the button would undo that one instead
        assert!(!top_made(&[copy.clone(), UndoOp::Created { path: PathBuf::from(r"C:\rf-test-card\other") }], &made));
        assert!(top_made(&[bin, copy], &made));
    }
}

/// Takes one folder organizer run off the undo stack (the "Geri al" button of its Status Center row
/// undoes it itself) and keeps it for Ctrl+Y. False when it is not on the stack: it ran by itself, or
/// 50 newer operations have pushed it off, or it was undone already.
pub fn forget_organized(token: u64) -> bool {
    let mut h = HISTORY.lock();
    let Some(i) = h.undo.iter().rposition(|e| matches!(&e.op, UndoOp::Organized { rec } if rec.token == token)) else { return false };
    let entry = h.undo.remove(i);
    h.redo.push(entry);
    h.changes += 1;
    true
}

/// (where an item is, where it goes) pairs by the folder they go to, with the new name of each item that does not go there under
/// the one it has now. WHY (issue 5266): "Keep both" and "Copy as…" name the arriving item, and a transfer told only the folder
/// left that name on it.
fn by_folder(pairs: impl Iterator<Item = (PathBuf, PathBuf)>) -> std::collections::BTreeMap<PathBuf, (Vec<PathBuf>, Names)> {
    let mut groups: std::collections::BTreeMap<PathBuf, (Vec<PathBuf>, Names)> = Default::default();
    for (now, to) in pairs {
        let Some(parent) = to.parent() else { continue };
        let (items, names) = groups.entry(parent.to_path_buf()).or_default();
        // (a phone's paths end in an id, not in a name)
        if to.file_name() != now.file_name() && !crate::status_center::is_shell_name(&now) && !crate::status_center::is_shell_name(&to) {
            if let Some(name) = to.file_name() {
                names.insert(now.clone(), name.into());
            }
        }
        items.push(now);
    }
    groups
}

/// The renames that take a batch back.
pub(crate) fn reversed(pairs: &[(String, String)]) -> Vec<(String, String)> {
    pairs.iter().map(|(old, new)| (new.clone(), old.clone())).collect()
}

fn rename_batch(title: &str, dir: PathBuf, pairs: Vec<(String, String)>, cx: &mut App) {
    let mut replay = RenameReplay::default();
    start_rename(cx, format!("{title} {}", crate::i18n::items(pairs.len())), move |_| {
        let (done, errors) = crate::bulk_rename::rename_all(&dir, &pairs);
        let r = if errors.is_empty() { Ok(true) } else { Err(anyhow::anyhow!(errors.join("\n"))) };
        let paths = crate::bulk_rename::in_folder(&dir, &done);
        if !done.is_empty() {
            replay.renamed(UndoOp::RenamedAll { dir, pairs: done });
        }
        (paths, r)
    });
}

/// The pairs whose item is at its new place on the disk and no longer at its old one: what an Undo or a Redo that skips some of its
/// items did move.
pub(crate) fn arrived(pairs: Vec<(PathBuf, PathBuf)>) -> Vec<(PathBuf, PathBuf)> {
    let there = |p: &PathBuf| std::fs::symlink_metadata(rf_win::wide::exact(p)).is_ok();
    pairs.into_iter().filter(|(from, to)| there(to) && !there(from)).collect()
}

/// Runs renames and moves, the first time or by an Undo or a Redo. `work` gives back the (old, new) paths of what it renamed or moved:
/// the tags follow those.
pub(crate) fn start_rename(cx: &mut App, title: String, work: impl FnOnce(&rf_win::fileops::Tracker) -> (Vec<(PathBuf, PathBuf)>, anyhow::Result<bool>) + Send + 'static) {
    let renamed = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let done = renamed.clone();
    crate::status_center::start_with(
        cx,
        title,
        move |t| {
            let (pairs, r) = work(&t);
            *done.lock().unwrap() = pairs;
            r
        },
        Some(Box::new(move |_, cx| {
            let pairs = renamed.lock().unwrap();
            crate::tags::renamed(cx, &pairs);
            crate::places::pins_follow_batch(cx, &pairs);
        })),
    );
}

fn rename_one(title: &str, from: PathBuf, to: PathBuf, cx: &mut App) {
    let name = to.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let mut replay = RenameReplay::default();
    start_rename(cx, format!("{title} {name}"), move |_| {
        let r = rf_win::fileops::rename_back(&from, &name);
        if matches!(r, Ok(true)) {
            replay.renamed(UndoOp::Renamed { from: from.clone(), to: to.clone() });
            (vec![(from, to)], r)
        } else {
            (Vec::new(), r)
        }
    });
}

fn replay_flatten(title: &str, dir: PathBuf, mut rec: crate::ops::Flattened, undo: bool, cx: &mut App) {
    let name = rf_core::history::display_name(&dir);
    let mut replay = RenameReplay::default();
    start_rename(cx, format!("{title} {name}"), move |_| {
        let r = if undo { crate::ops::unflatten(&mut rec) } else { crate::ops::reflatten(&mut rec) };
        // Like a bulk rename, a partial Flatten folder needs the same successful moves for tags and for the next Ctrl+Y or Ctrl+Z.
        let paths = if undo { rec.moves.iter().map(|(old, new)| (new.clone(), old.clone())).collect() } else { rec.moves.clone() };
        if !rec.moves.is_empty() || !rec.removed.is_empty() {
            replay.renamed(UndoOp::Flattened { dir, rec });
        }
        (paths, r)
    });
}

fn undo_op(op: UndoOp, cx: &mut App) {
    match op {
        UndoOp::RenamedAll { dir, pairs } => rename_batch(t!("Geri alınıyor: yeniden adlandırma →"), dir, reversed(&pairs), cx),
        UndoOp::Renamed { from, to } => rename_one(t!("Geri alınıyor: yeniden adlandırma →"), to, from, cx),
        UndoOp::Created { path } => crate::status_center::delete_ex(cx, vec![path], false, DeleteHistory::Ignore),
        UndoOp::CreatedAll { paths } => crate::status_center::delete_ex(cx, paths, false, DeleteHistory::Ignore),
        UndoOp::Transferred { kind: Transfer::Copy, pairs } => {
            crate::status_center::delete_ex(cx, pairs.into_iter().map(|(_, dst)| dst).collect(), false, DeleteHistory::Ignore)
        }
        UndoOp::Transferred { kind: Transfer::Move, pairs } => {
            // Move everything back, grouped by original folder.
            for (dir, (items, names)) in by_folder(pairs.into_iter().map(|(src, dst)| (dst, src))) {
                crate::status_center::transfer_replayed(cx, Transfer::Move, items, dir, names);
            }
        }
        UndoOp::Recycled { pairs } => {
            let mut replay = RecycleReplay::default();
            let n = pairs.len();
            let back = std::sync::Arc::new(Mutex::new(Vec::<PathBuf>::new()));
            let came = back.clone();
            crate::status_center::start_with(cx, format!("{} {}", t!("Geri dönüşüm kutusundan geri yükleniyor:"), crate::i18n::items(n)), move |t| {
                // each item moved back by us, one at a time and cancellable (issue 571: the shell's verb could wait for ever)
                let cancel = t.cancel.clone();
                let r = rf_win::recycle::restore_moved(&pairs, &|| cancel.load(std::sync::atomic::Ordering::Relaxed));
                // The shell can skip or rename a conflict without reporting the destination.
                // Never redo a delete against the unrelated file occupying its old name.
                let restored = !r.done.is_empty();
                *came.lock() = r.done.iter().map(|(orig, _)| orig.clone()).collect();
                replay.moved(r.done);
                // an item whose old place is taken goes to the shell's restore, which asks what to do
                if !r.taken.is_empty() {
                    let wanted: Vec<String> = r.taken.iter().map(|(_, bin)| bin.to_string_lossy().into_owned()).collect();
                    // (the items are found from the paths themselves; listing the whole bin asked the file system for every item, issue 2113)
                    let items = rf_win::recycle::items_by_keys(&wanted)?;
                    anyhow::ensure!(items.len() == wanted.len(), t!("öğeler geri dönüşüm kutusunda bulunamadı"));
                    rf_win::recycle::restore(&items)?;
                    came.lock().extend(crate::places::back_from_bin(&items));
                }
                anyhow::ensure!(restored || !r.taken.is_empty() || r.gone == 0, t!("öğeler geri dönüşüm kutusunda bulunamadı"));
                Ok(true)
            }, Some(Box::new(move |_, cx| crate::places::pins_return(cx, &back.lock()))));
        }
        UndoOp::Flattened { dir, rec } => replay_flatten(t!("Geri alınıyor: düzleştirme →"), dir, rec, true, cx),
        UndoOp::Organized { rec } => crate::organizer::undo_run(rec, None, cx),
    }
}

fn redo_op(op: UndoOp, cx: &mut App) {
    match op {
        UndoOp::RenamedAll { dir, pairs } => rename_batch(t!("Yineleniyor: yeniden adlandırma →"), dir, pairs, cx),
        UndoOp::Renamed { from, to } => rename_one(t!("Yineleniyor: yeniden adlandırma →"), from, to, cx),
        UndoOp::Created { .. } | UndoOp::CreatedAll { .. } => {}
        UndoOp::Transferred { kind, pairs } => {
            // (under the names they had there: asked again, another answer would leave this record naming an item that is not there)
            for (dir, (items, names)) in by_folder(pairs.into_iter()) {
                crate::status_center::transfer_replayed(cx, kind, items, dir, names);
            }
        }
        UndoOp::Recycled { pairs } => {
            crate::status_center::delete_ex(cx, pairs.into_iter().map(|(orig, _)| orig).collect(), false, DeleteHistory::Redo(RecycleReplay::default()))
        }
        UndoOp::Flattened { dir, rec } => replay_flatten(t!("Yineleniyor: düzleştirme →"), dir, rec, false, cx),
        UndoOp::Organized { rec } => crate::organizer::redo_run(rec, cx),
    }
}
