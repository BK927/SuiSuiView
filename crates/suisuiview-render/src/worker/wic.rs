use super::metadata::{apply_embedded_icc_to_rgba, apply_exif_orientation_to_page};
use super::selection::prepare_decoded_rgba;
use super::{DecodeBackend, DecodeOptions, PageError, PageNotice, PreparedPage};
use crate::codecs::wic::{decode_wic, WicError};
use image::metadata::Orientation;
use suisuiview_foundation::formats::SystemCodec;

/// HEIC/HEIF, JPEG XR and camera RAW pages through the user's Windows codecs.
/// WIC decodes full size; ICC conversion and orientation follow the same
/// settings as other formats, and the shared RGBA path resizes.
pub(super) fn prepare_wic(
    bytes: &[u8],
    target_long_edge: u32,
    options: DecodeOptions,
    codec: SystemCodec,
) -> Result<PreparedPage, PageError> {
    let decoded = decode_wic(bytes, codec).map_err(|error| match error {
        WicError::MissingCodec(codec) => PageError::MissingSystemCodec(codec),
        WicError::Failed(message) => PageError::Detail(message),
    })?;
    let mut rgba = decoded.rgba;
    let mut notice = None;
    if options.apply_embedded_icc {
        if let Some(profile) = &decoded.icc_profile {
            if let Err(error) = apply_embedded_icc_to_rgba(&mut rgba.pixels, profile) {
                notice = Some(PageNotice::IccProfileNotApplied { error });
            }
        }
    }
    let mut page = prepare_decoded_rgba(
        rgba,
        target_long_edge,
        options,
        DecodeBackend::Wic,
        bytes.len(),
    )?;
    page.notice = notice;
    if options.apply_exif_orientation {
        if let Some(orientation) = decoded.orientation.and_then(Orientation::from_exif) {
            page = apply_exif_orientation_to_page(page, orientation);
        }
    }
    Ok(page)
}

/// File extensions of the Windows image decoders installed on this PC
/// (lowercase, with the dot). Reads the registry: call it off the UI thread.
pub fn installed_system_codec_extensions() -> Vec<String> {
    crate::codecs::wic::installed_decoder_extensions()
}
