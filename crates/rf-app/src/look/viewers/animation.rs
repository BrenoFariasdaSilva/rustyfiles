//! Plays an animated GIF, PNG or WebP in the picture viewer while the rest of it is still being decoded.
//!
//! A thread of its own decodes a little ahead of what is on screen. Every frame stays in memory for the next rounds as long as the
//! film is small enough ([`KEEP_BYTES`]); of a longer one only the frames about to be shown are kept, and it is decoded again in
//! every round.
//!
//! WHY. The viewer decoded the whole film before it showed its first frame (100 frames of WebP at 1920×1080: 2 seconds), and cut a
//! film off where its frames filled the limit.

use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use gpui::RenderImage;
use rf_win::look::decode::Animation;

use super::image::{MAX_SIDE, invert_pixels, render_image_owned, see_through, shown_for, turn_pixels};

/// All frames of a film together: up to this many bytes and this many frames they are kept.
const KEEP_BYTES: usize = 768 << 20;
const KEEP_FRAMES: usize = 4096;
/// How much is decoded ahead of the frame on screen; [`AHEAD_FRAMES`] of them at least, however big they are.
const AHEAD_BYTES: usize = 64 << 20;
const AHEAD_FRAMES: usize = 3;
/// How soon to look again for a frame that is due and not decoded yet.
const NOT_READY: Duration = Duration::from_millis(5);
/// Further behind than this (the PC slept) the film goes on from where it is instead of running after its time.
const TOO_LATE: Duration = Duration::from_secs(1);

struct Shot {
    image: Arc<RenderImage>,
    ms: u32,
    bytes: usize,
    /// One can see through it somewhere.
    clear: bool,
}

/// The frames decoded so far and the one that is on screen.
struct Reel {
    shots: VecDeque<Shot>,
    /// The one on screen, counted in `shots`.
    at: usize,
    /// When it was due.
    since: Instant,
    kept: usize,
    /// How many frames the file seems to have; 0 when that is not known.
    expected: usize,
    /// Too long to be kept: what has been shown goes, and the film is decoded round after round.
    long: bool,
    /// Every frame there will be is in `shots`.
    ended: bool,
    stop: bool,
}

/// What a look at the clock brought.
#[derive(Default)]
pub(super) struct Step {
    /// Another picture than before, and whether one can see through it.
    pub shown: Option<(Arc<RenderImage>, bool)>,
    /// Frames that will not be shown again.
    pub gone: Vec<Arc<RenderImage>>,
    /// How long until the next look; `None` when nothing will change any more.
    pub wait: Option<Duration>,
}

fn too_long(bytes: usize, frames: usize) -> bool {
    bytes > KEEP_BYTES || frames > KEEP_FRAMES
}

impl Reel {
    fn new(now: Instant, expected: usize) -> Self {
        Self { shots: VecDeque::new(), at: 0, since: now, kept: 0, expected, long: false, ended: false, stop: false }
    }

    fn push(&mut self, shot: Shot) {
        self.kept += shot.bytes;
        // All frames are of one size, so the first one tells whether the film will fit.
        self.long |= too_long(self.kept, self.shots.len() + 1) || too_long(shot.bytes.saturating_mul(self.expected), self.expected);
        self.shots.push_back(shot);
    }

    /// A round of a long film is over, with so many frames of so many bytes in all. If they fit after all (the file is broken and had
    /// fewer than expected), they are kept from here on. Returns how many frames from the start are missing then.
    fn fits_after_all(&mut self, frames: usize, bytes: usize) -> Option<usize> {
        if !self.long || too_long(bytes, frames) {
            return None;
        }
        (self.long, self.expected) = (false, 0);
        // (the round's last frames are here, up to its end: with the first ones after them the film is whole)
        Some(frames.saturating_sub(self.shots.len()))
    }

    /// Whether the decoder is far enough ahead.
    fn full(&self) -> bool {
        let ahead = self.shots.len().saturating_sub(self.at + 1);
        ahead >= AHEAD_FRAMES && self.shots.iter().skip(self.at + 1).map(|s| s.bytes).sum::<usize>() >= AHEAD_BYTES
    }

    /// The frame after the one on screen, if there is one yet.
    fn next(&self) -> Option<usize> {
        let next = self.at + 1;
        if next < self.shots.len() {
            Some(next)
        } else {
            (self.ended && !self.long && self.shots.len() > 1).then_some(0)
        }
    }

    /// How long the frame on screen stays.
    fn time(&self) -> Duration {
        Duration::from_millis(self.shots.get(self.at).map_or(1, |s| s.ms.max(1)) as u64)
    }

    /// Goes to the frame whose turn it is at `now`: past the ones whose time is over, never to one before its time.
    ///
    /// WHY by the film's own time and not one wait after another: Windows rounds a wait up to its next clock tick (15.6 ms), so 25
    /// frames a second played at 21.
    fn step(&mut self, now: Instant) -> Step {
        let mut step = Step::default();
        if now.saturating_duration_since(self.since + self.time()) > TOO_LATE {
            self.since = now.checked_sub(self.time()).unwrap_or(now);
        }
        let from = self.at;
        while now >= self.since + self.time() {
            let Some(next) = self.next() else { break };
            self.since += self.time();
            self.at = next;
        }
        if self.at != from {
            step.shown = self.shots.get(self.at).map(|s| (s.image.clone(), s.clear));
        }
        if self.long {
            for shot in self.shots.drain(..self.at) {
                self.kept -= shot.bytes;
                step.gone.push(shot.image);
            }
            self.at = 0;
        }
        let over = self.ended && self.next().is_none();
        step.wait = (!over).then(|| (self.since + self.time()).saturating_duration_since(now).max(NOT_READY));
        step
    }
}

struct Shared {
    reel: Mutex<Reel>,
    /// A frame came, one was shown, or the film was stopped.
    turn: Condvar,
}

impl Shared {
    fn reel(&self) -> MutexGuard<'_, Reel> {
        self.reel.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn wait<'a>(&self, reel: MutexGuard<'a, Reel>) -> MutexGuard<'a, Reel> {
        self.turn.wait(reel).unwrap_or_else(|e| e.into_inner())
    }

    fn decode(&self, film: &Animation, quarters: u8, invert: bool) {
        let mut wanted = usize::MAX;
        loop {
            let (mut frames, mut all) = (0, 0);
            for (mut b, ms) in film.frames(MAX_SIDE).take(wanted) {
                if self.reel().stop {
                    return;
                }
                if quarters != 0 {
                    b = turn_pixels(b, quarters);
                }
                if invert {
                    invert_pixels(&mut b.data);
                }
                let (bytes, clear) = (b.data.len(), see_through(&b.data));
                let Some(image) = render_image_owned(b) else { break };
                frames += 1;
                all += bytes;
                let mut reel = self.reel();
                if reel.stop {
                    return;
                }
                reel.push(Shot { image, ms: shown_for(ms), bytes, clear });
                self.turn.notify_all();
                while reel.full() && !reel.stop {
                    reel = self.wait(reel);
                }
            }
            let mut reel = self.reel();
            if !reel.stop && frames > 0 && let Some(missing) = reel.fits_after_all(frames, all) {
                wanted = missing;
                if missing > 0 {
                    continue;
                }
            }
            if reel.stop || !reel.long || frames == 0 {
                reel.ended = true;
                self.turn.notify_all();
                return;
            }
        }
    }
}

pub(super) struct Player(Arc<Shared>);

impl Player {
    /// Starts the film in `path`, each frame turned by `quarters` and its colours inverted when `invert` is set. Returns when the
    /// first two frames are there (or the only one), so not on the UI thread; `None` when the file is no animation.
    pub fn start(path: &Path, quarters: u8, invert: bool) -> Option<Self> {
        let film = Animation::open(path)?;
        let shared = Arc::new(Shared { reel: Mutex::new(Reel::new(Instant::now(), film.expected())), turn: Condvar::new() });
        let player = Self(shared.clone());
        std::thread::Builder::new().name("look-animation".into()).spawn(move || shared.decode(&film, quarters, invert)).ok()?;
        let mut reel = player.0.reel();
        while reel.shots.len() < 2 && !reel.ended {
            reel = player.0.wait(reel);
        }
        reel.since = Instant::now();
        let empty = reel.shots.is_empty();
        drop(reel);
        (!empty).then_some(player)
    }

    /// The frame it is at, and whether one can see through it.
    pub fn shown(&self) -> Option<(Arc<RenderImage>, bool)> {
        let reel = self.0.reel();
        reel.shots.get(reel.at).map(|s| (s.image.clone(), s.clear))
    }

    /// Moves on to the frame whose turn it is.
    pub fn step(&self, now: Instant) -> Step {
        let step = self.0.reel().step(now);
        self.0.turn.notify_all();
        step
    }

    /// Whether `image` is one of its frames that will be shown (again).
    pub fn keeps(&self, image: &Arc<RenderImage>) -> bool {
        self.0.reel().shots.iter().any(|s| Arc::ptr_eq(&s.image, image))
    }

    /// Ends the film; its frames come back so that the GPU can let go of them.
    pub fn stop(self) -> Vec<Arc<RenderImage>> {
        let mut reel = self.0.reel();
        reel.stop = true;
        reel.shots.drain(..).map(|s| s.image).collect()
    }
}

/// The decoder stops after the frame it is at, or at once when it was waiting.
impl Drop for Player {
    fn drop(&mut self) {
        self.0.reel().stop = true;
        self.0.turn.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use rf_win::thumbs::Bgra;

    use super::{AHEAD_BYTES, KEEP_BYTES, Reel, Shot};

    fn shot(ms: u32, bytes: usize) -> Shot {
        let image = super::render_image_owned(Bgra { width: 1, height: 1, data: vec![0; 4] }).unwrap();
        Shot { image, ms, bytes, clear: false }
    }

    fn reel(count: usize, bytes: usize, ended: bool) -> (Reel, Instant) {
        let now = Instant::now();
        let mut r = Reel::new(now, 0);
        (0..count).for_each(|_| r.push(shot(40, bytes)));
        r.ended = ended;
        (r, now)
    }

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn late_looks_at_the_clock_do_not_slow_the_film() {
        let (mut r, t) = reel(100, 4, true);
        // looked at every 47 ms, as Windows' clock ticks: after 1034 ms the 26th frame, not the 23rd
        (1..=22).for_each(|n| drop(r.step(t + ms(47 * n))));
        assert_eq!(r.at, 25);
        let step = r.step(t + ms(1039));
        assert!(step.shown.is_none(), "the next one's time is 1040");
        assert_eq!(step.wait, Some(ms(5)), "looked for again no sooner than in 5 ms");
    }

    #[test]
    fn a_kept_film_goes_round_and_a_frame_not_decoded_yet_is_waited_for() {
        let (mut r, t) = reel(3, 4, false);
        assert!(r.step(t + ms(130)).shown.is_some());
        assert_eq!(r.at, 2, "the fourth is not there yet");
        r.push(shot(40, 4));
        r.ended = true;
        r.step(t + ms(131));
        assert_eq!(r.at, 3, "it is shown at once, though late");
        r.step(t + ms(165));
        assert_eq!((r.at, r.shots.len()), (0, 4));
    }

    #[test]
    fn after_a_long_sleep_the_film_goes_on_from_where_it_was() {
        let (mut r, t) = reel(100, 4, true);
        r.step(t + Duration::from_secs(3600));
        assert_eq!(r.at, 1);
    }

    #[test]
    fn a_film_of_one_frame_is_not_looked_at_again() {
        let (mut r, t) = reel(1, 4, true);
        assert!(r.step(t + ms(50)).wait.is_none());
        r.ended = false;
        assert!(r.step(t + ms(50)).wait.is_some(), "another may still come");
    }

    #[test]
    fn a_long_film_lets_go_of_what_was_shown() {
        let big = KEEP_BYTES / 10;
        let (mut r, t) = reel(11, big, false);
        assert!(r.long && r.full());
        let gone: usize = (1..=9).map(|n| r.step(t + ms(40 * n)).gone.len()).sum();
        assert_eq!((gone, r.shots.len(), r.kept), (9, 2, 2 * big));
        assert!(!r.full(), "the decoder goes on");
        assert!(r.step(t + ms(400)).shown.is_some());
        assert!(r.step(t + ms(440)).shown.is_none(), "it does not go back to a frame that is gone");
        assert_eq!(r.shots.len(), 1);
    }

    #[test]
    fn a_film_known_to_be_long_lets_go_from_the_start() {
        let (big, t) = (KEEP_BYTES / 10, Instant::now());
        let mut r = Reel::new(t, 11);
        (0..3).for_each(|_| r.push(shot(40, big)));
        assert!(r.long);
        assert_eq!((r.step(t + ms(40)).gone.len(), r.kept), (1, 2 * big));
        let mut r = Reel::new(t, 10);
        r.push(shot(40, big));
        assert!(!r.long, "ten of them fit");
        let mut r = Reel::new(t, usize::MAX);
        r.push(shot(40, big));
        assert!(r.long);
    }

    #[test]
    fn a_film_with_fewer_frames_than_expected_is_kept_after_its_first_round() {
        let (big, t) = (KEEP_BYTES / 10, Instant::now());
        let mut r = Reel::new(t, 1000);
        let film: Vec<Shot> = (0..5).map(|_| shot(40, big)).collect();
        let images: Vec<_> = film.iter().map(|s| s.image.clone()).collect();
        film.into_iter().for_each(|s| r.push(s));
        (1..=3).for_each(|n| drop(r.step(t + ms(40 * n))));
        assert_eq!(r.fits_after_all(11, 11 * big), None, "too long indeed");
        assert_eq!(r.fits_after_all(5, 5 * big), Some(3), "the last two are still there");
        images[..3].iter().for_each(|i| r.push(Shot { image: i.clone(), ms: 40, bytes: big, clear: false }));
        r.ended = true;
        let order: Vec<usize> = (4..=14)
            .map(|n| r.step(t + ms(40 * n)).shown.unwrap().0)
            .map(|s| images.iter().position(|i| std::sync::Arc::ptr_eq(i, &s)).unwrap())
            .collect();
        assert_eq!(order, [4, 0, 1, 2, 3, 4, 0, 1, 2, 3, 4], "in order, round after round, none decoded again");
    }

    #[test]
    fn the_decoder_stays_a_little_ahead() {
        let (mut r, t) = reel(3, AHEAD_BYTES, false);
        assert!(!r.full(), "three frames ahead, however big they are");
        r.push(shot(40, AHEAD_BYTES));
        assert!(r.full());
        r.step(t + ms(40));
        assert!(!r.full());
    }

    #[test]
    #[cfg(windows)]
    fn a_frame_without_a_time_of_its_own_stays_as_long_as_in_a_browser() {
        let gif = std::env::temp_dir().join(format!("rf-frame-times-{}.gif", std::process::id()));
        let mut enc = image::codecs::gif::GifEncoder::new(std::fs::File::create(&gif).unwrap());
        for (i, time) in [0, 10, 20, 40].into_iter().enumerate() {
            let img = image::RgbaImage::from_pixel(8, 8, image::Rgba([i as u8 * 60, 0, 0, 255]));
            enc.encode_frame(image::Frame::from_parts(img, 0, 0, image::Delay::from_numer_denom_ms(time, 1))).unwrap();
        }
        drop(enc);
        let player = super::Player::start(&gif, 0, false).unwrap();
        let until = Instant::now() + Duration::from_secs(10);
        while !player.0.reel().ended {
            assert!(Instant::now() < until, "the film does not end");
            std::thread::sleep(ms(5));
        }
        let times: Vec<u32> = player.0.reel().shots.iter().map(|s| s.ms).collect();
        assert_eq!(times, [100, 100, 20, 40]);
        player.stop();
        std::fs::remove_file(gif).unwrap();
    }

    /// The decoder's thread holds the other half of `Shared`: it is gone soon after the player.
    #[test]
    #[cfg(windows)]
    fn a_stopped_film_ends_its_thread() {
        let data = |name: &str| std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../rf-win/tests/data/look").join(name);
        let player = super::Player::start(&data("anim.gif"), 1, true).unwrap();
        assert!(player.shown().is_some());
        let shared = std::sync::Arc::downgrade(&player.0);
        assert!(player.stop().len() >= 2);
        let until = Instant::now() + Duration::from_secs(10);
        while shared.upgrade().is_some() {
            assert!(Instant::now() < until, "the thread is still there");
            std::thread::sleep(ms(5));
        }
        assert!(super::Player::start(&data("a.png"), 0, false).is_none());
    }
}
