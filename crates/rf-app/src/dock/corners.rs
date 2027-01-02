//! The screen's bottom corners (issue 313): bottom left does what the Start button does, bottom right shows the desktop.
//!
//! The windows and the rules are `rf_win::dock::corners`; here they are kept up to date and their clicks are carried out. The dock's
//! changes call [`refresh`]; a slow watch calls it too, for the hide of Windows' taskbar taking force, which nothing announces.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use futures::StreamExt;
use gpui::*;
use rf_win::dock::corners::Corner;

use super::host::{self, MonId};

const WATCH_EVERY: Duration = Duration::from_secs(2);

/// False from [`stop`] on: an update still waiting in the message loop must not make the windows again.
static ON: AtomicBool = AtomicBool::new(false);
/// Counts queued refreshes and stops so a delayed closure cannot recreate corner windows after a newer update (for example,
/// returning to full screen) was already queued.
static SYNC_GEN: AtomicU64 = AtomicU64::new(0);

fn should_apply(on: bool, sync_gen: u64, current: u64) -> bool {
    on && sync_gen == current
}

/// The two tasks live as long as this.
struct Watch {
    _clicks: Task<()>,
    _slow: Task<()>,
}

impl Global for Watch {}

pub(super) fn start(cx: &mut App) {
    let (tx, mut clicks) = futures::channel::mpsc::unbounded::<(u32, Corner)>();
    // (called from a window procedure: it only passes the news on)
    rf_win::dock::corners::on_click(move |mon, corner| {
        let _ = tx.unbounded_send((mon, corner));
    });
    let heard = cx.spawn(async move |cx| {
        while let Some((mon, corner)) = clicks.next().await {
            cx.update(|cx| act(MonId(mon), corner, cx));
        }
    });
    let slow = cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(WATCH_EVERY).await;
            cx.update(refresh);
        }
    });
    ON.store(true, Ordering::Relaxed);
    cx.set_global(Watch { _clicks: heard, _slow: slow });
    refresh(cx);
}

/// Makes the corner windows what the docks want now. Safe before [`start`] and after [`stop`].
pub(super) fn refresh(cx: &mut App) {
    if !cx.has_global::<Watch>() {
        return;
    }
    let want = host::corner_monitors(cx);
    let sync_gen = SYNC_GEN.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
    // (window work from the message loop, not from inside this update)
    host::on_message_loop(cx, move || {
        if should_apply(ON.load(Ordering::Relaxed), sync_gen, SYNC_GEN.load(Ordering::Relaxed)) {
            rf_win::dock::corners::sync(&want);
        }
    });
}

fn act(mon: MonId, corner: Corner, cx: &mut App) {
    match corner {
        Corner::Start => {
            host::bring_up(mon, cx);
            super::left::press_start(mon, cx);
        }
        Corner::Desktop => crate::shell::keylayer::toggle_show_desktop(),
    }
}

pub(super) fn stop(cx: &mut App) {
    ON.store(false, Ordering::Relaxed);
    SYNC_GEN.fetch_add(1, Ordering::Relaxed);
    if cx.has_global::<Watch>() {
        drop(cx.remove_global::<Watch>());
    }
    rf_win::dock::corners::clear();
}

#[cfg(test)]
mod tests {
    use super::should_apply;

    #[test]
    fn only_the_latest_corner_sync_runs_while_active() {
        assert!(should_apply(true, 4, 4), "the latest queued update runs while active");
        assert!(!should_apply(true, 3, 4), "an older update is skipped after a newer one is queued");
        assert!(!should_apply(false, 4, 4), "no queued update runs after stopping");
    }
}
