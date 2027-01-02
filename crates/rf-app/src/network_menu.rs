//! The Network entry: the Windows windows its right click menu starts, the FTP connections it lists, and the God Mode folder
//! the sidebar can put under it. The menu itself is `Workspace::network_menu_at`; what can be decided without a window is here.

use std::path::{Path, PathBuf};

/// Whether `loc` is Windows' Network folder (the sidebar's Network entry, and the crumb of a computer inside it).
pub fn is_network_root(loc: &rf_core::Location) -> bool {
    matches!(loc, rf_core::Location::Shell { parsing, .. } if parsing.trim_end_matches('\\').eq_ignore_ascii_case(rf_win::shellfolder::NETWORK))
}

/// `target` as an address the app's own FTP client opens (`ftp://host/dir`), when it is one: a network location made with Windows'
/// "Add a network location" wizard keeps the site as `ftp://…` (the shell may hand it back with backslashes). SFTP and FTPS count
/// too. Pure.
pub fn ftp_address(target: &Path) -> Option<PathBuf> {
    let s = target.to_string_lossy().replace('\\', "/");
    let (scheme, rest) = s.split_once(':')?;
    let scheme = scheme.to_ascii_lowercase();
    if !matches!(scheme.as_str(), "ftp" | "ftps" | "sftp") {
        return None;
    }
    let rest = rest.trim_start_matches('/');
    (!rest.is_empty()).then(|| PathBuf::from(format!("{scheme}://{rest}")))
}

/// Whether `p` is a whole FTP or SFTP server (`ftp://host:2221/`), with nothing in it named. Deleting that deletes everything the server
/// lets the user delete (issue 8853). `Path::parent` does not tell it: it takes `ftp:` for the folder above. Pure.
pub fn is_server_root(p: &Path) -> bool {
    ftp_address(p).is_some_and(|url| url.to_string_lossy().split_once("://").is_some_and(|(_, rest)| !rest.trim_end_matches('/').contains('/')))
}

/// Two Windows network locations can open the same address. The row the user clicked
/// tells us which shortcut to remove, even when the address is also pinned (issue 8853).
#[cfg(any(windows, test))]
pub fn location_to_remove(shortcuts: &[(String, PathBuf)], path: &Path, row: Option<&str>, is_pinned: bool) -> Option<String> {
    if let Some(name) = row {
        return Some(name.to_string());
    }
    if is_pinned {
        return None;
    }
    shortcuts.iter().find(|(_, target)| target == path).map(|(name, _)| name.clone())
}

/// The FTP connections the user has: the network locations that point at an FTP site, then the FTP folders pinned in the sidebar,
/// each once. (name to show, address to open). The name never carries a password. Pure.
pub fn ftp_connections(shortcuts: &[(String, PathBuf)], pins: &[PathBuf]) -> Vec<(String, PathBuf)> {
    let mut out: Vec<(String, PathBuf)> = Vec::new();
    let mut add = |name: String, url: PathBuf| {
        if !out.iter().any(|(_, u)| u.to_string_lossy().eq_ignore_ascii_case(&url.to_string_lossy())) {
            out.push((name, url));
        }
    };
    for (name, target) in shortcuts {
        if let Some(url) = ftp_address(target) {
            add(name.clone(), url);
        }
    }
    for pin in pins {
        if let Some(url) = ftp_address(pin) {
            let shown = rf_core::history::redact_credentials(&url.to_string_lossy());
            add(shown, url);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_ftp_location_is_told_from_a_folder() {
        assert_eq!(ftp_address(Path::new("ftp://host/pub")), Some(PathBuf::from("ftp://host/pub")));
        assert_eq!(ftp_address(Path::new(r"ftp:\\host\pub")), Some(PathBuf::from("ftp://host/pub")));
        assert_eq!(ftp_address(Path::new("FTPS://host")), Some(PathBuf::from("ftps://host")));
        assert_eq!(ftp_address(Path::new("sftp://u@host:22/home")), Some(PathBuf::from("sftp://u@host:22/home")));
        assert_eq!(ftp_address(Path::new(r"\\server\share")), None);
        assert_eq!(ftp_address(Path::new(r"C:\ftp")), None);
        assert_eq!(ftp_address(Path::new("https://host/x")), None);
        assert_eq!(ftp_address(Path::new("ftp://")), None);
    }

    #[test]
    fn a_whole_server_is_told_from_a_folder_on_it() {
        for root in ["ftp://192.0.2.1:2221/", "ftp://host", r"ftp:\\host\", "sftp://u@host:22/", "FTPS://host//"] {
            assert!(is_server_root(Path::new(root)), "{root}");
        }
        for inside in ["ftp://host/pub", "ftp://host/pub/", "sftp://u@host:22/home", r"\\server\share", r"C:\ftp"] {
            assert!(!is_server_root(Path::new(inside)), "{inside}");
        }
    }

    #[test]
    fn removing_the_second_location_keeps_the_first_one_at_the_same_address() {
        let path = PathBuf::from("ftp://example.test/");
        let places = vec![("First".to_string(), path.clone()), ("Second".to_string(), path.clone())];
        assert_eq!(location_to_remove(&places, &path, Some("Second"), false).as_deref(), Some("Second"));
    }

    #[test]
    fn a_network_location_and_a_pin_to_it_have_their_own_menus() {
        let path = PathBuf::from("ftp://example.test/");
        let places = vec![("Work".to_string(), path.clone())];
        assert_eq!(location_to_remove(&places, &path, Some("Work"), true).as_deref(), Some("Work"));
        assert_eq!(location_to_remove(&places, &path, None, true), None);
        assert_eq!(location_to_remove(&places, &path, None, false).as_deref(), Some("Work"));
        assert_eq!(location_to_remove(&places, Path::new("ftp://other.test/"), None, false), None);
    }

    #[test]
    fn connections_are_listed_once_and_without_a_password() {
        let shortcuts = vec![
            ("Site".to_string(), PathBuf::from("ftp://a.example/pub")),
            ("Share".to_string(), PathBuf::from(r"\\nas\share")),
        ];
        let pins = vec![PathBuf::from("ftp://a.example/PUB"), PathBuf::from("ftp://me:secret@b.example/x"), PathBuf::from(r"C:\Users")];
        let got = ftp_connections(&shortcuts, &pins);
        assert_eq!(got.len(), 2, "{got:?}");
        assert_eq!(got[0].0, "Site");
        assert_eq!(got[1].0, "ftp://me@b.example/x");
        assert_eq!(got[1].1, PathBuf::from("ftp://me:secret@b.example/x"), "the address keeps what opens it");
        assert!(ftp_connections(&[], &[]).is_empty());
    }

    #[test]
    fn the_network_folder_is_told_by_its_parsing_name() {
        let net = |p: &str| rf_core::Location::Shell { parsing: p.into(), name: String::new() };
        assert!(is_network_root(&net(rf_win::shellfolder::NETWORK)));
        assert!(is_network_root(&net("::{f02c1a0d-be21-4350-88b0-7367fc96ef3c}")));
        assert!(!is_network_root(&net("::{ED7BA470-8E54-465E-825C-99712043E01C}")));
    }
}
