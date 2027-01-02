//! The attributes Properties offers as check boxes (Read-only, Hidden, ...), as far as a Linux file has them.
//!
//! - Read-only is the write permission: set, a file has no write bit for anybody; cleared, its owner may write it again.
//! - Hidden is a dot at the start of the name. It is shown, but not changed here: that would be a rename.
//! - The others (System, Archive, Indexed) do not exist on Linux.

use rf_core::entry::attrs::{DIRECTORY, HIDDEN, READONLY};
use std::fs::Metadata;
use std::io;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

/// The attribute bits of an item, as Properties reads them. A folder is never read-only here: its check box means the files in it
/// (as on Windows), and a folder without a write bit would lock out the files inside instead.
pub fn of(path: &Path, meta: &Metadata) -> u32 {
    let mut bits = 0;
    if meta.is_dir() {
        bits |= DIRECTORY;
    } else if meta.permissions().readonly() {
        bits |= READONLY;
    }
    if path.file_name().is_some_and(|n| n.as_encoded_bytes().starts_with(b".")) {
        bits |= HIDDEN;
    }
    bits
}

/// Refuses a change that Linux cannot keep, before anything is changed: an attribute that was ticked and would vanish unnoticed
/// is worse than an error.
fn check(set: u32, clear: u32) -> io::Result<()> {
    let other = (set | clear) & !READONLY;
    if other == 0 {
        Ok(())
    } else if other & HIDDEN != 0 {
        Err(io::Error::new(io::ErrorKind::Unsupported, "a file is hidden on Linux by a dot at the start of its name: rename it to hide it"))
    } else {
        Err(io::Error::new(io::ErrorKind::Unsupported, "a Linux file does not have this attribute"))
    }
}

/// Sets or clears the attributes of one item. A folder is left as it is (see [`of`]); its files are [`set_tree`]'s.
pub fn set(path: &Path, set: u32, clear: u32) -> io::Result<()> {
    check(set, clear)?;
    if (set | clear) & READONLY == 0 {
        return Ok(());
    }
    change(path, set & READONLY != 0).map(|_| ())
}

/// Whether the write permission of the file was changed. A folder, and a file that has it as asked, are left alone.
fn change(path: &Path, readonly: bool) -> io::Result<bool> {
    let meta = std::fs::metadata(path)?;
    if meta.is_dir() {
        return Ok(false);
    }
    let mode = meta.permissions().mode();
    let new = if readonly { mode & !0o222 } else { mode | 0o200 };
    if new == mode {
        return Ok(false);
    }
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(new))?;
    Ok(true)
}

/// Sets or clears the attributes of the files inside a folder, at any depth, and says how many were changed. A link is not
/// followed: the file it points to may be somebody else's. `cancel` is asked before each item.
pub fn set_tree(dir: &Path, set: u32, clear: u32, cancel: &dyn Fn() -> bool) -> io::Result<usize> {
    check(set, clear)?;
    if (set | clear) & READONLY == 0 {
        return Ok(0);
    }
    let readonly = set & READONLY != 0;
    let (mut changed, mut folders) = (0, vec![dir.to_path_buf()]);
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(&folder)? {
            if cancel() {
                return Ok(changed);
            }
            let entry = entry?;
            let kind = entry.file_type()?;
            if kind.is_dir() {
                folders.push(entry.path());
            } else if kind.is_file() && change(&entry.path(), readonly)? {
                changed += 1;
            }
        }
    }
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn dir(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("rf-fileattrs-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn file(d: &Path, name: &str, mode: u32) -> std::path::PathBuf {
        let p = d.join(name);
        std::fs::write(&p, "x").unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(mode)).unwrap();
        p
    }

    fn mode(p: &Path) -> u32 {
        std::fs::metadata(p).unwrap().permissions().mode() & 0o7777
    }

    fn bits(p: &Path) -> u32 {
        of(p, &std::fs::metadata(p).unwrap())
    }

    const NOT_STOPPED: &dyn Fn() -> bool = &|| false;

    #[test]
    fn read_only_takes_every_write_bit_and_gives_back_the_owners() {
        let d = dir("ro");
        let script = file(&d, "run.sh", 0o755);
        let notes = file(&d, "notes.txt", 0o664);
        set(&script, READONLY, 0).unwrap();
        set(&notes, READONLY, 0).unwrap();
        assert_eq!((mode(&script), mode(&notes)), (0o555, 0o444), "the other bits stay as they were");
        assert_eq!(bits(&notes) & READONLY, READONLY);
        set(&script, 0, READONLY).unwrap();
        set(&notes, 0, READONLY).unwrap();
        assert_eq!((mode(&script), mode(&notes)), (0o755, 0o644), "only the owner may write again");
        assert_eq!(bits(&notes) & READONLY, 0);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_dot_makes_a_file_hidden_and_a_folder_is_never_read_only() {
        let d = dir("bits");
        assert_eq!(bits(&file(&d, ".env", 0o600)) & HIDDEN, HIDDEN);
        assert_eq!(bits(&file(&d, "env", 0o600)) & HIDDEN, 0);
        let folder = d.join("locked");
        std::fs::create_dir(&folder).unwrap();
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o555)).unwrap();
        assert_eq!(bits(&folder), DIRECTORY, "no read-only, whatever its permissions");
        set(&folder, READONLY, 0).unwrap();
        assert_eq!(mode(&folder), 0o555, "a folder is left as it is");
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o755)).unwrap();
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn an_attribute_linux_cannot_keep_is_refused_before_anything_changes() {
        let d = dir("refused");
        let f = file(&d, "a.txt", 0o644);
        let hidden = set(&f, READONLY | HIDDEN, 0).unwrap_err();
        assert_eq!(hidden.kind(), io::ErrorKind::Unsupported);
        assert!(hidden.to_string().contains("dot"), "{hidden}");
        assert_eq!(mode(&f), 0o644, "the read-only part was not applied either");
        assert!(set(&f, 0x20, 0).is_err(), "Archive");
        assert!(set_tree(&d, 0, 0x4, NOT_STOPPED).is_err(), "System");
        assert!(set(&f, 0, 0).is_ok());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_whole_folder_changes_its_files_and_not_its_folders_or_links() {
        let d = dir("tree");
        let top = file(&d, "a.txt", 0o644);
        let inner = d.join("sub/deep");
        std::fs::create_dir_all(&inner).unwrap();
        let deep = file(&inner, "b.txt", 0o600);
        let other = dir("tree-other");
        let outside = file(&other, "not-ours.txt", 0o644);
        std::os::unix::fs::symlink(&outside, d.join("link.txt")).unwrap();
        assert_eq!(set_tree(&d, READONLY, 0, NOT_STOPPED).unwrap(), 2);
        assert_eq!((mode(&top), mode(&deep)), (0o444, 0o400));
        assert_eq!(mode(&outside), 0o644, "the file a link points to is not ours");
        assert_ne!(mode(&inner) & 0o200, 0, "folders keep their permissions");
        assert_eq!(set_tree(&d, READONLY, 0, NOT_STOPPED).unwrap(), 0, "nothing left to change");
        assert_eq!(set_tree(&d, 0, READONLY, NOT_STOPPED).unwrap(), 2);
        assert_eq!((mode(&top), mode(&deep)), (0o644, 0o600));
        let _ = std::fs::remove_dir_all(&d);
        let _ = std::fs::remove_dir_all(&other);
    }

    #[test]
    fn a_stopped_run_keeps_what_it_has_done() {
        let d = dir("stop");
        for n in 0..6 {
            file(&d, &format!("{n}.txt"), 0o644);
        }
        let asked = AtomicUsize::new(0);
        let changed = set_tree(&d, READONLY, 0, &|| asked.fetch_add(1, Ordering::Relaxed) >= 3).unwrap();
        assert_eq!(changed, 3);
        let _ = std::fs::remove_dir_all(&d);
    }
}
