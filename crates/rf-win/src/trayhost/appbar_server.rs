//! Where the taskbar is, told by rustyfiles' own `Shell_TrayWnd` when there is no Explorer to ask (shell mode).
//!
//! WHY (issue 4468): programs, and Windows' own notification banners, ask the taskbar where it stands with `SHAppBarMessage`
//! (`ABM_GETTASKBARPOS`, `ABM_GETSTATE`). The tray host passes those on to Explorer's taskbar; as the Windows shell there is none, so
//! nobody answered, every such call returned 0, and the banners came up at the very bottom of the screen, over the Dock, although the
//! Dock had reserved its band of the work area. The answer is that band: the part of the primary monitor the work area leaves out.
//!
//! It also keeps which program's bar hides itself at which screen edge ([`AutoHideBars`]). A bar has to ask for its edge first
//! (`ABM_SETAUTOHIDEBAR`), and with nobody to answer the 0 read as "another bar has it": PowerToys' Command Palette dock said
//! "Auto-hide unavailable" and stayed open.

use crate::tray_wire::Rect;
use crate::tray_wire::appbar::{AbMessage, AppBarRequest};

/// `ABE_*`: the edge a bar stands on.
const ABE_LEFT: u32 = 0;
const ABE_TOP: u32 = 1;
const ABE_RIGHT: u32 = 2;
const ABE_BOTTOM: u32 = 3;
/// `ABS_*`: what `ABM_GETSTATE` answers.
const ABS_AUTOHIDE: isize = 1;
const ABS_ALWAYSONTOP: isize = 2;

/// The band a reserved bar leaves between a monitor and its work area, as (edge, rectangle). `None`: the work area is the whole
/// monitor (the Dock hides by itself, or reserves nothing). Pure.
pub fn band_of(monitor: Rect, work: Rect) -> Option<(u32, Rect)> {
    let m = monitor;
    if work.bottom < m.bottom {
        Some((ABE_BOTTOM, Rect { left: m.left, top: work.bottom, right: m.right, bottom: m.bottom }))
    } else if work.top > m.top {
        Some((ABE_TOP, Rect { left: m.left, top: m.top, right: m.right, bottom: work.top }))
    } else if work.right < m.right {
        Some((ABE_RIGHT, Rect { left: work.right, top: m.top, right: m.right, bottom: m.bottom }))
    } else if work.left > m.left {
        Some((ABE_LEFT, Rect { left: m.left, top: m.top, right: work.left, bottom: m.bottom }))
    } else {
        None
    }
}

/// What `ABM_GETSTATE` answers: always on top, as Explorer's taskbar says, and hidden by itself when it holds no band. Pure.
pub fn state_of(band: Option<(u32, Rect)>) -> isize {
    ABS_ALWAYSONTOP | if band.is_none() { ABS_AUTOHIDE } else { 0 }
}

/// The question behind `SHQueryUserNotificationState`, "may a program show a notification now?": shell32 sends this message to the
/// taskbar and gives its answer back as the state.
///
/// WHY (Discord, 2026-12-30: "notification banners don't pop up, for Discord only, only as the shell"): with no Explorer to pass it
/// to, the answer was 0, which is no state at all. Discord shows its notifications only when the state is
/// [`QUNS_ACCEPTS_NOTIFICATIONS`] or the one of a full-screen Store app, so it never posted one.
const NOTIFICATION_STATE: u32 = 0x04EF;
/// A full-screen program is in front: notifications wait.
const QUNS_BUSY: isize = 2;
const QUNS_ACCEPTS_NOTIFICATIONS: isize = 5;

/// The answer to a message other than an `SHAppBarMessage` request with no Explorer to pass it to, or `None` for one this tray does
/// not answer.
pub fn answer_other(server: &dyn AppBarServer, msg: u32) -> Option<isize> {
    (msg == NOTIFICATION_STATE).then(|| if server.full_screen() { QUNS_BUSY } else { QUNS_ACCEPTS_NOTIFICATIONS })
}

/// A bar that hides itself at an edge of a monitor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct AutoHideBar {
    monitor: isize,
    edge: u32,
    hwnd: isize,
}

/// The bars that hide themselves, one per edge of a monitor, as Explorer's taskbar keeps them. A bar whose window is gone gives up
/// its edge at the next question: a program that crashed never says so.
#[derive(Default)]
pub struct AutoHideBars(parking_lot::Mutex<Vec<AutoHideBar>>);

impl AutoHideBars {
    /// The window of the bar at an edge, 0 for none.
    fn at(&self, server: &dyn AppBarServer, monitor: isize, edge: u32) -> isize {
        let mut bars = self.0.lock();
        bars.retain(|b| server.window_exists(b.hwnd));
        bars.iter().find(|b| b.monitor == monitor && b.edge == edge).map_or(0, |b| b.hwnd)
    }

    /// Gives the edge to a bar. `false`: another bar has it, or there is no such edge or window.
    fn take(&self, server: &dyn AppBarServer, bar: AutoHideBar) -> bool {
        if bar.edge > ABE_BOTTOM || !server.window_exists(bar.hwnd) {
            return false;
        }
        match self.at(server, bar.monitor, bar.edge) {
            0 => {
                self.0.lock().push(bar);
                true
            }
            holder => holder == bar.hwnd,
        }
    }

    /// Frees the edge a bar has. `false`: it did not have it.
    fn give_back(&self, bar: AutoHideBar) -> bool {
        let mut bars = self.0.lock();
        let before = bars.len();
        bars.retain(|b| *b != bar);
        bars.len() != before
    }

    /// Frees every edge of a window.
    fn forget(&self, hwnd: isize) {
        self.0.lock().retain(|b| b.hwnd != hwnd);
    }
}

/// The things only the window code can do (it talks to Windows; this module does not, see `scans` in mod.rs).
pub trait AppBarServer {
    /// The primary monitor's band ([`band_of`] of its monitor and work area).
    fn band(&self) -> Option<(u32, Rect)>;
    /// Writes the edge and the rectangle into the request's shared `APPBARDATA` (shell32 made it in this process: see
    /// `tray_wire::appbar`). `false`: it could not be opened.
    fn write(&self, req: &AppBarRequest, edge: u32, rect: Rect) -> bool;
    /// Whether the window in front is a full-screen program.
    fn full_screen(&self) -> bool;
    /// The monitor a rectangle is on, or the primary one for `None`.
    fn monitor(&self, rect: Option<Rect>) -> isize;
    fn window_exists(&self, hwnd: isize) -> bool;
}

/// The answer to an `SHAppBarMessage` request with no Explorer to pass it to, or `None` for one this tray does not answer.
pub fn answer(server: &dyn AppBarServer, bars: &AutoHideBars, req: &AppBarRequest) -> Option<isize> {
    // (the plain messages are about the primary monitor, the `EX` ones about the monitor in the rectangle)
    let bar = |rect| AutoHideBar { monitor: server.monitor(rect), edge: req.edge, hwnd: req.hwnd_handle() };
    let set = |bar| isize::from(if req.lparam != 0 { bars.take(server, bar) } else { bars.give_back(bar) });
    match req.message {
        AbMessage::GetAutoHideBar => Some(bars.at(server, server.monitor(None), req.edge)),
        AbMessage::GetAutoHideBarEx => Some(bars.at(server, server.monitor(Some(req.rect)), req.edge)),
        AbMessage::SetAutoHideBar => Some(set(bar(None))),
        AbMessage::SetAutoHideBarEx => Some(set(bar(Some(req.rect)))),
        AbMessage::Remove => {
            bars.forget(req.hwnd_handle());
            None
        }
        AbMessage::GetTaskbarPos => {
            let (edge, rect) = server.band()?;
            server.write(req, edge, rect).then_some(1)
        }
        AbMessage::GetState => Some(state_of(server.band())),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MON: Rect = Rect { left: 0, top: 0, right: 1920, bottom: 1080 };

    /// Issue 4468: the Dock reserves 48 px at the bottom; the taskbar's place is that band.
    #[test]
    fn the_band_is_what_the_work_area_leaves_out() {
        let work = Rect { left: 0, top: 0, right: 1920, bottom: 1032 };
        assert_eq!(band_of(MON, work), Some((ABE_BOTTOM, Rect { left: 0, top: 1032, right: 1920, bottom: 1080 })));
        let right = Rect { left: 0, top: 0, right: 1860, bottom: 1080 };
        assert_eq!(band_of(MON, right), Some((ABE_RIGHT, Rect { left: 1860, top: 0, right: 1920, bottom: 1080 })));
        assert_eq!(band_of(MON, MON), None, "nothing reserved: no band");
        // a monitor left of the primary's origin
        let m = Rect { left: -1920, top: 0, right: 0, bottom: 1080 };
        let w = Rect { left: -1920, top: 0, right: 0, bottom: 1040 };
        assert_eq!(band_of(m, w), Some((ABE_BOTTOM, Rect { left: -1920, top: 1040, right: 0, bottom: 1080 })));
    }

    #[derive(Default)]
    struct Fake(Option<(u32, Rect)>, std::cell::Cell<Option<(u32, Rect)>>, bool);
    impl AppBarServer for Fake {
        fn band(&self) -> Option<(u32, Rect)> {
            self.0
        }
        fn write(&self, _: &AppBarRequest, edge: u32, rect: Rect) -> bool {
            self.1.set(Some((edge, rect)));
            true
        }
        fn full_screen(&self) -> bool {
            self.2
        }
        // (two monitors: everything left of 0 is the second)
        fn monitor(&self, rect: Option<Rect>) -> isize {
            if rect.is_some_and(|r| r.left < 0) { 2 } else { 1 }
        }
        // (a window with an odd number is gone)
        fn window_exists(&self, hwnd: isize) -> bool {
            hwnd % 2 == 0
        }
    }

    fn request(message: AbMessage) -> AppBarRequest {
        let mut r = AppBarRequest::parse(&crate::tray_wire::appbar::tests_support::golden_v3()).unwrap();
        r.message = message;
        r
    }

    #[test]
    fn the_taskbar_position_and_state_are_answered_from_the_band() {
        let band = Some((ABE_BOTTOM, Rect { left: 0, top: 1032, right: 1920, bottom: 1080 }));
        let s = Fake(band, Default::default(), false);
        assert_eq!(answer(&s, &AutoHideBars::default(), &request(AbMessage::GetTaskbarPos)), Some(1));
        assert_eq!(s.1.get(), band, "the band is written into the shared block");
        assert_eq!(answer(&s, &AutoHideBars::default(), &request(AbMessage::GetState)), Some(ABS_ALWAYSONTOP));
        assert_eq!(answer(&s, &AutoHideBars::default(), &request(AbMessage::New)), None, "a registration is not ours to answer");
        let none = Fake::default();
        assert_eq!(answer(&none, &AutoHideBars::default(), &request(AbMessage::GetTaskbarPos)), None, "no band: nothing to tell");
        assert_eq!(answer(&none, &AutoHideBars::default(), &request(AbMessage::GetState)), Some(ABS_ALWAYSONTOP | ABS_AUTOHIDE));
    }

    /// Discord asks this before every notification and takes only 5 and 7 for a yes; the answer was 0.
    #[test]
    fn notifications_are_welcome_unless_a_full_screen_program_is_in_front() {
        assert_eq!(answer_other(&Fake::default(), 0x04EF), Some(5));
        assert_eq!(answer_other(&Fake(None, Default::default(), true), 0x04EF), Some(2));
        assert_eq!(answer_other(&Fake::default(), 0x04F0), None, "no other message is answered");
    }

    #[test]
    fn the_state_says_auto_hide_only_without_a_band() {
        assert_eq!(state_of(Some((ABE_BOTTOM, MON))), ABS_ALWAYSONTOP);
        assert_eq!(state_of(None), ABS_ALWAYSONTOP | ABS_AUTOHIDE);
    }

    const SECOND: Rect = Rect { left: -1920, top: 0, right: 0, bottom: 1080 };

    fn bar_request(message: AbMessage, hwnd: u32, edge: u32, rect: Rect, on: bool) -> AppBarRequest {
        AppBarRequest { hwnd, edge, rect, lparam: i64::from(on), ..request(message) }
    }

    /// PowerToys' Command Palette dock asks for the top edge before it hides itself, and stays open at a 0.
    #[test]
    fn a_bar_gets_a_free_edge_and_keeps_it_until_it_gives_it_back() {
        let (s, bars) = (Fake::default(), AutoHideBars::default());
        let set = |hwnd, edge, rect, on| answer(&s, &bars, &bar_request(AbMessage::SetAutoHideBarEx, hwnd, edge, rect, on));
        let get = |edge, rect| answer(&s, &bars, &bar_request(AbMessage::GetAutoHideBarEx, 0, edge, rect, false));
        assert_eq!(get(ABE_TOP, MON), Some(0), "free");
        assert_eq!(set(100, ABE_TOP, MON, true), Some(1));
        assert_eq!(set(100, ABE_TOP, MON, true), Some(1), "asking again is fine");
        assert_eq!(get(ABE_TOP, MON), Some(100));
        assert_eq!(set(200, ABE_TOP, MON, true), Some(0), "another bar has it");
        assert_eq!(set(200, ABE_TOP, MON, false), Some(0), "and only that bar gives it back");
        assert_eq!(set(200, ABE_BOTTOM, MON, true), Some(1), "another edge");
        assert_eq!(set(200, ABE_TOP, SECOND, true), Some(1), "another monitor");
        assert_eq!(set(100, ABE_TOP, MON, false), Some(1));
        assert_eq!(get(ABE_TOP, MON), Some(0));
        assert_eq!(set(300, 4, MON, true), Some(0), "no such edge");
    }

    #[test]
    fn the_plain_messages_are_about_the_primary_monitor() {
        let (s, bars) = (Fake::default(), AutoHideBars::default());
        assert_eq!(answer(&s, &bars, &bar_request(AbMessage::SetAutoHideBar, 100, ABE_TOP, SECOND, true)), Some(1), "the rectangle is not read");
        assert_eq!(answer(&s, &bars, &bar_request(AbMessage::GetAutoHideBar, 0, ABE_TOP, SECOND, false)), Some(100));
        assert_eq!(answer(&s, &bars, &bar_request(AbMessage::GetAutoHideBarEx, 0, ABE_TOP, MON, false)), Some(100));
        assert_eq!(answer(&s, &bars, &bar_request(AbMessage::GetAutoHideBarEx, 0, ABE_TOP, SECOND, false)), Some(0));
    }

    #[test]
    fn an_edge_is_free_again_when_its_bar_is_removed_or_gone() {
        let (s, bars) = (Fake::default(), AutoHideBars::default());
        let set = |hwnd| answer(&s, &bars, &bar_request(AbMessage::SetAutoHideBarEx, hwnd, ABE_TOP, MON, true));
        assert_eq!(set(100), Some(1));
        assert_eq!(answer(&s, &bars, &bar_request(AbMessage::Remove, 100, 0, MON, false)), None, "answered as before");
        assert_eq!(set(200), Some(1));
        bars.0.lock()[0].hwnd = 201; // (its program crashed)
        assert_eq!(set(100), Some(1));
        assert_eq!(set(301), Some(0), "a window that is gone gets no edge");
    }
}
