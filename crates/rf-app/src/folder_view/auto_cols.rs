//! Details columns that are as wide as what they show.
//!
//! WHY (the header of a list some 900 px wide looked uneven): every column had one width whatever stood in it, 150 px for a
//! date, 150 for the type, 130 for the tags, 100 for the size. So "Tür" was followed by a hole before the right-aligned size, the tag
//! column was a stretch of nothing in a folder without a tagged file, and the name, the one column that never has enough room, was
//! squeezed to pay for it.
//!
//! WHAT IS DONE. A column that nobody has dragged is AUTOMATIC: its width is its widest text in this listing (measured with the font
//! and size the list really uses), never less than its heading needs, plus the same air towards the next column for every column.
//! What the name column gets is everything that is left. And the tag column is shown only in a folder that has a tagged item, the
//! way the Git column is shown only inside a repository.
//!
//! WHICH COLUMN IS AUTOMATIC: one whose stored width is still the stock one ([`STOCK_W`], `ColumnPrefs::default()`'s). Dragging a
//! column's edge stores a width for THAT column alone and it stays that wide; a double click on the edge gives it back (the stock
//! width is stored again). No new setting and no new text: a settings file from an older version reads as "all automatic" unless
//! its owner had dragged something.
//!
//! WHAT IT COSTS: nothing per frame beyond comparing a key. The widths are measured again when the listing, the language, the date
//! or size style, the font or the repository's status changes. Dates and sizes are measured from the widest forms their formatters
//! can give, not from the entries; the type column looks at the extensions of at most [`SCAN`] entries; the tag column asks the tag
//! store for this folder's own items, and the Git column asks the status which states this folder's items have. A listing arrives in
//! batches, and each batch used to pay for all of that again: the scan now only looks at the entries that arrived since the last
//! frame, and a text whose width cannot have changed (a date form, a size form, a heading, a type label, a Git state) is measured
//! once and kept, so a batch frame measures only what is new in it. The widths are the same at every step of the load.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};

use gpui::*;
use rf_core::format;
use rf_ui::tokens::icon;

use super::FolderView;
use crate::icons;
use crate::t;

/// The width of a column until somebody drags it: modified, created, type, size, tags, git, sync, in the order of
/// `FolderView::col_widths`. They are `ColumnPrefs::default()`'s (a test holds the two together).
pub(super) const STOCK_W: [f32; 7] = [150., 150., 150., 100., 130., 120., 150.];
/// Minimum automatic widths for the columns shown in the Explorer look's Details layout.
const EXPLORER_MIN: [f32; 4] = [168., 168., 132., 90.];
/// The icons the sync column has room for: the state, and OneDrive's marks for a shared item and a shortcut. Always for all three,
/// because the marks come in after the rows are drawn and the column would grow under the pointer (issue 2198).
const SYNC_ICONS: f32 = 3.;

/// A cell's and a heading's own padding (`px_2` on both sides).
const PAD: f32 = 16.;
/// The air between a column's widest text and the next column. With the two paddings that meet there, 30 px from text to text.
const AIR: f32 = 14.;
/// A heading's sort arrow with its gap.
const ARROW: f32 = 16.;
const NARROWEST: f32 = 56.;
const WIDEST: f32 = 300.;
/// How many entries the type column looks at. Past that a rarer, longer type may be cut with an ellipsis; a folder that large is
/// not asked for one more pass over all of it.
const SCAN: usize = 20_000;
/// How many different extensions are measured one by one.
const KINDS: usize = 48;

/// The width of an automatic column: for its widest text and for its heading, whichever needs more. `air`: the room towards the
/// next column (none for a right-aligned column, whose text ends at the column's end). Pure.
pub(super) fn fit(content: f32, heading: f32, air: f32) -> f32 {
    ((content + air).max(heading + ARROW) + PAD).ceil().clamp(NARROWEST, WIDEST)
}

/// The width of the sync column: for its icons or for its heading, whichever needs more. The heading decides in most languages, so
/// what stands around it is counted as the header draws it: the padding (`px_2`) and the gap (`gap_1`) grow with the text size, and
/// the arrow has a `number` beside it once more than one column sorts (issue 2198). Pure.
fn fit_sync(heading: f32, number: f32, rem: f32) -> f32 {
    let icons = SYNC_ICONS * f32::from(icon::SM) + (SYNC_ICONS - 1.) * rem * 0.375;
    let sorted = heading + rem * 0.25 + f32::from(icon::XS) + number;
    ((icons + AIR).max(sorted) + rem).ceil().clamp(NARROWEST, WIDEST)
}

/// Whether the column at `ix` (of `FolderView::col_widths`) is automatic, from its stored width. Pure.
pub(super) fn automatic(ix: usize, stored: f32) -> bool {
    ix < STOCK_W.len() && stored == STOCK_W[ix]
}

/// The width to store for a column the user dragged to `width`: never the stock width itself, which means "automatic". Pure.
pub(super) fn kept(ix: usize, width: f32) -> u16 {
    let w = width.round();
    (if automatic(ix, w) { w + 1. } else { w }) as u16
}

/// What this listing's automatic columns measure.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct AutoCols {
    /// The measured width per column (`None`: not measured, the stored width holds).
    pub w: [Option<f32>; 7],
    /// Some item of this folder has a tag: the tag column has something to show.
    pub tags_any: bool,
}

impl AutoCols {
    /// The stored widths with every automatic column at its measured width. Pure.
    pub(super) fn apply(&self, mut stored: [f32; 13]) -> [f32; 13] {
        for ix in 0..STOCK_W.len() {
            if let (true, Some(w)) = (automatic(ix, stored[ix]), self.w[ix]) {
                stored[ix] = w;
            }
        }
        stored
    }
}

/// The kinds of items a listing has, as far as the type column's width goes.
#[derive(Debug, Default, PartialEq)]
pub(super) struct Kinds {
    pub dir: bool,
    /// The first [`KINDS`] different extensions ("" for a file without one).
    pub exts: Vec<Arc<str>>,
    /// The longest extension among those that came after: measured too, as the likeliest to be wider than the rest.
    pub longest_more: Option<Arc<str>>,
}

impl Kinds {
    /// One more entry. Extensions are shared `Arc`s (one per extension and listing thread), so the ones already kept are
    /// recognised by address first; the text is compared too, for an extension another thread interned.
    fn add(&mut self, dir: bool, ext: &Arc<str>) {
        if dir {
            self.dir = true;
        } else if self.exts.iter().any(|x| Arc::ptr_eq(x, ext) || **x == **ext) {
        } else if self.exts.len() < KINDS {
            self.exts.push(ext.clone());
        } else if self.longest_more.as_ref().is_none_or(|l| ext.chars().count() > l.chars().count()) {
            self.longest_more = Some(ext.clone());
        }
    }
}

/// Looks at (is a folder, extension) of the entries. Pure.
pub(super) fn kinds<'a>(entries: impl Iterator<Item = (bool, &'a Arc<str>)>) -> Kinds {
    let mut k = Kinds::default();
    for (dir, ext) in entries {
        k.add(dir, ext);
    }
    k
}

/// What one pass over the listing finds for the type and size columns, kept between frames so a streamed batch only pays for
/// its own entries: the kinds and archive parts of the first [`SCAN`] entries, and the biggest size of all of them (a folder
/// counts as 100 GB, as the size column's one-unit form has always reckoned it).
#[derive(Debug, Default)]
pub(super) struct Scan {
    kinds: Kinds,
    parts: Vec<&'static str>,
    most: u64,
    /// How many entries have been looked at.
    seen: usize,
}

impl Scan {
    /// Looks at the entries past the ones already seen, and says how many that was. The caller says the earlier ones
    /// still stand as they were.
    fn extend(&mut self, entries: &[rf_core::Entry]) -> usize {
        for (i, e) in entries[self.seen..].iter().enumerate() {
            self.most = self.most.max(if e.is_dir() { 100 << 30 } else { e.size });
            if self.seen + i >= SCAN {
                continue;
            }
            self.kinds.add(e.is_dir(), &e.ext);
            if let Some(part) = icons::part_of_archive(e)
                && !self.parts.contains(&part)
            {
                self.parts.push(part);
            }
        }
        let looked = entries.len() - self.seen;
        self.seen = entries.len();
        looked
    }

    /// Whether the type column has nothing to show.
    fn types_empty(&self) -> bool {
        !self.kinds.dir && self.kinds.exts.is_empty() && self.kinds.longest_more.is_none() && self.parts.is_empty()
    }
}

/// Fixed timestamp well in the past (2024-12-28 22:58:00 UTC) for the date probe in [`Key`] and the full-date sample.
/// Keeping it constant lets [`format::datetime`] hit its per-second cache on every frame instead of formatting a fresh
/// timestamp and evicting cached row dates, and stops [`Key`] from invalidating every minute when the clock ticks.
const PROBE_TIME_MS: i64 = 1_735_426_680_000;
const DAY: i64 = 86_400_000;

/// What the measurement depends on: it is done again when this changes.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Key {
    listing: u64,
    /// A fixed past date and a size as they are written now: they catch regional format, language and size-style changes.
    probes: [String; 2],
    /// The chosen date style: a past date reads the same in `Application` (relative) and `System` (local), so the style
    /// itself sits in the key for switching between them to measure again.
    date_format: crate::settings::DatePref,
    /// The interface language (a translated text's address: another language is another table).
    language: usize,
    explorer_look: bool,
    /// The one unit of the size column, when it has one (issue 5810).
    size_step: Option<usize>,
    /// "Calculate size" can stand in the size column.
    calc_link: bool,
    /// The repository's status (its address: a refreshed status is another one), 0 outside a repository.
    git: usize,
    font: SharedString,
    rem: u32,
    /// This folder's tagged items: how many and which tags (the tag store has no change counter).
    tags: (usize, u64),
}

/// The date and size probe texts held in [`Key`]. Pure (reads the current formatter settings).
fn probes() -> [String; 2] {
    [format::datetime(PROBE_TIME_MS), format::size(1023)]
}

/// The tagged items in `dir` when the tag column is enabled, skipping path normalization and the tree lookup when no items
/// are tagged. Pure.
fn folder_tagged<'a>(store: &'a rf_core::tags::TagStore, dir: Option<&std::path::Path>, tags_col: bool) -> Vec<&'a rf_core::tags::Tagged> {
    if !tags_col || store.items.is_empty() {
        return Vec::new();
    }
    match dir {
        Some(d) => store.tagged_in(d).collect(),
        None => Vec::new(),
    }
}

/// What the texts that do not come from the listing depend on. The hour is in it because the date forms are taken from now:
/// they are measured again at most once an hour, as they were when a listing change happened to come after the clock moved.
#[derive(Clone, Debug, PartialEq)]
struct StaticKey {
    probes: [String; 2],
    date_format: crate::settings::DatePref,
    language: usize,
    size_step: Option<usize>,
    calc_link: bool,
    font: SharedString,
    rem: u32,
    hour: i64,
}

/// The measured widths of those texts: the widest date form, the widest size form (in no one unit), the seven headings in
/// `col_widths` order, and the sort number beside a heading's arrow.
#[derive(Clone, Copy, Debug)]
struct Statics {
    date_w: f32,
    size_w: f32,
    headings: [f32; 7],
    sort_number: f32,
}

/// A type label whose width is kept: a file's extension, the folder label, or a split archive part's.
#[derive(Debug, PartialEq)]
enum Label {
    Ext(Arc<str>),
    Dir,
    Part(&'static str),
}

/// The scan of a listing and which listing it belongs to. It may only grow while batches are added to that listing:
/// the view counts a new listing whenever the entries are replaced or changed in place (`FolderView::entries_listing`),
/// and that, or a shorter listing, starts the scan again. The listing is told apart by that count, not by where the
/// entries sit in memory: keeping a `Weak` to them made every batch move the list to a new allocation
/// (`Arc::make_mut`), so the scan never grew. A shell folder's listing is replaced item by item as it is read again,
/// so it is scanned whole every time.
#[derive(Debug)]
struct ScanState {
    listing: u64,
    scan: Scan,
}

/// The scan for this listing, and how many entries it looked at this time.
fn scan_of<'a>(state: &'a mut Option<ScanState>, entries: &[rf_core::Entry], listing: u64, shell: bool) -> (&'a Scan, usize) {
    let grows = !shell && state.as_ref().is_some_and(|s| s.listing == listing && entries.len() >= s.scan.seen);
    if !grows {
        *state = Some(ScanState { listing, scan: Scan::default() });
    }
    let state = state.as_mut().expect("just set");
    let looked = state.scan.extend(entries);
    (&state.scan, looked)
}

/// The width of a type label, measured once while the font, size and language stand (the cache is emptied when they change).
fn label_w(labels: &mut Vec<(Label, f32)>, label: Label, text: impl FnOnce() -> String, width: &impl Fn(&str, Pixels) -> f32, size: Pixels) -> f32 {
    if let Some((_, w)) = labels.iter().find(|(l, _)| *l == label) {
        return *w;
    }
    let w = width(&text(), size);
    labels.push((label, w));
    w
}

/// What the last measurement was made for, and the pieces of it that a new batch does not change.
#[derive(Debug)]
pub(super) struct Cache {
    key: Key,
    statics: Option<(StaticKey, Statics)>,
    scan: Option<ScanState>,
    labels: Vec<(Label, f32)>,
    /// The size column in one unit: the biggest size it was measured for, the unit, and the width.
    step_w: Option<(u64, Option<usize>, f32)>,
    /// The tag column: the folder, how many tagged items and which tags, the tag names as they stand, and the width.
    tag_w: Option<(Option<PathBuf>, usize, u64, u64, f32)>,
    /// The Git column: the status, the folder, and the width.
    git_w: Option<(Weak<rf_win::git::GitStatus>, PathBuf, f32)>,
}

impl Cache {
    fn new(key: Key) -> Self {
        Self { key, statics: None, scan: None, labels: Vec::new(), step_w: None, tag_w: None, git_w: None }
    }
}

impl FolderView {
    /// Measures the automatic columns when something they depend on changed (see the module's text). Called at the start of a frame
    /// that draws the details list.
    pub(super) fn refresh_auto_cols(&mut self, window: &Window, cx: &App) {
        let prefs = cx.global::<crate::settings::Settings>();
        let explorer_look = prefs.windows_file_explorer_theme;
        let date_format = prefs.date_format;
        let style = window.text_style();
        let rem = f32::from(window.rem_size());
        let dir = if self.is_search() { None } else { self.location().path().map(Path::to_path_buf) };
        let store = &cx.global::<crate::tags::Tags>().0;
        let tagged = folder_tagged(store, dir.as_deref(), self.col_prefs(cx).tags);
        let tags_sig = tagged.iter().fold(0u64, |h, t| t.tags.iter().fold(h.rotate_left(7) ^ 0x9E37, |h, id| h.wrapping_mul(31).wrapping_add(u64::from(*id))));
        let key = Key {
            listing: self.entries_gen,
            probes: probes(),
            date_format,
            language: t!("Boyut").as_ptr() as usize,
            explorer_look,
            size_step: prefs.size_column_unit.step(),
            calc_link: !self.folder_sizes_here(cx),
            git: self.git.as_ref().map_or(0, |g| Arc::as_ptr(g) as usize),
            font: style.font_family.clone(),
            rem: rem.to_bits(),
            tags: (tagged.len(), tags_sig),
        };
        if self.auto_cache.as_ref().is_some_and(|c| c.key == key) {
            return;
        }
        let mut cache = self.auto_cache.take().unwrap_or_else(|| Cache::new(key.clone()));
        let (sm, xs) = (px(rem * 0.875), px(rem * 0.75));
        let font = style.font();
        let ts = window.text_system();
        let width = |s: &str, size: Pixels| -> f32 {
            if s.is_empty() {
                return 0.;
            }
            let run = TextRun { len: s.len(), font: font.clone(), color: Hsla::default(), background_color: None, underline: None, strikethrough: None };
            f32::from(ts.layout_line(s, size, &[run], None).width)
        };
        let widest = |texts: &[String], size: Pixels| texts.iter().map(|s| width(s, size)).fold(0., f32::max);
        let heading = |label: &str| width(label, xs);
        let now = chrono::Utc::now().timestamp_millis();

        // the texts that do not come from the listing, measured once while what they depend on stands
        let static_key = StaticKey {
            probes: key.probes.clone(),
            date_format,
            language: key.language,
            size_step: key.size_step,
            calc_link: key.calc_link,
            font: key.font.clone(),
            rem: key.rem,
            hour: now.div_euclid(3_600_000),
        };
        if cache.statics.as_ref().map(|(k, _)| k) != Some(&static_key) {
            // dates: the widest forms the formatter gives in the style that is set (a full date; the longest "… ago" forms)
            let dates: Vec<String> = [PROBE_TIME_MS, now - 59 * 60_000, now - 23 * 3_600_000, now - 6 * DAY].into_iter().map(format::datetime).collect();
            // sizes: four digits, three with a unit, a decimal point; and the "calculate" link of a folder, which is drawn smaller
            let sizes: Vec<String> = match key.size_step {
                None => [1023, 1023 << 10, 104_752_742, 10_726_932_152, 1023 << 30].iter().map(|b| format::size(*b)).collect(),
                Some(_) => Vec::new(),
            };
            let statics = Statics {
                date_w: widest(&dates, sm),
                size_w: widest(&sizes, sm).max(if key.calc_link { width(t!("Boyutu hesapla"), xs) } else { 0. }),
                headings: [
                    heading(t!("Değiştirme tarihi")),
                    heading(t!("Oluşturma tarihi")),
                    heading(t!("Tür")),
                    heading(t!("Boyut")),
                    heading(t!("Dosya etiketi")),
                    heading(t!("Git durumu")),
                    heading(t!("Eşitleme durumu")),
                ],
                sort_number: ["1", "2", "3"].iter().map(|n| width(n, px(10.))).fold(0., f32::max),
            };
            cache.statics = Some((static_key, statics));
            cache.labels.clear();
            cache.step_w = None;
            cache.tag_w = None;
            cache.git_w = None;
        }
        let statics = cache.statics.as_ref().expect("just measured").1;
        let (date_w, headings, sort_number) = (statics.date_w, statics.headings, statics.sort_number);

        let Cache { scan: scan_state, labels, step_w, tag_w: tag_cache, git_w: git_cache, .. } = &mut cache;
        // types and the biggest size: what this listing has, looking only at what arrived since the last frame
        let shell = matches!(self.location(), rf_core::Location::Shell { .. });
        let (scan, _) = scan_of(scan_state, &self.entries, self.entries_listing, shell);
        let mut type_w = 0.;
        for ext in scan.kinds.exts.iter().chain(scan.kinds.longest_more.iter()) {
            type_w = f32::max(type_w, label_w(labels, Label::Ext(ext.clone()), || icons::type_label_of(false, ext), &width, sm));
        }
        if scan.kinds.dir {
            type_w = f32::max(type_w, label_w(labels, Label::Dir, || icons::type_label_of(true, ""), &width, sm));
        }
        for part in &scan.parts {
            type_w = f32::max(type_w, label_w(labels, Label::Part(*part), || icons::part_label(part), &width, sm));
        }
        let types_empty = scan.types_empty();
        // in one unit the biggest size is the widest; a folder's is not known yet, so there is room for one of 100 GB
        let size_w = match key.size_step {
            None => statics.size_w,
            Some(_) => match step_w {
                Some((most, step, w)) if *most == scan.most && *step == key.size_step => *w,
                _ => {
                    let w = width(&format::size_in_step(scan.most, key.size_step), sm)
                        .max(if key.calc_link { width(t!("Boyutu hesapla"), xs) } else { 0. });
                    *step_w = Some((scan.most, key.size_step, w));
                    w
                }
            },
        };
        // tags: the dots (8 px and a gap each) and the first tag's name, while the folder's tags and their names stand
        let defs_sig = store.defs.iter().fold(0u64, |h, d| {
            d.name.bytes().fold(h.rotate_left(7) ^ u64::from(d.id), |h, b| h.wrapping_mul(31).wrapping_add(u64::from(b)))
        });
        let tag_w = match tag_cache {
            Some((d, n, sig, defs, w)) if d.as_deref() == dir.as_deref() && *n == tagged.len() && *sig == tags_sig && *defs == defs_sig => *w,
            _ => {
                let w = tagged
                    .iter()
                    .map(|t| {
                        let name = t.tags.first().and_then(|id| store.def(*id)).map(|d| width(&crate::i18n::td(&d.name), sm)).unwrap_or(0.);
                        t.tags.len() as f32 * 12. + name
                    })
                    .fold(0., f32::max);
                *tag_cache = Some((dir.clone(), tagged.len(), tags_sig, defs_sig, w));
                w
            }
        };
        // git: the states this folder's items have now (a new state is a new status, and the column is measured again)
        let git_w = match (&self.git, dir.as_deref()) {
            (Some(g), Some(d)) => match git_cache {
                Some((status, gd, w)) if Weak::ptr_eq(status, &Arc::downgrade(g)) && gd.as_path() == d => *w,
                _ => {
                    let w = rf_win::git::states_in(g, d).into_iter().map(|s| width(super::git_label(s), sm)).fold(0., f32::max);
                    *git_cache = Some((Arc::downgrade(g), d.to_path_buf(), w));
                    w
                }
            },
            _ => 0.,
        };
        let tags_any = dir.is_none() || !tagged.is_empty();

        let fit_explorer = |width: f32, minimum: f32| if explorer_look { width.max(minimum) } else { width };
        self.auto_cols = AutoCols {
            w: [
                Some(fit_explorer(fit(date_w, headings[0], AIR), EXPLORER_MIN[0])),
                Some(fit_explorer(fit(date_w, headings[1], AIR), EXPLORER_MIN[1])),
                (!types_empty).then(|| fit_explorer(fit(type_w, headings[2], AIR), EXPLORER_MIN[2])),
                Some(fit_explorer(fit(size_w, headings[3], 0.), EXPLORER_MIN[3])),
                (!tagged.is_empty()).then(|| fit(tag_w, headings[4], AIR)),
                (key.git != 0).then(|| fit(git_w, headings[5], AIR)),
                Some(fit_sync(headings[6], sort_number, rem)),
            ],
            // (a place that is not a folder, and a search, keep the column as it was: its items are not "this folder's")
            tags_any,
        };
        cache.key = key;
        self.auto_cache = Some(cache);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::{AIR, ARROW, AutoCols, KINDS, Key, Kinds, NARROWEST, PAD, PROBE_TIME_MS, STOCK_W, Scan, WIDEST, automatic, fit, fit_sync, folder_tagged, kept, kinds, probes, scan_of};

    fn sample_key(date_format: crate::settings::DatePref) -> Key {
        Key {
            listing: 1,
            probes: probes(),
            date_format,
            language: 0,
            explorer_look: false,
            size_step: None,
            calc_link: false,
            git: 0,
            font: gpui::SharedString::from("Segoe UI"),
            rem: 16.0f32.to_bits(),
            tags: (0, 0),
        }
    }

    #[test]
    fn the_stock_widths_are_the_settings_defaults() {
        let d = crate::settings::ColumnPrefs::default();
        let stored: Vec<f32> = d.widths.iter().chain(d.extra_widths.iter()).map(|w| f32::from(*w)).collect();
        assert_eq!(stored, STOCK_W, "a column is automatic while its stored width is the default one: the two lists must agree");
    }

    #[test]
    fn a_column_is_as_wide_as_its_text_or_its_heading() {
        // a date of 105 px under a heading of 96: the text decides, with the air and the padding
        assert_eq!(fit(105., 96., AIR), 105. + AIR + PAD);
        // a type of 40 px ("Dosya") under a wide heading: the heading and its arrow decide
        assert_eq!(fit(40., 90., AIR), 90. + ARROW + PAD);
        // the right-aligned size has no air of its own
        assert_eq!(fit(62., 34., 0.), 62. + PAD);
        // nothing to show: the narrowest; a text beyond all reason: the widest
        assert_eq!(fit(0., 0., AIR), NARROWEST);
        assert_eq!(fit(900., 40., AIR), WIDEST);
        assert_eq!(fit(100.2, 0., AIR), (100.2f32 + AIR + PAD).ceil(), "whole pixels");
    }

    /// Issue 2198: at a larger text size, or with a second sort column, the heading was cut ("Sync sta…").
    #[test]
    fn the_sync_column_has_room_for_its_icons_and_its_sorted_heading() {
        // a short heading: three icons of 14 px and two gaps of 6 decide
        assert_eq!(fit_sync(20., 6., 16.), 54. + AIR + 16.);
        // the heading, a gap of 4, the arrow of 12 and the sort number
        assert_eq!(fit_sync(60., 6., 16.), 60. + 4. + 12. + 6. + 16.);
        // the largest text size: the padding is 20 and the gap 5
        assert_eq!(fit_sync(75., 6., 20.), 75. + 5. + 12. + 6. + 20.);
        assert_eq!(fit_sync(900., 6., 16.), WIDEST);
    }

    #[test]
    fn a_dragged_column_keeps_its_width_and_only_the_stock_width_is_automatic() {
        let auto = AutoCols { w: [Some(135.), Some(135.), Some(112.), Some(98.), Some(90.), Some(110.), Some(77.)], tags_any: true };
        let mut stored = [150., 150., 150., 100., 130., 120., 150., 240., 130., 140., 90., 106., 90.];
        assert_eq!(auto.apply(stored), [135., 135., 112., 98., 90., 110., 77., 240., 130., 140., 90., 106., 90.], "commit, file age and duration columns keep their stored widths");
        stored[2] = 220.; // the user widened the type column
        assert_eq!(auto.apply(stored)[2], 220.);
        assert_eq!(auto.apply(stored)[0], 135., "the others stay automatic");
        // nothing measured (no listing yet): the stored widths
        assert_eq!(AutoCols::default().apply(stored), stored);
    }

    #[test]
    fn a_drag_that_ends_on_the_stock_width_is_still_a_width_of_the_users() {
        assert_eq!(kept(0, 150.), 151);
        assert_eq!(kept(3, 99.6), 101, "rounded first: 100 is the size column's stock width");
        assert_eq!(kept(0, 180.4), 180);
        assert_eq!(kept(6, 150.), 151);
        assert_eq!(kept(7, 240.), 240, "the commit columns are never automatic");
        assert!(automatic(2, 150.) && !automatic(2, 151.) && automatic(6, 150.) && !automatic(9, 140.));
    }

    #[test]
    fn the_kinds_of_a_listing() {
        let e = |s: &str| -> Arc<str> { Arc::from(s) };
        let items = [(true, e("")), (false, e("rs")), (false, e("rs")), (false, e("")), (false, e("toml")), (true, e("d"))];
        let k = kinds(items.iter().map(|(d, x)| (*d, x)));
        assert!(k.dir);
        assert_eq!(k.exts.iter().map(|x| &**x).collect::<Vec<_>>(), ["rs", "", "toml"], "each once, a folder's own extension not counted");
        assert_eq!(k.longest_more, None);
        assert_eq!(kinds(std::iter::empty()), Kinds::default());
    }

    #[test]
    fn past_the_measured_extensions_the_longest_is_kept() {
        let many: Vec<(bool, Arc<str>)> = (0..KINDS + 3).map(|i| (false, Arc::from(format!("e{i}{}", if i == KINDS + 1 { "-long-one" } else { "" })))).collect();
        let k = kinds(many.iter().map(|(d, x)| (*d, x)));
        assert_eq!(k.exts.len(), KINDS);
        assert_eq!(k.longest_more.as_deref(), Some(&*format!("e{}-long-one", KINDS + 1)));
        assert!(!k.dir);
    }

    static DATE_STYLE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn the_date_probe_is_fixed_and_key_stays_stable() {
        let _guard = DATE_STYLE_LOCK.lock().unwrap();
        let p1 = probes();
        let p2 = probes();
        assert!(!p1[0].is_empty(), "the fixed probe formats as a real date, never blank");
        assert_eq!(p1, p2);
        // The probe comes from a fixed past timestamp, not the wall clock, so the key does not change as time advances.
        let k1 = sample_key(crate::settings::DatePref::Application);
        let k2 = sample_key(crate::settings::DatePref::Application);
        assert_eq!(k1, k2);
        assert!(PROBE_TIME_MS > 0 && PROBE_TIME_MS < 1_750_000_000_000);
    }

    #[test]
    fn switching_between_relative_and_system_date_styles_invalidates_the_key() {
        use crate::settings::DatePref;
        use rf_core::format::{self, DateStyle};

        let _guard = DATE_STYLE_LOCK.lock().unwrap();
        format::set_date_style(DateStyle::Local);
        let k_local = sample_key(DatePref::System);
        format::set_date_style(DateStyle::Relative);
        let k_relative = sample_key(DatePref::Application);
        // The fixed past probe reads the same in Local and Relative, so `date_format` in Key is what invalidates it.
        assert_eq!(k_local.probes[0], k_relative.probes[0]);
        assert_ne!(k_local, k_relative);

        format::set_date_style(DateStyle::Universal);
        let k_universal = sample_key(DatePref::Universal);
        assert_ne!(k_local, k_universal);
        assert_ne!(k_relative, k_universal);

        format::set_date_style(DateStyle::Relative);
    }

    #[test]
    fn empty_tag_store_skips_lookup_and_populated_store_returns_folder_items() {
        use std::path::{Path, PathBuf};
        use rf_core::tags::TagStore;

        let mut store = TagStore::default();
        assert!(store.items.is_empty());
        assert!(folder_tagged(&store, Some(Path::new("work")), true).is_empty());
        assert!(folder_tagged(&store, None, true).is_empty());

        store.toggle(&[PathBuf::from("work/a.txt"), PathBuf::from("work/sub/b.txt"), PathBuf::from("workshop/c.txt")], 1);
        let in_work = folder_tagged(&store, Some(Path::new("work")), true);
        assert_eq!(in_work.len(), 1);
        assert_eq!(in_work[0].path, PathBuf::from("work/a.txt"));
        assert!(folder_tagged(&store, Some(Path::new("work")), false).is_empty(), "hidden tag column skips lookup");
        assert!(folder_tagged(&store, None, true).is_empty());
    }

    #[test]
    fn an_extension_from_another_thread_is_not_counted_twice() {
        // the same text in two different Arcs (interned on different listing threads) is one kind
        let items = [(false, Arc::from("rs")), (false, Arc::from("rs")), (false, Arc::from("toml"))];
        let k = kinds(items.iter().map(|(d, x)| (*d, x)));
        assert_eq!(k.exts.iter().map(|x| &**x).collect::<Vec<_>>(), ["rs", "toml"]);
    }

    #[test]
    fn a_scan_grown_batch_by_batch_finds_what_a_whole_scan_finds() {
        use rf_core::{Entry, EntryKind};
        let file = |name: &str, size: u64| Entry::new(name, EntryKind::File, size, 0, 0, 0);
        let mut entries: Vec<Entry> = (0..700).map(|i| file(&format!("f{i}.{}", ["jpg", "png", "txt", "zip"][i % 4]), i as u64 * 1000)).collect();
        entries.push(Entry::new("folder", EntryKind::Dir, 0, 0, 0, 0));
        entries.push(file("backup.zip.001", 5));
        entries.push(file("backup.zip.002", 6));
        entries.extend((0..80).map(|i| file(&format!("g{i}.ext{i}"), 7)));
        let mut grown = Scan::default();
        let mut end = 0;
        while end < entries.len() {
            end = (end + 512).min(entries.len());
            grown.extend(&entries[..end]);
            let mut whole = Scan::default();
            whole.extend(&entries[..end]);
            assert_eq!(grown.kinds, whole.kinds, "kinds at {end}");
            assert_eq!(grown.parts, whole.parts, "parts at {end}");
            assert_eq!(grown.most, whole.most, "biggest size at {end}");
            assert_eq!(grown.types_empty(), whole.types_empty());
        }
        assert!(grown.kinds.dir);
        assert_eq!(grown.parts, ["zip"]);
        assert_eq!(grown.most, 100 << 30, "a folder counts as 100 GB");
    }

    #[test]
    fn a_scan_only_grows_within_the_same_load() {
        use rf_core::{Entry, EntryKind};
        let file = |name: &str, size: u64| Entry::new(name, EntryKind::File, size, 0, 0, 0);
        let mut entries = vec![file("a.jpg", 1), file("b.png", 2)];
        let mut state = None;
        let (scan, looked) = scan_of(&mut state, &entries, 1, false);
        assert_eq!(looked, 2, "the first frame looks at the whole listing");
        assert_eq!(scan.kinds.exts.len(), 2);
        // a streamed batch of the same listing: only the new entries are looked at, however often this repeats
        let mut total = looked;
        for batch in 0..10 {
            entries.extend((0..512).map(|i| file(&format!("f{batch}-{i}.txt"), 3)));
            let (_, looked) = scan_of(&mut state, &entries, 1, false);
            assert_eq!(looked, 512, "a batch looks at its own entries and no others");
            total += looked;
        }
        assert_eq!(total, entries.len(), "the whole load looked at each entry once");
        let (scan, looked) = scan_of(&mut state, &entries, 1, false);
        assert_eq!(looked, 0, "nothing new, nothing looked at");
        assert_eq!(scan.kinds.exts.len(), 3);
        // the listing was replaced or changed in place (the watcher, a reload, measured sizes): the view counts a new
        // listing, and the scan starts again even at the same length, so a changed size is seen
        entries[0].size = 999;
        let (scan, looked) = scan_of(&mut state, &entries, 2, false);
        assert_eq!(looked, entries.len(), "a new listing is scanned whole");
        assert_eq!(scan.most, 999, "the changed size is in the scan");
        // a shorter listing under the same count starts again too
        let (scan, looked) = scan_of(&mut state, &entries[..3], 2, false);
        assert_eq!(looked, 3);
        assert_eq!(scan.seen, 3);
        // a shell folder is scanned whole every time: its items are replaced as they are read again
        let (_, looked) = scan_of(&mut state, &entries, 2, true);
        assert_eq!(looked, entries.len());
        let (_, looked) = scan_of(&mut state, &entries, 2, true);
        assert_eq!(looked, entries.len(), "and again on the next frame");
    }
}
