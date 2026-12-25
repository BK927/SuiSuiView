//! The faces of the screens made of covers: the thumbnail overview and the
//! book lists. Bold carries titles there, so size and boxes do not have to.

use egui::{FontFamily, FontId};

pub(in crate::app) const TEXT_FONT: &str = "suisuiview-text";
pub(in crate::app) const BOLD_FONT: &str = "suisuiview-bold";

pub(in crate::app) fn text(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(TEXT_FONT.into()))
}

pub(in crate::app) fn bold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(BOLD_FONT.into()))
}
