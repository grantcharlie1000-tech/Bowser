//! Decode only raster site icons. Never hand a web response to an SVG loader.
use super::{FaviconBitmap, MAX_FAVICON_FILE_BYTES};
use webkit6::gtk::gdk_pixbuf::{InterpType, PixbufLoader, prelude::*};

fn png_size(bytes: &[u8]) -> Option<u32> {
    let width = u32::from_be_bytes(bytes.get(16..20)?.try_into().ok()?);
    let height = u32::from_be_bytes(bytes.get(20..24)?.try_into().ok()?);
    Some(width.max(height))
}

fn icon_frame(bytes: &[u8], target: u32) -> Option<&[u8]> {
    let data = bytes.strip_prefix(&[0, 0, 1, 0])?;
    let count = u16::from_le_bytes(data.get(..2)?.try_into().ok()?) as usize;
    data.get(2..2 + count * 16)?
        .chunks_exact(16)
        .filter_map(|entry| {
            let len = u32::from_le_bytes(entry[8..12].try_into().ok()?) as usize;
            let at = u32::from_le_bytes(entry[12..16].try_into().ok()?) as usize;
            let png = bytes.get(at..at.checked_add(len)?)?;
            if !png.starts_with(b"\x89PNG\r\n\x1a\n") {
                return None;
            }
            let side = png_size(png)?;
            (1..=1024).contains(&side).then_some((side, png))
        })
        .min_by_key(|(side, _)| (*side < target, side.abs_diff(target)))
        .map(|(_, png)| png)
}

pub fn decode(bytes: &[u8], target_px: u32) -> Option<FaviconBitmap> {
    if !(1..=256).contains(&target_px) || bytes.len() > MAX_FAVICON_FILE_BYTES {
        return None;
    }
    // Many ICO files embed complete PNGs. Some GdkPixbuf ICO loaders
    // only handle bitmap frames, so give the PNG loader its own frame.
    let bytes = icon_frame(bytes, target_px).unwrap_or(bytes);
    let kind = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") && png_size(bytes)? <= 1024 {
        "png"
    } else if bytes.starts_with(&[0, 0, 1, 0]) {
        "ico"
    } else {
        return None;
    };
    let loader = PixbufLoader::with_type(kind).ok()?;
    let result = loader.write(bytes);
    loader.close().ok()?;
    result.ok()?;
    let src = loader.pixbuf()?;
    let (w, h) = (src.width(), src.height());
    if !(1..=1024).contains(&w) || !(1..=1024).contains(&h) {
        return None;
    }
    let size = target_px as i32;
    let scale = |n: i32| ((n * size + w.max(h) / 2) / w.max(h)).max(1);
    let (width, height) = (scale(w), scale(h));
    let image = src.scale_simple(width, height, InterpType::Bilinear)?;
    let stride = image.rowstride() as usize;
    let channels = image.n_channels() as usize;
    if image.bits_per_sample() != 8 || !matches!(channels, 3 | 4) {
        return None;
    }
    let data = image.read_pixel_bytes();
    let mut pixels = vec![0; (size * size * 4) as usize];
    for y in 0..height {
        for x in 0..width {
            let src = y as usize * stride + x as usize * channels;
            let dst = (((size - height) / 2 + y) * size + (size - width) / 2 + x) as usize * 4;
            let rgb = data.get(src..src + channels)?;
            let a = rgb.get(3).copied().unwrap_or(255);
            let premul = |value: u8| ((value as u32 * a as u32 + 127) / 255) as u8;
            pixels[dst..dst + 4].copy_from_slice(&[
                premul(rgb[2]),
                premul(rgb[1]),
                premul(rgb[0]),
                a,
            ]);
        }
    }
    Some(FaviconBitmap {
        width: target_px,
        height: target_px,
        bgra_premultiplied: pixels,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_multi_resolution_icon_and_rejects_broken_offsets() {
        let icon = include_bytes!("../../icons/bowser.ico");
        assert_eq!(icon_frame(icon, 32).and_then(png_size), Some(32));
        assert!(decode(icon, 32).is_some());
        assert!(icon_frame(&icon[..40], 32).is_none());
        let mut malformed = icon[..22].to_vec();
        malformed[4..6].copy_from_slice(&1u16.to_le_bytes());
        malformed[18..22].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(icon_frame(&malformed, 32).is_none());
    }

    #[test]
    fn scales_centres_and_premultiplies_a_raster_icon() {
        let png = crate::bookmark_icons::encode_png(2, 1, &[240, 120, 60, 128].repeat(2)).unwrap();
        let icon = decode(&png, 4).unwrap();
        assert_eq!((icon.width, icon.height), (4, 4));
        let bytes = icon.bgra_premultiplied;
        assert_eq!(&bytes[..16], &[0; 16]);
        assert_eq!(&bytes[16..48], &[30, 60, 120, 128].repeat(8));
        assert_eq!(&bytes[48..], &[0; 16]);
        assert!(decode(b"<svg/>", 16).is_none());
        assert!(decode(&png, 0).is_none());
        assert!(decode(&png, u32::MAX).is_none());
        assert!(decode(&png[..20], 32).is_none());
        let mut huge = png;
        huge[16..20].copy_from_slice(&u32::MAX.to_be_bytes());
        assert!(decode(&huge, 32).is_none());
    }
}
