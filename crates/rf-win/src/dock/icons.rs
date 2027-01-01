//! Icons for the dock: one function, [`icon_bgra`], that returns a square bitmap with alpha at exactly the pixel size asked for, for
//! whatever an item is made of (a program, an icon in a file, a packaged app, a shell place such as the Recycle Bin, a running
//! window that has an icon of its own). The shell's own icon machinery does the finding (`IShellItemImageFactory`, as `thumbs`
//! already uses for the file list); the resampling to the exact size is ours, because the shell answers with the nearest frame of
//! the icon, which is not the size the island wants.
//!
//! Blocking, with COM: call from a worker thread, never the UI thread.

use std::path::Path;

use super::model::IconSource;
use crate::thumbs::{Bgra, Kind};

/// What to ask the shell for when `px` is wanted: the next size up of the sizes icons are usually drawn in, so the shell hands back
/// a frame that is sharper than needed and our own resampling brings it down (a frame scaled UP by the shell is always soft).
pub fn request_size(px: u32) -> u32 {
    [32u32, 48, 64, 96, 128, 256].into_iter().find(|&s| s >= px).unwrap_or(256)
}

/// The icon for `src`, `px` x `px`, straight (not premultiplied) BGRA with alpha, top-down rows. A picture that is not square is
/// scaled to fit and centred on a transparent square.
pub fn icon_bgra(src: &IconSource, px: u32) -> anyhow::Result<Bgra> {
    Ok(fit_square(&raw_icon(src, px)?, px))
}

/// What the system gives for `src` when about `px` is wanted, at the size it came in (not fitted to a square). The dock's own loader
/// (`iconload`) takes it from here and does the resampling itself, from this picture, once for every size it keeps.
pub(super) fn raw_icon(src: &IconSource, px: u32) -> anyhow::Result<Bgra> {
    raw_icon_in(src, px, false)
}

/// [`raw_icon`]; `first`: the shell is asked before everything that waits for it.
fn raw_icon_in(src: &IconSource, px: u32, first: bool) -> anyhow::Result<Bgra> {
    anyhow::ensure!((1..=1024).contains(&px), "icon size {px} out of range");
    let shell = |p: &Path| on_shell_thread(p.to_path_buf(), request_size(px), first);
    let got = match src {
        // (an Inno Setup installer runs its wizard from a `.tmp` file. The shell goes by the ending and gives the blank document, not an
        // error, so the window's icon after it in the chain was never asked for either: issue 5207)
        IconSource::File(p) => match super::iconload::tmp_program_icon(p, px) {
            Some(b) => b,
            None => shell(p)?,
        },
        IconSource::Shell(name) => shell(Path::new(name))?,
        IconSource::Packaged(id) => shell(Path::new(&crate::apps::parsing_of(id)))?,
        // (an icon file on another computer is not opened, by this call or by the shell after it)
        IconSource::Resource { file, .. } if crate::folder_custom::icon_on_another_computer(file, None) => {
            anyhow::bail!("the icon file is on another computer")
        }
        IconSource::Resource { file, index } => match extract_resource(file, *index, px) {
            Some(b) => b,
            // a damaged or moved icon file: what the shell shows for the file itself
            None => shell(file)?,
        },
        IconSource::Window(hwnd) => window_icon(*hwnd, px).ok_or_else(|| anyhow::anyhow!("window {hwnd:#x} has no icon"))?,
    };
    Ok(got)
}

/// The first of `srcs` that gives a picture (see [`crate::dock::DockApp::icon_chain`]): the app's own icon, then what its windows have
/// set themselves, then its package's logo. The error is the first source's, which is the one that says why the app has no icon of its
/// own. An empty list is an error too.
///
/// For what the user is looking at now (the cards of Alt+Tab): the shell is asked before the icons that wait for it, or a card would
/// stay empty behind the hundreds Start's "All apps" asks for.
pub fn icon_bgra_chain(srcs: &[IconSource], px: u32) -> anyhow::Result<Bgra> {
    let mut first_error = None;
    for src in srcs {
        let t = std::time::Instant::now();
        log::debug!("dock icon: asking {src:?} at {px} px on tid {}", unsafe { windows::Win32::System::Threading::GetCurrentThreadId() });
        // A packaged app's own logo file first, its unplated form when the package has one, as the dock loads it
        // (`iconload::fetch`): the shell's icon for `shell:AppsFolder\id` is the logo small on a plate of the accent colour
        // (issue 3555, as "Open with" had in 1198). The shell stays the fallback for a package whose files cannot be read.
        if let IconSource::Packaged(id) = src
            && let Some(logo) = super::iconload::package_logo(id, px)
        {
            log::debug!("dock icon: {src:?} gave its package's logo in {:?}", t.elapsed());
            return Ok(fit_square(&logo.bgra, px));
        }
        match raw_icon_in(src, px, true).map(|b| fit_square(&b, px)) {
            Ok(b) => {
                log::debug!("dock icon: {src:?} gave a picture in {:?}", t.elapsed());
                return Ok(b);
            }
            Err(e) => {
                log::debug!("dock icon: {src:?} failed in {:?}: {e:#}", t.elapsed());
                first_error.get_or_insert(e);
            }
        }
    }
    Err(first_error.unwrap_or_else(|| anyhow::anyhow!("no icon source")))
}

/// The biggest frame many programs have. Asked for more, the shell centres that frame in the bigger picture and draws a thin box
/// around it.
const SMALL_FRAME_PX: u32 = 48;

/// How big the shell draws that frame inside the box, at the system's `dpi`: it scales it with the display for a program that knows the
/// display's scaling, as ours does (72 px at 150 %). Pure.
fn boxed_icon_px(dpi: u32) -> u32 {
    (SMALL_FRAME_PX * dpi.max(96)).div_ceil(96)
}

/// Whether `img` is a small icon the shell centred in a bigger picture: a thin translucent line along the edges, nothing inside it,
/// and the icon in the middle `icon` px ([`boxed_icon_px`]). Scaled down as a whole, such a picture leaves the icon far too small.
/// (Measured on Windows 11 at 54, 96, 128 and 256 px: the line is 1 to 5 px wide, its alpha 13 to 77, its corners can be missing.) Pure.
fn small_icon_in_a_box(img: &Bgra, icon: u32) -> bool {
    let side = img.width;
    if side != img.height || side <= icon || img.data.len() != (side * side * 4) as usize {
        return false;
    }
    let line = side.div_ceil(SMALL_FRAME_PX);
    let from = (side - icon) / 2;
    let middle = from..side - from;
    let (mut outermost, mut translucent) = (0u32, 0u32);
    for (i, p) in img.data.as_chunks::<4>().0.iter().enumerate() {
        let (x, y) = (i as u32 % side, i as u32 / side);
        let edge = x.min(y).min(side - 1 - x).min(side - 1 - y);
        if edge == 0 {
            outermost += 1;
            translucent += u32::from((1..128).contains(&p[3]));
        } else if edge >= line && p[3] != 0 && !(middle.contains(&x) && middle.contains(&y)) {
            return false;
        }
    }
    translucent * 10 >= outermost * 9
}

/// The square of `side` px of `img` that starts `from` px from its left and from its top. Pure.
fn cut(img: &Bgra, from: u32, side: u32) -> Bgra {
    let rows = (from..from + side).flat_map(|y| {
        let row = ((y * img.width + from) * 4) as usize;
        &img.data[row..row + (side * 4) as usize]
    });
    Bgra { width: side, height: side, data: rows.copied().collect() }
}

/// The icon of `icon` px in the middle of `img`, without its box. Sometimes the shell puts a [`SMALL_FRAME_PX`] icon in the top left
/// corner of that place instead, and then only the corner is cut out. That happens when its icon cache was just emptied and a program
/// that does not know the display's scaling asked for the same icon first. Pure.
fn out_of_its_box(img: &Bgra, icon: u32) -> Bgra {
    let place = cut(img, (img.width - icon) / 2, icon);
    let (mut first, mut last) = ((icon, icon), (0, 0));
    for (i, p) in place.data.as_chunks::<4>().0.iter().enumerate() {
        if p[3] != 0 {
            let (x, y) = (i as u32 % icon, i as u32 / icon);
            first = (first.0.min(x), first.1.min(y));
            last = (last.0.max(x), last.1.max(y));
        }
    }
    // (a small drawing in the middle of the place can end inside the corner too, so it has to be nearer the corner's centre)
    let in_corner = |first: u32, last: u32| last < SMALL_FRAME_PX && first + last + 1 < (SMALL_FRAME_PX + icon) / 2;
    if in_corner(first.0, last.0) && in_corner(first.1, last.1) { cut(&place, 0, SMALL_FRAME_PX) } else { place }
}

/// The shell's icon for `p` at about `size` px. A program without a frame that big gives its small one, without the box the shell draws
/// around it (see [`small_icon_in_a_box`]): the caller scales it to the size it needs. It is cut out of the picture:
/// asked again for 48 px, the shell gives a smaller icon in a corner more often (see [`out_of_its_box`]).
fn shell_icon(p: &Path, size: u32) -> anyhow::Result<Bgra> {
    let img = ask_shell(p, size)?;
    // (the shell and this call both go by whether the program knows the display's scaling)
    let dpi = unsafe { windows::Win32::UI::HiDpi::GetDpiForSystem() };
    let icon = boxed_icon_px(dpi);
    Ok(if small_icon_in_a_box(&img, icon) { out_of_its_box(&img, icon) } else { img })
}

/// The shell's icon for `p` at about `size` px, as the shell gives it. The shell answers E_PENDING ("not ready yet") when another
/// thread is just extracting the same icon (the dock asks for many at once, and a program's icon can be asked for at two sizes); the
/// answer is there a moment later, so a few short waits are worth more than a missing icon.
fn ask_shell(p: &Path, size: u32) -> anyhow::Result<Bgra> {
    const E_PENDING: i32 = 0x8000_000Au32 as i32;
    let mut tries = 0;
    loop {
        match crate::thumbs::get_image(p, size, Kind::Icon) {
            Err(e) if tries < 8 && e.downcast_ref::<windows::core::Error>().is_some_and(|w| w.code().0 == E_PENDING) => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
            other => return other,
        }
    }
}

/// How long the shell may take for one icon before the dock gives up on this ask (it asks again later).
const SHELL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(4);
/// How long an icon may wait for the shell thread in all, its queue included (`sta::call_from_start`): Start asks for every app's icon at once.
const SHELL_QUEUE_CAP: std::time::Duration = std::time::Duration::from_secs(60);

/// The shell's icon for `p`, asked on the shell thread and waited for here, with a limit (see [`crate::sta::call`] for what happened
/// when the dock's worker threads asked the shell themselves).
fn on_shell_thread(p: std::path::PathBuf, size: u32, first: bool) -> anyhow::Result<Bgra> {
    let ask = move || shell_icon(&p, size);
    let got = if first { crate::sta::call_first_from_start(SHELL_TIMEOUT, SHELL_QUEUE_CAP, ask) } else { crate::sta::call_from_start(SHELL_TIMEOUT, SHELL_QUEUE_CAP, ask) };
    match got {
        Some(r) => r,
        None => anyhow::bail!("the shell did not give the icon in {SHELL_TIMEOUT:?}"),
    }
}

/// The bitmap as RGBA bytes (what image libraries and some GPU upload paths want).
pub fn to_rgba(b: &Bgra) -> Vec<u8> {
    let mut v = b.data.clone();
    for p in v.as_chunks_mut::<4>().0.iter_mut() {
        p.swap(0, 2);
    }
    v
}

/// Scales `img` to fit into a `px` x `px` square, centred on transparent pixels. Downscaling averages the covered source pixels
/// (area weighting), upscaling interpolates; colours are weighted by their alpha, so the edge of an icon does not pick up the dark
/// fringe that transparent black pixels would give it.
pub fn fit_square(img: &Bgra, px: u32) -> Bgra {
    if img.width == px && img.height == px && img.data.len() == (px * px * 4) as usize {
        return img.clone();
    }
    let mut out = Bgra { width: px, height: px, data: vec![0; (px * px * 4) as usize] };
    if img.width == 0 || img.height == 0 || img.data.len() < (img.width * img.height * 4) as usize {
        return out;
    }
    let k = px as f32 / img.width.max(img.height) as f32;
    let dw = ((img.width as f32 * k).round() as u32).clamp(1, px);
    let dh = ((img.height as f32 * k).round() as u32).clamp(1, px);
    let scaled = resample(img, dw, dh);
    let (ox, oy) = ((px - dw) / 2, (px - dh) / 2);
    for y in 0..dh {
        let from = (y * dw * 4) as usize;
        let to = (((y + oy) * px + ox) * 4) as usize;
        out.data[to..to + (dw * 4) as usize].copy_from_slice(&scaled[from..from + (dw * 4) as usize]);
    }
    out
}

fn resample(src: &Bgra, dw: u32, dh: u32) -> Vec<u8> {
    let (sw, sh) = (src.width as usize, src.height as usize);
    // premultiplied floats
    let pre: Vec<[f32; 4]> = src
        .data
        .as_chunks::<4>().0.iter()
        .take(sw * sh)
        .map(|p| {
            let a = p[3] as f32 / 255.0;
            [p[0] as f32 * a, p[1] as f32 * a, p[2] as f32 * a, a * 255.0]
        })
        .collect();
    let at = |x: isize, y: isize| pre[y.clamp(0, sh as isize - 1) as usize * sw + x.clamp(0, sw as isize - 1) as usize];
    let (fx, fy) = (sw as f32 / dw as f32, sh as f32 / dh as f32);
    let mut out = vec![0u8; (dw * dh * 4) as usize];
    for dy in 0..dh as usize {
        for dx in 0..dw as usize {
            let mut acc = [0f32; 4];
            if fx > 1.0 || fy > 1.0 {
                // average of the footprint, edge pixels weighted by how much of them is covered
                let (x0, x1) = (dx as f32 * fx, (dx + 1) as f32 * fx);
                let (y0, y1) = (dy as f32 * fy, (dy + 1) as f32 * fy);
                let mut wsum = 0.0;
                let mut y = y0.floor() as isize;
                while (y as f32) < y1 && (y as usize) < sh {
                    let wy = (y1.min(y as f32 + 1.0) - y0.max(y as f32)).max(0.0);
                    let mut x = x0.floor() as isize;
                    while (x as f32) < x1 && (x as usize) < sw {
                        let wx = (x1.min(x as f32 + 1.0) - x0.max(x as f32)).max(0.0);
                        let w = wx * wy;
                        let p = at(x, y);
                        for c in 0..4 {
                            acc[c] += p[c] * w;
                        }
                        wsum += w;
                        x += 1;
                    }
                    y += 1;
                }
                if wsum > 0.0 {
                    for a in &mut acc {
                        *a /= wsum;
                    }
                }
            } else {
                // bilinear at the centre of the destination pixel
                let (cx, cy) = ((dx as f32 + 0.5) * fx - 0.5, (dy as f32 + 0.5) * fy - 0.5);
                let (x0, y0) = (cx.floor(), cy.floor());
                let (tx, ty) = (cx - x0, cy - y0);
                let (x0, y0) = (x0 as isize, y0 as isize);
                let (p00, p10, p01, p11) = (at(x0, y0), at(x0 + 1, y0), at(x0, y0 + 1), at(x0 + 1, y0 + 1));
                for c in 0..4 {
                    acc[c] = (p00[c] * (1.0 - tx) + p10[c] * tx) * (1.0 - ty) + (p01[c] * (1.0 - tx) + p11[c] * tx) * ty;
                }
            }
            let a = acc[3];
            let o = (dy * dw as usize + dx) * 4;
            if a > 0.0 {
                let un = 255.0 / a;
                out[o] = (acc[0] * un).round().clamp(0.0, 255.0) as u8;
                out[o + 1] = (acc[1] * un).round().clamp(0.0, 255.0) as u8;
                out[o + 2] = (acc[2] * un).round().clamp(0.0, 255.0) as u8;
                out[o + 3] = a.round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    out
}

/// An icon stored in a file, at the size asked for (`PrivateExtractIconsW` picks the frame closest to it).
pub(crate) fn extract_resource(file: &Path, index: i32, px: u32) -> Option<Bgra> {
    use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, HICON, PrivateExtractIconsW};
    let w = crate::wide::wide(file);
    let mut buf = [0u16; 260];
    let n = w.len().min(buf.len() - 1);
    buf[..n].copy_from_slice(&w[..n]);
    let mut icons = [HICON::default()];
    let got = unsafe { PrivateExtractIconsW(&buf, index, px as i32, px as i32, Some(&mut icons), None, 0) };
    if got == 0 || got == u32::MAX || icons[0].is_invalid() {
        return None;
    }
    let r = hicon_to_bgra(icons[0]);
    unsafe {
        let _ = DestroyIcon(icons[0]);
    }
    r
}

/// The generic Windows application icon (`IDI_APPLICATION`) that classes get by default. It must not be treated as a window's own
/// icon, or it beats the program's embedded icon when `WM_GETICON` returns 0 or times out during startup.
fn is_stock_app_icon(icon: windows::Win32::UI::WindowsAndMessaging::HICON) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{IDI_APPLICATION, LoadIconW};
    unsafe { LoadIconW(None, IDI_APPLICATION).is_ok_and(|stock| icon.0 == stock.0) }
}

/// The handle of the icon a window has set itself, 0 when it has none. `None`: it did not answer in time.
pub(super) fn asked_icon(hwnd: isize) -> Option<isize> {
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{ICON_BIG, ICON_SMALL2, SMTO_ABORTIFHUNG, SMTO_BLOCK, SendMessageTimeoutW, WM_GETICON};
    let ask = |kind: u32| {
        let mut out = 0usize;
        let r = unsafe { SendMessageTimeoutW(HWND(hwnd as *mut _), WM_GETICON, WPARAM(kind as usize), LPARAM(0), SMTO_ABORTIFHUNG | SMTO_BLOCK, 100, Some(&mut out)) };
        // the stock application icon every class gets by default is not the window's own: it counts as none
        (r.0 != 0).then_some(if out != 0 && is_stock_app_icon(windows::Win32::UI::WindowsAndMessaging::HICON(out as *mut _)) { 0 } else { out as isize })
    };
    match ask(ICON_BIG)? {
        0 => ask(ICON_SMALL2),
        icon => Some(icon),
    }
}

/// The icon a window has set itself (or its class has), asked without ever waiting long for a window that does not answer.
pub(super) fn window_icon(hwnd: isize, px: u32) -> Option<Bgra> {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{GCLP_HICON, GCLP_HICONSM, GetClassLongPtrW, HICON};
    let h = HWND(hwnd as *mut _);
    let asked = asked_icon(hwnd);
    // (a window that is busy now, or gets another icon later, is looked at again)
    super::iconwatch::read(hwnd, asked);
    let class = |idx| {
        let v = unsafe { GetClassLongPtrW(h, idx) };
        (v != 0).then_some(HICON(v as *mut _)).filter(|&h| !is_stock_app_icon(h))
    };
    // never destroyed: these belong to the window or its class
    let icon = asked.filter(|i| *i != 0).map(|i| HICON(i as *mut _)).or_else(|| class(GCLP_HICON)).or_else(|| class(GCLP_HICONSM))?;
    let _ = px;
    hicon_to_bgra(icon)
}

/// An `HICON` as straight-alpha BGRA at its own size. An icon without an alpha channel gets its transparency from its mask.
pub(crate) fn hicon_to_bgra(icon: windows::Win32::UI::WindowsAndMessaging::HICON) -> Option<Bgra> {
    use windows::Win32::Graphics::Gdi::{BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DeleteObject, GetDC, GetDIBits, GetObjectW, HGDIOBJ, ReleaseDC};
    use windows::Win32::UI::WindowsAndMessaging::{GetIconInfo, ICONINFO};
    unsafe {
        let mut ii = ICONINFO::default();
        GetIconInfo(icon, &mut ii).ok()?;
        let free = |ii: &ICONINFO| {
            if !ii.hbmColor.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(ii.hbmColor.0));
            }
            if !ii.hbmMask.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(ii.hbmMask.0));
            }
        };
        if ii.hbmColor.is_invalid() {
            // a monochrome icon (colour and mask stacked in one bitmap): not worth drawing
            free(&ii);
            return None;
        }
        let mut bm = BITMAP::default();
        if GetObjectW(HGDIOBJ(ii.hbmColor.0), size_of::<BITMAP>() as i32, Some(&mut bm as *mut _ as *mut _)) == 0 || bm.bmWidth <= 0 || bm.bmHeight <= 0 {
            free(&ii);
            return None;
        }
        let (w, h) = (bm.bmWidth as u32, bm.bmHeight as u32);
        let read = |bmp: windows::Win32::Graphics::Gdi::HBITMAP| -> Option<Vec<u8>> {
            let mut data = vec![0u8; crate::thumbs::bgra_bytes(w, h)?];
            let mut bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w as i32,
                    biHeight: -(h as i32),
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let dc = GetDC(None);
            let lines = GetDIBits(dc, bmp, 0, h, Some(data.as_mut_ptr() as *mut _), &mut bmi, DIB_RGB_COLORS);
            ReleaseDC(None, dc);
            (lines as u32 == h).then_some(data)
        };
        let color = read(ii.hbmColor);
        let mask = if ii.hbmMask.is_invalid() { None } else { read(ii.hbmMask) };
        free(&ii);
        let mut data = color?;
        if data.as_chunks::<4>().0.iter().all(|p| p[3] == 0) {
            // no alpha channel: opaque where the mask is black
            for (i, p) in data.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let opaque = mask.as_ref().is_none_or(|m| m[i * 4] == 0);
                p[3] = if opaque { 255 } else { 0 };
            }
        }
        Some(Bgra { width: w, height: h, data })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(w: u32, h: u32, bgra: [u8; 4]) -> Bgra {
        Bgra { width: w, height: h, data: bgra.iter().copied().cycle().take((w * h * 4) as usize).collect() }
    }

    fn at(b: &Bgra, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * b.width + x) * 4) as usize;
        [b.data[i], b.data[i + 1], b.data[i + 2], b.data[i + 3]]
    }

    #[test]
    fn request_sizes_are_the_next_size_up() {
        assert_eq!(request_size(16), 32);
        assert_eq!(request_size(44), 48);
        assert_eq!(request_size(56), 64);
        assert_eq!(request_size(84), 96);
        assert_eq!(request_size(500), 256);
    }

    /// A `side` px picture with a line of `alpha` along its edges and an opaque square of `icon` px in the middle.
    fn boxed(side: u32, alpha: u8, icon: u32) -> Bgra {
        let mut b = solid(side, side, [0; 4]);
        let from = (side - icon) / 2;
        for (i, p) in b.data.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let (x, y) = (i as u32 % side, i as u32 / side);
            if x == 0 || y == 0 || x == side - 1 || y == side - 1 {
                *p = [168, 168, 168, alpha];
            } else if (from..from + icon).contains(&x) && (from..from + icon).contains(&y) {
                *p = [66, 174, 0, 255];
            }
        }
        b
    }

    #[test]
    fn a_small_icon_the_shell_put_in_a_box_is_recognised() {
        for side in [54, 64, 96, 128, 256] {
            assert!(small_icon_in_a_box(&boxed(side, 47, 48), 48), "a 48 px icon in a {side} px box");
        }
        let mut no_corners = boxed(256, 38, 48);
        for (x, y) in [(0, 0), (255, 0), (0, 255), (255, 255)] {
            no_corners.data[((y * 256 + x) * 4 + 3) as usize] = 0;
        }
        assert!(small_icon_in_a_box(&no_corners, 48), "the shell leaves the corners of the 256 px box out");
    }

    #[test]
    fn an_icon_drawn_at_full_size_is_not_taken_for_a_boxed_one() {
        assert!(!small_icon_in_a_box(&solid(256, 256, [66, 174, 0, 255]), 48), "an icon that fills the picture");
        assert!(!small_icon_in_a_box(&boxed(256, 0, 48), 48), "a small drawing without a box is the icon's own look");
        assert!(!small_icon_in_a_box(&boxed(256, 255, 48), 48), "an opaque border is part of the icon");
        assert!(!small_icon_in_a_box(&boxed(256, 47, 200), 48), "a big drawing with a thin border");
        assert!(!small_icon_in_a_box(&boxed(48, 47, 20), 48), "a picture no bigger than the icon has no box");
        assert!(!small_icon_in_a_box(&Bgra { width: 256, height: 256, data: Vec::new() }, 48), "a picture without its pixels");
    }

    /// On a scaled display the icon in the box is bigger than 48 px, and Start still showed it tiny.
    #[test]
    fn a_boxed_icon_is_recognised_at_every_display_scaling() {
        for (dpi, icon) in [(96, 48), (120, 60), (144, 72), (168, 84), (192, 96), (240, 120), (288, 144)] {
            assert_eq!(boxed_icon_px(dpi), icon);
            assert!(small_icon_in_a_box(&boxed(256, 38, icon), boxed_icon_px(dpi)), "a {icon} px icon at {dpi} dpi");
            assert!(!small_icon_in_a_box(&boxed(256, 38, icon + 8), boxed_icon_px(dpi)), "a bigger drawing at {dpi} dpi");
        }
    }

    #[test]
    fn the_icon_is_cut_out_of_its_box_whole() {
        for (side, icon) in [(256, 48), (256, 72), (128, 72), (96, 60)] {
            let b = out_of_its_box(&boxed(side, 47, icon), icon);
            assert_eq!((b.width, b.height, b.data.len()), (icon, icon, (icon * icon * 4) as usize));
            assert!(b.data.as_chunks::<4>().0.iter().all(|p| *p == [66, 174, 0, 255]), "a {icon} px icon in a {side} px box");
        }
    }

    /// A 256 px box with an opaque square that goes from `from` to `to` px, both ways, in the place of an icon of `icon` px.
    fn boxed_drawing(icon: u32, from: u32, to: u32) -> Bgra {
        let mut b = boxed(256, 47, 0);
        let place = (256 - icon) / 2;
        for y in place + from..place + to {
            for x in place + from..place + to {
                b.data[((y * 256 + x) * 4) as usize..][..4].copy_from_slice(&[66, 174, 0, 255]);
            }
        }
        b
    }

    #[test]
    fn an_icon_left_in_the_corner_of_its_place_is_cut_out_there() {
        for icon in [60, 72, 96, 144] {
            let b = out_of_its_box(&boxed_drawing(icon, 0, 48), icon);
            assert_eq!(b.width, 48, "a 48 px icon in the place of a {icon} px one");
            assert!(b.data.as_chunks::<4>().0.iter().all(|p| p[3] == 255));
            assert_eq!(out_of_its_box(&boxed_drawing(icon, 9, 39), icon).width, 48, "a small drawing in the 48 px icon");
            assert_eq!(out_of_its_box(&boxed_drawing(icon, icon / 2 - 8, icon / 2 + 8), icon).width, icon, "a small drawing in the middle");
            assert_eq!(out_of_its_box(&boxed_drawing(icon, 0, 49), icon).width, icon, "a drawing that goes past the corner");
        }
        assert_eq!(out_of_its_box(&boxed_drawing(48, 0, 30), 48).width, 48, "without scaling there is one size only");
        assert_eq!(out_of_its_box(&boxed_drawing(72, 0, 0), 72).width, 72, "an empty picture");
    }

    /// The shell itself: an icon file with only a 48 px frame, asked for at a size above it.
    #[test]
    fn an_icon_without_a_big_frame_fills_the_size_it_is_drawn_at() {
        let ico = std::env::temp_dir().join(format!("rustyfiles-only-48-px-{}.ico", std::process::id()));
        image::RgbaImage::from_pixel(48, 48, image::Rgba([0, 174, 66, 255])).save(&ico).unwrap();
        let b = icon_bgra(&IconSource::Shell(ico.to_string_lossy().into_owned()), 54);
        let _ = std::fs::remove_file(&ico);
        let b = b.unwrap();
        for (x, y) in [(2, 27), (51, 27), (27, 2), (27, 51), (27, 27)] {
            assert_eq!(at(&b, x, y)[3], 255, "the icon reaches {x},{y}");
        }
    }

    /// The same in a program that knows the display's scaling, as ours does. In a process of its own: the shell keeps the size of its
    /// icons for the whole process, so the tests beside this one would get theirs bigger too.
    #[test]
    fn an_icon_without_a_big_frame_fills_its_size_on_a_scaled_display() {
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "dock::icons::tests::scaled_display_child", "--nocapture"])
            .env("RUSTYFILES_ICON_SCALED_TEST", "1")
            .output()
            .unwrap();
        assert!(child.status.success(), "{}", String::from_utf8_lossy(&child.stderr));
    }

    #[test]
    fn scaled_display_child() {
        use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};
        if std::env::var_os("RUSTYFILES_ICON_SCALED_TEST").is_none() {
            return;
        }
        unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) }.unwrap();
        let ico = std::env::temp_dir().join(format!("rustyfiles-only-48-px-scaled-{}.ico", std::process::id()));
        image::RgbaImage::from_pixel(48, 48, image::Rgba([0, 174, 66, 255])).save(&ico).unwrap();
        // (the loader Start uses: it asks the shell for 256 px, and at 64 px there is no box)
        let b = crate::dock::iconload::load_one(&[IconSource::Shell(ico.to_string_lossy().into_owned())], 54);
        let _ = std::fs::remove_file(&ico);
        let b = b.unwrap();
        for (x, y) in [(2, 27), (51, 27), (27, 2), (27, 51), (27, 27)] {
            // (the shell's own scaling can leave 254; the line of the box has 77 at most)
            assert!(at(&b, x, y)[3] > 250, "the icon reaches {x},{y}");
        }
    }

    #[test]
    fn the_exact_size_comes_back_unchanged() {
        let b = solid(44, 44, [10, 20, 30, 255]);
        let f = fit_square(&b, 44);
        assert_eq!((f.width, f.height), (44, 44));
        assert_eq!(f.data, b.data);
    }

    #[test]
    fn scaling_keeps_a_solid_colour_and_its_alpha() {
        for (from, to) in [(64u32, 44u32), (256, 44), (48, 44), (32, 44), (44, 84)] {
            let f = fit_square(&solid(from, from, [10, 200, 90, 255]), to);
            assert_eq!((f.width, f.height), (to, to));
            for (x, y) in [(0, 0), (to / 2, to / 2), (to - 1, to - 1)] {
                assert_eq!(at(&f, x, y), [10, 200, 90, 255], "{from} -> {to} at {x},{y}");
            }
            let t = fit_square(&solid(from, from, [40, 60, 80, 128]), to);
            let p = at(&t, to / 2, to / 2);
            assert_eq!(p[3], 128);
            assert!((p[0] as i32 - 40).abs() <= 1 && (p[1] as i32 - 60).abs() <= 1 && (p[2] as i32 - 80).abs() <= 1, "{p:?}");
        }
    }

    #[test]
    fn a_soft_edge_does_not_pick_up_a_dark_fringe() {
        // the left 30 of 64 columns opaque red, the rest fully transparent black (the boundary falls inside a destination pixel): after scaling down, the pixels on the boundary are red with partial alpha
        let mut b = solid(64, 64, [0, 0, 0, 0]);
        for y in 0..64 {
            for x in 0..30 {
                let i = ((y * 64 + x) * 4) as usize;
                b.data[i..i + 4].copy_from_slice(&[0, 0, 255, 255]);
            }
        }
        let f = fit_square(&b, 44);
        let edge = (0..44).map(|x| at(&f, x, 22)).find(|p| p[3] > 0 && p[3] < 255).expect("a partly covered pixel");
        assert!(edge[2] >= 250 && edge[0] <= 3, "the boundary is red, not dark red: {edge:?}");
        assert_eq!(at(&f, 2, 22), [0, 0, 255, 255]);
        assert_eq!(at(&f, 40, 22)[3], 0);
    }

    #[test]
    fn a_wide_picture_is_centred_on_a_transparent_square() {
        let f = fit_square(&solid(64, 32, [1, 2, 3, 255]), 44);
        assert_eq!((f.width, f.height), (44, 44));
        assert_eq!(at(&f, 22, 22), [1, 2, 3, 255]);
        assert_eq!(at(&f, 22, 0)[3], 0, "above the picture");
        assert_eq!(at(&f, 22, 43)[3], 0, "below the picture");
        assert_eq!(at(&f, 0, 22)[3], 255, "the width is used in full");
    }

    #[test]
    fn nonsense_input_gives_a_transparent_square_not_a_panic() {
        let f = fit_square(&Bgra { width: 4, height: 4, data: vec![0; 3] }, 8);
        assert_eq!((f.width, f.height, f.data.len()), (8, 8, 256));
        assert!(f.data.iter().all(|&b| b == 0));
        assert!(icon_bgra(&IconSource::File("x".into()), 0).is_err());
        assert!(icon_bgra(&IconSource::Window(0), 44).is_err());
    }

    #[test]
    fn the_chain_takes_the_first_source_that_gives_a_picture() {
        let good = IconSource::File(r"C:\Windows\explorer.exe".into());
        let bad = IconSource::File(r"C:\no\such\program.exe".into());
        // a window that does not exist has no icon either
        let no_window = IconSource::Window(0x7fff_0001);
        let img = icon_bgra_chain(&[bad.clone(), no_window.clone(), good.clone()], 44).expect("the third source works");
        assert_eq!((img.width, img.height), (44, 44));
        assert_eq!(icon_bgra_chain(&[good.clone(), bad.clone()], 44).unwrap().data, icon_bgra(&good, 44).unwrap().data, "the first that works is the one used");
        // nothing works: an error, not a panic (the dock draws its letter)
        assert!(icon_bgra_chain(&[bad, no_window], 44).is_err());
        assert!(icon_bgra_chain(&[], 44).is_err());
    }

    #[test]
    fn stock_app_icon_is_recognized() {
        use windows::Win32::UI::WindowsAndMessaging::{HICON, IDI_APPLICATION, LoadIconW};
        let stock = unsafe { LoadIconW(None, IDI_APPLICATION) }.expect("stock IDI_APPLICATION icon");
        assert!(is_stock_app_icon(stock));
        assert!(!is_stock_app_icon(HICON::default()));
        assert!(!is_stock_app_icon(HICON(1 as *mut _)));
    }

    #[test]
    fn rgba_swaps_red_and_blue() {
        let b = solid(1, 1, [1, 2, 3, 4]);
        assert_eq!(to_rgba(&b), vec![3, 2, 1, 4]);
    }

    // The shell tests below only read: they ask the shell for icons of what every Windows has.

    #[test]
    fn a_program_has_an_icon_at_the_exact_size_with_alpha() {
        let img = icon_bgra(&IconSource::File(r"C:\Windows\explorer.exe".into()), 44).unwrap();
        assert_eq!((img.width, img.height), (44, 44));
        assert!(img.data.as_chunks::<4>().0.iter().any(|p| p[3] == 255), "something opaque");
        assert!(img.data.as_chunks::<4>().0.iter().any(|p| p[3] < 255), "and something transparent around it");
    }

    #[test]
    fn the_recycle_bin_and_downloads_have_icons() {
        let rb = icon_bgra(&IconSource::Shell("shell:RecycleBinFolder".into()), 56).unwrap();
        assert_eq!((rb.width, rb.height), (56, 56));
        assert!(rb.data.as_chunks::<4>().0.iter().any(|p| p[3] > 0));
        let dl = icon_bgra(&super::super::model::Place::Downloads.icon_source(), 56).unwrap();
        assert!(dl.data.as_chunks::<4>().0.iter().any(|p| p[3] > 0));
        let tm = icon_bgra(&super::super::model::Place::TaskManager.icon_source(), 56).unwrap();
        assert!(tm.data.as_chunks::<4>().0.iter().any(|p| p[3] > 0));
    }

    #[test]
    fn an_icon_stored_in_a_file_is_found_by_index() {
        let img = icon_bgra(&IconSource::Resource { file: r"C:\Windows\System32\shell32.dll".into(), index: 3 }, 44).unwrap();
        assert_eq!((img.width, img.height), (44, 44));
        assert!(img.data.as_chunks::<4>().0.iter().any(|p| p[3] > 0));
    }

    #[test]
    fn a_packaged_app_has_an_icon() {
        // Settings is on every Windows 10 and 11
        let img = icon_bgra(&IconSource::Packaged("windows.immersivecontrolpanel_cw5n1h2txyewy!microsoft.windows.immersivecontrolpanel".into()), 44);
        if let Ok(img) = img {
            assert_eq!((img.width, img.height), (44, 44));
        }
    }

    #[test]
    fn the_chain_draws_a_packaged_app_without_its_coloured_plate() {
        // Issue 3555: the shell's icon for a package is the logo on an opaque plate of the accent colour; the chain takes the
        // package's own file, which has transparent pixels. (Settings is on every Windows 10 and 11; skipped where it cannot be read.)
        let id = "windows.immersivecontrolpanel_cw5n1h2txyewy!microsoft.windows.immersivecontrolpanel";
        if super::super::iconload::package_logo(id, 48).is_none() {
            return;
        }
        let img = icon_bgra_chain(&[IconSource::Packaged(id.into())], 48).unwrap();
        assert_eq!((img.width, img.height), (48, 48));
        assert!(img.data.as_chunks::<4>().0.iter().any(|p| p[3] == 0), "transparent around the logo, not a plate");
    }
}
