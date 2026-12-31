//! Explorer Home shares a file with frequent folders. Only DestList pin slots
//! belong in the preview (#3). Never load a shell link or resolve its target.
use std::path::{Path, PathBuf};
use super::destlist::DestList;

pub const LIMIT: usize = 2048;

fn extract(list: DestList) -> Option<Vec<PathBuf>> {
    let pins = list.pinned();
    if !matches!(list.version, 3 | 4 | 6) || list.declared_entries as usize != list.entries.len()
        || pins.len() != list.declared_pinned as usize || pins.len() > LIMIT
        || pins.windows(2).any(|w| w[0].pin == w[1].pin)
        || pins.iter().any(|e| e.path.is_empty() || e.path.contains(['\0', '\u{fffd}']) || e.path.len() > 32767)
    {
        return None;
    }
    Some(pins.into_iter().map(|e| PathBuf::from(&e.path)).collect())
}

#[cfg(windows)]
pub fn read() -> Option<Vec<PathBuf>> {
    let file = super::appid::recent_root()?.join("AutomaticDestinations").join("f01b4d95cf55d32a.automaticDestinations-ms");
    local(&file, false)?;
    let bytes = super::read_shared(&file)?;
    extract(super::read_destlist(&bytes)?.0)
}

fn drive(path: &Path) -> Option<u8> {
    let s = path.to_str()?;
    let [letter, b':', b'\\' | b'/', ..] = *s.as_bytes() else { return None };
    if s.len() > 32767 || s[3..].split(['/', '\\']).count() > 128 { return None }
    let reserved = |part: &str| {
        let name = part.split('.').next().unwrap_or_default().trim_end().to_ascii_uppercase();
        matches!(name.as_str(), "CON" | "NUL" | "PRN" | "AUX" | "CONIN$" | "CONOUT$")
            || ["COM", "LPT"].iter().any(|prefix| name.strip_prefix(*prefix).is_some_and(|n|
                n.chars().count() == 1 && "0123456789¹²³".contains(n)))
    };
    if !letter.is_ascii_alphabetic() || s[3..].split(['/', '\\']).any(|part|
        reserved(part) || part.ends_with(['.', ' ']) || part.contains([':', '?', '*', '<', '>', '"', '|']) || part.chars().any(char::is_control))
    {
        return None;
    }
    Some(letter)
}

#[cfg(windows)]
fn allowed(attributes: u32, tag: u32, directory: bool, importing: bool) -> bool {
    use windows::Win32::Storage::FileSystem::*;
    if (attributes & FILE_ATTRIBUTE_DIRECTORY.0 != 0) != directory { return false }
    if attributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        // Cloud Files directories can carry offline and recall flags even when
        // their metadata is available. Never extend this exception to the store (gelenmedya/rustyfiles#4287).
        return importing && directory && crate::listing::is_cloud_tag(tag);
    }
    attributes & (FILE_ATTRIBUTE_OFFLINE | FILE_ATTRIBUTE_RECALL_ON_OPEN | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS).0 == 0
}

#[cfg(windows)]
fn local(path: &Path, folder: bool) -> Option<windows::Win32::Storage::FileSystem::BY_HANDLE_FILE_INFORMATION> {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    use windows::{core::PCWSTR, Win32::{Foundation::HANDLE, Storage::FileSystem::*}};
    let root = [drive(path)? as u16, 58, 92, 0];
    if unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) } != 3 { return None }
    let _see = crate::listing::SeePlaceholders::new();
    let mut prefix = PathBuf::new();
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    for part in path.components() {
        prefix.push(part);
        if matches!(part, std::path::Component::Prefix(_)) { continue }
        // Check each parent before descending. Query the tag and identity on
        // the same metadata-only handle, without following a link (gelenmedya/rustyfiles#4287).
        let file = std::fs::OpenOptions::new().access_mode(FILE_READ_ATTRIBUTES.0)
            .custom_flags((FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_OPEN_NO_RECALL).0)
            .open(&prefix).ok()?;
        let handle = HANDLE(file.as_raw_handle());
        unsafe { GetFileInformationByHandle(handle, &mut info) }.ok()?;
        let mut tag = FILE_ATTRIBUTE_TAG_INFO::default();
        if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
            unsafe {
                GetFileInformationByHandleEx(handle, FileAttributeTagInfo, std::ptr::from_mut(&mut tag).cast(),
                    std::mem::size_of_val(&tag) as u32)
            }.ok()?;
        }
        if !allowed(info.dwFileAttributes, tag.ReparseTag, prefix != path || folder, folder) { return None }
    }
    Some(info)
}

#[cfg(windows)]
pub fn identity(path: &Path) -> Option<(u32, u64)> {
    let info = local(path, true)?;
    let index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
    (index != 0).then_some((info.dwVolumeSerialNumber, index))
}

#[cfg(test)]
mod tests {
    use super::{drive, extract};
    use super::super::destlist::{DestEntry, build, parse};
    use std::path::{Path, PathBuf};

    #[cfg(windows)]
    #[test]
    fn cloud_directories_are_allowed_only_on_the_folder_side() {
        use super::allowed;
        use windows::Win32::Storage::FileSystem::*;
        let dir = FILE_ATTRIBUTE_DIRECTORY.0;
        let rp = FILE_ATTRIBUTE_REPARSE_POINT.0;
        let recall = [FILE_ATTRIBUTE_OFFLINE.0, FILE_ATTRIBUTE_RECALL_ON_OPEN.0, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS.0];
        assert!(allowed(dir, 0, true, true));
        assert!(allowed(0, 0, false, false));
        for subtype in 0..16 {
            let cloud = 0x9000_001a | (subtype << 12);
            assert!(allowed(dir | rp, cloud, true, true));
            for flag in recall {
                assert!(allowed(dir | rp | flag, cloud, true, true));
                assert!(!allowed(dir | flag, 0, true, true));
            }
            assert!(!allowed(rp, cloud, true, true));
            assert!(!allowed(rp, cloud, false, false));
            assert!(!allowed(dir | rp, cloud, true, false));
        }
        // Missing tag, mount point, symbolic link and an unrelated provider.
        for tag in [0, 0xa000_0003, 0xa000_000c, 0x9000_001b] {
            assert!(!allowed(dir | rp, tag, true, true));
        }
    }

    #[cfg(windows)]
    #[test]
    fn identity_refuses_a_junction_and_its_descendants() {
        let root = std::env::temp_dir().join(format!("rf-quick-access-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let target = root.join("target");
        let child = target.join("child");
        std::fs::create_dir_all(&child).unwrap();
        assert!(super::identity(&child).is_some());
        let link = root.join("link");
        let made = std::process::Command::new("cmd").args(["/d", "/c", "mklink", "/J"])
            .arg(&link).arg(&target).output().unwrap();
        if made.status.success() {
            assert!(super::identity(&link).is_none());
            assert!(super::identity(&link.join("child")).is_none());
            std::fs::remove_dir(link).unwrap();
        }
        std::fs::remove_dir(child).unwrap();
        std::fs::remove_dir(target).unwrap();
        std::fs::remove_dir(root).unwrap();
    }

    #[test]
    fn recent_is_excluded_and_partial_or_unknown_lists_fail_closed() {
        let entry = |number, pin, path: &str| DestEntry { number, pin, path: path.into(), last_used: 0, uses: 1 };
        let entries = [entry(1, Some(1), r"C:\A"), entry(2, None, r"C:\recent"), entry(3, Some(0), r"C:\Ü")];
        let bytes = build(3, &entries);
        assert_eq!(extract(parse(&bytes).unwrap()).unwrap(), [PathBuf::from(r"C:\Ü"), PathBuf::from(r"C:\A")]);
        assert!(extract(parse(&bytes[..bytes.len()-10]).unwrap()).is_none());
        assert!(extract(parse(&build(9, &entries)).unwrap()).is_none());
    }

    #[cfg(windows)]
    #[test]
    fn extraction_ignores_shortcut_arguments_and_does_not_change_the_file() {
        use super::super::{fixture, read_destlist};
        let row = DestEntry { number: 1, pin: Some(0), path: r"C:\Work".into(), last_used: 0, uses: 0 };
        let link = fixture::L { target: Some(r"C:\Other".into()), args: Some("ignored".into()), ..Default::default() };
        let bytes = fixture::automatic_file(6, &[(row, Some(link))]);
        let before = bytes.clone();
        assert_eq!(extract(read_destlist(&bytes).unwrap().0).unwrap(), [PathBuf::from(r"C:\Work")]);
        assert_eq!(bytes, before);
    }

    #[test]
    fn rejects_remote_device_relative_and_stream_paths_before_io() {
        for bad in [r"\\server\dir", r"\\?\C:\dir", "ftp://a", "C:dir", r"C:\..\A", r"C:\A:stream", r"C:\nul.txt", r"C:\Lpt2"] {
            assert!(drive(Path::new(bad)).is_none());
        }
        assert_eq!(drive(Path::new(r"C:\A\")), Some(b'C'));
    }
}
