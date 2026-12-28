use super::{decode_bmp, decode_ico, decode_png_crate, decode_zune_jpeg, DecodedPixels};
use image::{DynamicImage, GrayImage, ImageFormat, Luma};
use std::io::Cursor;

/// Two 32-bit pixels, the first with a zero fourth byte, the second with 255.
fn dib_with_mixed_fourth_bytes(height: i32) -> Vec<u8> {
    let mut dib = Vec::new();
    dib.extend_from_slice(&40_u32.to_le_bytes());
    dib.extend_from_slice(&2_i32.to_le_bytes());
    dib.extend_from_slice(&height.to_le_bytes());
    dib.extend_from_slice(&1_u16.to_le_bytes());
    dib.extend_from_slice(&32_u16.to_le_bytes());
    dib.resize(40, 0);
    dib.extend_from_slice(&[30, 20, 10, 0, 60, 50, 40, 255]);
    dib
}

#[test]
fn the_unused_byte_of_a_32_bit_bmp_file_is_not_alpha() {
    let mut bmp = b"BM".to_vec();
    bmp.resize(10, 0);
    bmp.extend_from_slice(&54_u32.to_le_bytes());
    bmp.extend_from_slice(&dib_with_mixed_fourth_bytes(1));

    let decoded = decode_bmp(&bmp).unwrap();

    assert_eq!((decoded.width, decoded.height), (2, 1));
    assert_eq!(decoded.pixels, [10, 20, 30, 255, 40, 50, 60, 255]);
}

#[test]
fn the_fourth_byte_of_an_icon_stays_alpha() {
    // An icon's DIB counts the rows of its mask as well.
    let dib = dib_with_mixed_fourth_bytes(2);
    let mut ico = vec![0, 0, 1, 0, 1, 0];
    ico.extend_from_slice(&[2, 1, 0, 0, 1, 0, 32, 0]);
    ico.extend_from_slice(&(dib.len() as u32).to_le_bytes());
    ico.extend_from_slice(&22_u32.to_le_bytes());
    ico.extend_from_slice(&dib);

    let decoded = decode_ico(&ico).unwrap();

    assert_eq!((decoded.width, decoded.height), (2, 1));
    assert_eq!(decoded.pixels, [10, 20, 30, 0, 40, 50, 60, 255]);
}

#[test]
fn gray_jpeg_and_png_decode_to_one_byte_per_pixel() {
    let gray = GrayImage::from_fn(33, 17, |x, y| Luma([(x * 5 + y * 3) as u8]));
    for (format, decode) in [
        (
            ImageFormat::Jpeg,
            decode_zune_jpeg as fn(&[u8]) -> Result<DecodedPixels, String>,
        ),
        (ImageFormat::Png, decode_png_crate),
    ] {
        let mut bytes = Cursor::new(Vec::new());
        DynamicImage::ImageLuma8(gray.clone())
            .write_to(&mut bytes, format)
            .unwrap();

        let decoded = decode(bytes.get_ref()).unwrap();

        assert_eq!(decoded.dimensions(), (33, 17));
        let DecodedPixels::Luma { pixels, .. } = decoded else {
            panic!("{format:?} was expanded");
        };
        // The image crate reads JPEG through the same decoder.
        let expected = image::load_from_memory(bytes.get_ref()).unwrap();
        assert_eq!(pixels, expected.into_luma8().into_raw(), "{format:?}");
    }
}
