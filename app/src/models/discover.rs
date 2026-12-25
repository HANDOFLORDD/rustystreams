use crate::models::details::load_meta_details_for_video;
use crate::models::pagination::{PaginationIdentity, PaginationScope, gate as pagination_gate};
use crate::models::{
    Fingerprint, SyncFingerprint, catalog_media_card, clear_sync_fingerprint,
    sync_fingerprint_changed,
};
use crate::{AppModel, AppModelField, MainWindow, NavigationController, NavigationIntent};
use crate::{DiscoverFilterOption, DiscoverRow};
use core_env::DesktopEnv;
use slint::{ComponentHandle, Model};
use std::sync::{Arc, Mutex, OnceLock};
use stremio_core::{
    models::{
        catalog_with_filters::{
            CatalogWithFilters, SelectableCatalog, SelectableType, Selected as CatalogSelected,
        },
        common::{Loadable, ResourceError},
    },
    runtime::{
        Runtime, RuntimeAction,
        msg::{Action, ActionCatalogWithFilters, ActionCtx, ActionLoad},
    },
    types::{
        addon::{Descriptor, ExtraValue},
        resource::MetaItemPreview,
    },
};

static LAST_SYNC_STATE: OnceLock<Mutex<Option<SyncFingerprint>>> = OnceLock::new();

pub fn clear_sync_state() {
    clear_sync_fingerprint(&LAST_SYNC_STATE);
    pagination_gate().reset(PaginationScope::Discover);
}

fn mark_discover_loading(ui_weak: &slint::Weak<MainWindow>) {
    if let Some(ui) = ui_weak.upgrade() {
        ui.set_discover_has_next_page(false);
        ui.set_discover_scroll_y(0.0);
        ui.set_discover_loading(true);
        ui.set_discover_error("".into());
        ui.set_discover_rows(slint::ModelRc::default());
        ui.set_discover_has_preview(false);
    }
}

/// Resolves the UI type label back to a core `SelectableType`. Core stores
/// lowercase manifest types such as `movie`, `series`, `tv`, `sport`, and
/// `channel`; the dropdown may hand back display labels or translated aliases.
pub(crate) fn resolve_selectable_type<'a>(
    types: &'a [SelectableType],
    input: &str,
) -> Option<&'a SelectableType> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(exact) = types
        .iter()
        .find(|t| t.r#type.eq_ignore_ascii_case(trimmed))
    {
        return Some(exact);
    }
    let lowered = trimmed.to_ascii_lowercase();
    let candidates: &[&str] = match lowered.as_str() {
        "movies" | "movie" => &["movie"],
        "series" | "shows" | "show" | "tv shows" | "tv show" => &["series"],
        "tv" => &["tv"],
        "tv channel" | "tv channels" | "tv-channel" | "tv-channels" => &["tv", "channel"],
        "channel" | "channels" => &["channel", "tv"],
        "sport" | "sports" => &["sport"],
        "anime" => &["anime"],
        "other" | "others" => &["other"],
        _ => &[],
    };
    candidates.iter().find_map(|candidate| {
        types
            .iter()
            .find(|t| t.r#type.eq_ignore_ascii_case(candidate))
    })
}

/// Builds the catalog dropdown labels. Duplicate catalog names from different
/// addons are disambiguated as `"{catalog} · {addon}"`; even identical addon
/// names get a stable `#n` suffix so every entry remains selectable.
pub(crate) fn format_catalog_labels(
    catalogs: &[SelectableCatalog],
    addons: &[Descriptor],
) -> Vec<String> {
    let mut catalog_name_counts: std::collections::HashMap<&str, usize> =
        std::collections::HashMap::new();
    for catalog in catalogs {
        *catalog_name_counts
            .entry(catalog.catalog.as_str())
            .or_default() += 1;
    }
    let base_labels: Vec<String> = catalogs
        .iter()
        .map(|catalog| {
            let duplicate = catalog_name_counts
                .get(catalog.catalog.as_str())
                .copied()
                .unwrap_or_default()
                > 1;
            if duplicate {
                let addon_name = addons
                    .iter()
                    .find(|addon| addon.transport_url == catalog.request.base)
                    .map(|addon| addon.manifest.name.as_str())
                    .filter(|name| !name.is_empty())
                    .unwrap_or_else(|| catalog.request.base.as_str());
                format!("{} · {addon_name}", catalog.catalog)
            } else {
                catalog.catalog.clone()
            }
        })
        .collect();
    let mut base_label_counts: std::collections::HashMap<String, usize> =
        std::collections::HashMap::new();
    for label in &base_labels {
        *base_label_counts.entry(label.clone()).or_default() += 1;
    }
    let mut seen: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    base_labels
        .into_iter()
        .map(|label| {
            let duplicate = base_label_counts
                .get(&label)
                .copied()
                .unwrap_or_default()
                > 1;
            if duplicate {
                let count = seen.entry(label.clone()).or_default();
                *count += 1;
                format!("{label} #{count}")
            } else {
                label
            }
        })
        .collect()
}

/// Computes Discover's dedicated loading/error presentation state from the
/// core catalog model.
pub(crate) fn discover_loading_and_error(
    discover: &CatalogWithFilters<MetaItemPreview>,
) -> (bool, String) {
    let has_options = discover.selected.is_some()
        || !discover.selectable.types.is_empty()
        || !discover.selectable.catalogs.is_empty();
    if !has_options {
        return (false, String::new());
    }
    let is_loading = discover.selected.is_none()
        || discover.catalog.is_empty()
        || discover
            .catalog
            .iter()
            .any(|page| matches!(page.content, None | Some(Loadable::Loading)));
    if is_loading {
        return (true, String::new());
    }
    let has_items = discover.catalog.iter().any(|page| {
        matches!(&page.content, Some(Loadable::Ready(items)) if !items.is_empty())
    });
    if has_items {
        return (false, String::new());
    }
    let error_message = discover
        .catalog
        .iter()
        .filter_map(|page| page.content.as_ref().and_then(|content| content.err()))
        .find(|error| !matches!(error, ResourceError::EmptyContent))
        .map(ToString::to_string)
        .unwrap_or_default();
    (false, error_message)
}

pub fn setup(
    ui: &MainWindow,
    runtime: &Arc<Runtime<DesktopEnv, AppModel>>,
    navigation: &NavigationController,
) {
    let ui_weak = ui.as_weak();

    ui.on_discover_load_next_page({
        let runtime = runtime.clone();
        move || {
            let identity = runtime.model().ok().and_then(|model| {
                model
                    .discover
                    .selectable
                    .next_page
                    .as_ref()
                    .and_then(|next_page| {
                        PaginationIdentity::new(
                            PaginationScope::Discover,
                            model
                                .discover
                                .selected
                                .as_ref()
                                .map(|selected| &selected.request),
                            &next_page.request,
                        )
                    })
            });
            if pagination_gate().try_begin(identity) {
                runtime.dispatch(RuntimeAction {
                    field: Some(AppModelField::Discover),
                    action: Action::CatalogWithFilters(ActionCatalogWithFilters::LoadNextPage),
                });
            }
        }
    });

    // Type change callback
    ui.on_discover_type_changed({
        let runtime = runtime.clone();
        let ui_weak = ui_weak.clone();
        move |r_type| {
            let request = runtime.model().ok().and_then(|model| {
                resolve_selectable_type(&model.discover.selectable.types, r_type.as_str())
                    .map(|selectable_type| selectable_type.request.clone())
            });
            if let Some(request) = request {
                mark_discover_loading(&ui_weak);
                clear_sync_state();
                tracing::info!(
                    r_type = %r_type,
                    catalog_id = %request.path.id,
                    "discover type changed"
                );
                runtime.dispatch(RuntimeAction {
                    field: Some(AppModelField::Discover),
                    action: Action::Load(ActionLoad::CatalogWithFilters(Some(CatalogSelected {
                        request,
                    }))),
                });
            } else {
                tracing::warn!(r_type = %r_type, "discover type selection did not match any type");
            }
        }
    });

    // Catalog change callback
    ui.on_discover_catalog_changed({
        let runtime = runtime.clone();
        let ui_weak = ui_weak.clone();
        move |cat_name| {
            let request = runtime.model().ok().and_then(|model| {
                let labels = format_catalog_labels(
                    &model.discover.selectable.catalogs,
                    &model.ctx.profile.addons,
                );
                let index = labels
                    .iter()
                    .position(|label| label == cat_name.as_str())
                    .or_else(|| {
                        model
                            .discover
                            .selectable
                            .catalogs
                            .iter()
                            .position(|catalog| catalog.catalog == cat_name.as_str())
                    })?;
                model
                    .discover
                    .selectable
                    .catalogs
                    .get(index)
                    .map(|catalog| catalog.request.clone())
            });
            if let Some(request) = request {
                mark_discover_loading(&ui_weak);
                clear_sync_state();
                tracing::info!(
                    catalog = %cat_name,
                    r_type = %request.path.r#type,
                    catalog_id = %request.path.id,
                    "discover catalog changed"
                );
                runtime.dispatch(RuntimeAction {
                    field: Some(AppModelField::Discover),
                    action: Action::Load(ActionLoad::CatalogWithFilters(Some(CatalogSelected {
                        request,
                    }))),
                });
            } else {
                tracing::warn!(catalog = %cat_name, "discover catalog selection did not match any catalog");
            }
        }
    });

    // Genre change callback
    ui.on_discover_genre_changed({
        let runtime = runtime.clone();
        let ui_weak = ui_weak.clone();
        move |genre_val| {
            let request = runtime.model().ok().and_then(|model| {
                let extra_field = model
                    .discover
                    .selectable
                    .extra
                    .iter()
                    .find(|extra| extra.name == "genre")?;
                let trimmed = genre_val.trim();
                let reset = trimmed.is_empty()
                    || trimmed.eq_ignore_ascii_case("genre")
                    || trimmed.eq_ignore_ascii_case("all genres")
                    || trimmed.eq_ignore_ascii_case("all");
                let matched = if reset {
                    extra_field
                        .options
                        .iter()
                        .find(|option| option.value.is_none())
                        .or_else(|| {
                            (extra_field.is_required)
                                .then(|| extra_field.options.first())
                                .flatten()
                        })
                } else {
                    extra_field
                        .options
                        .iter()
                        .find(|option| option.value.as_deref() == Some(trimmed))
                        .or_else(|| {
                            extra_field.options.iter().find(|option| {
                                option
                                    .value
                                    .as_deref()
                                    .is_some_and(|value| value.eq_ignore_ascii_case(trimmed))
                            })
                        })
                        .or_else(|| {
                            (extra_field.is_required)
                                .then(|| extra_field.options.first())
                                .flatten()
                        })
                };
                matched.map(|option| option.request.clone())
            });
            if let Some(request) = request {
                mark_discover_loading(&ui_weak);
                clear_sync_state();
                tracing::info!(
                    genre = %genre_val,
                    r_type = %request.path.r#type,
                    catalog_id = %request.path.id,
                    "discover genre changed"
                );
                runtime.dispatch(RuntimeAction {
                    field: Some(AppModelField::Discover),
                    action: Action::Load(ActionLoad::CatalogWithFilters(Some(CatalogSelected {
                        request,
                    }))),
                });
            } else {
                tracing::warn!(genre = %genre_val, "discover genre selection did not match any option");
            }
        }
    });

    ui.on_discover_extra_changed({
        let runtime = runtime.clone();
        let ui_weak = ui_weak.clone();
        move |name, value| {
            let request = runtime.model().ok().and_then(|model| {
                model
                    .discover
                    .selectable
                    .extra
                    .iter()
                    .find(|extra| extra.name == name.as_str())
                    .and_then(|extra| {
                        extra.options.iter().find(|option| {
                            option.value.as_deref().unwrap_or_default() == value.as_str()
                        })
                    })
                    .map(|option| option.request.clone())
            });
            if let Some(request) = request {
                mark_discover_loading(&ui_weak);
                clear_sync_state();
                runtime.dispatch(RuntimeAction {
                    field: Some(AppModelField::Discover),
                    action: Action::Load(ActionLoad::CatalogWithFilters(Some(CatalogSelected {
                        request,
                    }))),
                });
            } else {
                tracing::warn!(extra = %name, "discover extra filter did not match any option");
            }
        }
    });

    ui.on_discover_metadata_filter_selected({
        let ui_weak = ui_weak.clone();
        move |value| {
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_search_query(value.clone());
                ui.invoke_global_search_submitted(value);
            }
        }
    });

    ui.on_discover_install_selected_addon({
        let runtime = runtime.clone();
        move || {
            let selected_base = runtime.model().ok().and_then(|model| {
                model
                    .discover
                    .selected
                    .as_ref()
                    .map(|selected| selected.request.base.clone())
            });
            let descriptor = selected_base.and_then(|base| {
                runtime.model().ok().and_then(|model| {
                    model
                        .remote_addons
                        .catalog
                        .iter()
                        .filter_map(|page| page.content.as_ref().and_then(Loadable::ready))
                        .flatten()
                        .find(|addon| addon.transport_url == base)
                        .cloned()
                })
            });
            if let Some(descriptor) = descriptor {
                runtime.dispatch(RuntimeAction {
                    field: None,
                    action: Action::Ctx(ActionCtx::InstallAddon(descriptor)),
                });
            }
        }
    });

    // Search query callback
    ui.on_discover_search_changed({
        let runtime = runtime.clone();
        let ui_weak = ui_weak.clone();
        move |query| {
            let query = query.to_string();
            let request = runtime.model().ok().and_then(|model| {
                let mut request = model
                    .discover
                    .selected
                    .as_ref()
                    .map(|selected| selected.request.clone())
                    .or_else(|| {
                        model
                            .discover
                            .selectable
                            .types
                            .first()
                            .map(|t| t.request.clone())
                    })?;
                request.path.extra.retain(|extra| extra.name != "search");
                if !query.is_empty() {
                    model
                        .discover
                        .selectable
                        .extra
                        .iter()
                        .find(|extra| extra.name == "search")?;
                    request.path.extra.push(ExtraValue {
                        name: "search".to_string(),
                        value: query.clone(),
                    });
                }
                Some(request)
            });
            if let Some(request) = request {
                mark_discover_loading(&ui_weak);
                clear_sync_state();
                runtime.dispatch(RuntimeAction {
                    field: Some(AppModelField::Discover),
                    action: Action::Load(ActionLoad::CatalogWithFilters(Some(CatalogSelected {
                        request,
                    }))),
                });
            } else {
                tracing::warn!(query = %query, "discover search could not build a catalog request");
            }
        }
    });

    ui.on_discover_retry({
        let runtime = runtime.clone();
        let ui_weak = ui_weak.clone();
        move || {
            let request = runtime.model().ok().and_then(|model| {
                model
                    .discover
                    .selected
                    .as_ref()
                    .map(|selected| selected.request.clone())
            });
            if let Some(request) = request {
                mark_discover_loading(&ui_weak);
                clear_sync_state();
                runtime.dispatch(RuntimeAction {
                    field: Some(AppModelField::Discover),
                    action: Action::Load(ActionLoad::CatalogWithFilters(Some(CatalogSelected {
                        request,
                    }))),
                });
            } else {
                tracing::warn!("discover retry requested without a selected catalog");
            }
        }
    });

    // Item selection callback
    ui.on_discover_item_selected({
        let runtime = runtime.clone();
        let navigation = navigation.clone();
        move |id, media_type, video_id| {
            let id = id.to_string();
            let transition = navigation.dispatch(NavigationIntent::SelectDiscoverPreview {
                media_id: id.clone(),
            });
            if transition.changed {
                load_meta_details_for_video(
                    &runtime,
                    id,
                    Some(media_type.to_string()),
                    (!video_id.is_empty()).then(|| video_id.to_string()),
                );
            }
        }
    });

    // Discover mirrors the official desktop interaction: one click updates
    // the preview, while a double-click opens the full details route.
    ui.on_discover_item_activated({
        let runtime = runtime.clone();
        let ui_weak = ui_weak.clone();
        let navigation = navigation.clone();
        move |id, media_type, video_id| {
            let id = id.to_string();
            if navigation.snapshot().discover_preview_id.as_deref() != Some(id.as_str()) {
                navigation.dispatch(NavigationIntent::SelectDiscoverPreview {
                    media_id: id.clone(),
                });
                load_meta_details_for_video(
                    &runtime,
                    id.clone(),
                    Some(media_type.to_string()),
                    (!video_id.is_empty()).then(|| video_id.to_string()),
                );
            }
            if let Some(ui) = ui_weak.upgrade() {
                crate::models::details::open_details_route(&ui, &runtime, &navigation, &id);
            }
        }
    });

    ui.on_play_preview({
        let ui_weak = ui_weak.clone();
        let navigation = navigation.clone();
        let runtime = runtime.clone();
        move || {
            let Some(media_id) = navigation.snapshot().discover_preview_id else {
                return;
            };
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            let needs_load = runtime.model().ok().and_then(|model| {
                let already_selected = model
                    .meta_details
                    .selected
                    .as_ref()
                    .is_some_and(|s| s.meta_path.id == media_id);
                if already_selected {
                    return None;
                }
                let media_type = model
                    .discover
                    .catalog
                    .iter()
                    .find_map(|page| page.content.as_ref()?.ready())
                    .and_then(|items| items.iter().find(|item| item.id == media_id))
                    .map(|item| item.r#type.clone());
                Some(media_type)
            });
            crate::models::details::open_details_route(&ui, &runtime, &navigation, &media_id);
            if let Some(media_type) = needs_load {
                load_meta_details_for_video(&runtime, media_id, media_type, None);
            }
        }
    });

    ui.on_toggle_library_preview({
        let runtime = runtime.clone();
        move || {
            let rt = runtime.clone();
            tokio::spawn(async move {
                let model = rt.model().expect("model read failed");
                if let Some(selected) = &model.meta_details.selected {
                    let id = selected.meta_path.id.clone();
                    let mut meta_preview = None;
                    for resource in &model.meta_details.meta_items {
                        if let Some(Loadable::Ready(meta_item)) = &resource.content
                            && meta_item.preview.id == id
                        {
                            meta_preview = Some(meta_item.preview.clone());
                            break;
                        }
                    }

                    let is_in_library = model
                        .ctx
                        .library
                        .items
                        .get(&id)
                        .map(|item| !item.removed)
                        .unwrap_or(false);
                    drop(model);

                    if is_in_library {
                        rt.dispatch(RuntimeAction {
                            field: None,
                            action: Action::Ctx(ActionCtx::RemoveFromLibrary(id)),
                        });
                    } else if let Some(preview) = meta_preview {
                        rt.dispatch(RuntimeAction {
                            field: None,
                            action: Action::Ctx(ActionCtx::AddToLibrary(preview)),
                        });
                    }
                }
            });
        }
    });
}

#[tracing::instrument(skip_all)]
pub fn sync(
    ui: &MainWindow,
    discover: &CatalogWithFilters<MetaItemPreview>,
    _ui_weak: &slint::Weak<MainWindow>,
    runtime: &Arc<Runtime<DesktopEnv, AppModel>>,
    navigation: &NavigationController,
) {
    let pagination_identity = discover
        .selectable
        .next_page
        .as_ref()
        .and_then(|next_page| {
            PaginationIdentity::new(
                PaginationScope::Discover,
                discover.selected.as_ref().map(|selected| &selected.request),
                &next_page.request,
            )
        });
    pagination_gate().observe(PaginationScope::Discover, pagination_identity);
    ui.set_discover_has_next_page(pagination_identity.is_some());

    let (is_loading, error_message) = discover_loading_and_error(discover);
    ui.set_discover_loading(is_loading);
    ui.set_discover_error(error_message.clone().into());

    // Calculate items count first to compute indices
    let estimated_count = {
        let _span = tracing::info_span!("compute_discover_metrics").entered();
        discover
            .catalog
            .iter()
            .filter_map(|page| {
                if let Some(Loadable::Ready(items)) = &page.content {
                    Some(items.len())
                } else {
                    None
                }
            })
            .sum::<usize>()
    };

    let mut raw_items = Vec::with_capacity(estimated_count);
    for page in &discover.catalog {
        if let Some(Loadable::Ready(items)) = &page.content {
            for item in items {
                raw_items.push(item);
            }
        }
    }

    let metrics = crate::models::media_grid_metrics(ui);
    // The official Discover route reserves a fixed 29rem metadata preview on
    // desktop. Account for that drawer when chunking the virtualized grid.
    let columns = metrics.columns.saturating_sub(2).max(4);

    // Compute active filters
    let active_type_raw = discover
        .selected
        .as_ref()
        .map(|s| s.request.path.r#type.clone())
        .unwrap_or_else(|| "movie".to_string());
    let active_type = {
        let mut value = active_type_raw.clone();
        if let Some(first) = value.get_mut(0..1) {
            first.make_ascii_uppercase();
        }
        value
    };

    let mut active_genre = String::new();
    if let Some(genre_extra) = discover.selectable.extra.iter().find(|e| e.name == "genre") {
        for opt in &genre_extra.options {
            if opt.selected
                && let Some(val) = &opt.value
            {
                active_genre = val.clone();
            }
        }
    }

    let (selected_addon_installed, selected_addon_name, installed_addons) = runtime
        .model()
        .ok()
        .map(|model| {
            let selected_base = discover
                .selected
                .as_ref()
                .map(|selected| &selected.request.base);
            let installed = selected_base.is_none_or(|base| {
                model
                    .ctx
                    .profile
                    .addons
                    .iter()
                    .any(|addon| &addon.transport_url == base)
            });
            let name = selected_base
                .and_then(|base| {
                    model
                        .remote_addons
                        .catalog
                        .iter()
                        .filter_map(|page| page.content.as_ref().and_then(Loadable::ready))
                        .flatten()
                        .find(|addon| &addon.transport_url == base)
                        .map(|addon| addon.manifest.name.clone())
                })
                .unwrap_or_default();
            let addons = model.ctx.profile.addons.clone();
            (installed, name, addons)
        })
        .unwrap_or((true, String::new(), Vec::new()));

    let catalog_labels = format_catalog_labels(&discover.selectable.catalogs, &installed_addons);
    let active_catalog = discover
        .selectable
        .catalogs
        .iter()
        .position(|catalog| catalog.selected)
        .and_then(|index| catalog_labels.get(index).cloned())
        .unwrap_or_default();

    let mut fingerprint = Fingerprint::new();
    fingerprint.usize(columns);
    fingerprint.bool(is_loading);
    fingerprint.str(&error_message);
    fingerprint.str(&active_type);
    fingerprint.str(&active_catalog);
    fingerprint.str(&active_genre);
    fingerprint.bool(selected_addon_installed);
    fingerprint.str(&selected_addon_name);
    for selectable_type in &discover.selectable.types {
        fingerprint.str(&selectable_type.r#type);
        fingerprint.bool(selectable_type.selected);
    }
    for (index, catalog) in discover.selectable.catalogs.iter().enumerate() {
        fingerprint.str(&catalog.catalog);
        fingerprint.str(catalog.request.base.as_str());
        fingerprint.str(&catalog.request.path.id);
        fingerprint.str(&catalog.request.path.r#type);
        fingerprint.bool(catalog.selected);
        if let Some(label) = catalog_labels.get(index) {
            fingerprint.str(label);
        }
    }
    for extra in &discover.selectable.extra {
        fingerprint.str(&extra.name);
        fingerprint.bool(extra.is_required);
        for option in &extra.options {
            fingerprint.optional_str(option.value.as_deref());
            fingerprint.bool(option.selected);
        }
    }
    for item in &raw_items {
        fingerprint.str(&item.id);
        fingerprint.str(&item.r#type);
        fingerprint.str(&item.name);
        fingerprint.optional_str(item.poster.as_ref().map(url::Url::as_str));
        fingerprint.optional_str(item.release_info.as_deref());
        fingerprint.optional_str(item.behavior_hints.default_video_id.as_deref());
    }
    let needs_rows = !raw_items.is_empty() && ui.get_discover_rows().row_count() == 0;
    if !sync_fingerprint_changed(&LAST_SYNC_STATE, fingerprint.finish()) && !needs_rows {
        return;
    }
    tracing::info!(
        active_type = %active_type,
        active_catalog = %active_catalog,
        active_genre = %active_genre,
        loading = is_loading,
        items = raw_items.len(),
        has_error = !error_message.is_empty(),
        "discover synced"
    );

    // 1. Sync Selectable Types
    let types: Vec<slint::SharedString> = discover
        .selectable
        .types
        .iter()
        .map(|t| {
            let mut value = t.r#type.clone();
            if let Some(first) = value.get_mut(0..1) {
                first.make_ascii_uppercase();
            }
            slint::SharedString::from(value)
        })
        .collect();
    let types_model = slint::VecModel::from(types);
    ui.set_discover_types(slint::ModelRc::new(types_model));
    ui.set_discover_active_type(active_type.into());

    // 2. Sync Selectable Catalogs
    let catalogs: Vec<slint::SharedString> = catalog_labels
        .iter()
        .map(|label| slint::SharedString::from(label.as_str()))
        .collect();
    let catalogs_model = slint::VecModel::from(catalogs);
    ui.set_discover_catalogs(slint::ModelRc::new(catalogs_model));
    ui.set_discover_active_catalog(active_catalog.into());

    // 3. Sync Selectable Genres (extra filter named "genre")
    let mut genres = vec![slint::SharedString::from("Genre")];
    if let Some(genre_extra) = discover.selectable.extra.iter().find(|e| e.name == "genre") {
        for opt in &genre_extra.options {
            if let Some(val) = &opt.value {
                genres.push(slint::SharedString::from(val));
            }
        }
    }
    let genres_model = slint::VecModel::from(genres);
    ui.set_discover_genres(slint::ModelRc::new(genres_model));
    ui.set_discover_active_genre(active_genre.into());

    let extra_options = discover
        .selectable
        .extra
        .iter()
        .filter(|extra| extra.name != "search" && extra.name != "genre")
        .flat_map(|extra| {
            let label = prettify_extra_name(&extra.name);
            extra
                .options
                .iter()
                .map(move |option| DiscoverFilterOption {
                    extra_name: extra.name.as_str().into(),
                    extra_label: label.as_str().into(),
                    value: option.value.as_deref().unwrap_or_default().into(),
                    label: option.value.as_deref().unwrap_or("All").into(),
                    selected: option.selected,
                })
        })
        .collect::<Vec<_>>();
    ui.set_discover_extra_options(slint::ModelRc::new(slint::VecModel::from(extra_options)));
    ui.set_discover_selected_addon_installed(selected_addon_installed);
    ui.set_discover_selected_addon_name(selected_addon_name.into());

    let visible_items = {
        let _span = tracing::info_span!("map_visible_items").entered();
        let mut visible_items = Vec::with_capacity(raw_items.len());
        for item in &raw_items {
            visible_items.push(catalog_media_card(item));
        }
        visible_items
    };

    ui.set_discover_column_count(columns as i32);

    let rows_model = {
        let _span = tracing::info_span!("chunk_discover_rows").entered();
        let chunked = crate::models::chunk_vector_owned(visible_items, columns);
        let mut slint_rows = Vec::with_capacity(chunked.len());
        for row_items in chunked {
            let row_model = slint::VecModel::from(row_items);
            slint_rows.push(DiscoverRow {
                cols: slint::ModelRc::new(row_model),
            });
        }
        slint::VecModel::from(slint_rows)
    };

    ui.set_discover_rows(slint::ModelRc::new(rows_model));

    // Auto-select the first item for preview on catalog load if no item is selected yet (matching web behavior)
    if navigation.snapshot().discover_preview_id.is_none()
        && let Some(first_item) = raw_items.first()
    {
        let media_id = first_item.id.clone();
        let media_type = first_item.r#type.clone();
        let video_id = first_item.behavior_hints.default_video_id.clone();
        let transition = navigation.dispatch(NavigationIntent::SelectDiscoverPreview {
            media_id: media_id.clone(),
        });
        if transition.changed {
            load_meta_details_for_video(runtime, media_id, Some(media_type), video_id);
        }
    }
}

fn prettify_extra_name(name: &str) -> String {
    let mut label = name.replace(['_', '-'], " ");
    if let Some(first) = label.get_mut(0..1) {
        first.make_ascii_uppercase();
    }
    label
}

#[cfg(test)]
mod tests {
    use super::*;
    use stremio_core::{
        models::{
            catalog_with_filters::{Selectable, SelectableExtra},
            common::ResourceLoadable,
        },
        types::addon::{ResourcePath, ResourceRequest},
    };

    fn resource_request(base: &str, r_type: &str, id: &str) -> ResourceRequest {
        ResourceRequest {
            base: url::Url::parse(base).expect("valid base URL"),
            path: ResourcePath {
                resource: "catalog".to_owned(),
                r#type: r_type.to_owned(),
                id: id.to_owned(),
                extra: Vec::new(),
            },
        }
    }

    fn selectable_type(r_type: &str) -> SelectableType {
        SelectableType {
            r#type: r_type.to_owned(),
            selected: false,
            request: resource_request("https://example.com/manifest.json", r_type, "popular"),
        }
    }

    fn selectable_catalog(name: &str, base: &str, id: &str) -> SelectableCatalog {
        SelectableCatalog {
            catalog: name.to_owned(),
            selected: false,
            request: resource_request(base, "sport", id),
        }
    }

    fn descriptor(id: &str, name: &str, base: &str) -> Descriptor {
        serde_json::from_value(serde_json::json!({
            "manifest": {
                "id": id,
                "version": "1.0.0",
                "name": name,
                "types": ["sport"],
                "resources": ["catalog"]
            },
            "transportUrl": base
        }))
        .expect("valid addon descriptor")
    }

    fn meta_item(id: &str) -> MetaItemPreview {
        serde_json::from_value(serde_json::json!({
            "id": id,
            "type": "movie",
            "name": id
        }))
        .expect("valid meta preview")
    }

    fn catalog_page(
        content: Option<Loadable<Vec<MetaItemPreview>, ResourceError>>,
    ) -> ResourceLoadable<Vec<MetaItemPreview>> {
        ResourceLoadable {
            request: resource_request("https://example.com/manifest.json", "movie", "popular"),
            content,
        }
    }

    fn discover_model(
        selected: Option<CatalogSelected>,
        catalog: Vec<ResourceLoadable<Vec<MetaItemPreview>>>,
        types: Vec<SelectableType>,
    ) -> CatalogWithFilters<MetaItemPreview> {
        CatalogWithFilters {
            selected,
            selectable: Selectable {
                types,
                catalogs: Vec::new(),
                extra: Vec::<SelectableExtra>::new(),
                next_page: None,
            },
            catalog,
        }
    }

    #[test]
    fn resolve_selectable_type_matches_core_types_and_aliases() {
        let types = vec![
            selectable_type("movie"),
            selectable_type("series"),
            selectable_type("tv"),
            selectable_type("sport"),
            selectable_type("channel"),
            selectable_type("anime"),
            selectable_type("other"),
        ];
        let resolved = |input: &str| {
            resolve_selectable_type(&types, input).map(|selectable| selectable.r#type.as_str())
        };

        assert_eq!(resolved("Movie"), Some("movie"));
        assert_eq!(resolved("  movie  "), Some("movie"));
        assert_eq!(resolved("Movies"), Some("movie"));
        assert_eq!(resolved("Series"), Some("series"));
        assert_eq!(resolved("Sport"), Some("sport"));
        assert_eq!(resolved("TV"), Some("tv"));
        assert_eq!(resolved("TV channel"), Some("tv"));
        assert_eq!(resolved("TV Channel"), Some("tv"));
        assert_eq!(resolved("Channel"), Some("channel"));
        assert_eq!(resolved("Anime"), Some("anime"));
        assert_eq!(resolved("Others"), Some("other"));
        assert_eq!(resolved("Not A Real Type"), None);
        assert_eq!(resolved(""), None);
    }

    #[test]
    fn format_catalog_labels_disambiguates_duplicate_names() {
        let one = descriptor(
            "com.example.one",
            "Sports One",
            "https://one.example/manifest.json",
        );
        let two = descriptor(
            "com.example.two",
            "Sports Two",
            "https://two.example/manifest.json",
        );
        let addons = vec![one.clone(), two.clone()];

        let unique = format_catalog_labels(
            &[
                selectable_catalog("Popular", "https://one.example/manifest.json", "popular"),
                selectable_catalog("Featured", "https://two.example/manifest.json", "featured"),
            ],
            &addons,
        );
        assert_eq!(unique, vec!["Popular", "Featured"]);

        let duplicates = format_catalog_labels(
            &[
                selectable_catalog("Live Now", "https://one.example/manifest.json", "live-one"),
                selectable_catalog("Live Channels", "https://one.example/manifest.json", "channels"),
                selectable_catalog("Live Now", "https://two.example/manifest.json", "live-two"),
            ],
            &addons,
        );
        assert_eq!(
            duplicates,
            vec![
                "Live Now · Sports One",
                "Live Channels",
                "Live Now · Sports Two"
            ]
        );

        // Two different addons sharing even the same display name still get
        // distinct, selectable labels.
        let same_name = vec![
            descriptor(
                "com.example.one",
                "Sports",
                "https://one.example/manifest.json",
            ),
            descriptor(
                "com.example.two",
                "Sports",
                "https://two.example/manifest.json",
            ),
        ];
        let identical = format_catalog_labels(
            &[
                selectable_catalog("Live Now", "https://one.example/manifest.json", "live-one"),
                selectable_catalog("Live Now", "https://two.example/manifest.json", "live-two"),
            ],
            &same_name,
        );
        assert_eq!(
            identical,
            vec!["Live Now · Sports #1", "Live Now · Sports #2"]
        );
    }

    #[test]
    fn discover_loading_and_error_covers_all_states() {
        let types = vec![selectable_type("movie")];
        let selected = CatalogSelected {
            request: resource_request("https://example.com/manifest.json", "movie", "popular"),
        };

        let (loading, error) =
            discover_loading_and_error(&CatalogWithFilters::<MetaItemPreview>::default());
        assert!(!loading);
        assert_eq!(error, "");

        let loading_model = discover_model(
            Some(selected.clone()),
            vec![catalog_page(Some(Loadable::Loading))],
            types.clone(),
        );
        assert_eq!(discover_loading_and_error(&loading_model), (true, String::new()));

        let pending_model = discover_model(
            Some(selected.clone()),
            vec![catalog_page(None)],
            types.clone(),
        );
        assert_eq!(discover_loading_and_error(&pending_model), (true, String::new()));

        let no_selection_model = discover_model(None, Vec::new(), types.clone());
        assert_eq!(
            discover_loading_and_error(&no_selection_model),
            (true, String::new())
        );

        let error_model = discover_model(
            Some(selected.clone()),
            vec![catalog_page(Some(Loadable::Err(
                ResourceError::UnexpectedResponse("boom".to_owned()),
            )))],
            types.clone(),
        );
        assert_eq!(
            discover_loading_and_error(&error_model),
            (
                false,
                "UnexpectedResponse: boom".to_owned()
            )
        );

        let empty_content_model = discover_model(
            Some(selected.clone()),
            vec![catalog_page(Some(Loadable::Err(
                ResourceError::EmptyContent,
            )))],
            types.clone(),
        );
        assert_eq!(
            discover_loading_and_error(&empty_content_model),
            (false, String::new())
        );

        let ready_empty_model = discover_model(
            Some(selected.clone()),
            vec![catalog_page(Some(Loadable::Ready(Vec::new())))],
            types.clone(),
        );
        assert_eq!(
            discover_loading_and_error(&ready_empty_model),
            (false, String::new())
        );

        let ready_model = discover_model(
            Some(selected),
            vec![catalog_page(Some(Loadable::Ready(vec![meta_item("tt1")])))],
            types,
        );
        assert_eq!(discover_loading_and_error(&ready_model), (false, String::new()));
    }
}
