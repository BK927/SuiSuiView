//! Settings-only browsing of the existing upscalers. Selection and the
//! recommended choice continue to belong to the existing display state and renderer.
use crate::core::i18n::I18n;
use crate::core::state::WgpuUpscaleMethod;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum CatalogView {
    #[default]
    Recommended,
    All,
    Experimental,
}

pub(super) fn show(ui: &mut egui::Ui, selected: &mut WgpuUpscaleMethod, i18n: I18n) -> bool {
    let id = ui.make_persistent_id("upscaler-catalog-view");
    let mut view = ui
        .ctx()
        .data(|data| data.get_temp::<CatalogView>(id).unwrap_or_default());
    ui.horizontal(|ui| {
        for (candidate, key) in [
            (
                CatalogView::Recommended,
                "settings.rendering.upscaler_catalog.recommended",
            ),
            (CatalogView::All, "settings.rendering.upscaler_catalog.all"),
            (
                CatalogView::Experimental,
                "settings.rendering.upscaler_catalog.experimental",
            ),
        ] {
            ui.selectable_value(&mut view, candidate, i18n.text(key));
        }
    });
    ui.ctx().data_mut(|data| data.insert_temp(id, view));
    ui.label(egui::RichText::new(i18n.text("settings.rendering.upscaler_catalog.intro")).small());
    ui.separator();
    let mut changed = false;
    for family in ["Basic", "Anime4K", "ACNet", "CuNNy", "ArtCNN"] {
        let choices: Vec<_> = WgpuUpscaleMethod::SETTINGS_CHOICES
            .into_iter()
            .filter(|method| family_of(*method) == family)
            .filter(|method| match view {
                CatalogView::Recommended => recommended(*method),
                CatalogView::All => true,
                CatalogView::Experimental => method.experimental_selectable(),
            })
            .collect();
        if choices.is_empty() {
            continue;
        }
        ui.label(
            egui::RichText::new(if family == "Basic" {
                i18n.text("settings.rendering.upscaler_catalog.basic")
            } else {
                family.to_owned()
            })
            .strong(),
        );
        for method in choices {
            let response =
                ui.selectable_value(selected, method, method.settings_label_i18n(i18n));
            changed |= response.changed();
            if response.clicked() {
                ui.close();
            }
            if method.experimental_selectable() {
                response.on_hover_text(i18n.text("settings.rendering.experimental_upscaler.help"));
            } else {
                response.on_hover_text(i18n.text(match family {
                    "Anime4K" => "settings.rendering.upscaler_catalog.anime4k.help",
                    "ACNet" => "settings.rendering.upscaler_catalog.acnet.help",
                    "CuNNy" => "settings.rendering.upscaler_catalog.cunny.help",
                    _ => "settings.rendering.upscaler_catalog.other.help",
                }));
            }
        }
        ui.add_space(4.0);
    }
    changed
}

fn recommended(method: WgpuUpscaleMethod) -> bool {
    matches!(
        method,
        WgpuUpscaleMethod::Recommended
            | WgpuUpscaleMethod::None
            | WgpuUpscaleMethod::WgslFsr1EasuRcas
            | WgpuUpscaleMethod::Cunny4x12Soft
            | WgpuUpscaleMethod::WgslAnime4kV32CnnX2M
            | WgpuUpscaleMethod::WgslAnime4kRestoreUpscaleM
    )
}

fn family_of(method: WgpuUpscaleMethod) -> &'static str {
    match method {
        WgpuUpscaleMethod::WgslAnime4kV32CnnX2S
        | WgpuUpscaleMethod::WgslAnime4kV32CnnX2M
        | WgpuUpscaleMethod::WgslAnime4kRestoreUpscaleM => "Anime4K",
        WgpuUpscaleMethod::WgslAcnetF8B4Luma
        | WgpuUpscaleMethod::WgslAcnetF8B4BoxLuma
        | WgpuUpscaleMethod::WgslAcnetF8B4HdnLuma
        | WgpuUpscaleMethod::WgslAcnetF8B4BoxHdnLuma => "ACNet",
        _ if method.token().contains("cunny") => "CuNNy",
        _ if method.token().contains("artcnn") => "ArtCNN",
        _ => "Basic",
    }
}
