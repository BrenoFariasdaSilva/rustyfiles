//! The window's background picture, scaled to the open windows' size (issue 8595).
//!
//! GPUI used to decode the file at its full resolution and keep it in RAM and GPU memory even in a small window.
//! Here the picture is decoded off the interface thread to just cover the largest open window (without upscaling),
//! re-decoded only when a window crosses a 128-px size bucket (debounced while dragging), and dropped when cleared
//! or resting in the tray. JPEG XL goes through Windows' codec from the Microsoft Store (issue 6868).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use gpui::{App, Global, RenderImage, Task, Window, WindowId};
use rf_win::look::decode::{DecodedSource, JxlProblem, decode_jxl, decode_picture, dimensions};

use crate::t;

/// The longest side kept, px: a 4K screen's. A larger picture is made smaller while it is read.
const MAX_SIDE: u32 = 3840;
/// Physical window dimensions are rounded up to this step so small drags do not decode repeatedly.
const BUCKET_PX: u32 = 128;
/// Wait before decoding a new size for an image that is already on screen.
const RESIZE_DEBOUNCE: Duration = Duration::from_millis(180);

/// The kinds the file dialog offers.
pub const FILTER: &str = if cfg!(windows) { "*.png;*.jpg;*.jpeg;*.webp;*.bmp;*.gif;*.jxl" } else { "*.png;*.jpg;*.jpeg;*.webp;*.bmp;*.gif" };

struct BgCache {
    path: Option<PathBuf>,
    epoch: u64,
    windows: HashMap<WindowId, (u32, u32)>,
    src_size: Option<(u32, u32)>,
    shown: Option<(u32, Arc<RenderImage>)>,
    loading: Option<u32>,
    failed: bool,
    _task: Option<Task<()>>,
}

impl Default for BgCache {
    fn default() -> Self {
        Self { path: None, epoch: 0, windows: HashMap::new(), src_size: None, shown: None, loading: None, failed: false, _task: None }
    }
}

impl Global for BgCache {}

fn bucket(px: u32) -> u32 {
    px.clamp(1, MAX_SIDE).div_ceil(BUCKET_PX).saturating_mul(BUCKET_PX).min(MAX_SIDE)
}

/// Longest decoded side needed for `ObjectFit::Cover` inside `(view_w, view_h)`, without upscaling or passing [`MAX_SIDE`].
fn cover_max_side(src_w: u32, src_h: u32, view_w: u32, view_h: u32) -> u32 {
    if src_w == 0 || src_h == 0 || view_w == 0 || view_h == 0 {
        return view_w.max(view_h).clamp(BUCKET_PX, MAX_SIDE);
    }
    let src_long = src_w.max(src_h);
    let scale = (view_w as f64 / src_w as f64).max(view_h as f64 / src_h as f64);
    let need = (src_long as f64 * scale).ceil() as u32;
    need.clamp(1, src_long.min(MAX_SIDE))
}

fn is_jxl(path: &Path) -> bool {
    cfg!(windows) && path.extension().is_some_and(|e| e.eq_ignore_ascii_case("jxl"))
}

fn decode_image(path: &Path, view_w: u32, view_h: u32) -> Option<((u32, u32), u32, Arc<RenderImage>)> {
    // The side is the one `for_window` works out for the same window from the size given here: were it another one, the picture would be
    // read again and again. An animation's `decoded` size is that of its shrunk frames, so the file's own size comes first.
    let sized = |(w, h): (u32, u32), img| ((w, h), cover_max_side(w, h, view_w, view_h), img);
    let dims = dimensions(path).or_else(|| image::image_dimensions(path).ok());
    let target = dims.map_or_else(|| view_w.max(view_h).clamp(BUCKET_PX, MAX_SIDE), |(w, h)| cover_max_side(w, h, view_w, view_h));
    if is_jxl(path) {
        let b = match decode_jxl(path, target) {
            Ok(b) => b,
            Err(e) => {
                log::warn!("background picture: {}: {e:?}", path.display());
                return None;
            }
        };
        let img = crate::image_cache::to_render_image(&b)?;
        return Some(sized(dims.unwrap_or((b.width, b.height)), img));
    }
    let decoded = match decode_picture(path, target) {
        Ok(d) => d,
        Err(e) => {
            log::warn!("background picture: {}: {e:#}", path.display());
            return None;
        }
    };
    if matches!(decoded.source, DecodedSource::ShellThumbnail | DecodedSource::ShellImage) {
        log::warn!("background picture: {}: refusing shell fallback", path.display());
        return None;
    }
    let size = dims.unwrap_or((decoded.width, decoded.height));
    // (an animation stands still behind the window, as it always has: a moving one would draw the whole window anew at every frame)
    let (first, _) = decoded.frames.into_iter().next()?;
    Some(sized(size, crate::image_cache::to_render_image(&first)?))
}

fn drop_later(img: Option<Arc<RenderImage>>, cx: &mut App) {
    if let Some(img) = img {
        cx.defer(move |cx| cx.drop_image(img, None));
    }
}

/// Returns the background picture sized for the largest open window, starting or debouncing a background decode when needed.
pub fn for_window(path: &Path, window: &Window, cx: &mut App) -> Option<Arc<RenderImage>> {
    let vp = window.viewport_size();
    let scale = window.scale_factor().max(1.0);
    let vw = (f32::from(vp.width) * scale).round().max(0.0) as u32;
    let vh = (f32::from(vp.height) * scale).round().max(0.0) as u32;
    let wid = window.window_handle().window_id();
    let live: HashSet<WindowId> = cx.windows().into_iter().map(|w| w.window_id()).collect();

    if !cx.has_global::<BgCache>() {
        cx.set_global(BgCache::default());
    }
    let (old_img, spawn) = {
        let cache = cx.global_mut::<BgCache>();
        let mut old_img = None;
        if cache.path.as_deref() != Some(path) {
            cache.epoch = cache.epoch.wrapping_add(1);
            cache.path = Some(path.to_path_buf());
            cache.src_size = None;
            old_img = cache.shown.take().map(|(_, i)| i);
            cache.loading = None;
            cache.failed = false;
            cache._task = None;
        }
        if vw == 0 || vh == 0 {
            (old_img, None)
        } else {
            cache.windows.retain(|id, _| live.contains(id));
            cache.windows.insert(wid, (bucket(vw), bucket(vh)));
            let (max_bw, max_bh) = cache.windows.values().fold((0u32, 0u32), |(mw, mh), &(w, h)| (mw.max(w), mh.max(h)));
            if cache.failed {
                (old_img, None)
            } else {
                let want_side = match cache.src_size {
                    Some((sw, sh)) => cover_max_side(sw, sh, max_bw, max_bh),
                    None => max_bw.max(max_bh).min(MAX_SIDE),
                };
                let have_want = cache.src_size.is_some() && cache.shown.as_ref().is_some_and(|(side, _)| *side == want_side);
                let loading_want = cache.loading == Some(want_side);
                if have_want || loading_want {
                    (old_img, None)
                } else {
                    let debounce = cache.shown.is_some();
                    cache.loading = Some(want_side);
                    (old_img, Some((cache.epoch, path.to_path_buf(), max_bw, max_bh, debounce)))
                }
            }
        }
    };
    drop_later(old_img, cx);

    if let Some((epoch, path, max_bw, max_bh, debounce)) = spawn {
        let task = cx.spawn(async move |cx| {
            if debounce {
                cx.background_executor().timer(RESIZE_DEBOUNCE).await;
            }
            let decoded = cx.background_executor().spawn(async move { decode_image(&path, max_bw, max_bh) }).await;
            let _ = cx.update(|cx| {
                let (stale, old_img, refresh) = {
                    let cache = cx.global_mut::<BgCache>();
                    if cache.epoch != epoch {
                        (decoded.map(|(_, _, img)| img), None, false)
                    } else {
                        cache.loading = None;
                        cache._task = None;
                        match decoded {
                            Some((src_dims, decoded_side, img)) => {
                                cache.src_size = Some(src_dims);
                                cache.failed = false;
                                let old = cache.shown.replace((decoded_side, img)).map(|(_, i)| i);
                                (None, old, true)
                            }
                            None => {
                                cache.failed = true;
                                (None, cache.shown.take().map(|(_, i)| i), false)
                            }
                        }
                    }
                };
                drop_later(stale, cx);
                drop_later(old_img, cx);
                if refresh {
                    cx.refresh_windows();
                }
            });
        });
        let cache = cx.global_mut::<BgCache>();
        if cache.epoch == epoch {
            cache._task = Some(task);
        }
    }
    cx.global::<BgCache>().shown.as_ref().map(|(_, i)| i.clone())
}

/// Drops the cached background picture from memory and the GPU atlas.
pub fn clear(cx: &mut App) {
    if !cx.has_global::<BgCache>() {
        return;
    }
    let old_img = {
        let cache = cx.global_mut::<BgCache>();
        if cache.path.is_none() && cache.shown.is_none() && cache._task.is_none() {
            return;
        }
        cache.epoch = cache.epoch.wrapping_add(1);
        cache.path = None;
        cache.windows.clear();
        cache.src_size = None;
        cache.loading = None;
        cache.failed = false;
        cache._task = None;
        cache.shown.take().map(|(_, i)| i)
    };
    drop_later(old_img, cx);
}

/// Whether a picture just chosen can be shown, with the reason when it cannot. Reads the file: not for the interface thread.
pub fn check(path: &Path) -> Result<(), JxlProblem> {
    if is_jxl(path) { decode_jxl(path, MAX_SIDE).map(|_| ()) } else { Ok(()) }
}

pub fn why(problem: JxlProblem) -> &'static str {
    match problem {
        JxlProblem::NoCodec => t!("Bu JPEG XL resmi gösterilemiyor: Windows'un \"JPEG XL Görüntü Uzantısı\" gerekli (Microsoft Store)"),
        JxlProblem::Unreadable => t!("Bu JPEG XL resmi okunamadı; dosya bozuk olabilir."),
    }
}

/// Forgets what was read before, so a file chosen again is read again: it may have changed, or the codec may be there now.
pub fn forget(path: &PathBuf, cx: &mut App) {
    if cx.has_global::<BgCache>() && cx.global::<BgCache>().path.as_ref() == Some(path) {
        clear(cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bucket_rounds_up_and_caps_at_max_side() {
        assert_eq!(bucket(0), 128);
        assert_eq!(bucket(128), 128);
        assert_eq!(bucket(129), 256);
        assert_eq!(bucket(1200), 1280);
        assert_eq!(bucket(800), 896);
        assert_eq!(bucket(3840), MAX_SIDE);
        assert_eq!(bucket(5000), MAX_SIDE);
    }

    #[test]
    fn cover_max_side_matches_window_without_upscaling() {
        assert_eq!(cover_max_side(4096, 2160, 1280, 896), 1700);
        assert_eq!(cover_max_side(4096, 2160, 1920, 1080), 2048);
        assert_eq!(cover_max_side(4096, 2160, 3840, 2160), MAX_SIDE);
        // Portrait image covering a landscape window scales by width.
        assert_eq!(cover_max_side(2000, 4000, 1200, 800), 2400);
        // Small images are never upscaled past their original longest side.
        assert_eq!(cover_max_side(800, 600, 1920, 1080), 800);
        // Extreme panoramas stay capped at MAX_SIDE.
        assert_eq!(cover_max_side(8000, 1000, 1920, 1080), MAX_SIDE);
    }

    #[test]
    fn decode_image_shrinks_large_png_shows_a_gifs_first_frame_and_rejects_bad_files() {
        let dir = std::env::temp_dir().join(format!("rf-bg-picture-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let png = dir.join("big.png");
        image::RgbaImage::from_pixel(2048, 1080, image::Rgba([40, 90, 180, 255])).save(&png).unwrap();
        let (src, side, rendered) = decode_image(&png, 1024, 540).expect("big png should decode");
        assert_eq!(src, (2048, 1080));
        assert_eq!(side, 1024);
        assert_eq!(rendered.size(0), gpui::size(gpui::DevicePixels(1024), gpui::DevicePixels(540)));

        let gif_path = dir.join("anim.gif");
        let file = std::fs::File::create(&gif_path).unwrap();
        let mut enc = image::codecs::gif::GifEncoder::new(file);
        let f1 = image::Frame::from_parts(image::RgbaImage::from_pixel(301, 203, image::Rgba([255, 0, 0, 255])), 0, 0, image::Delay::from_numer_denom_ms(80, 1));
        let f2 = image::Frame::from_parts(image::RgbaImage::from_pixel(301, 203, image::Rgba([0, 0, 255, 255])), 0, 0, image::Delay::from_numer_denom_ms(120, 1));
        enc.encode_frames([f1, f2]).unwrap();
        drop(enc);
        let (src, side, still) = decode_image(&gif_path, 128, 128).expect("animated gif should decode");
        assert_eq!(still.frame_count(), 1, "it stands still");
        assert_eq!(src, (301, 203), "the file's size, not the shrunk frame's: a larger window still gets a sharper picture");
        assert_eq!(side, cover_max_side(src.0, src.1, 128, 128), "what the next look asks for, or it would be read for ever");

        let bad = dir.join("broken.png");
        std::fs::write(&bad, b"not an image").unwrap();
        assert!(decode_image(&bad, 1280, 896).is_none(), "corrupt files must not produce a shell fallback");
        assert!(decode_image(&dir.join("missing.png"), 1280, 896).is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_a_jpeg_xl_picture_is_checked_before_use() {
        for name in ["a.png", "a.jpg", "a.webp", "a.gif", "jxl", "a.jxl.png"] {
            assert_eq!(check(Path::new(name)), Ok(()), "{name}: not even opened");
        }
        assert_eq!(FILTER.contains("jxl"), cfg!(windows));
    }

    #[test]
    fn a_missing_codec_and_a_damaged_file_do_not_say_the_same() {
        assert!(why(JxlProblem::NoCodec).contains("Microsoft Store"));
        assert!(!why(JxlProblem::Unreadable).contains("Microsoft Store"));
    }
}
