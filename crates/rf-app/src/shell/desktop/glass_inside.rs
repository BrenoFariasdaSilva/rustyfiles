//! What a glass folder (`glass_icon`) has in it: the pictures of a few of its files, and for a shortcut the folder it leads to.
//! Read on a worker. Nothing here goes to the network or reads a file that is only online.

use std::cmp::Reverse;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rf_win::thumbs::{Kind, get_image};

use super::glass_icon::Paper;

/// How many names of a folder are looked at. The papers are a hint, not a listing.
const LOOK: usize = 400;
/// No further picture is asked for after this long: the other folders wait for their turn.
const PATIENCE: Duration = Duration::from_secs(2);

/// The folder a shortcut leads to, when it is drawn as a plain folder: not one on the network, no icon chosen for the shortcut or for the
/// folder itself.
fn folder_of(link: &Path) -> Option<PathBuf> {
    let to = rf_win::shortcut::resolve(link).ok()?;
    if !to.icon.is_empty() || to.target.as_os_str().is_empty() || rf_win::drives::is_network_path(&to.target) {
        return None;
    }
    let m = std::fs::metadata(&to.target).ok().filter(|m| m.is_dir())?;
    let own = rf_win::thumbs::folder_has_own_icon(m.file_attributes()) && rf_win::folder_custom::folder_icon(&to.target).is_some();
    (!own).then_some(to.target)
}

/// The papers of the folder at `path`, or of the one the shortcut at `path` leads to (`None`: it leads to no plain folder). `count`:
/// how many at most, `px`: how big their pictures are.
pub fn look(path: &Path, link: bool, count: usize, px: u32) -> Option<Vec<Paper>> {
    let folder = if link { folder_of(path)? } else { path.to_path_buf() };
    if count == 0 || rf_win::drives::is_network_path(&folder) || rf_win::thumbs::is_online_only_path(&folder) {
        return Some(Vec::new());
    }
    let started = Instant::now();
    Some(names(&folder).iter().take_while(|_| started.elapsed() < PATIENCE).filter_map(|p| paper_of(p, px)).take(count).collect())
}

/// What may look out of the folder, the best first: pictures and films, then other files, then folders; the newest first.
fn names(folder: &Path) -> Vec<PathBuf> {
    const HIDDEN_OR_SYSTEM: u32 = 0x2 | 0x4;
    let Ok(all) = std::fs::read_dir(folder) else { return Vec::new() };
    let mut found: Vec<_> = all
        .take(LOOK)
        .flatten()
        .filter_map(|e| {
            let m = e.metadata().ok()?;
            let attrs = m.file_attributes();
            if attrs & HIDDEN_OR_SYSTEM != 0 || rf_win::propcols::is_online_only(attrs) {
                return None;
            }
            let path = e.path();
            Some(((m.is_dir(), !shows_itself(&path), Reverse(m.last_write_time())), path))
        })
        .collect();
    found.sort();
    found.truncate(8);
    found.into_iter().map(|(_, p)| p).collect()
}

fn shows_itself(p: &Path) -> bool {
    const FILMS: [&str; 6] = ["mp4", "mkv", "mov", "avi", "webm", "m4v"];
    rf_win::fileactions::is_image(p) || p.extension().is_some_and(|e| FILMS.iter().any(|f| e.eq_ignore_ascii_case(f)))
}

pub(super) fn paper_of(path: &Path, px: u32) -> Option<Paper> {
    let own = if shows_itself(path) { Kind::Thumbnail } else { Kind::ThumbnailOnly };
    // (a folder's own picture would be a folder with papers again)
    if !path.is_dir()
        && let Ok(picture) = get_image(path, px, own)
    {
        return Some(Paper { picture, photo: true });
    }
    get_image(path, (px / 3).max(32), Kind::Icon).ok().map(|picture| Paper { picture, photo: false })
}

#[cfg(test)]
mod tests {
    use super::{look, names};

    /// An empty folder of its own, gone at the end.
    struct Scratch(std::path::PathBuf);
    impl Scratch {
        fn new(name: &str) -> Scratch {
            let p = std::env::temp_dir().join(format!("rf-glass-inside-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            Scratch(p)
        }
        fn path(&self) -> &std::path::Path {
            &self.0
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn pictures_come_first_then_files_then_folders() {
        let t = Scratch::new("order");
        std::fs::create_dir(t.path().join("a folder")).unwrap();
        for n in ["notes.txt", "photo.png", "film.MP4"] {
            std::fs::write(t.path().join(n), b"").unwrap();
        }
        let got: Vec<String> = names(t.path()).iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
        assert_eq!(got.len(), 4);
        assert!(got[..2].contains(&"photo.png".into()) && got[..2].contains(&"film.MP4".into()), "{got:?}");
        assert_eq!(got[2..], ["notes.txt".to_string(), "a folder".to_string()]);
    }

    #[test]
    fn a_text_file_is_a_page_with_its_icon_on_a_thread_of_its_own() {
        let t = Scratch::new("page");
        std::fs::write(t.path().join("notes.txt"), b"hello").unwrap();
        let folder = t.path().to_path_buf();
        let papers = std::thread::spawn(move || look(&folder, false, 3, 96)).join().unwrap().unwrap();
        assert_eq!(papers.len(), 1);
        assert!(papers[0].picture.width > 0);
    }

    #[test]
    fn an_empty_or_missing_folder_has_no_papers_and_a_shortcut_to_a_file_is_no_folder() {
        let t = Scratch::new("links");
        assert!(look(t.path(), false, 3, 64).is_some_and(|p| p.is_empty()));
        assert!(look(&t.path().join("gone"), false, 3, 64).is_some_and(|p| p.is_empty()));
        let file = t.path().join("a.txt");
        std::fs::write(&file, b"x").unwrap();
        let (to_file, to_folder) = (t.path().join("file.lnk"), t.path().join("folder.lnk"));
        rf_win::shortcut::create(&to_file, &file).unwrap();
        rf_win::shortcut::create(&to_folder, t.path()).unwrap();
        assert!(look(&to_file, true, 0, 64).is_none());
        assert!(look(&to_folder, true, 0, 64).is_some());
    }
}
