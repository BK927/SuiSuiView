//! An animated page whose frames are not playing must behave like a static
//! page: one texture upload, then texture-cache hits.
use crate::app::runtime::{AppRuntime, StartupReveal};
use crate::app::viewer::PageVisual;
use crate::app::SuiSuiViewApp;
use crate::core::source::{BookSource, SourceError};
use crate::core::state::StateStore;
use crate::core::worker::{DecodeBackend, PagePixels, PreparedPage};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

struct OneGifBook {
    path: PathBuf,
    bytes: Vec<u8>,
}

impl BookSource for OneGifBook {
    fn title(&self) -> &str {
        "animated"
    }
    fn source_path(&self) -> &Path {
        &self.path
    }
    fn book_id(&self) -> &str {
        "animated-texture-reuse"
    }
    fn page_count(&self) -> usize {
        1
    }
    fn page_name(&self, index: usize) -> Option<&str> {
        (index == 0).then_some("page.gif")
    }
    fn read_page(&self, _index: usize) -> Result<Vec<u8>, SourceError> {
        Ok(self.bytes.clone())
    }
}

/// A two-frame GIF cut inside its second frame: the header walk calls it
/// animated, but its frames never decode.
fn truncated_animated_gif() -> Vec<u8> {
    let mut bytes = Vec::new();
    {
        let palette = [255, 0, 0, 0, 0, 255];
        let mut encoder = gif::Encoder::new(&mut bytes, 8, 8, &palette).unwrap();
        for i in 0..2u8 {
            let frame = gif::Frame::from_indexed_pixels(8, 8, vec![i; 64], None);
            encoder.write_frame(&frame).unwrap();
        }
    }
    bytes.truncate(bytes.len() - 4);
    assert!(crate::core::worker::detect_animated_format(&bytes).is_some());
    let plan = crate::core::worker::plan_animation(
        Arc::from(bytes.as_slice()),
        1024,
        crate::core::worker::DecodeOptions::default(),
        usize::MAX,
        &|| false,
    );
    assert!(!matches!(
        plan,
        Ok(crate::core::worker::AnimationPlan::AllFrames(_)
            | crate::core::worker::AnimationPlan::Stream(_))
    ));
    bytes
}

fn ready_texture_id(visual: PageVisual) -> egui::TextureId {
    match visual {
        PageVisual::Ready { texture, .. } => texture.id(),
        _ => panic!("expected the page's static texture"),
    }
}

#[test]
fn animated_page_without_playable_frames_reuses_its_static_texture() {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("suisuiview-app-anim-texture-{stamp}"));
    std::fs::create_dir_all(&dir).unwrap();
    let ctx = egui::Context::default();
    let mut app = SuiSuiViewApp::new(
        AppRuntime::new(ctx.clone(), StartupReveal::HostManaged),
        StateStore::open_in(&dir),
        None,
        None,
        None,
    );
    app.session.source = Some(Arc::new(OneGifBook {
        path: dir.join("animated.cbz"),
        bytes: truncated_animated_gif(),
    }));
    app.session.book_id = Some("animated-texture-reuse".to_owned());
    let target = app.session.target_long_edge;
    let key = app.page_key_at(0, target).expect("page key");
    app.session.decoded_pages.put(
        key,
        Arc::new(PreparedPage {
            pixels: PagePixels::Rgba(Arc::new(vec![255; 8 * 8 * 4])),
            original_width: 8,
            original_height: 8,
            display_width: 8,
            display_height: 8,
            byte_size: 8 * 8 * 4,
            target_long_edge: target,
            decode_backend: DecodeBackend::ImageCrate,
            notice: None,
            is_animated: true,
        }),
    );

    // Frames loading: the first frame is uploaded once, then reused.
    let first = ready_texture_id(app.page_visual(&ctx, 0, target));
    assert!(app.session.animations.is_tracked(key.page_id));
    assert_eq!(ready_texture_id(app.page_visual(&ctx, 0, target)), first);

    // Frames failed to decode: still the same static texture.
    let deadline = Instant::now() + Duration::from_secs(20);
    while app.session.animations.is_tracked(key.page_id) {
        assert!(Instant::now() < deadline, "animation worker did not report");
        std::thread::sleep(Duration::from_millis(5));
        app.drive_animations(&ctx);
    }
    assert_eq!(ready_texture_id(app.page_visual(&ctx, 0, target)), first);
    assert_eq!(ready_texture_id(app.page_visual(&ctx, 0, target)), first);

    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}
