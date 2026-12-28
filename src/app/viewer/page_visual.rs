//! Decoded-page selection and the final texture/source supplied to the viewer.
use super::*;

impl SuiSuiViewApp {
    pub(in crate::app) fn page_visual(
        &mut self,
        ctx: &egui::Context,
        index: usize,
        target_long_edge: u32,
    ) -> PageVisual {
        let Some(key) = self.page_key_at(index, target_long_edge) else {
            return PageVisual::Loading { size: None };
        };
        if let Some(visual) = self.original_texture_only_visual(index, key) {
            return visual;
        }
        let Some(best_key) = self
            .best_page_key(key)
            .or_else(|| self.oversized_page_key(key))
        else {
            if self.debug_compare.enabled {
                self.request_debug_compare_page(key);
            }
            if let Some(error) = self.session.page_errors.get(&key) {
                let missing_codec = match error {
                    crate::core::worker::PageError::MissingSystemCodec(codec) => Some(*codec),
                    _ => None,
                };
                return PageVisual::Failed {
                    size: None,
                    message: crate::app::worker_events::page_error_text(error, self.i18n()),
                    missing_codec,
                };
            }
            return PageVisual::Loading { size: None };
        };
        let sampling = self.texture_sampling_for_page_key(best_key);
        let texture_key = TextureCacheKey {
            picture: None,
            page: best_key,
            effects: self.display_effects(),
            sampling,
        };
        let max_side = ctx.input(|input| input.max_texture_side);
        let downscale_filter = self.settings.expert_downscale.cpu.filter();

        let page_size = self
            .session
            .decoded_pages
            .peek(&best_key)
            .map(|page| page.image_size());
        let is_animated = self
            .session
            .decoded_pages
            .peek(&best_key)
            .is_some_and(|page| page.is_animated);
        let use_wgsl_effects =
            page_size.is_some_and(|size| self.page_uses_wgsl_paint(size, max_side));
        if let Some(page_size) = page_size {
            let expected_texture_size = fitted_texture_size(
                page_size,
                max_side,
                texture_key.effects.transform.rotation_quadrants,
            );
            let stale = self
                .session
                .textures
                .peek(&texture_key)
                .is_some_and(|entry| entry.texture.size() != expected_texture_size);
            if stale {
                let _ = self.session.textures.pop(&texture_key);
            }
        }
        if is_animated {
            let page = self
                .session
                .decoded_pages
                .get(&best_key)
                .cloned()
                .expect("best page key should exist in decoded cache");
            if let Some(visual) = self.animated_page_visual(ctx, index, best_key, &page) {
                return visual;
            }
            // No playing frame yet (frames loading, failed to decode, or the
            // first one still rendering): the page is an ordinary static page
            // until then, so it must hit the texture cache below instead of
            // re-uploading every pass.
        }
        if !use_wgsl_effects {
            if let Some(texture) = self
                .session
                .textures
                .get(&texture_key)
                .map(|entry| entry.texture.clone())
            {
                let page = self.session.decoded_pages.peek(&best_key);
                if let Some(page) = page {
                    let size = transformed_page_size(
                        page.original_width as f32,
                        page.original_height as f32,
                        self.display_effects().transform,
                    );
                    #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
                    perf::record_open_to_first_visible_if_pending(
                        &mut self.open_to_first_visible_trace,
                        self.session.book_id.as_deref(),
                        index,
                        best_key.target_long_edge,
                        false,
                    );
                    let render_info = Some(PageRenderInfo::from_page(index, best_key, page));
                    if texture_key.effects != ViewEffects::default() {
                        self.session
                            .adjusted_on_screen
                            .insert(best_key.page_id, (texture_key, texture.clone()));
                    }
                    return PageVisual::Ready {
                        texture,
                        size,
                        render_info,
                    };
                }
            }
        }

        let page = self
            .session
            .decoded_pages
            .get(&best_key)
            .cloned()
            .expect("best page key should exist in decoded cache");
        if use_wgsl_effects {
            let wgpu_upscale_method = self.active_wgpu_upscale_method();
            #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
            perf::record_open_to_first_visible_if_pending(
                &mut self.open_to_first_visible_trace,
                self.session.book_id.as_deref(),
                index,
                best_key.target_long_edge,
                true,
            );
            // Only the pixels change hands: size and effects treat the tool's
            // picture as this page with more detail. What is still missing to
            // the size on screen is not redrawn by another upscaler.
            let picture = self.tool_picture(best_key, &page, max_side);
            let (source_key, image_size, pixels, wgpu_upscale_method) = match picture {
                Some((picture, serial)) => (
                    self.tool_paint_source_key(best_key, serial),
                    picture.size,
                    picture.pixels,
                    crate::app::external_tool::PLAIN_ENLARGEMENT,
                ),
                None => (
                    GpuPaintSourceKey {
                        book: self.gpu_paint_book_key(),
                        page: best_key,
                    },
                    page.image_size(),
                    page.pixels.clone(),
                    wgpu_upscale_method,
                ),
            };
            return PageVisual::ReadyGpu {
                source_key,
                image_size,
                pixels,
                size: transformed_page_size(
                    page.original_width as f32,
                    page.original_height as f32,
                    self.display_effects().transform,
                ),
                effects: self.display_effects(),
                wgpu_upscale_method,
                wgpu_downscale_method: self.settings.expert_downscale.gpu.method(),
                render_info: PageRenderInfo::from_page(index, best_key, &page),
            };
        }
        if self.display_effects() != ViewEffects::default() {
            // Preparation changes pixels only. The known transformed geometry
            // must remain stable while its CPU texture is pending or unavailable.
            let size = transformed_page_size(
                page.original_width as f32,
                page.original_height as f32,
                texture_key.effects.transform,
            );
            if let Err(message) = self.request_cpu_adjustment(
                texture_key,
                page.pixels.clone(),
                page.image_size(),
                max_side,
                downscale_filter,
            ) {
                return PageVisual::Failed {
                    size: Some(size),
                    message,
                    missing_codec: None,
                };
            }
            // A control drag keeps this page's last complete rendering visible.
            // Never borrow another page, orientation or decode policy. Another
            // size of the same page is only a little softer or sharper, and the
            // alternative after a resize or zoom is the loading placeholder.
            let expected_texture_size = fitted_texture_size(
                page.image_size(),
                max_side,
                texture_key.effects.transform.rotation_quadrants,
            );
            let previous = self
                .session
                .textures
                .iter()
                .find(|(key, entry)| {
                    key.page == texture_key.page
                        && key.effects.transform == texture_key.effects.transform
                        && key.sampling == texture_key.sampling
                        && entry.texture.size() == expected_texture_size
                })
                .map(|(_, entry)| entry.texture.clone())
                .or_else(|| {
                    let (shown, texture) =
                        self.session.adjusted_on_screen.get(&best_key.page_id)?;
                    (shown.page.decode == best_key.decode
                        && shown.effects.transform == texture_key.effects.transform)
                        .then(|| texture.clone())
                });
            if let Some(texture) = previous {
                return PageVisual::Ready {
                    texture,
                    size,
                    render_info: Some(PageRenderInfo::from_page(index, best_key, &page)),
                };
            }
            return PageVisual::Loading { size: Some(size) };
        }
        let image = Arc::new(crate::core::worker::color_image_within_texture_limit(
            &page.pixels,
            page.image_size(),
            max_side,
            downscale_filter,
        ));

        #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
        let texture_started = Instant::now();
        let texture_byte_size = image
            .size
            .iter()
            .copied()
            .product::<usize>()
            .saturating_mul(BYTES_PER_RGBA_PIXEL);
        let texture = ctx.load_texture(
            format!(
                "page-{index}-{}-{:?}",
                best_key.target_long_edge,
                self.display_effects()
            ),
            ImageData::Color(image),
            texture_options_for_sampling(sampling),
        );
        ctx.request_repaint_after(crate::app::TEXTURE_PRESENT_REPAINT_DELAY);
        #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
        perf::record_texture_load(texture_started, index, best_key.target_long_edge);
        self.session.textures.put(
            texture_key,
            TextureEntry {
                texture: texture.clone(),
                byte_size: texture_byte_size,
            },
        );
        self.prune_texture_cache();
        let dropped_original = !page.is_animated
            && self.drop_original_after_texture_upload_if_enabled(best_key);
        #[cfg(not(any(feature = "perf-dev", feature = "perf-diagnostics")))]
        let _ = dropped_original;
        #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
        self.record_cache_snapshot(if dropped_original {
            "original_texture_only_drop"
        } else {
            "texture_upload"
        });

        #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
        perf::record_open_to_first_visible_if_pending(
            &mut self.open_to_first_visible_trace,
            self.session.book_id.as_deref(),
            index,
            best_key.target_long_edge,
            false,
        );
        PageVisual::Ready {
            texture,
            size: transformed_page_size(
                page.original_width as f32,
                page.original_height as f32,
                self.display_effects().transform,
            ),
            render_info: Some(PageRenderInfo::from_page(index, best_key, &page)),
        }
    }

    /// Whether a decoded page of `image_size` is painted by the WGSL path
    /// (`PageVisual::ReadyGpu`). A page above the device texture limit can
    /// never be a WGSL source texture, so it takes the CPU texture path and its
    /// adjustments run on the CPU worker, not on the UI thread at paint time.
    /// The debug comparison keeps its own WGSL handling of such pages.
    pub(in crate::app) fn page_uses_wgsl_paint(
        &self,
        image_size: [usize; 2],
        max_side: usize,
    ) -> bool {
        self.can_paint_wgsl_effects()
            && (self.debug_compare.enabled || !exceeds_texture_limit(image_size, max_side))
    }

    pub(super) fn original_texture_only_visual(
        &mut self,
        index: usize,
        requested: PageCacheKey,
    ) -> Option<PageVisual> {
        if self.debug_compare.enabled
            || self.session.animations.is_tracked(requested.page_id)
            || !perf::original_texture_only_enabled()
            || !self
                .current_prepared_target_intent()
                .is_original_inspection()
            || requested.target_long_edge <= MAX_TARGET_LONG_EDGE
        {
            return None;
        }
        let texture_key = TextureCacheKey {
            picture: None,
            page: requested,
            effects: self.display_effects(),
            sampling: self.texture_sampling_for_page_key(requested),
        };
        let texture = self
            .session
            .textures
            .get(&texture_key)
            .map(|entry| entry.texture.clone())?;
        let metrics = self.session.page_metrics.get(&requested.page_id).copied()?;
        #[cfg(not(any(feature = "perf-dev", feature = "perf-diagnostics")))]
        let _ = index;
        #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
        perf::record_open_to_first_visible_if_pending(
            &mut self.open_to_first_visible_trace,
            self.session.book_id.as_deref(),
            index,
            requested.target_long_edge,
            false,
        );
        Some(PageVisual::Ready {
            texture,
            size: transformed_page_size(
                metrics.width,
                metrics.height,
                self.display_effects().transform,
            ),
            render_info: None,
        })
    }
}

pub(super) fn exceeds_texture_limit(size: [usize; 2], max_side: usize) -> bool {
    max_side > 0 && (size[0] > max_side || size[1] > max_side)
}

fn fitted_texture_size(
    page_size: [usize; 2],
    max_side: usize,
    rotation_quadrants: u8,
) -> [usize; 2] {
    let fitted = crate::core::worker::fit_size_within_limit(page_size, max_side);
    if rotation_quadrants % 2 == 1 {
        [fitted[1], fitted[0]]
    } else {
        fitted
    }
}

#[cfg(test)]
#[path = "page_visual_tests.rs"]
mod tests;
