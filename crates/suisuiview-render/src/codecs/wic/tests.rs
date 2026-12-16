use super::{decode_wic, factory, installed_decoder_extensions, WicError};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};
use suisuiview_foundation::decoder_backend::{detect_format, DecoderFormat};
use suisuiview_foundation::formats::SystemCodec;
use windows::core::{GUID, HSTRING};
use windows::Win32::Foundation::GENERIC_WRITE;
use windows::Win32::Graphics::Imaging::{
    GUID_ContainerFormatHeif, GUID_ContainerFormatWmp, GUID_WICPixelFormat32bppBGRA,
    IWICBitmapFrameEncode, WICBitmapEncoderNoCache,
};
use windows::Win32::System::Com::StructuredStorage::IPropertyBag2;

fn temp_path(name: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!("suisuiview-wic-{stamp}-{name}"))
}

/// Encodes straight BGRA pixels with WIC's own encoder for `container`.
/// None when this PC has no such encoder.
fn encode(container: GUID, width: u32, height: u32, bgra: &[u8], name: &str) -> Option<Vec<u8>> {
    let path = temp_path(name);
    let factory = factory().ok()?;
    // SAFETY: COM calls on objects owned by this function.
    let written = unsafe {
        let encoder = factory.CreateEncoder(&container, std::ptr::null()).ok()?;
        let stream = factory.CreateStream().ok()?;
        stream
            .InitializeFromFilename(&HSTRING::from(path.as_os_str()), GENERIC_WRITE.0)
            .ok()?;
        encoder.Initialize(&stream, WICBitmapEncoderNoCache).ok()?;
        let mut frame: Option<IWICBitmapFrameEncode> = None;
        let mut options: Option<IPropertyBag2> = None;
        encoder.CreateNewFrame(&mut frame, &mut options).ok()?;
        let frame = frame?;
        frame.Initialize(options.as_ref()).ok()?;
        frame.SetSize(width, height).ok()?;
        let mut format = GUID_WICPixelFormat32bppBGRA;
        frame.SetPixelFormat(&mut format).ok()?;
        if format != GUID_WICPixelFormat32bppBGRA {
            return None;
        }
        frame.WritePixels(height, width * 4, bgra).ok()?;
        frame.Commit().ok()?;
        encoder.Commit().ok()
    };
    let bytes = written.and_then(|()| std::fs::read(&path).ok());
    let _ = std::fs::remove_file(&path);
    bytes
}

/// Four flat quadrants: red, green, blue, white (BGRA order).
fn quadrants(width: u32, height: u32) -> Vec<u8> {
    let mut bgra = Vec::with_capacity((width * height * 4) as usize);
    for y in 0..height {
        for x in 0..width {
            let rgb = match (x < width / 2, y < height / 2) {
                (true, true) => [255, 0, 0],
                (false, true) => [0, 255, 0],
                (true, false) => [0, 0, 255],
                (false, false) => [255, 255, 255],
            };
            bgra.extend_from_slice(&[rgb[2], rgb[1], rgb[0], 255]);
        }
    }
    bgra
}

fn rgba_at(pixels: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
    let offset = ((y * width + x) * 4) as usize;
    pixels[offset..offset + 4].try_into().unwrap()
}

fn close(actual: [u8; 4], expected: [u8; 4]) -> bool {
    actual
        .iter()
        .zip(expected)
        .all(|(&a, b)| a.abs_diff(b) <= 24)
}

#[test]
fn jpeg_xr_decodes_through_windows_codecs() {
    let (width, height) = (64, 48);
    let Some(jxr) = encode(
        GUID_ContainerFormatWmp,
        width,
        height,
        &quadrants(width, height),
        "q.jxr",
    ) else {
        panic!("Windows always ships the JPEG XR encoder");
    };
    assert_eq!(detect_format(&jxr), Some(DecoderFormat::JpegXr));
    let decoded = match decode_wic(&jxr, SystemCodec::JpegXr) {
        Ok(decoded) => decoded,
        Err(WicError::MissingCodec(_)) => panic!("JPEG XR codec missing"),
        Err(WicError::Failed(message)) => panic!("{message}"),
    };
    assert_eq!((decoded.rgba.width, decoded.rgba.height), (width, height));
    let pixels = &decoded.rgba.pixels;
    assert!(close(rgba_at(pixels, width, 8, 8), [255, 0, 0, 255]));
    assert!(close(rgba_at(pixels, width, 56, 8), [0, 255, 0, 255]));
    assert!(close(rgba_at(pixels, width, 8, 40), [0, 0, 255, 255]));
    assert!(close(rgba_at(pixels, width, 56, 40), [255, 255, 255, 255]));
    assert_eq!(decoded.orientation, None);
}

#[test]
fn oversized_windows_codec_output_is_refused_before_copying() {
    // No WIC encoder here writes a side over MAX_DECODE_DIMENSION (100,000), so
    // the check decode_wic runs on the frame size, before converting or
    // copying pixels, is tested directly.
    let over_limit = suisuiview_foundation::limits::MAX_DECODE_DIMENSION + 1;
    for (width, height) in [(over_limit, 1), (1, over_limit), (9_000, 9_000)] {
        match super::check_frame_size(width, height) {
            Err(WicError::Failed(message)) => assert!(
                message.contains("limit") || message.contains("too large"),
                "{width}x{height}: {message}"
            ),
            other => panic!("{width}x{height} was not refused: {:?}", other.is_ok()),
        }
    }
    assert!(super::check_frame_size(64, 48).is_ok());
}
#[test]
fn unrecognized_bytes_name_the_codec_to_install() {
    for codec in [
        SystemCodec::Heif,
        SystemCodec::CameraRaw,
        SystemCodec::JpegXr,
    ] {
        match decode_wic(b"no Windows codec reads this", codec) {
            Err(WicError::MissingCodec(reported)) => assert_eq!(reported, codec),
            Err(WicError::Failed(message)) => panic!("{codec:?}: {message}"),
            Ok(_) => panic!("{codec:?}: decoded garbage"),
        }
    }
    assert!(SystemCodec::Heif
        .message()
        .contains("HEIF Image Extensions"));
    assert!(SystemCodec::Hevc
        .message()
        .contains("HEVC Video Extensions"));
    assert!(SystemCodec::CameraRaw
        .message()
        .contains("Raw Image Extension"));
    assert!(matches!(
        super::map_error(
            windows::core::Error::from_hresult(super::MF_E_TOPO_CODEC_NOT_FOUND),
            SystemCodec::Heif
        ),
        WicError::MissingCodec(SystemCodec::Hevc)
    ));
    assert!(matches!(
        super::map_error(
            windows::core::Error::from_hresult(windows::Win32::Foundation::WINCODEC_ERR_COMPONENTNOTFOUND),
            SystemCodec::Heif
        ),
        WicError::MissingCodec(SystemCodec::Heif)
    ));
}

#[test]
fn installed_decoders_include_the_ones_windows_ships() {
    let extensions = installed_decoder_extensions();
    let has = |extension: &str| extensions.iter().any(|e| e == extension);
    eprintln!(
        "this PC: HEIC decoder {}, camera RAW (.nef) decoder {}",
        has(".heic"),
        has(".nef")
    );
    for built_in in [".png", ".jpg", ".jxr", ".wdp"] {
        assert!(
            extensions.iter().any(|e| e == built_in),
            "{built_in} in {extensions:?}"
        );
    }
}

/// HEIC needs the HEIF and HEVC Store extensions, which may be missing; prints
/// what this PC can do instead of failing.
#[test]
fn heic_round_trip_when_this_pc_has_the_codecs() {
    let (width, height) = (64, 48);
    let Some(heic) = encode(
        GUID_ContainerFormatHeif,
        width,
        height,
        &quadrants(width, height),
        "q.heic",
    ) else {
        eprintln!("no HEIF encoder on this PC; HEIC decode stays untested");
        return;
    };
    assert_eq!(detect_format(&heic), Some(DecoderFormat::Heif));
    match decode_wic(&heic, SystemCodec::Heif) {
        Ok(decoded) => {
            assert_eq!((decoded.rgba.width, decoded.rgba.height), (width, height));
            assert!(close(
                rgba_at(&decoded.rgba.pixels, width, 8, 8),
                [255, 0, 0, 255]
            ));
        }
        Err(WicError::MissingCodec(_)) => eprintln!("HEIF encoder present but decoder missing"),
        Err(WicError::Failed(message)) => panic!("{message}"),
    }
}

#[test]
fn jpeg_xr_pages_prepare_through_wic_in_every_mode() {
    use crate::worker::{
        prepare_image, prepare_image_with_options, DecodeBackend, DecodeOptions, DecodeStrategy,
    };
    let (width, height) = (300, 200);
    let jxr = encode(
        GUID_ContainerFormatWmp,
        width,
        height,
        &quadrants(width, height),
        "p.jxr",
    )
    .expect("JPEG XR encoder");
    let page = prepare_image(&jxr, 1024).unwrap();
    assert_eq!(page.decode_backend, DecodeBackend::Wic);
    assert_eq!((page.original_width, page.original_height), (300, 200));
    let page = prepare_image_with_options(
        &jxr,
        1024,
        DecodeOptions {
            strategy: DecodeStrategy::ImageCrate,
            apply_embedded_icc: true,
            apply_exif_orientation: true,
            allow_display_upscale: true,
            ..DecodeOptions::default()
        },
    )
    .unwrap();
    assert_eq!(page.decode_backend, DecodeBackend::Wic);
    assert_eq!((page.display_width, page.display_height), (1024, 683));
    assert!(page.notice.is_none());
}
