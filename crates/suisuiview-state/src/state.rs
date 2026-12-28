use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};
use suisuiview_foundation::i18n::I18n;

mod book_cache;
mod bookmarks;
mod decoders;
mod display;
mod fast_prepare;
mod fast_start;
mod input;
mod open_prepare;
mod persistence;
#[cfg(test)]
mod profile_tests;
mod render_controls;
mod rendering;
pub use fast_prepare::{FastPrepareOverride, FastPrepareOverrides};
pub use render_controls::{CpuDownscaleChoice, ExpertDownscale, GpuDownscaleChoice};
#[cfg(test)]
mod scale_plan_tests;
mod scalers;
#[cfg(test)]
mod settings_tests;
mod storage;
mod store;
mod tolerant;
pub use bookmarks::{
    BookRecord, BookRecordAdoption, BookRecordInput, PageBookmark, PageBookmarkChange,
    PageBookmarkEntry, PageBookmarkPathRebase, ReadingPosition,
};
pub use decoders::{DecodeMode, DecoderPreference, DecoderPreferences};
pub use display::{GpuEffectMode, WgpuUpscaleMethod};
pub use fast_start::FastStartFailureNotice;
pub use input::{
    adopt_default_bindings_for_new_commands, default_key_bindings, default_mouse_bindings,
    CommandId, KeyBinding, KeyCode, KeyShortcut, MouseBinding, MouseGesture,
};
pub use open_prepare::{BookRecordAdoptionHint, PrepareBookForOpenError, PreparedBookState};
pub use rendering::RendererMode;
pub use scalers::{
    CpuScaleFilter, ResizeFilter, WgpuDownscaleMethod, WgpuScaleDirection, WgpuScalePlan,
    CPU_DOWNSCALE_FILTER, WGPU_DOWNSCALE_METHOD,
};
pub use storage::startup::StartupProblem;
pub use suisuiview_foundation::deband::DebandStrength;
pub use suisuiview_foundation::i18n::Language;
pub const DEFAULT_TOP_BAR_CPU_SCALE_FILTERS: [CpuScaleFilter; 5] = [
    CpuScaleFilter::Nearest,
    CpuScaleFilter::Bilinear,
    CpuScaleFilter::Hamming,
    CpuScaleFilter::CatmullRom,
    CpuScaleFilter::Lanczos3,
];
pub const DEFAULT_TOP_BAR_WGPU_UPSCALE_METHODS: [WgpuUpscaleMethod; 4] = [
    WgpuUpscaleMethod::Recommended,
    WgpuUpscaleMethod::WgslBilinear,
    WgpuUpscaleMethod::WgslFsr1EasuRcas,
    WgpuUpscaleMethod::WgslAnime4kV32CnnX2M,
];
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReadingDirection {
    LeftToRight,
    #[default]
    RightToLeft,
}

impl ReadingDirection {
    pub fn label(self) -> &'static str {
        match self {
            Self::LeftToRight => "L -> R",
            Self::RightToLeft => "R -> L",
        }
    }

    pub fn label_i18n(self, i18n: I18n) -> String {
        match self {
            Self::LeftToRight => i18n.text("label.reading.ltr"),
            Self::RightToLeft => i18n.text("label.reading.rtl"),
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FitMode {
    #[default]
    FitPage,
    FitWidth,
    FitHeight,
    Original,
    Manual,
}

impl FitMode {
    pub const ALL: [Self; 5] = [
        Self::FitPage,
        Self::FitWidth,
        Self::FitHeight,
        Self::Original,
        Self::Manual,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::FitPage => "Fit",
            Self::FitWidth => "Width",
            Self::FitHeight => "Height",
            Self::Original => "1:1",
            Self::Manual => "Zoom",
        }
    }

    pub fn label_i18n(self, i18n: I18n) -> String {
        match self {
            Self::FitPage => i18n.text("label.fit.page"),
            Self::FitWidth => i18n.text("label.fit.width"),
            Self::FitHeight => i18n.text("label.fit.height"),
            Self::Original => i18n.text("label.fit.original"),
            Self::Manual => i18n.text("label.fit.manual"),
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EdgePageAction {
    #[default]
    Stop,
    Ask,
    Wrap,
    NextBook,
}

impl EdgePageAction {
    pub const ALL: [Self; 4] = [Self::Stop, Self::Ask, Self::Wrap, Self::NextBook];

    pub fn label(self) -> &'static str {
        match self {
            Self::Stop => "아무것도 하지 않음",
            Self::Ask => "무엇을 할지 물어보기",
            Self::Wrap => "다시 처음으로 돌아가기",
            Self::NextBook => "다음/이전 폴더/파일로 넘어가기",
        }
    }

    pub fn label_i18n(self, i18n: I18n) -> String {
        match self {
            Self::Stop => i18n.text("label.edge.stop"),
            Self::Ask => i18n.text("label.edge.ask"),
            Self::Wrap => i18n.text("label.edge.wrap"),
            Self::NextBook => i18n.text("label.edge.next_book"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TopBarItems {
    #[serde(default = "default_true")]
    pub open: bool,
    #[serde(default = "default_true")]
    pub page: bool,
    #[serde(default = "default_true")]
    pub view: bool,
    #[serde(default = "default_true")]
    pub adjust: bool,
    #[serde(default)]
    pub compare: bool,
    #[serde(default = "default_true")]
    pub plugins: bool,
    #[serde(default = "default_true")]
    pub bookmarks: bool,
}

impl Default for TopBarItems {
    fn default() -> Self {
        Self {
            open: true,
            page: true,
            view: true,
            adjust: true,
            compare: false,
            plugins: true,
            bookmarks: true,
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CacheMemoryMode {
    #[default]
    Auto,
    Saver,
    Standard,
    Ample,
    Manual,
}

pub const MANUAL_CACHE_MB_MIN: u32 = 64;
pub const MANUAL_CACHE_MB_MAX: u32 = 2048;
pub const DEFAULT_MANUAL_CACHE_MB: u32 = 160;

pub const FIXED_2X_SR_MIN_SCALE_PCT_MIN: u32 = 100;
pub const FIXED_2X_SR_MIN_SCALE_PCT_MAX: u32 = 200;

pub const PIXEL_GRID_MIN_ZOOM_PCT_MIN: u32 = 200;
pub const PIXEL_GRID_MIN_ZOOM_PCT_MAX: u32 = 6400;

/// Vertical-strip scroll sensitivity, percent of the raw input delta. A wheel
/// notch is ~40 egui points, far too little for webtoon strips, hence the
/// boosted default; drag stays closer to direct manipulation.
pub const STRIP_WHEEL_SCROLL_PCT_MIN: u32 = 100;
pub const STRIP_WHEEL_SCROLL_PCT_MAX: u32 = 1200;
pub const STRIP_DRAG_SCROLL_PCT_MIN: u32 = 100;
pub const STRIP_DRAG_SCROLL_PCT_MAX: u32 = 400;

/// Seconds each page stays on screen in a slideshow.
pub const SLIDESHOW_INTERVAL_SECS_MIN: u32 = 1;
pub const SLIDESHOW_INTERVAL_SECS_MAX: u32 = 600;

/// Fixed total-memory budgets (bytes) for the preset modes. These caps dominate every cache
/// pool; the current-page working set is always exempt so display never breaks.
pub const SAVER_TOTAL_BUDGET_BYTES: usize = 128 * 1024 * 1024;
pub const STANDARD_TOTAL_BUDGET_BYTES: usize = 256 * 1024 * 1024;
pub const AMPLE_TOTAL_BUDGET_BYTES: usize = 768 * 1024 * 1024;

impl CacheMemoryMode {
    pub fn label_i18n(self, i18n: I18n) -> String {
        match self {
            Self::Auto => i18n.text("state.auto"),
            Self::Saver => i18n.text("state.cache.saver"),
            Self::Standard => i18n.text("state.cache.standard"),
            Self::Ample => i18n.text("state.cache.ample"),
            Self::Manual => i18n.text("state.manual"),
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LargeImageAnchor {
    #[default]
    Center,
    Top,
    TopLeft,
}

impl LargeImageAnchor {
    pub const ALL: [Self; 3] = [Self::Center, Self::Top, Self::TopLeft];

    pub fn label(self) -> &'static str {
        match self {
            Self::Center => "Center",
            Self::Top => "Top",
            Self::TopLeft => "Top left",
        }
    }

    pub fn label_i18n(self, i18n: I18n) -> String {
        match self {
            Self::Center => i18n.text("label.anchor.center"),
            Self::Top => i18n.text("label.anchor.top"),
            Self::TopLeft => i18n.text("label.anchor.top_left"),
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WheelMode {
    #[default]
    PageTurn,
    ScrollWhenZoomed,
}

impl WheelMode {
    pub const ALL: [Self; 2] = [Self::PageTurn, Self::ScrollWhenZoomed];

    pub fn label(self) -> &'static str {
        match self {
            Self::PageTurn => "Page turn",
            Self::ScrollWhenZoomed => "Scroll when zoomed",
        }
    }

    pub fn label_i18n(self, i18n: I18n) -> String {
        match self {
            Self::PageTurn => i18n.text("label.wheel.page_turn"),
            Self::ScrollWhenZoomed => i18n.text("label.wheel.scroll_when_zoomed"),
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PageTransitionStyle {
    None,
    #[default]
    SlideFade,
    Fade,
    Push,
    ZoomFade,
    BookFlip2d,
}

impl PageTransitionStyle {
    pub const ALL: [Self; 6] = [
        Self::None,
        Self::SlideFade,
        Self::Fade,
        Self::Push,
        Self::ZoomFade,
        Self::BookFlip2d,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::None => "없음",
            Self::SlideFade => "슬라이드 + 페이드",
            Self::Fade => "페이드",
            Self::Push => "밀기",
            Self::ZoomFade => "줌 페이드",
            Self::BookFlip2d => "책장 넘김",
        }
    }

    pub fn label_i18n(self, i18n: I18n) -> String {
        match self {
            Self::None => i18n.text("label.transition.none"),
            Self::SlideFade => i18n.text("label.transition.slide_fade"),
            Self::Fade => i18n.text("label.transition.fade"),
            Self::Push => i18n.text("label.transition.push"),
            Self::ZoomFade => i18n.text("label.transition.zoom_fade"),
            Self::BookFlip2d => i18n.text("label.transition.book_flip"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppSettings {
    #[serde(default)]
    pub language: Language,
    #[serde(default = "default_true")]
    pub confirm_delete: bool,
    #[serde(default = "default_true")]
    pub esc_to_quit: bool,
    #[serde(default)]
    pub always_on_top: bool,
    #[serde(default = "default_true")]
    pub show_toasts: bool,
    #[serde(default = "default_true")]
    pub remember_recent_locations: bool,
    #[serde(default)]
    pub single_instance: bool,
    #[serde(default)]
    pub show_status_bar: bool,
    #[serde(default = "default_true")]
    pub top_bar_pinned: bool,
    #[serde(default)]
    pub top_bar_items: TopBarItems,
    #[serde(default = "default_top_bar_cpu_scale_filters")]
    pub top_bar_cpu_scale_filters: Vec<CpuScaleFilter>,
    #[serde(default = "default_top_bar_wgpu_upscale_methods")]
    pub top_bar_wgpu_upscale_methods: Vec<WgpuUpscaleMethod>,
    #[serde(default)]
    pub show_filename_overlay: bool,
    #[serde(default = "default_true")]
    pub show_main_border: bool,
    #[serde(default = "default_true")]
    pub show_page_arrows: bool,
    #[serde(default = "default_true")]
    pub show_page_seek_bar: bool,
    #[serde(default)]
    pub pixel_grid_enabled: bool,
    #[serde(default = "default_pixel_grid_min_zoom_pct")]
    pub pixel_grid_min_zoom_pct: u32,
    #[serde(default)]
    pub edge_page_action: EdgePageAction,
    #[serde(default = "default_image_edge_page_action")]
    pub image_edge_page_action: EdgePageAction,
    #[serde(default = "default_archive_edge_page_action")]
    pub archive_edge_page_action: EdgePageAction,

    #[serde(default)]
    pub decode_mode: DecodeMode,
    #[serde(default)]
    pub decoder_preferences: DecoderPreferences,
    #[serde(default = "default_true")]
    pub fast_sampled_scaled_decode: bool,
    #[serde(default, deserialize_with = "render_controls::deserialize_or_default")]
    pub fast_prepare_overrides: FastPrepareOverrides,
    #[serde(default, deserialize_with = "render_controls::deserialize_or_default")]
    pub view_adjustments: suisuiview_foundation::effects::SavedViewAdjustments,
    #[serde(default, deserialize_with = "render_controls::deserialize_or_default")]
    pub expert_downscale: ExpertDownscale,
    #[serde(default, deserialize_with = "render_controls::deserialize_or_default")]
    pub custom_deband: suisuiview_foundation::deband::CustomDeband,
    #[serde(default, deserialize_with = "render_controls::deserialize_or_default")]
    pub background_refine: bool,
    #[serde(default, deserialize_with = "render_controls::deserialize_or_default")]
    pub monitor_color_management: bool,
    #[serde(default = "default_cpu_upscale_filter")]
    pub cpu_upscale_filter: CpuScaleFilter,
    #[serde(default)]
    pub gpu_effect_mode: GpuEffectMode,
    #[serde(default)]
    pub renderer_mode: RendererMode,
    /// Falls back to the default rather than failing the parse: `load` drops the
    /// whole file on any deserialization error, so an upscaler that a later
    /// version withdraws would otherwise take the window placement, the book
    /// list and every other setting with it. `normalize_product_choices` is
    /// what settles on the replacement.
    #[serde(default, deserialize_with = "deserialize_known_upscale_method")]
    pub wgpu_upscale_method: WgpuUpscaleMethod,
    /// Debanding strength for the WGPU display path; `Off` by default.
    #[serde(default)]
    #[serde(deserialize_with = "render_controls::deserialize_or_default")]
    pub deband: DebandStrength,
    /// Linear-light averaging for the WGPU downscale legs. Off (gamma) by
    /// default: measured stroke washout on line art outweighed mean-luminance
    /// correctness for comic content; photos benefit from turning it on.
    #[serde(default)]
    pub linear_light_downscale: bool,
    #[serde(default = "default_fixed_2x_sr_min_scale_pct")]
    pub fixed_2x_sr_min_scale_pct: u32,
    #[serde(default = "default_true")]
    pub prefetch_enabled: bool,
    #[serde(default)]
    pub progressive_preview_enabled: bool,
    #[serde(default)]
    pub cache_memory_mode: CacheMemoryMode,
    #[serde(default = "default_manual_cache_mb")]
    pub manual_cache_mb: u32,

    #[serde(default)]
    pub transition_effect: bool,
    #[serde(default)]
    pub page_transition_style: PageTransitionStyle,
    #[serde(default)]
    pub large_image_anchor: LargeImageAnchor,
    #[serde(default)]
    pub remember_zoom_per_book: bool,
    #[serde(default = "default_true")]
    pub double_click_maximize: bool,
    #[serde(default = "default_true")]
    pub middle_click_fullscreen: bool,
    #[serde(default)]
    pub wheel_mode: WheelMode,
    #[serde(default = "default_strip_wheel_scroll_pct")]
    pub strip_wheel_scroll_pct: u32,
    #[serde(default = "default_strip_drag_scroll_pct")]
    pub strip_drag_scroll_pct: u32,
    /// When set, keyboard viewport-steps in vertical-strip mode snap to panel
    /// boundaries (gutters) instead of taking a fixed fraction-of-a-viewport jump.
    #[serde(default = "default_true")]
    pub strip_panel_snap: bool,

    #[serde(default = "default_true")]
    pub apply_exif_orientation: bool,
    #[serde(default)]
    pub apply_embedded_icc: bool,
    /// Display-only prepare-time auto-crop for uniform scan margins (default off).
    #[serde(default)]
    pub auto_crop_margins: bool,

    #[serde(default = "default_true")]
    pub auto_save_reading_position: bool,
    #[serde(default = "default_true")]
    pub resume_by_file_identity: bool,
    /// Whether another archive found at a remembered path takes over that
    /// path's record. Off: a replaced file is a new book and the old record
    /// stays with its contents. Folders always continue, because adding or
    /// deleting an image is how a folder changes.
    #[serde(default)]
    pub continue_replaced_archive: bool,
    #[serde(default = "default_true")]
    pub remember_archive_page_name: bool,
    #[serde(default = "default_key_bindings")]
    pub key_bindings: Vec<KeyBinding>,
    #[serde(default = "default_mouse_bindings")]
    pub mouse_bindings: Vec<MouseBinding>,
    /// Commands this profile has been offered default shortcuts for; commands
    /// missing here get theirs appended on load (see
    /// `adopt_default_bindings_for_new_commands`). Empty on legacy profiles.
    #[serde(default)]
    pub seen_commands: Vec<CommandId>,
    /// Ids of installed plugins the user enabled. Installed
    /// plugins stay off until they appear here.
    #[serde(default)]
    pub enabled_plugins: Vec<String>,
    /// The one-time "make SuiSuiView the default app" hint has been shown to
    /// a registered copy (Windows only).
    #[serde(default)]
    pub default_app_hint_shown: bool,
    #[serde(default = "default_slideshow_interval_secs")]
    pub slideshow_interval_secs: u32,
    /// Program "Open in external editor" starts with the page's file. Empty:
    /// the file's Windows default app.
    #[serde(default)]
    pub external_editor_path: String,
    /// Programs the user installed and chose for plugins that wrap one, by
    /// plugin id.
    #[serde(default)]
    pub tool_programs: BTreeMap<String, String>,
    /// The plugin's page tool that redraws enlarged pages (`PageTool::key`).
    /// Empty: off.
    #[serde(default)]
    pub upscale_tool: String,
    /// Book lists of plugins show rows instead of covers.
    #[serde(default)]
    pub catalog_as_list: bool,
}

impl AppSettings {
    pub fn normalize_product_choices(&mut self) {
        self.view_adjustments.tone.normalize();
        self.custom_deband.normalize();
        if !self.wgpu_upscale_method.user_selectable() {
            self.wgpu_upscale_method = WgpuUpscaleMethod::Recommended;
        }
        // There is no setting for this any more; a saved CpuOnly would silently
        // turn off every GPU effect, upscaler and deband pass.
        self.gpu_effect_mode = GpuEffectMode::Auto;

        self.fixed_2x_sr_min_scale_pct = self
            .fixed_2x_sr_min_scale_pct
            .clamp(FIXED_2X_SR_MIN_SCALE_PCT_MIN, FIXED_2X_SR_MIN_SCALE_PCT_MAX);

        self.pixel_grid_min_zoom_pct = self
            .pixel_grid_min_zoom_pct
            .clamp(PIXEL_GRID_MIN_ZOOM_PCT_MIN, PIXEL_GRID_MIN_ZOOM_PCT_MAX);

        self.strip_wheel_scroll_pct = self
            .strip_wheel_scroll_pct
            .clamp(STRIP_WHEEL_SCROLL_PCT_MIN, STRIP_WHEEL_SCROLL_PCT_MAX);
        self.strip_drag_scroll_pct = self
            .strip_drag_scroll_pct
            .clamp(STRIP_DRAG_SCROLL_PCT_MIN, STRIP_DRAG_SCROLL_PCT_MAX);
        self.slideshow_interval_secs = self
            .slideshow_interval_secs
            .clamp(SLIDESHOW_INTERVAL_SECS_MIN, SLIDESHOW_INTERVAL_SECS_MAX);

        adopt_default_bindings_for_new_commands(&mut self.key_bindings, &mut self.seen_commands);
    }

    pub fn strip_wheel_scroll_multiplier(&self) -> f32 {
        self.strip_wheel_scroll_pct
            .clamp(STRIP_WHEEL_SCROLL_PCT_MIN, STRIP_WHEEL_SCROLL_PCT_MAX) as f32
            / 100.0
    }

    pub fn strip_drag_scroll_multiplier(&self) -> f32 {
        self.strip_drag_scroll_pct
            .clamp(STRIP_DRAG_SCROLL_PCT_MIN, STRIP_DRAG_SCROLL_PCT_MAX) as f32
            / 100.0
    }

    pub fn fixed_2x_sr_min_scale(&self) -> f32 {
        self.fixed_2x_sr_min_scale_pct
            .clamp(FIXED_2X_SR_MIN_SCALE_PCT_MIN, FIXED_2X_SR_MIN_SCALE_PCT_MAX) as f32
            / 100.0
    }

    pub fn effective_page_transition_style(&self) -> PageTransitionStyle {
        if self.transition_effect {
            self.page_transition_style
        } else {
            PageTransitionStyle::None
        }
    }

    pub fn set_page_transition_style(&mut self, style: PageTransitionStyle) {
        self.transition_effect = style != PageTransitionStyle::None;
        if self.transition_effect {
            self.page_transition_style = style;
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct WindowPlacement {
    #[serde(default)]
    pub inner_size: Option<[f32; 2]>,
    #[serde(default)]
    pub outer_position: Option<[f32; 2]>,
    #[serde(default)]
    pub outer_position_px: Option<[i32; 2]>,
    /// Raw `rcNormalPosition` (the restore rect) from GetWindowPlacement, stored
    /// VERBATIM in workspace coordinates as `[left, top, right, bottom]`. It is
    /// restored via SetWindowPlacement in the same coordinate space, so no
    /// workspace<->screen or physical<->logical translation ever happens for the
    /// authoritative placement. The `inner_size`/`outer_position*` fields remain
    /// as creation-time hints (so the window is born near the right monitor at
    /// the right scale) and as a legacy fallback for state saved by older builds.
    #[serde(default)]
    pub normal_rect_px: Option<[i32; 4]>,
    #[serde(default)]
    pub maximized: bool,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            language: Language::Auto,
            confirm_delete: true,
            esc_to_quit: true,
            always_on_top: false,
            show_toasts: true,
            remember_recent_locations: true,
            single_instance: false,
            show_status_bar: false,
            top_bar_pinned: true,
            top_bar_items: TopBarItems::default(),
            top_bar_cpu_scale_filters: default_top_bar_cpu_scale_filters(),
            top_bar_wgpu_upscale_methods: default_top_bar_wgpu_upscale_methods(),
            show_filename_overlay: false,
            show_main_border: true,
            show_page_arrows: true,
            show_page_seek_bar: true,
            pixel_grid_enabled: false,
            pixel_grid_min_zoom_pct: default_pixel_grid_min_zoom_pct(),
            edge_page_action: EdgePageAction::Stop,
            image_edge_page_action: EdgePageAction::Wrap,
            archive_edge_page_action: default_archive_edge_page_action(),
            decode_mode: DecodeMode::AutoFast,
            decoder_preferences: DecoderPreferences::default(),
            fast_sampled_scaled_decode: true,
            fast_prepare_overrides: FastPrepareOverrides::default(),
            view_adjustments: suisuiview_foundation::effects::SavedViewAdjustments::default(),
            expert_downscale: ExpertDownscale::default(),
            custom_deband: suisuiview_foundation::deband::CustomDeband::default(),
            background_refine: false,
            monitor_color_management: false,
            cpu_upscale_filter: default_cpu_upscale_filter(),
            gpu_effect_mode: GpuEffectMode::Auto,
            renderer_mode: RendererMode::Wgpu,
            wgpu_upscale_method: WgpuUpscaleMethod::Recommended,
            deband: DebandStrength::Off,
            linear_light_downscale: false,
            fixed_2x_sr_min_scale_pct: default_fixed_2x_sr_min_scale_pct(),
            prefetch_enabled: true,
            progressive_preview_enabled: false,
            cache_memory_mode: CacheMemoryMode::Auto,
            manual_cache_mb: default_manual_cache_mb(),
            transition_effect: false,
            page_transition_style: PageTransitionStyle::SlideFade,
            large_image_anchor: LargeImageAnchor::Center,
            remember_zoom_per_book: false,
            double_click_maximize: true,
            middle_click_fullscreen: true,
            wheel_mode: WheelMode::PageTurn,
            strip_wheel_scroll_pct: default_strip_wheel_scroll_pct(),
            strip_drag_scroll_pct: default_strip_drag_scroll_pct(),
            strip_panel_snap: default_true(),
            apply_exif_orientation: true,
            apply_embedded_icc: false,
            auto_crop_margins: false,
            auto_save_reading_position: true,
            resume_by_file_identity: true,
            continue_replaced_archive: false,
            remember_archive_page_name: true,
            key_bindings: default_key_bindings(),
            mouse_bindings: default_mouse_bindings(),
            seen_commands: CommandId::ALL.to_vec(),
            enabled_plugins: Vec::new(),
            default_app_hint_shown: false,
            slideshow_interval_secs: default_slideshow_interval_secs(),
            external_editor_path: String::new(),
            tool_programs: BTreeMap::new(),
            upscale_tool: String::new(),
            catalog_as_list: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersistedState {
    #[serde(default = "default_state_version")]
    pub version: u32,
    #[serde(default)]
    pub settings: AppSettings,
    #[serde(default)]
    pub window: WindowPlacement,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fast_start_failure: Option<FastStartFailureNotice>,
}

fn default_state_version() -> u32 {
    4
}

impl Default for PersistedState {
    fn default() -> Self {
        Self {
            version: default_state_version(),
            settings: AppSettings::default(),
            window: WindowPlacement::default(),
            fast_start_failure: None,
        }
    }
}

/// Settings, window state and book records, persisted in the profile's SQLite
/// database (`storage`). Cloning and `fork_for_background` give a store with
/// its own, not yet opened, connection; neither does I/O.
#[derive(Clone)]
pub struct StateStore {
    /// The database file; also the profile's identity for single-instance IPC.
    path: PathBuf,
    db: storage::Db,
    state: PersistedState,
    pending_books: BTreeMap<String, BookRecord>,
    state_dirty: bool,
    /// Book records this process has already read.
    ///
    /// The bookmark star and other per-frame questions read this, never the
    /// database. Writes always re-read the record inside their transaction
    /// before updating this display cache, so cached data is never used as the
    /// write source of truth.
    ///
    /// `RefCell` because the query methods are `&self` and shared widely; the
    /// store is single-threaded (it lives in the app struct, never in an `Arc`).
    ///
    /// With single-instance turned off, a second instance's edit to a book this
    /// one has already read becomes visible after the next local mutation or
    /// reopen; whole-library read-only views can otherwise remain temporarily
    /// stale for the lifetime of this store.
    books: RefCell<BookRecordCache>,
    startup_problem: Option<StartupProblem>,
}

/// Records already read. `all_loaded` means every record has been read once
/// and `records` is the complete set, so whole-library queries can be answered
/// without touching the disk again.
#[derive(Debug, Default, Clone)]
struct BookRecordCache {
    records: BTreeMap<String, BookRecord>,
    all_loaded: bool,
}

fn now_unix_nanos() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos().min(u64::MAX as u128) as u64)
        .unwrap_or_default()
}

fn default_true() -> bool {
    true
}

fn default_image_edge_page_action() -> EdgePageAction {
    EdgePageAction::Wrap
}

fn default_archive_edge_page_action() -> EdgePageAction {
    EdgePageAction::Ask
}

fn default_manual_cache_mb() -> u32 {
    DEFAULT_MANUAL_CACHE_MB
}

fn default_fixed_2x_sr_min_scale_pct() -> u32 {
    (scalers::FIXED_2X_SR_SMALL_SCALE_MIN * 100.0) as u32
}

fn default_pixel_grid_min_zoom_pct() -> u32 {
    800
}

fn default_strip_wheel_scroll_pct() -> u32 {
    400
}

fn default_strip_drag_scroll_pct() -> u32 {
    150
}

fn default_slideshow_interval_secs() -> u32 {
    5
}

fn default_cpu_upscale_filter() -> CpuScaleFilter {
    CpuScaleFilter::CatmullRom
}

/// Read a `WgpuUpscaleMethod`, treating a name this build no longer knows as
/// absent instead of as a parse failure.
fn deserialize_known_upscale_method<'de, D>(deserializer: D) -> Result<WgpuUpscaleMethod, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(value).unwrap_or_default())
}

pub fn default_top_bar_cpu_scale_filters() -> Vec<CpuScaleFilter> {
    DEFAULT_TOP_BAR_CPU_SCALE_FILTERS.to_vec()
}

pub fn default_top_bar_wgpu_upscale_methods() -> Vec<WgpuUpscaleMethod> {
    DEFAULT_TOP_BAR_WGPU_UPSCALE_METHODS.to_vec()
}
