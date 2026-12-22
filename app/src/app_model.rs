use std::{
    ops::{Deref, DerefMut},
    sync::{Mutex, OnceLock},
};

use stremio_core::{
    Model,
    models::{
        addon_details::AddonDetails,
        calendar::Calendar,
        catalog_with_filters::CatalogWithFilters,
        catalogs_with_extra::CatalogsWithExtra,
        continue_watching_preview::ContinueWatchingPreview,
        ctx::Ctx,
        data_export::DataExport,
        installed_addons_with_filters::InstalledAddonsWithFilters,
        library_with_filters::{ContinueWatchingFilter, LibraryWithFilters, NotRemovedFilter},
        link::Link,
        local_search::LocalSearch,
        meta_details::MetaDetails,
        player::Player,
        streaming_server::StreamingServer,
    },
    runtime::{
        Effect,
        msg::{Action, ActionCtx, Internal, Msg},
    },
    types::{
        addon::Descriptor,
        api::LinkAuthKey,
        library::LibraryBucket,
        resource::MetaItemPreview,
    },
};

use core_env::DesktopEnv;

static PENDING_LIBRARY_IMPORT: OnceLock<Mutex<Option<LibraryBucket>>> = OnceLock::new();

/// Queue a locally discovered `LibraryBucket` (e.g., from 1-click Stremio import)
/// to be atomically merged into `ctx.library` on the next `SyncLibraryWithAPI` dispatch.
pub fn queue_pending_library_import(bucket: LibraryBucket) {
    let slot = PENDING_LIBRARY_IMPORT.get_or_init(|| Mutex::new(None));
    let mut guard = slot
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    match guard.as_mut() {
        Some(existing) => existing.merge_bucket(bucket),
        None => *guard = Some(bucket),
    }
}

fn take_pending_library_import() -> Option<LibraryBucket> {
    PENDING_LIBRARY_IMPORT
        .get_or_init(|| Mutex::new(None))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .take()
}

#[derive(Model, Clone)]
#[model(DesktopEnv)]
pub struct InnerAppModel {
    pub ctx: Ctx,
    pub auth_link: Link<LinkAuthKey>,
    pub data_export: DataExport,
    pub continue_watching_preview: ContinueWatchingPreview,
    pub board: CatalogsWithExtra,
    pub discover: CatalogWithFilters<MetaItemPreview>,
    pub library: LibraryWithFilters<NotRemovedFilter>,
    pub continue_watching: LibraryWithFilters<ContinueWatchingFilter>,
    pub search: CatalogsWithExtra,
    pub local_search: LocalSearch,
    pub calendar: Calendar,
    pub meta_details: MetaDetails,
    pub player: Player,
    pub remote_addons: CatalogWithFilters<Descriptor>,
    pub installed_addons: InstalledAddonsWithFilters,
    pub addon_details: AddonDetails,
    pub streaming_server: StreamingServer,
}

pub type AppModelField = InnerAppModelField;

#[derive(Clone)]
pub struct AppModel {
    inner: InnerAppModel,
}

impl AppModel {
    pub fn from_inner(inner: InnerAppModel) -> Self {
        Self { inner }
    }
}

impl Deref for AppModel {
    type Target = InnerAppModel;

    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

impl DerefMut for AppModel {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.inner
    }
}

impl stremio_core::runtime::Model<DesktopEnv> for AppModel {
    type Field = AppModelField;

    fn update(&mut self, msg: &Msg) -> (Vec<Effect>, Vec<Self::Field>) {
        if matches!(msg, Msg::Action(Action::Ctx(ActionCtx::SyncLibraryWithAPI)))
            && let Some(mut imported) = take_pending_library_import()
        {
            imported.uid = self.inner.ctx.profile.uid();
            self.inner.ctx.library.merge_bucket(imported);
            let effects = vec![
                Effect::Msg(Box::new(Msg::Internal(Internal::LibraryChanged(false)))),
                Effect::Msg(Box::new(Msg::Internal(Internal::LibraryChanged(true)))),
            ];
            return (effects, vec![AppModelField::Ctx]);
        }
        self.inner.update(msg)
    }

    fn update_field(&mut self, msg: &Msg, field: &Self::Field) -> (Vec<Effect>, Vec<Self::Field>) {
        self.inner.update_field(msg, field)
    }
}

pub fn format_rate(bytes_per_second: f64) -> String {
    const KIB: f64 = 1_024.0;
    const MIB: f64 = KIB * 1_024.0;
    if bytes_per_second >= MIB {
        format!("{:.1} MiB/s", bytes_per_second / MIB)
    } else {
        format!("{:.0} KiB/s", bytes_per_second.max(0.0) / KIB)
    }
}
