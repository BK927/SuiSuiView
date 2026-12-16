//! HEIC/HEIF, JPEG XR and camera RAW through Windows Imaging Component
//! (`format-wic`). The codecs are the user's own (built into Windows or
//! installed from the Microsoft Store); SuiSuiView bundles none. Decoding
//! runs on the calling worker thread, which joins the multithreaded COM
//! apartment once.

use std::cell::Cell;
use suisuiview_foundation::decoder_backend::{ensure_backend_rgba_budget, DecodedRgba};
use suisuiview_foundation::formats::SystemCodec;
use windows::core::{w, Interface, HRESULT};
use windows::Win32::Foundation::{
    WINCODEC_ERR_COMPONENTINITIALIZEFAILURE, WINCODEC_ERR_COMPONENTNOTFOUND,
};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppRGBA, IWICBitmapCodecInfo,
    IWICBitmapFrameDecode, IWICColorContext, IWICImagingFactory, WICBitmapDitherTypeNone,
    WICBitmapPaletteTypeCustom, WICColorContextProfile, WICComponentEnumerateDefault,
    WICDecodeMetadataCacheOnDemand, WICDecoder,
};
use windows::Win32::System::Com::StructuredStorage::{PropVariantClear, PROPVARIANT};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, IEnumUnknown, CLSCTX_INPROC_SERVER,
    COINIT_MULTITHREADED,
};
use windows::Win32::System::Variant::VT_UI2;

/// Media Foundation's "no suitable codec": the HEIF extension is present but
/// the HEVC (or other) video codec its image needs is not.
const MF_E_TOPO_CODEC_NOT_FOUND: HRESULT = HRESULT(0xC00D_5212_u32 as i32);

pub(crate) struct WicDecoded {
    pub(crate) rgba: DecodedRgba,
    /// EXIF-numbered orientation from `System.Photo.Orientation`; the pixels
    /// are not rotated.
    pub(crate) orientation: Option<u8>,
    /// The frame's embedded ICC profile, if it has one.
    pub(crate) icc_profile: Option<Vec<u8>>,
}

pub(crate) enum WicError {
    /// The Windows codec for this format is not installed.
    MissingCodec(SystemCodec),
    Failed(String),
}

impl From<String> for WicError {
    fn from(message: String) -> Self {
        Self::Failed(message)
    }
}

thread_local! {
    static APARTMENT: Apartment = Apartment::join();
}

/// Membership of the calling thread in the multithreaded apartment, left at
/// thread exit. A thread already in a single-threaded apartment keeps it;
/// WIC works there too.
struct Apartment {
    joined: Cell<bool>,
}

impl Apartment {
    fn join() -> Self {
        // SAFETY: plain COM initialization of the current thread.
        let joined = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
        Self {
            joined: Cell::new(joined),
        }
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        if self.joined.get() {
            // SAFETY: balances the successful CoInitializeEx above, on the
            // same thread, after every WIC object of this thread is gone.
            unsafe { CoUninitialize() };
        }
    }
}

fn factory() -> windows::core::Result<IWICImagingFactory> {
    APARTMENT.with(|_| ());
    // SAFETY: COM is initialized on this thread.
    unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }
}

/// The first frame of `bytes` as straight-alpha RGBA, with its orientation
/// and ICC profile, within the backend size limits.
/// Refuses a frame over the decoder limits before any pixel is copied.
fn check_frame_size(width: u32, height: u32) -> Result<(), WicError> {
    ensure_backend_rgba_budget(width, height, "Windows codec output")?;
    Ok(())
}

pub(crate) fn decode_wic(bytes: &[u8], codec: SystemCodec) -> Result<WicDecoded, WicError> {
    if codec == SystemCodec::Heif
        && suisuiview_foundation::formats::preview_missing_system_codec(SystemCodec::Hevc)
    {
        return Err(WicError::MissingCodec(SystemCodec::Hevc));
    }
    if suisuiview_foundation::formats::preview_missing_system_codec(codec) {
        return Err(WicError::MissingCodec(codec));
    }
    let map = |error: windows::core::Error| map_error(error, codec);
    let factory = factory().map_err(|error| WicError::Failed(format!("WIC: {error}")))?;
    // SAFETY: the stream reads `bytes`, which outlives every object below.
    unsafe {
        let stream = factory.CreateStream().map_err(map)?;
        stream.InitializeFromMemory(bytes).map_err(map)?;
        let decoder = factory
            .CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)
            .map_err(map)?;
        let frame = decoder.GetFrame(0).map_err(map)?;
        let (mut width, mut height) = (0, 0);
        frame.GetSize(&mut width, &mut height).map_err(map)?;
        check_frame_size(width, height)?;
        let converter = factory.CreateFormatConverter().map_err(map)?;
        converter
            .Initialize(
                &frame,
                &GUID_WICPixelFormat32bppRGBA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
            .map_err(map)?;
        let stride = width
            .checked_mul(4)
            .ok_or_else(|| "Windows codec output stride overflows".to_owned())?;
        let mut pixels = vec![0_u8; stride as usize * height as usize];
        converter
            .CopyPixels(std::ptr::null(), stride, &mut pixels)
            .map_err(map)?;
        Ok(WicDecoded {
            rgba: DecodedRgba::new(width, height, pixels)?,
            orientation: orientation(&frame),
            icc_profile: icc_profile(&factory, &frame),
        })
    }
}

fn map_error(error: windows::core::Error, codec: SystemCodec) -> WicError {
    let code = error.code();
    if code == MF_E_TOPO_CODEC_NOT_FOUND && codec == SystemCodec::Heif {
        return WicError::MissingCodec(SystemCodec::Hevc);
    }
    let missing = code == WINCODEC_ERR_COMPONENTNOTFOUND
        || code == WINCODEC_ERR_COMPONENTINITIALIZEFAILURE
        || code == MF_E_TOPO_CODEC_NOT_FOUND;
    if missing {
        WicError::MissingCodec(codec)
    } else {
        WicError::Failed(format!("Windows codec could not decode the page: {error}"))
    }
}

/// `System.Photo.Orientation` (1-8), if the codec reports it.
unsafe fn orientation(frame: &IWICBitmapFrameDecode) -> Option<u8> {
    let reader = frame.GetMetadataQueryReader().ok()?;
    let mut value = PROPVARIANT::default();
    reader
        .GetMetadataByName(w!("System.Photo.Orientation"), &mut value)
        .ok()?;
    let inner = &value.Anonymous.Anonymous;
    let orientation = (inner.vt == VT_UI2).then(|| inner.Anonymous.uiVal);
    let _ = PropVariantClear(&mut value);
    orientation
        .and_then(|value| u8::try_from(value).ok())
        .filter(|value| (1..=8).contains(value))
}

/// The first ICC profile among the frame's color contexts. EXIF color-space
/// contexts (sRGB or uncalibrated) carry no profile and are skipped.
unsafe fn icc_profile(
    factory: &IWICImagingFactory,
    frame: &IWICBitmapFrameDecode,
) -> Option<Vec<u8>> {
    // Size queries pass an empty buffer; codecs may report an error for it
    // while still giving the size.
    let mut count = 0;
    let _ = frame.GetColorContexts(&mut [], &mut count);
    if count == 0 {
        return None;
    }
    let mut contexts: Vec<Option<IWICColorContext>> = (0..count.min(16))
        .map(|_| factory.CreateColorContext().ok())
        .collect();
    if contexts.iter().any(Option::is_none) {
        return None;
    }
    frame.GetColorContexts(&mut contexts, &mut count).ok()?;
    contexts.into_iter().flatten().find_map(|context| {
        if context.GetType().ok()? != WICColorContextProfile {
            return None;
        }
        let mut length = 0;
        let _ = context.GetProfileBytes(&mut [], &mut length);
        if length == 0 {
            return None;
        }
        let mut profile = vec![0_u8; length as usize];
        context.GetProfileBytes(&mut profile, &mut length).ok()?;
        profile.truncate(length as usize);
        (!profile.is_empty()).then_some(profile)
    })
}

/// File extensions (lowercase, with the dot) of the WIC decoders installed on
/// this PC. Reads the registry and may load codec DLLs: call it off the UI
/// thread.
pub fn installed_decoder_extensions() -> Vec<String> {
    let mut extensions = Vec::new();
    let Ok(factory) = factory() else {
        return extensions;
    };
    // SAFETY: COM calls on interfaces owned by this function.
    unsafe {
        let Ok(enumerator) = factory
            .CreateComponentEnumerator(WICDecoder.0 as u32, WICComponentEnumerateDefault.0 as u32)
        else {
            return extensions;
        };
        collect_extensions(&enumerator, &mut extensions);
    }
    extensions.sort();
    extensions.dedup();
    extensions
}

unsafe fn collect_extensions(enumerator: &IEnumUnknown, extensions: &mut Vec<String>) {
    loop {
        let mut item = [None];
        let mut fetched = 0;
        if enumerator.Next(&mut item, Some(&mut fetched)).is_err() || fetched == 0 {
            return;
        }
        let Some(info) = item[0]
            .take()
            .and_then(|unknown| unknown.cast::<IWICBitmapCodecInfo>().ok())
        else {
            continue;
        };
        let mut length = 0;
        let _ = info.GetFileExtensions(&mut [], &mut length);
        if length == 0 {
            continue;
        }
        let mut text = vec![0_u16; length as usize];
        if info.GetFileExtensions(&mut text, &mut length).is_err() {
            continue;
        }
        let text = String::from_utf16_lossy(
            &text[..text
                .iter()
                .position(|&unit| unit == 0)
                .unwrap_or(text.len())],
        );
        extensions.extend(
            text.split(',')
                .map(|extension| extension.trim().to_ascii_lowercase())
                .filter(|extension| extension.starts_with('.')),
        );
    }
}

#[cfg(test)]
mod tests;
