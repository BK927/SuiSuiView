//! The source crate's in-process fake plugin, compiled once for the app's
//! tests (the catalog and the strip prescan drive it).

use crate::core::plugin; // for `fake`

#[path = "../../crates/suisuiview-source/src/plugin/tests/fake.rs"]
#[allow(dead_code)]
pub(in crate::app) mod fake;
