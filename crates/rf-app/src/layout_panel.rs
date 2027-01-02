//! The "Layout" flyout of the command bar, shaped like Files': five layout tiles, a size
//! slider, and switches for hidden items, file extensions and adaptive layout (plus our dual
//! pane and shelf). Everything applies to the current folder (remembered per folder).

use std::cell::Cell;
use std::rc::Rc;

use rf_ui::{Icon, IconName as L, tokens::icon};
use gpui::*;
use rf_ui::{FluentBuilder as _, h_flex, v_flex};

use crate::folder_view::{FolderView, GridStyle, ViewMode};
use crate::t;
use crate::theme::{self, Palette};
use crate::workspace::Workspace;

/// (six layout tiles of 68 px since Photos came: the five of 76 px did not leave room for a sixth)
const WIDTH: f32 = 476.;

pub fn open(ws: WeakEntity<Workspace>, pos: Point<Pixels>, window: &mut Window, cx: &mut App) {
    let owner = window.window_handle();
    let focus = cx.focus_handle();
    let first = Cell::new(true);
    let body: crate::flyout::Body = Rc::new(move |p, window, cx| {
        let Some(ws) = ws.upgrade() else { return div().into_any_element() };
        if cfg!(windows) && first.replace(false) { window.focus(&focus, cx); }
        render(&ws, &focus, owner, p, window, cx)
    });
    let explorer_style = cx.global::<crate::settings::Settings>().windows_file_explorer_theme;
    crate::flyout::toggle("layout", pos, WIDTH, body, explorer_style, window, cx);
}

fn dual_pane_switch_shown(pinned: bool, can_split: bool) -> bool {
    !pinned && can_split
}

fn refresh_flyout_after_action(owner: AnyWindowHandle, action: Box<dyn Action>, window: &mut Window, cx: &mut App) {
    let _ = owner.update(cx, |_, w, cx| w.dispatch_action(action, cx));
    let flyout = window.window_handle();
    window.refresh();
    cx.defer(move |cx| {
        let _ = flyout.update(cx, |_, w, _| w.refresh());
    });
}

fn update_active_pane(ws: &WeakEntity<Workspace>, cx: &mut App, f: impl FnOnce(&mut FolderView, &mut Context<FolderView>)) {
    if let Some(tab) = ws.upgrade().map(|ws| ws.read(cx).active_view()) {
        tab.update(cx, f);
    }
}

pub(crate) fn toggle_extensions(window: &mut Window, cx: &mut App) {
    crate::settings::update(cx, |s| s.show_extensions = !s.show_extensions);
    window.refresh();
}

pub(crate) fn toggle_thumbnails(window: &mut Window, cx: &mut App) {
    crate::settings::update(cx, |s| s.show_thumbnails = !s.show_thumbnails);
    window.refresh();
}

fn section(p: &Palette, title: &str) -> Div {
    div().px_4().pt_3().pb_2().text_sm().font_weight(FontWeight::SEMIBOLD).text_color(p.text).child(title.to_string())
}

fn divider(p: &Palette) -> Div {
    div().mt_2().h(px(1.)).w_full().bg(p.divider)
}

fn render(ws: &Entity<Workspace>, focus: &FocusHandle, owner: AnyWindowHandle, p: &Palette, _window: &mut Window, cx: &mut App) -> AnyElement {
    let (v, d, can_split, sh) = {
        let w = ws.read(cx);
        (w.active_view(), w.is_dual_pane(), w.can_toggle_dual_pane(cx), w.is_shelf_open())
    };
    let (mode, style, size, hidden, compared, subfolders) = {
        let r = v.read(cx);
        (r.view_mode, r.grid_style, r.layout_size(), r.filter.show_hidden, r.is_compared(), r.compare_subfolders())
    };
    let s = cx.global::<crate::settings::Settings>().clone();
    let weak = ws.downgrade();

    // ---- layout tiles
    let tile = |id: &'static str, icon: L, label: &str, m: ViewMode, st: GridStyle| {
        let on = mode == m && (m != ViewMode::Grid || style == st);
        let w = weak.clone();
        let label = label.to_string();
        rf_ui::a11y::radio(v_flex().id(id), label.clone(), on)
            .w(px(68.))
            .h(px(68.))
            .gap_1()
            .items_center()
            .justify_center()
            .rounded(theme::RADIUS)
            .text_xs()
            .when(on, |d| d.bg(p.accent).text_color(p.accent_text))
            .when(!on, |d| d.bg(p.hover).hover(|s| s.bg(p.pressed)))
            .child(Icon::new(icon).size(icon::XL))
            // (one line whatever the language: a long word broke in two and pushed the icon out of its place, issue 7699)
            .child(
                div()
                    .w_full()
                    .px(px(2.))
                    .text_center()
                    .truncate()
                    .when(label.chars().count() > 9, |d| d.text_size(rems(0.65)))
                    .child(label),
            )
            .on_click(move |_, window, cx| {
                update_active_pane(&w, cx, |v, cx| v.set_layout(m, st, cx));
                window.refresh();
            })
    };
    let tiles = h_flex()
        .px_4()
        .gap_2()
        .justify_between()
        .child(tile("lt-details", L::List, t!("Ayrıntılar"), ViewMode::Details, GridStyle::Tiles))
        .child(tile("lt-list", L::TextAlignJustify, t!("Liste"), ViewMode::Grid, GridStyle::List))
        .child(tile("lt-cards", L::LayoutList, t!("Kartlar"), ViewMode::Grid, GridStyle::Cards))
        .child(tile("lt-grid", L::LayoutGrid, t!("Izgara"), ViewMode::Grid, GridStyle::Tiles))
        // (Photos after the grid and Columns last, the order Ctrl+wheel goes through them, issue 1710)
        .child(tile("lt-photos", L::Images, t!("Fotoğraflar"), ViewMode::Grid, GridStyle::Photos))
        .child(tile("lt-cols", L::Columns3, t!("Sütunlar"), ViewMode::Columns, GridStyle::Tiles));

    // ---- size slider (Details row height / grid tile size)
    let enabled = size.is_some();
    let stops_count = FolderView::size_stops(mode, style).max(2);
    let max_stop = stops_count - 1;
    let cur = size.unwrap_or(1).min(max_stop as u8) as usize;
    let frac = cur as f32 / max_stop as f32;
    let track_color = if enabled { p.accent } else { p.text_tertiary };
    let mut stop_row = h_flex().absolute().inset_0();
    for i in (0..stops_count).map(|i| crate::rtl::place_from_the_left(i, stops_count, gpui::layout_rtl())) {
        let w = weak.clone();
        stop_row = stop_row.child(
            div()
                .id(("lt-stop", i))
                .flex_1()
                .h_full()
                .when(enabled, |d| d.cursor_pointer())
                .on_click(move |_, window, cx| {
                    update_active_pane(&w, cx, |v, cx| v.set_layout_size(stop_value(i), cx));
                    window.refresh();
                }),
        );
    }
    let slider = rf_ui::a11y::slider(div().id("lt-size"), t!("Boyut"), cur as f64, 0., max_stop as f64)
        .relative()
        .mx_4()
        .h(px(24.))
        .child(
            // track, filled up to the knob
            div()
                .absolute()
                .left(px(KNOB_R))
                .right(px(KNOB_R))
                .top(px(10.))
                .h(px(4.))
                .rounded_full()
                .bg(p.pressed)
                .child(crate::rtl::from_the_left(div()).h_full().rounded_full().bg(track_color).w(relative(frac))),
        )
        .child(
            div()
                .absolute()
                .top(px(3.))
                .left(px(knob_left(frac)))
                .size(px(KNOB_D))
                .rounded_full()
                .bg(p.card_bg)
                .border_1()
                .border_color(p.border)
                .child(div().m(px(4.)).size(px(8.)).rounded_full().bg(track_color)),
        )
        .child(stop_row);
    let size_icons = div()
        .relative()
        .mx_4()
        .mt_1()
        .h(px(MAX_ICON_SIZE))
        .text_color(if enabled { p.text_secondary } else { p.text_tertiary })
        .children(size_stop_specs(stops_count).into_iter().enumerate().map(|(i, (center_x, icon_size))| {
            // The icons are what the eye aims at, so a click on one selects its stop too (they used to
            // do nothing: the leftmost, the smallest size, read as unselectable), and the stop the
            // knob sits on is drawn in the accent so it reads as selected, stop 0 included.
            let w = weak.clone();
            div()
                .id(("lt-size-icon", i))
                .absolute()
                .left(px(center_x - icon_size / 2.))
                .top(px((MAX_ICON_SIZE - icon_size) / 2.))
                .text_color(if stop_selected(i, cur, enabled) {
                    p.accent
                } else if enabled {
                    p.text_secondary
                } else {
                    p.text_tertiary
                })
                .when(enabled, |d| d.cursor_pointer())
                .on_click(move |_, window, cx| {
                    update_active_pane(&w, cx, |v, cx| v.set_layout_size(stop_value(i), cx));
                    window.refresh();
                })
                .child(
                    Icon::new(if mode == ViewMode::Details { L::Rows3 } else { L::Image })
                        .size(px(icon_size)),
                )
        }));

    // ---- switches
    let row = |label: &str, control: AnyElement| {
        h_flex().px_4().h(px(44.)).items_center().child(div().flex_1().text_sm().child(label.to_string())).child(control)
    };
    let w_hidden = weak.clone();
    let ext = s.show_extensions;
    let thumbs = s.show_thumbnails;
    let adaptive = s.default_view == crate::settings::DefaultView::Adaptive;
    // the List as Explorer's: each column filled from the top, scrolled sideways (issue 170); only while the List is shown
    let columns_first = s.list_columns_first;
    let list_shown = mode == ViewMode::Grid && style == GridStyle::List;
    // (what the tiles show, as in Settings: only while tiles are shown, so the effect is seen at once)
    let tiles_shown = mode == ViewMode::Grid && style == GridStyle::Tiles;
    let videos_shown = mode == ViewMode::Grid && style != GridStyle::List;
    let (name_lines, size_line, flip) = (s.tile_name_lines.clamp(2, 4), s.tile_size_line, s.tile_flip);
    // (a switch whose item is pinned to the command bar is left out here, so it is not offered twice: discussion 2971)
    let pinned = |key: &str| crate::toolbar_layout::view_item_pinned(s.show_toolbar, &s.toolbar_extra, key);

    let scope_menu = move |cx: &mut App| {
        let weak = weak.clone();
        cx.defer(move |cx| {
            crate::flyout::close(cx);
            let _ = owner.update(cx, |_, window, cx| {
                if let Some(ws) = weak.upgrade() {
                    let view = ws.read(cx).active_view();
                    let items = crate::ctx_menu::scope_items(&view.downgrade(), view.read(cx), cx);
                    let menu = crate::fluent_menu::Menu { quick: Vec::new(), items };
                    crate::fluent_menu::show_wide(menu, window.mouse_position(), 360., window, cx);
                }
            });
        });
    };
    let keyboard = scope_menu.clone();
    v_flex()
        .w_full()
        .track_focus(focus)
        .on_key_down(move |ev: &KeyDownEvent, _, cx| {
            if cfg!(windows) && ev.keystroke.key == "enter" { keyboard(cx); }
        })
        .pb_2()
        .child(section(p, t!("Sayfa düzeni")))
        .child(tiles)
        .when(cfg!(windows), |d| d.child(h_flex().id("layout-scope").px_4().h(px(34.)).text_sm().justify_between()
            .hover(|s| s.bg(p.hover)).child(t!("Düzeni uygula")).child("Enter  ›")
            .on_click(move |_, _, cx| scope_menu(cx))))
        .child(divider(p))
        .child(section(p, t!("Boyut")).when(!enabled, |d| d.text_color(p.text_tertiary)))
        .child(slider)
        .child(size_icons)
        .child(divider(p))
        .when(!pinned("hidden"), |el| {
            el.child(row(
                t!("Gizli öğeler"),
                crate::settings_view::switch("lt-hidden", p, hidden, move |window, cx| {
                    update_active_pane(&w_hidden, cx, |v, cx| v.toggle_hidden(cx));
                    window.refresh();
                }),
            ))
        })
        .when(!pinned("extensions"), |el| {
            el.child(row(
                t!("Dosya uzantıları"),
                crate::settings_view::switch("lt-ext", p, ext, toggle_extensions),
            ))
        })
        // (here as well as in Settings: a switch one changes while looking at a folder, discussion 1418)
        .child(row(
            t!("Küçük resimler"),
            crate::settings_view::switch("lt-thumbs", p, thumbs, toggle_thumbnails),
        ))
        .when(list_shown, |d| {
            d.child(row(
                t!("Listeyi sütun sütun doldur"),
                crate::settings_view::switch("lt-colfirst", p, columns_first, move |window, cx| {
                    crate::settings::update(cx, |s| s.list_columns_first = !columns_first);
                    window.refresh();
                }),
            ))
        })
        .when(tiles_shown, |d| {
            d.child(row(t!("Izgarada ad satırları"), name_lines_choice(p, name_lines))).child(row(
                t!("Izgarada adın altında boyut"),
                crate::settings_view::switch("lt-size-line", p, size_line, move |window, cx| {
                    crate::settings::update(cx, |s| s.tile_size_line = !size_line);
                    window.refresh();
                }),
            ))
        })
        .when(videos_shown && thumbs, |d| {
            d.child(row(
                t!("Videoların üzerinde kaydırarak gezin"),
                crate::settings_view::switch("lt-flip", p, flip, move |window, cx| {
                    crate::settings::update(cx, |s| s.tile_flip = !flip);
                    window.refresh();
                }),
            ))
        })
        .child(row(
            t!("Uyarlanabilir düzen"),
            crate::settings_view::switch("lt-adaptive", p, adaptive, move |window, cx| {
                crate::settings::update(cx, |s| {
                    s.default_view = if adaptive { crate::settings::DefaultView::Details } else { crate::settings::DefaultView::Adaptive }
                });
                window.refresh();
            }),
        ))
        .when(dual_pane_switch_shown(pinned("dual"), can_split), |el| {
            el.child(row(
                t!("Çift panel"),
                crate::settings_view::switch("lt-dual", p, d, move |window, cx| {
                    refresh_flyout_after_action(owner, Box::new(crate::actions::ToggleDualPane), window, cx);
                }),
            ))
        })
        // (only while the tab is split: comparing is between its two panes)
        .when(d, |el| {
            el.child(row(
                t!("Panelleri karşılaştır"),
                crate::settings_view::switch("lt-compare", p, compared, move |window, cx| {
                    refresh_flyout_after_action(owner, Box::new(crate::actions::ComparePanes), window, cx);
                }),
            ))
        })
        // (off unless asked for: walking two whole trees reads every folder in them)
        .when(d && compared, |el| {
            el.child(row(
                t!("Alt klasörleri de karşılaştır"),
                crate::settings_view::switch("lt-compare-sub", p, subfolders, move |window, cx| {
                    refresh_flyout_after_action(owner, Box::new(crate::actions::CompareSubfolders), window, cx);
                }),
            ))
        })
        .when(!pinned("shelf"), |el| {
            el.child(row(
                t!("Raf"),
                crate::settings_view::switch("lt-shelf", p, sh, move |window, cx| {
                    refresh_flyout_after_action(owner, Box::new(crate::actions::ToggleShelf), window, cx);
                }),
            ))
        })
        .into_any_element()
}

/// How many lines a name takes under its tile, one button each.
fn name_lines_choice(p: &Palette, now: u8) -> AnyElement {
    let hover = p.hover;
    let button = |lines: u8| {
        let on = lines == now;
        rf_ui::a11y::radio(div().id(("lt-name-lines", lines as usize)), format!("{} {}", t!("Izgarada ad satırları"), lines), on)
            .size(px(28.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(theme::RADIUS_SM)
            .text_sm()
            .when(on, |d| d.bg(p.accent).text_color(p.accent_text))
            .when(!on, |d| d.hover(move |s| s.bg(hover)))
            .child(lines.to_string())
            .on_click(move |_, window, cx| {
                crate::settings::update(cx, |s| s.tile_name_lines = lines);
                window.refresh();
            })
    };
    h_flex().gap_1().children((2..=4).map(button)).into_any_element()
}

const SLIDER_TRACK_W: f32 = WIDTH - 32.;
const KNOB_D: f32 = 18.;
const KNOB_R: f32 = KNOB_D / 2.;
const MIN_ICON_SIZE: f32 = 12.;
const MAX_ICON_SIZE: f32 = 20.;

fn knob_left(frac: f32) -> f32 {
    frac.clamp(0., 1.) * (SLIDER_TRACK_W - KNOB_D)
}

/// Returns `(center_x, icon_size)` for each slider stop so every icon sits
/// centered directly under its corresponding slider knob stop.
fn size_stop_specs(stops: usize) -> Vec<(f32, f32)> {
    let stops = stops.max(2);
    let max_stop = (stops - 1) as f32;
    (0..stops)
        .map(|i| {
            let frac = i as f32 / max_stop;
            let center_x = knob_left(frac) + KNOB_R;
            let icon_size = MIN_ICON_SIZE + (MAX_ICON_SIZE - MIN_ICON_SIZE) * frac;
            (center_x, icon_size)
        })
        .collect()
}

/// The size a click on stop `i` selects. Stop 0 is a real size (the smallest), not "no size".
fn stop_value(i: usize) -> u8 {
    i.min(u8::MAX as usize) as u8
}

/// Whether stop `i` is the one the slider sits on, so its icon is drawn selected (a layout
/// without sizes, `enabled` off, shows no selected stop).
fn stop_selected(i: usize, cur: usize, enabled: bool) -> bool {
    enabled && i == cur
}

#[cfg(test)]
mod tests {
    // Explicit imports: `use super::*` pulls in `gpui`'s own `test` macro and shadows `#[test]`.
    use super::{KNOB_R, MAX_ICON_SIZE, MIN_ICON_SIZE, knob_left, size_stop_specs, stop_selected, stop_value};

    #[test]
    fn stop_icons_match_stop_count_and_align_with_knob_centers() {
        for stops in [5usize, 8usize] {
            let specs = size_stop_specs(stops);
            assert_eq!(specs.len(), stops);
            assert!((specs[0].1 - MIN_ICON_SIZE).abs() < 1e-4);
            assert!((specs[stops - 1].1 - MAX_ICON_SIZE).abs() < 1e-4);

            for (i, &(center_x, icon_size)) in specs.iter().enumerate() {
                let frac = i as f32 / (stops - 1) as f32;
                let knob_center = knob_left(frac) + KNOB_R;
                assert!(
                    (center_x - knob_center).abs() < 1e-4,
                    "stop {i}/{stops} icon center {center_x} != knob center {knob_center}"
                );
                if i > 0 {
                    assert!(icon_size > specs[i - 1].1);
                    assert!(center_x > specs[i - 1].0);
                }
            }
        }
    }

    #[test]
    fn smallest_stop_is_reachable_and_shown_selected() {
        for stops in [5usize, 8usize] {
            // stop 0 selects (and applies) the smallest size of either layout that has sizes
            assert_eq!(stop_value(0), 0, "stop 0 of {stops} must select a size");
            assert_eq!(crate::folder_view::ROW_SIZES[stop_value(0) as usize], 22., "Details row height at stop 0");
            assert_eq!(crate::folder_view::GRID_SIZES[stop_value(0) as usize].0, 76., "Grid tile width at stop 0");
            // ...and draws as selected when the slider sits on it, and only then
            assert!(stop_selected(0, 0, true), "stop 0 of {stops} must show as selected at size 0");
            assert!(!stop_selected(1, 0, true));
            assert!(!stop_selected(0, 1, true));
            assert!(!stop_selected(0, 0, false), "a layout without sizes shows no selected stop");
            // the leftmost icon sits under the knob's stop-0 position, at the smallest icon size
            let specs = size_stop_specs(stops);
            assert!((specs[0].0 - (knob_left(0.) + KNOB_R)).abs() < 1e-4);
            assert!((specs[0].1 - MIN_ICON_SIZE).abs() < 1e-4);
        }
    }

    #[test]
    fn dual_pane_switch_is_hidden_when_pinned_or_disallowed() {
        use super::dual_pane_switch_shown;
        assert!(dual_pane_switch_shown(false, true));
        assert!(!dual_pane_switch_shown(true, true));
        assert!(!dual_pane_switch_shown(false, false));
        assert!(!dual_pane_switch_shown(true, false));
    }

    #[test]
    fn details_five_stop_sizes_preserve_existing_scale() {
        let sizes: Vec<f32> = size_stop_specs(5).into_iter().map(|(_, s)| s).collect();
        assert_eq!(sizes, vec![12., 14., 16., 18., 20.]);
    }
}
