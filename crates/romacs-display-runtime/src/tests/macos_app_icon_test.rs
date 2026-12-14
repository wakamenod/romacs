use super::*;

#[test]
fn the_app_icon_is_the_mark_on_a_shaded_tile_with_a_soft_shadow() {
    let icon = load_app_icon().expect("decode the application icon");
    assert_eq!((icon.width(), icon.height()), (APP_ICON_SIZE, APP_ICON_SIZE));
    let png = icon.png().expect("encode the application icon");
    assert!(png.starts_with(b"\x89PNG"));
    let rgba = load_rgba(&png);
    let pixel = |x: u32, y: u32| {
        let offset = ((y * APP_ICON_SIZE + x) * 4) as usize;
        <[u8; 4]>::try_from(&rgba[offset..offset + 4]).unwrap()
    };
    let last = APP_ICON_SIZE - 1;
    for (x, y) in [(0, 0), (last, 0), (0, last), (last, last), (52, 52)] {
        assert_eq!(pixel(x, y)[3], 0, "transparent outside the tile at ({x}, {y})");
    }
    assert_eq!(pixel(256, 256), [255, 95, 89, 255], "the red R");
    let (top, bottom) = (pixel(256, 70), pixel(256, 455));
    assert_eq!((top[3], bottom[3], pixel(60, 256)[3]), (255, 255, 255), "the tile is opaque");
    assert!(top[0] > bottom[0] + 20, "the tile shades to black: {top:?} over {bottom:?}");
    let shadow = pixel(256, 468)[3];
    assert!((1..255).contains(&shadow), "a soft shadow below the tile: alpha {shadow}");
}

/// The RGBA pixels of PNG, as AppKit will read them.
fn load_rgba(png: &[u8]) -> Vec<u8> {
    resvg::tiny_skia::Pixmap::decode_png(png).expect("decode the PNG").take()
}
