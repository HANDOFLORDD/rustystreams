// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// cSpell: ignore fboid
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::time::Duration;
use std::num::NonZeroU32;
use std::{sync::Arc};

use glutin::{
    config::GetGlConfig,
    context::{ContextApi, ContextAttributesBuilder},
    display::GetGlDisplay,
    prelude::*,
    surface::{SurfaceAttributesBuilder, WindowSurface},
};
use i_slint_core::api::{GraphicsAPI, PhysicalSize as PhysicalWindowSize, Window};
use i_slint_core::graphics::{
    BorrowedOpenGLTexture, BorrowedOpenGLTextureOrigin, RequestedGraphicsAPI,
    RequestedOpenGLVersion,
};
use i_slint_core::partial_renderer::DirtyRegion;
use i_slint_core::platform::PlatformError;
use i_slint_core::renderer::DrawOutcome;

use crate::SkiaSharedContext;

/// Wraps a [`glutin::context::PossiblyCurrentContext`] and makes it not-current on drop,
/// so that no stale thread-local state remains after the context is destroyed.
struct GlutinContext(Option<glutin::context::PossiblyCurrentContext>);

impl GlutinContext {
    fn new(context: glutin::context::PossiblyCurrentContext) -> Self {
        Self(Some(context))
    }
}

impl std::ops::Deref for GlutinContext {
    type Target = glutin::context::PossiblyCurrentContext;
    fn deref(&self) -> &Self::Target {
        self.0.as_ref().unwrap()
    }
}

impl Drop for GlutinContext {
    fn drop(&mut self) {
        if let Some(context) = self.0.take()
            && let Err(e) = context.make_not_current()
        {
            i_slint_core::debug_log!(
                "Skia OpenGL Renderer: Failed to make context not current: {e}"
            );
        }
    }
}

/// Cap for Skia's GPU resource cache (textures, buffers, atlases). Without a
/// limit Skia keeps every rendered poster/backdrop tile alive for the lifetime
/// of the window. Setting the cap below a single 2560x1440 RGBA8 surface
/// (14.75 MiB) caused Skia to purge and recreate transient layers on every
/// video frame (24-60 Hz), inflating NVIDIA's WGL/WDDM deferred reuse pool.
/// 48 MiB holds 2-3 fullscreen layers cleanly without per-frame texture churn,
/// while [`purge_gpu_caches`] still frees everything immediately on minimize,
/// player open, and player close.
const GPU_RESOURCE_CACHE_LIMIT_BYTES: usize = 48 * 1024 * 1024;

/// Resources unused for this long are returned to the driver on the next
/// rendered frame (e.g. posters scrolled out of view).
const GPU_CACHE_IDLE_CLEANUP: Duration = Duration::from_secs(5);

/// Identity of a borrowed OpenGL texture as seen by Skia. Slint's video
/// surface alternates between two GL textures for the lifetime of a playback,
/// so this key usually matches from one frame to the next even though a new
/// `slint::Image` is published for every decoded frame.
#[derive(Clone, Copy, Debug, PartialEq)]
struct BorrowedTextureKey {
    texture_id: NonZeroU32,
    width: i32,
    height: i32,
    origin: BorrowedOpenGLTextureOrigin,
}

fn borrowed_texture_key(
    texture_id: NonZeroU32,
    width: u32,
    height: u32,
    origin: BorrowedOpenGLTextureOrigin,
) -> Option<BorrowedTextureKey> {
    let width = i32::try_from(width).ok().filter(|width| *width > 0)?;
    let height = i32::try_from(height).ok().filter(|height| *height > 0)?;
    Some(BorrowedTextureKey {
        texture_id,
        width,
        height,
        origin,
    })
}

/// Cached `SkImage` borrowing an imported OpenGL texture.
///
/// Without this cache every decoded video frame re-created a
/// `GrBackendTexture` and an `SkImage` for the same underlying GL texture
/// object, churning Skia's resource cache and GL wrappers 24-60 times per
/// second. Skipping the re-wrap is safe because the `SkImage` only borrows the
/// GL texture storage: libmpv updates the texture contents in place, and the
/// wrapper becomes stale as soon as the texture id, size or origin changes.
struct ImportedOpenGlTexture {
    key: BorrowedTextureKey,
    image: skia_safe::Image,
}

/// Two-entry MRU cache for borrowed textures.
///
/// libmpv renders into a *pair* of alternating FBO textures, so frame N uses
/// texture A and frame N+1 uses texture B before returning to A. A single-entry
/// cache would miss on every frame; keeping the two most recently used
/// wrappers makes every frame a cache hit while staying bounded to two
/// `SkImage` wrapper objects (no pixel storage is duplicated: both images
/// merely borrow the application's GL textures).
struct ImportedTextureCache {
    entries: [Option<ImportedOpenGlTexture>; 2],
}

impl ImportedTextureCache {
    fn new() -> Self {
        Self {
            entries: [None, None],
        }
    }

    fn get(&mut self, key: BorrowedTextureKey) -> Option<skia_safe::Image> {
        if self.entries[0]
            .as_ref()
            .is_some_and(|entry| entry.key == key)
        {
            return self.entries[0].as_ref().map(|entry| entry.image.clone());
        }
        if self.entries[1]
            .as_ref()
            .is_some_and(|entry| entry.key == key)
        {
            self.entries.swap(0, 1);
            return self.entries[0].as_ref().map(|entry| entry.image.clone());
        }
        None
    }

    fn clear_texture(&mut self, texture_id: NonZeroU32) {
        for slot in &mut self.entries {
            if slot
                .as_ref()
                .is_some_and(|entry| entry.key.texture_id == texture_id)
            {
                *slot = None;
            }
        }
    }

    fn insert(&mut self, key: BorrowedTextureKey, image: skia_safe::Image) {
        self.clear_texture(key.texture_id);
        self.entries[1] = self.entries[0].take();
        self.entries[0] = Some(ImportedOpenGlTexture { key, image });
    }

    fn clear(&mut self) {
        self.entries = [None, None];
    }
}

/// Registered per-surface handle used by [`purge_gpu_caches`] to release
/// Skia's GPU resources on minimize, hide and player close without waiting
/// for another frame to be rendered.
struct GpuCacheHandle {
    gr_context: Rc<RefCell<skia_safe::gpu::DirectContext>>,
    glutin_context: Rc<GlutinContext>,
    glutin_surface: Rc<glutin::surface::Surface<glutin::surface::WindowSurface>>,
    imported_texture: Rc<RefCell<ImportedTextureCache>>,
}

thread_local! {
    static GPU_CACHE_HANDLES: RefCell<Vec<Weak<GpuCacheHandle>>> = const { RefCell::new(Vec::new()) };
}

/// Releases Skia's cached GPU resources (textures, buffers, atlases) on the
/// calling (UI) thread. Safe to call from window event hooks and Slint
/// callbacks; it is a no-op if a context is currently being rendered.
///
/// This is the unified entry point: it purges both OpenGL surfaces and (on
/// Windows) Direct3D 12 surfaces.
pub fn purge_gpu_caches() {
    crate::purge_gpu_caches();
}

/// OpenGL-only half of [`crate::purge_gpu_caches`].
pub(crate) fn purge_opengl_gpu_caches() {
    GPU_CACHE_HANDLES.with(|handles| {
        let mut handles = handles.borrow_mut();
        handles.retain(|weak| {
            let Some(handle) = weak.upgrade() else {
                return false;
            };
            if !handle.glutin_context.is_current()
                && handle
                    .glutin_context
                    .make_current(&handle.glutin_surface)
                    .is_err()
            {
                return true;
            }
            if let Ok(mut gr_context) = handle.gr_context.try_borrow_mut() {
                // Drop the cached SkImage wrapping the application's borrowed
                // GL texture before purging Skia's resources, so the driver
                // texture is no longer referenced by any Skia wrapper when the
                // application deletes or resizes its render targets.
                handle.imported_texture.borrow_mut().clear();
                gr_context.free_gpu_resources();
                gr_context.perform_deferred_cleanup(
                    Duration::from_secs(0),
                    skia_safe::gpu::PurgeResourceOptions::AllResources,
                );
            }
            true
        });
    });
}

/// This surface type renders into the given window with OpenGL, using glutin and glow libraries.
pub struct OpenGLSurface {
    fb_info: skia_safe::gpu::gl::FramebufferInfo,
    surface: RefCell<skia_safe::Surface>,
    gr_context: Rc<RefCell<skia_safe::gpu::DirectContext>>,
    glutin_context: Rc<GlutinContext>,
    glutin_surface: Rc<glutin::surface::Surface<glutin::surface::WindowSurface>>,
    imported_texture: Rc<RefCell<ImportedTextureCache>>,
    _cache_handle: Rc<GpuCacheHandle>,
    minimized_cleared: Cell<bool>,
}

impl super::Surface for OpenGLSurface {
    fn new(
        _shared_context: &SkiaSharedContext,
        window_handle: Arc<dyn raw_window_handle::HasWindowHandle + Send + Sync>,
        display_handle: Arc<dyn raw_window_handle::HasDisplayHandle + Send + Sync>,
        size: PhysicalWindowSize,
        requested_graphics_api: Option<RequestedGraphicsAPI>,
    ) -> Result<Self, PlatformError> {
        Self::new_with_config(
            window_handle,
            display_handle,
            size,
            requested_graphics_api
                .as_ref()
                .map(TryInto::try_into)
                .transpose()?,
            glutin::config::ConfigTemplateBuilder::new(),
            None,
        )
    }

    fn name(&self) -> &'static str {
        "opengl"
    }

    fn with_graphics_api(&self, callback: &mut dyn FnMut(GraphicsAPI<'_>)) {
        let api = GraphicsAPI::NativeOpenGL {
            get_proc_address: &|name| {
                self.glutin_context.display().get_proc_address(name) as *const _
            },
        };
        callback(api)
    }

    fn with_active_surface(&self, callback: &mut dyn FnMut()) -> Result<(), PlatformError> {
        self.ensure_context_current()?;
        callback();
        Ok(())
    }

    fn render(
        &self,
        window: &Window,
        size: PhysicalWindowSize,
        callback: &dyn Fn(
            &skia_safe::Canvas,
            Option<&mut skia_safe::gpu::DirectContext>,
            u8,
        ) -> Option<DirtyRegion>,
        pre_present_callback: &RefCell<Option<Box<dyn FnMut()>>>,
    ) -> Result<DrawOutcome, PlatformError> {
        self.ensure_context_current()?;

        let current_context = &self.glutin_context;

        if window.is_minimized() {
            // A minimized window is not visible; release Skia's GPU resources
            // once and skip all rendering until it is restored.
            if !self.minimized_cleared.replace(true) {
                let mut gr_context = self.gr_context.borrow_mut();
                self.imported_texture.borrow_mut().clear();
                gr_context.free_gpu_resources();
                gr_context.perform_deferred_cleanup(
                    Duration::from_secs(0),
                    skia_safe::gpu::PurgeResourceOptions::AllResources,
                );
            }
            return Ok(DrawOutcome::Success);
        }
        self.minimized_cleared.set(false);

        let gr_context = &mut self.gr_context.borrow_mut();

        let mut surface = self.surface.borrow_mut();

        let width = size.width.try_into().ok();
        let height = size.height.try_into().ok();

        if let Some((width, height)) = width.zip(height)
            && (width != surface.width() || height != surface.height())
        {
            // The application may recreate its borrowed video textures for
            // the new size; never keep a SkImage wrapper for the old ones.
            self.imported_texture.borrow_mut().clear();
            *surface = Self::create_internal_surface(
                self.fb_info,
                current_context,
                gr_context,
                width,
                height,
            )?;
        }

        let skia_canvas = surface.canvas();

        skia_canvas.save();
        callback(
            skia_canvas,
            Some(gr_context),
            u8::try_from(self.glutin_surface.buffer_age()).unwrap_or_default(),
        );
        skia_canvas.restore();

        // The rendering notifier may run libmpv on this shared context between
        // Skia draw calls. Even though playback-mpv restores the driver state,
        // invalidate Skia's cached texture-unit bindings once per frame so the
        // next Skia draw re-binds its own textures/samplers defensively.
        gr_context.reset_gl_texture_bindings();

        if let Some(pre_present_callback) = pre_present_callback.borrow_mut().as_mut() {
            pre_present_callback();
        }

        let swap_result: Result<DrawOutcome, PlatformError> = self
            .glutin_surface
            .swap_buffers(current_context)
            .map(|_| DrawOutcome::Success)
            .map_err(|glutin_error| {
                format!("Skia OpenGL Renderer: Error swapping buffers: {glutin_error}").into()
            });
        if swap_result.is_ok() {
            gr_context.perform_deferred_cleanup(GPU_CACHE_IDLE_CLEANUP, None);
        }
        swap_result
    }

    fn resize_event(&self, size: PhysicalWindowSize) -> Result<(), PlatformError> {
        self.ensure_context_current()?;

        if let Some((width, height)) = size.width.try_into().ok().zip(size.height.try_into().ok()) {
            self.glutin_surface
                .resize(&self.glutin_context, width, height);
        }

        Ok(())
    }

    fn bits_per_pixel(&self) -> Result<u8, PlatformError> {
        let config = self.glutin_context.config();
        let rgb_bits = match config.color_buffer_type() {
            Some(glutin::config::ColorBufferType::Rgb {
                r_size,
                g_size,
                b_size,
            }) => r_size + g_size + b_size,
            other => {
                return Err(format!(
                    "Skia OpenGL Renderer: unsupported color buffer {other:?} encountered"
                )
                .into());
            }
        };
        Ok(rgb_bits + config.alpha_size())
    }

    fn import_opengl_texture(
        &self,
        canvas: &skia_safe::Canvas,
        BorrowedOpenGLTexture {
            texture_id,
            size,
            origin,
            ..
        }: &BorrowedOpenGLTexture,
    ) -> Option<skia_safe::Image> {
        let Some(key) = borrowed_texture_key(*texture_id, size.width, size.height, *origin) else {
            // Invalid or zero-sized texture: drop any stale wrapper.
            self.imported_texture.borrow_mut().clear();
            return None;
        };
        if let Some(image) = self.imported_texture.borrow_mut().get(key) {
            return Some(image);
        }

        // Release any stale wrapper for this GL texture name (same id but a new
        // size or origin) before wrapping it again so Skia never keeps two
        // GrTextures pointing at the same texture object.
        self.imported_texture
            .borrow_mut()
            .clear_texture(*texture_id);

        let mut recording_context = canvas.recording_context()?;
        let image = unsafe {
            let mut texture_info = skia_safe::gpu::gl::TextureInfo::from_target_and_id(
                glow::TEXTURE_2D,
                texture_id.get(),
            );
            texture_info.format = glow::RGBA8;
            let backend_texture = skia_safe::gpu::backend_textures::make_gl(
                (key.width, key.height),
                skia_safe::gpu::Mipmapped::No,
                texture_info,
                "Borrowed GL texture",
            );
            skia_safe::image::Image::from_texture(
                &mut recording_context,
                &backend_texture,
                match key.origin {
                    BorrowedOpenGLTextureOrigin::TopLeft => skia_safe::gpu::SurfaceOrigin::TopLeft,
                    BorrowedOpenGLTextureOrigin::BottomLeft => {
                        skia_safe::gpu::SurfaceOrigin::BottomLeft
                    }
                    _ => unimplemented!(
                        "internal error: missing implementation for BorrowedOpenGLTextureOrigin"
                    ),
                },
                skia_safe::ColorType::RGBA8888,
                // libmpv renders opaque video into the FBO and the texture is
                // created with GL_TEXTURE_SWIZZLE_A = GL_ONE. Declaring the
                // image opaque lets Skia skip unpremul conversion and take its
                // opaque draw fast path.
                skia_safe::AlphaType::Opaque,
                None,
            )
        }?;
        self.imported_texture
            .borrow_mut()
            .insert(key, image.clone());
        Some(image)
    }
}

impl OpenGLSurface {
    pub fn new_with_config(
        window_handle: Arc<dyn raw_window_handle::HasWindowHandle>,
        display_handle: Arc<dyn raw_window_handle::HasDisplayHandle>,
        size: PhysicalWindowSize,
        requested_opengl_version: Option<RequestedOpenGLVersion>,
        config_builder: glutin::config::ConfigTemplateBuilder,
        config_filter: Option<&dyn Fn(&glutin::config::Config) -> bool>,
    ) -> Result<Self, PlatformError> {
        let width: std::num::NonZeroU32 = size.width.try_into().map_err(|_| {
            format!(
                "Attempting to create window surface with an invalid width: {}",
                size.width
            )
        })?;
        let height: std::num::NonZeroU32 = size.height.try_into().map_err(|_| {
            format!(
                "Attempting to create window surface with an invalid height: {}",
                size.height
            )
        })?;

        let window_handle = window_handle
            .window_handle()
            .map_err(|e| format!("error obtaining window handle for skia opengl renderer: {e}"))?;
        let display_handle = display_handle
            .display_handle()
            .map_err(|e| format!("error obtaining display handle for skia opengl renderer: {e}"))?;

        let (current_glutin_context, glutin_surface) = Self::init_glutin(
            window_handle,
            display_handle,
            width,
            height,
            requested_opengl_version,
            config_builder,
            config_filter,
        )?;

        glutin_surface.resize(&current_glutin_context, width, height);

        let fb_info = {
            use glow::HasContext;

            let gl = unsafe {
                glow::Context::from_loader_function_cstr(|name| {
                    current_glutin_context.display().get_proc_address(name) as *const _
                })
            };
            let fboid = unsafe { gl.get_parameter_i32(glow::FRAMEBUFFER_BINDING) };

            skia_safe::gpu::gl::FramebufferInfo {
                fboid: fboid.try_into().map_err(|_| {
                    "Skia Renderer: Internal error, framebuffer binding returned signed id"
                        .to_string()
                })?,
                format: skia_safe::gpu::gl::Format::RGBA8.into(),
                ..Default::default()
            }
        };

        let gl_interface = skia_safe::gpu::gl::Interface::new_load_with_cstr(|name| {
            current_glutin_context.display().get_proc_address(name) as *const _
        })
        .ok_or_else(|| {
            "Skia Renderer: Internal Error: Could not create OpenGL Interface".to_string()
        })?;

        let mut gr_context =
            skia_safe::gpu::direct_contexts::make_gl(gl_interface, None).ok_or_else(|| {
                "Skia Renderer: Internal Error: Could not create Skia Direct Context from GL interface".to_string()
            })?;
        gr_context.set_resource_cache_limit(GPU_RESOURCE_CACHE_LIMIT_BYTES);

        let width: i32 = size.width.try_into().map_err(|e| {
                format!("Attempting to create window surface with width that doesn't fit into non-zero i32: {e}")
            })?;
        let height: i32 = size.height.try_into().map_err(|e| {
                format!(
                    "Attempting to create window surface with height that doesn't fit into non-zero i32: {e}"
                )
            })?;

        let surface = Self::create_internal_surface(
            fb_info,
            &current_glutin_context,
            &mut gr_context,
            width,
            height,
        )?
        .into();

        let gr_context = Rc::new(RefCell::new(gr_context));
        let glutin_context = Rc::new(GlutinContext::new(current_glutin_context));
        let glutin_surface = Rc::new(glutin_surface);
        let imported_texture = Rc::new(RefCell::new(ImportedTextureCache::new()));
        let cache_handle = Rc::new(GpuCacheHandle {
            gr_context: Rc::clone(&gr_context),
            glutin_context: Rc::clone(&glutin_context),
            glutin_surface: Rc::clone(&glutin_surface),
            imported_texture: Rc::clone(&imported_texture),
        });
        GPU_CACHE_HANDLES.with(|handles| {
            let mut handles = handles.borrow_mut();
            handles.retain(|weak| weak.strong_count() > 0);
            handles.push(Rc::downgrade(&cache_handle));
        });
        Ok(Self {
            fb_info,
            surface,
            gr_context,
            glutin_context,
            glutin_surface,
            imported_texture,
            _cache_handle: cache_handle,
            minimized_cleared: Cell::new(false),
        })
    }

    fn init_glutin(
        _window_handle: raw_window_handle::WindowHandle<'_>,
        _display_handle: raw_window_handle::DisplayHandle<'_>,
        width: NonZeroU32,
        height: NonZeroU32,
        requested_opengl_version: Option<RequestedOpenGLVersion>,
        config_template_builder: glutin::config::ConfigTemplateBuilder,
        config_filter: Option<&dyn Fn(&glutin::config::Config) -> bool>,
    ) -> Result<
        (
            glutin::context::PossiblyCurrentContext,
            glutin::surface::Surface<glutin::surface::WindowSurface>,
        ),
        PlatformError,
    > {
        cfg_if::cfg_if! {
            if #[cfg(target_os = "macos")] {
                let display_api_preference = glutin::display::DisplayApiPreference::Cgl;
            } else if #[cfg(not(target_family = "windows"))] {
                let display_api_preference = glutin::display::DisplayApiPreference::Egl;
            } else {
                let display_api_preference = glutin::display::DisplayApiPreference::EglThenWgl(Some(_window_handle.as_raw()));
            }
        }

        let gl_display = unsafe {
            glutin::display::Display::new(_display_handle.as_raw(), display_api_preference)
                .map_err(|glutin_error| {
                    format!(
                        "Error creating glutin display for native display {:?}: {}",
                        _display_handle.as_raw(),
                        glutin_error
                    )
                })?
        };

        // On macOS, there's only one GL config and that's initialized based on the values in the config template
        // builder. So if that one has transparency enabled, it'll show up in the config, and will be set on the
        // context later. So we must enable it here, there's no way of enabling it later.
        // On EGL/GLX/WGL there are system provided configs that may or may not support transparency. Here in case
        // the system doesn't support transparency, we want to fall back to a config that doesn't - better than not
        // rendering anything at all. So we don't want to limit the configurations we get to see early on.
        // Commented out due to https://github.com/rust-windowing/glutin/issues/1640
        #[cfg(target_os = "macos")]
        let config_template_builder = config_template_builder.with_transparency(true);

        // Upstream advises to use this only on Windows.
        #[cfg(target_family = "windows")]
        let config_template_builder =
            config_template_builder.compatible_with_native_window(_window_handle.as_raw());

        let config_template = config_template_builder.build();

        let config = unsafe {
            gl_display
                .find_configs(config_template)
                .map_err(|e| format!("Could not find valid OpenGL display configurations: {e}"))?
                .filter(|config| {
                    config_filter
                        .as_ref()
                        .is_none_or(|filter_fn| filter_fn(config))
                })
                .reduce(|accum, config| {
                    let transparency_check = config.supports_transparency().unwrap_or(false)
                        & !accum.supports_transparency().unwrap_or(false);

                    if transparency_check || config.num_samples() < accum.num_samples() {
                        config
                    } else {
                        accum
                    }
                })
                .ok_or("Unable to find suitable GL config")?
        };

        let requested_opengl_version =
            requested_opengl_version.unwrap_or(RequestedOpenGLVersion::OpenGLES(Some((3, 0))));
        let preferred_context_attributes = match requested_opengl_version {
            // glutin maps OpenGL(None) to exactly 3.3 instead of asking the
            // driver for its newest context. Try standardized desktop GL
            // versions in descending order so Slint's unversioned request has
            // the intended "highest available" behavior.
            RequestedOpenGLVersion::OpenGL(None) => [
                (4, 6),
                (4, 5),
                (4, 4),
                (4, 3),
                (4, 2),
                (4, 1),
                (4, 0),
                (3, 3),
                (3, 2),
                (3, 1),
                (3, 0),
                (2, 1),
            ]
            .into_iter()
            .map(|(major, minor)| {
                ContextAttributesBuilder::new()
                    .with_context_api(ContextApi::OpenGl(Some(glutin::context::Version {
                        major,
                        minor,
                    })))
                    .build(Some(_window_handle.as_raw()))
            })
            .collect::<Vec<_>>(),
            RequestedOpenGLVersion::OpenGL(Some((major, minor))) => {
                vec![
                    ContextAttributesBuilder::new()
                        .with_context_api(ContextApi::OpenGl(Some(glutin::context::Version {
                            major,
                            minor,
                        })))
                        .build(Some(_window_handle.as_raw())),
                ]
            }
            RequestedOpenGLVersion::OpenGLES(version) => {
                let version =
                    version.map(|(major, minor)| glutin::context::Version { major, minor });

                vec![
                    ContextAttributesBuilder::new()
                        .with_context_api(ContextApi::Gles(version))
                        .build(Some(_window_handle.as_raw())),
                ]
            }
        };

        let gles2_fallback_context_attributes = ContextAttributesBuilder::new()
            .with_context_api(ContextApi::Gles(Some(glutin::context::Version {
                major: 2,
                minor: 0,
            })))
            .build(Some(_window_handle.as_raw()));

        let fallback_context_attributes =
            ContextAttributesBuilder::new().build(Some(_window_handle.as_raw()));

        let preferred_gl_context = preferred_context_attributes.iter().find_map(|attributes| {
            // SAFETY: The attributes use this window's live raw handle and the
            // configuration was obtained from the same GL display.
            unsafe { gl_display.create_context(&config, attributes).ok() }
        });
        let not_current_gl_context = if let Some(context) = preferred_gl_context {
            context
        } else {
            // SAFETY: Both fallback attribute sets refer to the same live
            // window handle and GL display configuration as above.
            unsafe {
                gl_display
                    .create_context(&config, &gles2_fallback_context_attributes)
                    .or_else(|_| gl_display.create_context(&config, &fallback_context_attributes))
                    .map_err(|e| format!("Error creating OpenGL context: {e}"))
            }?
        };

        let attrs = SurfaceAttributesBuilder::<WindowSurface>::new().build(
            _window_handle.as_raw(),
            width,
            height,
        );

        let surface = unsafe {
            config
                .display()
                .create_window_surface(&config, &attrs)
                .map_err(|e| format!("Error creating OpenGL window surface: {e}"))?
        };

        let context = not_current_gl_context.make_current(&surface)
            .map_err(|glutin_error: glutin::error::Error| -> PlatformError {
                format!("Skia Renderer: Failed to make newly created OpenGL context current: {glutin_error}")
                .into()
        })?;

        // Align the GL layer to the top-left, so that resizing only invalidates the bottom/right
        // part of the window.
        #[cfg(target_os = "macos")]
        if let raw_window_handle::RawWindowHandle::AppKit(raw_window_handle::AppKitWindowHandle {
            ns_view,
            ..
        }) = _window_handle.as_raw()
        {
            let ns_view: &objc2_app_kit::NSView = unsafe { ns_view.cast().as_ref() };
            ns_view.setLayerContentsPlacement(objc2_app_kit::NSViewLayerContentsPlacement::TopLeft);
        }

        // Sanity check, as all this might succeed on Windows without working GL drivers, but this will fail:
        if context
            .display()
            .get_proc_address(&std::ffi::CString::new("glCreateShader").unwrap())
            .is_null()
        {
            return Err(
                "Failed to initialize OpenGL driver: Could not locate glCreateShader symbol"
                    .to_string()
                    .into(),
            );
        }

        // Try to default to vsync and ignore if the driver doesn't support it.
        surface
            .set_swap_interval(
                &context,
                glutin::surface::SwapInterval::Wait(NonZeroU32::new(1).unwrap()),
            )
            .ok();

        Ok((context, surface))
    }

    fn create_internal_surface(
        fb_info: skia_safe::gpu::gl::FramebufferInfo,
        gl_context: &glutin::context::PossiblyCurrentContext,
        gr_context: &mut skia_safe::gpu::DirectContext,
        width: i32,
        height: i32,
    ) -> Result<skia_safe::Surface, PlatformError> {
        let config = gl_context.config();

        let backend_render_target = skia_safe::gpu::backend_render_targets::make_gl(
            (width, height),
            Some(config.num_samples() as _),
            config.stencil_size() as _,
            fb_info,
        );
        match skia_safe::gpu::surfaces::wrap_backend_render_target(
            gr_context,
            &backend_render_target,
            skia_safe::gpu::SurfaceOrigin::BottomLeft,
            skia_safe::ColorType::RGBA8888,
            None,
            None,
        ) {
            Some(surface) => Ok(surface),
            None => Err(
                "Skia OpenGL Renderer: Failed to allocate internal backend rendering target".into(),
            ),
        }
    }

    fn ensure_context_current(&self) -> Result<(), PlatformError> {
        if !self.glutin_context.is_current() {
            self.glutin_context
                .make_current(&self.glutin_surface)
                .map_err(|glutin_error| -> PlatformError {
                    format!("Skia Renderer: Error making context current: {glutin_error}").into()
                })?;
        }
        Ok(())
    }
}

impl Drop for OpenGLSurface {
    fn drop(&mut self) {
        // Drop the borrowed-texture wrappers while the application's GL context
        // is still alive; they point at textures owned by playback-mpv.
        self.imported_texture.borrow_mut().clear();
        // Make sure that the context is current before Skia calls glDelete***
        // In the event that this fails for some reason (lost GL context), convey that to Skia so that it doesn't try to call
        // glDelete***
        if self.ensure_context_current().is_err() {
            i_slint_core::debug_log!(
                "Skia OpenGL Renderer warning: Failed to make context current for destruction - considering context abandoned."
            );
            self.gr_context.borrow_mut().abandon();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{BorrowedTextureKey, ImportedTextureCache, borrowed_texture_key};
    use i_slint_core::graphics::BorrowedOpenGLTextureOrigin;
    use std::num::NonZeroU32;

    fn dummy_image() -> skia_safe::Image {
        let info = skia_safe::ImageInfo::new(
            (1, 1),
            skia_safe::ColorType::RGBA8888,
            skia_safe::AlphaType::Premul,
            None,
        );
        skia_safe::images::raster_from_data(&info, skia_safe::Data::new_copy(&[0u8; 4]), 4).unwrap()
    }

    fn key(texture_id: u32, width: i32, height: i32) -> BorrowedTextureKey {
        BorrowedTextureKey {
            texture_id: NonZeroU32::new(texture_id).unwrap(),
            width,
            height,
            origin: BorrowedOpenGLTextureOrigin::TopLeft,
        }
    }

    #[test]
    fn borrowed_texture_key_rejects_zero_and_overflowing_dimensions() {
        let texture_id = NonZeroU32::new(7).unwrap();
        let top_left = BorrowedOpenGLTextureOrigin::TopLeft;
        assert!(borrowed_texture_key(texture_id, 0, 720, top_left).is_none());
        assert!(borrowed_texture_key(texture_id, 1280, 0, top_left).is_none());
        assert!(borrowed_texture_key(texture_id, u32::MAX, 720, top_left).is_none());
        assert_eq!(
            borrowed_texture_key(texture_id, 2560, 1440, top_left),
            Some(BorrowedTextureKey {
                texture_id,
                width: 2560,
                height: 1440,
                origin: top_left,
            })
        );
    }

    #[test]
    fn borrowed_texture_key_distinguishes_id_size_and_origin() {
        let base = BorrowedTextureKey {
            texture_id: NonZeroU32::new(1).unwrap(),
            width: 2560,
            height: 1440,
            origin: BorrowedOpenGLTextureOrigin::TopLeft,
        };
        let other_texture = BorrowedTextureKey {
            texture_id: NonZeroU32::new(2).unwrap(),
            ..base
        };
        let other_size = BorrowedTextureKey {
            width: 1280,
            ..base
        };
        let other_origin = BorrowedTextureKey {
            origin: BorrowedOpenGLTextureOrigin::BottomLeft,
            ..base
        };
        assert_ne!(base, other_texture);
        assert_ne!(base, other_size);
        assert_ne!(base, other_origin);
    }

    #[test]
    fn imported_texture_cache_hits_both_alternating_video_textures() {
        let mut cache = ImportedTextureCache::new();
        let first = key(1, 2560, 1440);
        let second = key(6, 2560, 1440);
        cache.insert(first, dummy_image());
        cache.insert(second, dummy_image());
        assert!(cache.get(first).is_some());
        assert!(cache.get(second).is_some());
        assert!(cache.get(first).is_some());
        assert!(cache.get(second).is_some());
    }

    #[test]
    fn imported_texture_cache_is_bounded_and_invalidates_resized_ids() {
        let mut cache = ImportedTextureCache::new();
        let first = key(1, 1280, 720);
        let second = key(2, 1280, 720);
        let third = key(3, 1280, 720);
        cache.insert(first, dummy_image());
        cache.insert(second, dummy_image());
        cache.insert(third, dummy_image());
        // Only the two most recently used wrappers survive.
        assert!(cache.get(first).is_none());
        assert!(cache.get(third).is_some());
        assert!(cache.get(second).is_some());

        // A resized or re-origined texture with the same GL name misses and
        // the old wrapper can be evicted before re-wrapping.
        let resized_third = key(3, 2560, 1440);
        assert!(cache.get(resized_third).is_none());
        cache.clear_texture(third.texture_id);
        assert!(cache.get(third).is_none());

        cache.clear();
        assert!(cache.get(second).is_none());
    }
}
