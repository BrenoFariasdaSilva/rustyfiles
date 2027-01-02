//! Starts that end in a crash soon after the saved tabs came back (issue 8143). The session is written as soon as the tabs change, so a
//! tab that ends the program was opened again by every start, and nothing but deleting the settings file got past it. After two such
//! starts in a row the tabs stay closed once.

use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// How long after the tabs came back a crash is put down to them.
const SOON: Duration = Duration::from_secs(60);
/// Crashes further back than this many seconds say nothing about this start.
const RECENT_S: u64 = 15 * 60;

static RESTORED: OnceLock<Instant> = OnceLock::new();

fn file() -> Option<PathBuf> {
    Some(crate::settings::app_dir()?.join("start-crashes.txt"))
}

fn now_s() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// The saved tabs are being opened.
pub(crate) fn tabs_restored() {
    let _ = RESTORED.set(Instant::now());
}

/// From the panic hook: notes the crash when it came soon after the tabs.
pub(crate) fn on_panic() {
    use std::io::Write;
    if RESTORED.get().is_some_and(|t| t.elapsed() < SOON)
        && let Some(f) = file()
        && let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(f)
    {
        let _ = writeln!(f, "{}", now_s());
    }
}

/// Whether the saved tabs are left out of this start. The notes are used up by it: the next start brings tabs back again.
pub(crate) fn take() -> bool {
    let Some(f) = file() else { return false };
    let Ok(text) = std::fs::read_to_string(&f) else { return false };
    let skip = crashed_twice(&text, now_s());
    if skip {
        log::warn!("two starts ended soon after the saved tabs were opened: this one starts at Home");
        let _ = std::fs::remove_file(&f);
    }
    skip
}

/// Two noted crashes that are recent. Pure.
fn crashed_twice(text: &str, now: u64) -> bool {
    text.lines().filter_map(|l| l.trim().parse::<u64>().ok()).filter(|&t| t <= now && now - t <= RECENT_S).count() >= 2
}

#[cfg(test)]
mod tests {
    use super::crashed_twice;

    #[test]
    fn two_recent_crashes_leave_the_tabs_out() {
        assert!(!crashed_twice("", 10_000));
        assert!(!crashed_twice("9990\n", 10_000));
        assert!(crashed_twice("9900\n9990\n", 10_000));
        assert!(!crashed_twice("100\n9990\n", 10_000), "an old crash counts for nothing");
        assert!(!crashed_twice("9990\nbroken\n20000\n", 10_000));
    }
}
