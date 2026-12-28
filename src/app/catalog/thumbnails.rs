//! Catalog thumbnails: a small pool of background workers fetches them
//! through `catalog/readThumbnail` and decodes them; the UI thread only
//! uploads the decoded image and keeps a bounded texture cache.
//!
//! Thumbnails of a content-warning plugin are not even requested until the
//! user shows them.

use crate::app::overview::cover::{decode_cover, soften};
use crate::core::plugin::catalog::read_thumbnail;
use crate::core::plugin::runtime;
use crate::core::worker::DecodeOptions;
use crossbeam_channel::{unbounded, Receiver, Sender};
use egui::{ColorImage, TextureHandle, TextureOptions};
use lru::LruCache;
use std::collections::HashSet;
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

/// Decode sizes; about twice what is drawn, for high-DPI displays.
pub(super) const COVER_EDGE: usize = 420;
pub(super) const GALLERY_EDGE: usize = 900;
pub(super) const BANNER_EDGE: usize = 1600;
/// About 60 MB of covers, or of the larger pictures of a gallery.
pub(super) const COVERS_KEPT: usize = 120;
pub(super) const GALLERY_KEPT: usize = 28;
/// What stays while the list is closed: about one screen.
const CLOSED_TEXTURE_LIMIT: usize = 30;
/// Requests outstanding at once, so a fast scroll does not queue hundreds.
const MAX_IN_FLIGHT: usize = 16;
/// Concurrent thumbnail workers so one slow or stalled image does not block the
/// rest of the visible rows, while leaving host request slots free for listing
/// and opening books.
const THUMBNAIL_WORKERS: usize = 3;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) struct ThumbnailKey {
    pub(super) plugin_id: String,
    pub(super) thumbnail: String,
    /// The longest side it is decoded to.
    pub(super) edge: usize,
}

pub(super) enum Thumbnail<'a> {
    Ready(&'a TextureHandle),
    Loading,
    Failed,
}

struct Request {
    generation: u64,
    key: ThumbnailKey,
    decode: DecodeOptions,
    ctx: egui::Context,
}

struct Outcome {
    generation: u64,
    key: ThumbnailKey,
    result: Result<Picture, String>,
}

struct Picture {
    image: ColorImage,
    /// For the ground behind it.
    soft: ColorImage,
}

enum Entry {
    Ready {
        texture: TextureHandle,
        soft: TextureHandle,
    },
    Failed,
}

pub(super) struct ThumbnailCache {
    entries: LruCache<ThumbnailKey, Entry>,
    in_flight: HashSet<ThumbnailKey>,
    generation: Arc<AtomicU64>,
    requests: Option<Sender<Request>>,
    outcomes: Option<Receiver<Outcome>>,
}

impl Default for ThumbnailCache {
    fn default() -> Self {
        Self {
            entries: LruCache::new(NonZeroUsize::new(COVERS_KEPT).expect("nonzero")),
            in_flight: HashSet::new(),
            generation: Arc::new(AtomicU64::new(0)),
            requests: None,
            outcomes: None,
        }
    }
}

impl ThumbnailCache {
    /// Lets the cache hold everything that is on the screen: smaller, it would
    /// drop and fetch the same covers forever on a large monitor. `usual` are
    /// kept in any case.
    pub(super) fn make_room(&mut self, on_screen: usize, usual: usize) {
        let limit = usual.max(on_screen + on_screen / 4);
        if self.entries.cap().get() != limit {
            self.entries
                .resize(NonZeroUsize::new(limit).expect("nonzero"));
        }
    }

    /// The thumbnail for `key`, requesting it when it is neither cached nor
    /// in flight.
    pub(super) fn get(
        &mut self,
        ctx: &egui::Context,
        key: &ThumbnailKey,
        decode: DecodeOptions,
    ) -> Thumbnail<'_> {
        if self.entries.contains(key) {
            return match self.entries.get(key) {
                Some(Entry::Ready { texture, .. }) => Thumbnail::Ready(texture),
                _ => Thumbnail::Failed,
            };
        }
        if !self.in_flight.contains(key) && self.in_flight.len() < MAX_IN_FLIGHT {
            self.request(ctx, key.clone(), decode);
        }
        Thumbnail::Loading
    }

    /// The colours of a picture that is there.
    pub(super) fn soft(&self, key: &ThumbnailKey) -> Option<&TextureHandle> {
        match self.entries.peek(key) {
            Some(Entry::Ready { soft, .. }) => Some(soft),
            _ => None,
        }
    }

    /// Upload decoded thumbnails that arrived since the last frame.
    pub(super) fn poll(&mut self, ctx: &egui::Context) {
        let Some(outcomes) = self.outcomes.as_ref() else {
            return;
        };
        let current_generation = self.generation.load(Ordering::Acquire);
        let arrived: Vec<Outcome> = outcomes.try_iter().collect();
        for outcome in arrived {
            if outcome.generation != current_generation {
                continue;
            }
            self.in_flight.remove(&outcome.key);
            let entry = match outcome.result {
                Ok(Picture { image, soft }) => {
                    let name = format!(
                        "catalog-thumbnail-{}-{}",
                        outcome.key.plugin_id, outcome.key.thumbnail
                    );
                    let linear = TextureOptions::LINEAR;
                    Entry::Ready {
                        soft: ctx.load_texture(format!("{name}-soft"), soft, linear),
                        texture: ctx.load_texture(name, image, linear),
                    }
                }
                Err(_) => Entry::Failed,
            };
            self.entries.put(outcome.key, entry);
        }
    }

    /// Discard queued and in-flight requests (for example when closing the
    /// catalog, switching catalogs/filters, or hiding thumbnails). Cached
    /// textures stay available, and what failed is asked for again the next
    /// time it is shown.
    pub(super) fn invalidate_pending(&mut self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
        self.in_flight.clear();
        self.forget_failures();
    }

    /// Keeps only the pictures shown last.
    pub(super) fn trim(&mut self) {
        while self.entries.len() > CLOSED_TEXTURE_LIMIT {
            self.entries.pop_lru();
        }
    }

    fn forget_failures(&mut self) {
        let failed: Vec<ThumbnailKey> = self
            .entries
            .iter()
            .filter(|(_, entry)| matches!(entry, Entry::Failed))
            .map(|(key, _)| key.clone())
            .collect();
        for key in failed {
            self.entries.pop(&key);
        }
    }

    fn request(&mut self, ctx: &egui::Context, key: ThumbnailKey, decode: DecodeOptions) {
        if self.requests.is_none() && !self.start_workers() {
            self.entries.put(key, Entry::Failed);
            return;
        }
        let request = Request {
            generation: self.generation.load(Ordering::Acquire),
            key: key.clone(),
            decode,
            ctx: ctx.clone(),
        };
        let sent = self
            .requests
            .as_ref()
            .is_some_and(|requests| requests.send(request).is_ok());
        if sent {
            self.in_flight.insert(key);
        } else {
            self.entries.put(key, Entry::Failed);
        }
    }

    fn start_workers(&mut self) -> bool {
        let (request_tx, request_rx) = unbounded::<Request>();
        let (outcome_tx, outcome_rx) = unbounded::<Outcome>();
        let mut started = 0;
        for index in 0..THUMBNAIL_WORKERS {
            let request_rx = request_rx.clone();
            let outcome_tx = outcome_tx.clone();
            let generation = Arc::clone(&self.generation);
            let spawned = std::thread::Builder::new()
                .name(format!("suisuiview-catalog-thumbnails-{index}"))
                .spawn(move || {
                    // Ends when the cache (and with it the sender) is dropped.
                    for request in request_rx {
                        if generation.load(Ordering::Acquire) != request.generation {
                            continue;
                        }
                        let result = load(&request.key, request.decode);
                        if generation.load(Ordering::Acquire) != request.generation {
                            continue;
                        }
                        let _ = outcome_tx.send(Outcome {
                            generation: request.generation,
                            key: request.key,
                            result,
                        });
                        request.ctx.request_repaint();
                    }
                });
            if spawned.is_ok() {
                started += 1;
            }
        }
        if started == 0 {
            return false;
        }
        self.requests = Some(request_tx);
        self.outcomes = Some(outcome_rx);
        true
    }
}

fn load(key: &ThumbnailKey, decode: DecodeOptions) -> Result<Picture, String> {
    let host = runtime::current()
        .and_then(|runtime| runtime.host(&key.plugin_id))
        .ok_or("plugin is not enabled")?;
    let attachment = read_thumbnail(&host, &key.thumbnail).map_err(|error| error.to_string())?;
    let image = decode_cover(&attachment.bytes, key.edge, decode)?;
    let soft = soften(&image);
    Ok(Picture { image, soft })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_large_monitor_gets_room_for_everything_it_shows() {
        let mut cache = ThumbnailCache::default();
        cache.make_room(40, COVERS_KEPT);
        assert_eq!(cache.entries.cap().get(), COVERS_KEPT);
        cache.make_room(200, COVERS_KEPT);
        assert_eq!(cache.entries.cap().get(), 250);
        cache.make_room(40, COVERS_KEPT);
        assert_eq!(cache.entries.cap().get(), COVERS_KEPT);
    }

    /// Leaving the list or choosing a tab is enough; Refresh would lose the
    /// reader's place.
    #[test]
    fn a_failed_cover_gets_another_try() {
        let mut cache = ThumbnailCache::default();
        let key = ThumbnailKey {
            plugin_id: "synth".to_owned(),
            thumbnail: "cover".to_owned(),
            edge: COVER_EDGE,
        };
        cache.entries.put(key.clone(), Entry::Failed);
        cache.invalidate_pending();
        assert!(!cache.entries.contains(&key));
    }
}
