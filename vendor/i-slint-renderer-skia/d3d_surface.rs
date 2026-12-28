// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// cSpell: ignore HRESULT

//! Direct3D 12 + DirectComposition surface with a dual-video/UI visual tree.
//!
//! Instead of presenting straight into the HWND with `CreateSwapChainForHwnd`,
//! this surface builds a three-node DirectComposition visual tree on the Slint
//! window:
//!
//! ```text
//! root_visual (target root)
//! ├── video_visual   (bottom; content attached by the zero-copy playback engine)
//! └── ui_visual       (top; content = Skia's D3D12 composition swap chain)
//! ```
//!
//! Both swap chains are `CreateSwapChainForComposition` surfaces, so DWM can
//! hardware-composite the video plane and the premultiplied-alpha UI plane
//! independently (including true Multi-Plane Overlay promotion and native
//! 10-bit HDR10 passthrough of the video plane).

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::time::Duration;

use i_slint_core::api::{PhysicalSize as PhysicalWindowSize, Window};
use i_slint_core::graphics::RequestedGraphicsAPI;
use i_slint_core::partial_renderer::DirtyRegion;
use i_slint_core::platform::PlatformError;
use i_slint_core::renderer::DrawOutcome;
use windows::Win32::Foundation::{
    CloseHandle, DXGI_STATUS_OCCLUDED, HANDLE, HWND, S_OK, WAIT_OBJECT_0,
};
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
use windows::Win32::Graphics::Direct3D12::{
    D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_COMMAND_QUEUE_DESC, D3D12_FENCE_FLAG_NONE,
    D3D12_RESOURCE_STATE_PRESENT, D3D12CreateDevice, ID3D12CommandQueue, ID3D12Device, ID3D12Fence,
    ID3D12Resource,
};
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice, IDCompositionClip, IDCompositionDevice, IDCompositionTarget,
    IDCompositionVisual,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
    DXGI_STANDARD_MULTISAMPLE_QUALITY_PATTERN,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory2, DXGI_ADAPTER_FLAG, DXGI_ADAPTER_FLAG_NONE, DXGI_ADAPTER_FLAG_SOFTWARE,
    DXGI_CREATE_FACTORY_FLAGS, DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET, DXGI_PRESENT,
    DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FLAG, DXGI_SWAP_EFFECT_FLIP_DISCARD,
    DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIDevice, IDXGIFactory4, IDXGIOutput, IDXGISwapChain3,
};
use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObjectEx};
use windows::core::{IUnknown, Interface};

use crate::SkiaSharedContext;

trait MapToPlatformError<T> {
    fn map_platform_error(self, msg: &str) -> Result<T, PlatformError>;
}

impl<T> MapToPlatformError<T> for windows::core::Result<T> {
    fn map_platform_error(self, msg: &str) -> Result<T, PlatformError> {
        match self {
            Ok(r) => Ok(r),
            Err(hr) => Err(format!("{} failed. {:x}", msg, hr.code().0).into()),
        }
    }
}

/// Native DWM composition format. Skia renders into this surface with
/// `ColorType::BGRA8888` so red and blue channels are never swapped.
const DEFAULT_SURFACE_FORMAT: DXGI_FORMAT = DXGI_FORMAT_B8G8R8A8_UNORM;

/// Cap for Skia's GPU resource cache (mirrors `opengl_surface.rs`).
const GPU_RESOURCE_CACHE_LIMIT_BYTES: usize = 48 * 1024 * 1024;

/// Resources unused for this long are returned to the driver after a present.
const GPU_CACHE_IDLE_CLEANUP: Duration = Duration::from_secs(5);

fn is_device_lost_hr(hr: windows::core::HRESULT) -> bool {
    hr == DXGI_ERROR_DEVICE_REMOVED || hr == DXGI_ERROR_DEVICE_RESET
}

fn is_device_lost(error: &windows::core::Error) -> bool {
    is_device_lost_hr(error.code())
}

/// State shared by the D3DSurface, its swap chain and the UI-thread registry
/// used by the frozen public compositor API.
struct DCompHandle {
    dcomp_device: IDCompositionDevice,
    /// Keeps the HWND binding alive for the lifetime of the visual tree.
    _target: IDCompositionTarget,
    /// Keeps the visual tree rooted while the surface is alive.
    _root_visual: IDCompositionVisual,
    /// Bottom visual that receives the zero-copy video swap chain.
    video_visual: IDCompositionVisual,
    /// Top visual that hosts Skia's premultiplied-alpha UI swap chain.
    ui_visual: IDCompositionVisual,
    gr_context: Rc<RefCell<skia_safe::gpu::DirectContext>>,
    /// Latest window size in physical pixels, used to decide when a video
    /// viewport clip can be omitted (full-window rectangle).
    window_size: Cell<(u32, u32)>,
}

thread_local! {
    /// Weak handles to every live DirectComposition-backed `D3DSurface` on the
    /// UI thread, in creation order. Stale entries are pruned lazily.
    static DCOMP_HANDLES: RefCell<Vec<Weak<DCompHandle>>> = const { RefCell::new(Vec::new()) };
}

fn live_dcomp_handles() -> Vec<Rc<DCompHandle>> {
    DCOMP_HANDLES.with(|handles| {
        let mut handles = handles.borrow_mut();
        let live: Vec<Rc<DCompHandle>> = handles
            .iter()
            .filter_map(Weak::upgrade)
            .collect();
        handles.retain(|weak| weak.strong_count() > 0);
        live
    })
}

fn with_latest_dcomp_handle<R>(f: impl FnOnce(&DCompHandle) -> R) -> Option<R> {
    live_dcomp_handles().last().map(|handle| f(handle))
}

/// Returns `true` iff at least one live DirectComposition-backed `D3DSurface`
/// is registered on the calling (UI) thread.
pub fn is_direct_composition_active() -> bool {
    !live_dcomp_handles().is_empty()
}

/// Attaches a libmpv-owned `IDXGISwapChain1` to the bottom (`video_visual`)
/// layer without taking ownership of the caller's COM reference.
///
/// The pointer is only borrowed for the duration of the call:
/// `IUnknown::from_raw_borrowed` does not `AddRef`; `SetContent` performs its
/// own `AddRef` synchronously.
pub fn set_video_swapchain(swapchain_ptr: usize) -> Result<(), String> {
    if swapchain_ptr == 0 {
        return Err("cannot attach a null IDXGISwapChain1 pointer".to_owned());
    }

    with_latest_dcomp_handle(|handle| -> Result<(), String> {
        // SAFETY: libmpv's `display-swapchain` property exposes a live
        // IDXGISwapChain1 COM pointer for the duration of this call.
        // `from_raw_borrowed` borrows it without changing the reference count.
        let raw = swapchain_ptr as *mut c_void;
        let unknown = unsafe { IUnknown::from_raw_borrowed(&raw) }
            .ok_or_else(|| "cannot attach a null IDXGISwapChain1 pointer".to_owned())?;
        // SAFETY: `unknown` is a valid live COM interface pointer and the
        // DirectComposition visual/device belong to this UI thread.
        unsafe {
            handle
                .video_visual
                .SetContent(unknown)
                .map_err(|error| format!("unable to attach video swap chain to DirectComposition visual: {error}"))?;
            handle
                .video_visual
                .SetOffsetX2(0.0)
                .map_err(|error| format!("unable to reset video visual X offset: {error}"))?;
            handle
                .video_visual
                .SetOffsetY2(0.0)
                .map_err(|error| format!("unable to reset video visual Y offset: {error}"))?;
            let _ = handle.video_visual.SetClip(None::<&IDCompositionClip>);
            handle
                .dcomp_device
                .Commit()
                .map_err(|error| format!("unable to commit DirectComposition swap chain attachment: {error}"))?;
        }
        Ok(())
    })
    .unwrap_or_else(|| Err("no active DirectComposition surface".to_owned()))
}

/// Detaches the video swap chain from `video_visual` and blocks until DWM /
/// DirectComposition has processed the commit, guaranteeing that the
/// compositor has released its COM reference to libmpv's swap chain before
/// this function returns.
pub fn clear_video_swapchain() {
    let _ = with_latest_dcomp_handle(|handle| {
        // SAFETY: Called on the UI thread that owns the DirectComposition
        // device and visuals.
        let result = unsafe {
            handle
                .video_visual
                .SetContent(Option::<&IUnknown>::None)
                .and_then(|()| {
                    let _ = handle.video_visual.SetClip(None::<&IDCompositionClip>);
                    let _ = handle.video_visual.SetOffsetX2(0.0);
                    let _ = handle.video_visual.SetOffsetY2(0.0);
                    handle.dcomp_device.Commit()
                })
                .and_then(|()| handle.dcomp_device.WaitForCommitCompletion())
        };
        if let Err(error) = result {
            i_slint_core::debug_log!(
                "Skia D3D renderer: failed to clear video swap chain: {error}"
            );
        }
    });
}

/// Positions and clips the video visual inside the Slint window. A non-empty
/// sub-rectangle gets a DirectComposition rectangle clip; an empty rectangle
/// or the full window clears the clip so the video can be promoted to a
/// hardware overlay plane by DWM.
pub fn set_video_viewport_rect(x: f32, y: f32, width: f32, height: f32) {
    let _ = with_latest_dcomp_handle(|handle| {
        let x = if x.is_finite() { x } else { 0.0 };
        let y = if y.is_finite() { y } else { 0.0 };
        let width = if width.is_finite() { width.max(0.0) } else { 0.0 };
        let height = if height.is_finite() { height.max(0.0) } else { 0.0 };
        let (window_width, window_height) = handle.window_size.get();
        let full_window = (x - 0.0).abs() < 0.5
            && (y - 0.0).abs() < 0.5
            && (width - window_width as f32).abs() < 0.5
            && (height - window_height as f32).abs() < 0.5;
        // SAFETY: Called on the UI thread that owns the DirectComposition
        // device and visuals.
        unsafe {
            let _ = handle.video_visual.SetOffsetX2(x);
            let _ = handle.video_visual.SetOffsetY2(y);
            if width <= 0.0 || height <= 0.0 || full_window {
                let _ = handle.video_visual.SetClip(None::<&IDCompositionClip>);
            } else if let Ok(clip) = handle.dcomp_device.CreateRectangleClip() {
                let _ = clip.SetLeft2(0.0);
                let _ = clip.SetTop2(0.0);
                let _ = clip.SetRight2(width);
                let _ = clip.SetBottom2(height);
                let _ = handle.video_visual.SetClip(&clip);
            }
            let _ = handle.dcomp_device.Commit();
        }
    });
}

/// Releases cached Skia GPU resources for every live D3D surface on this UI
/// thread. Called by the unified [`crate::purge_gpu_caches`].
pub(crate) fn purge_gpu_caches() {
    for handle in live_dcomp_handles() {
        if let Ok(mut gr_context) = handle.gr_context.try_borrow_mut() {
            gr_context.free_gpu_resources();
            gr_context.perform_deferred_cleanup(
                Duration::from_secs(0),
                skia_safe::gpu::PurgeResourceOptions::AllResources,
            );
        }
    }
}

struct SwapChain {
    dcomp: Rc<DCompHandle>,
    command_queue: ID3D12CommandQueue,
    swap_chain: IDXGISwapChain3,
    surfaces: Option<[skia_safe::Surface; 2]>,
    current_buffer_index: usize,
    fence: ID3D12Fence,
    fence_values: [u64; 2],
    next_fence_value: u64,
    fence_event: HANDLE,
    device_lost: bool,
    width: u32,
    height: u32,
}

impl SwapChain {
    fn new(
        dcomp: Rc<DCompHandle>,
        command_queue: ID3D12CommandQueue,
        device: &ID3D12Device,
        size: PhysicalWindowSize,
        dxgi_factory: &IDXGIFactory4,
    ) -> Result<Self, PlatformError> {
        let swap_chain_desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: size.width,
            Height: size.height,
            Format: DEFAULT_SURFACE_FORMAT,
            BufferCount: 2,
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Scaling: DXGI_SCALING_STRETCH,
            AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
            ..Default::default()
        };

        let swap_chain1 = unsafe {
            dxgi_factory.CreateSwapChainForComposition(
                &command_queue,
                &swap_chain_desc,
                None::<&IDXGIOutput>,
            )
        }
        .map_platform_error("unable to create DirectComposition UI swap chain")?;

        let swap_chain: IDXGISwapChain3 = swap_chain1
            .cast()
            .map_platform_error("unable to cast swap chain 1 to v3")?;

        // Attach Skia's swap chain to the top (UI) visual and publish the tree.
        unsafe {
            dcomp
                .ui_visual
                .SetContent(&swap_chain1)
                .map_platform_error("unable to attach UI swap chain to DirectComposition visual")?;
            dcomp
                .dcomp_device
                .Commit()
                .map_platform_error("unable to commit DirectComposition UI visual")?;
        }

        let fence = unsafe { device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }
            .map_platform_error("unable to create D3D12 fence")?;

        let fence_event = match unsafe { CreateEventW(None, false, false, None) } {
            Ok(event) => event,
            Err(error) => {
                return Err(format!("error creating fence event: {error}").into());
            }
        };

        let surfaces = {
            let gr_context = Rc::clone(&dcomp.gr_context);
            let mut gr_context = match gr_context.try_borrow_mut() {
                Ok(context) => context,
                Err(_) => {
                    unsafe {
                        let _ = CloseHandle(fence_event);
                    }
                    return Err("Skia D3D renderer: rendering context is busy during swap chain creation".into());
                }
            };
            match Self::create_surfaces(
                &swap_chain,
                &mut gr_context,
                size.width as i32,
                size.height as i32,
            ) {
                Ok(surfaces) => surfaces,
                Err(error) => {
                    drop(gr_context);
                    unsafe {
                        let _ = CloseHandle(fence_event);
                    }
                    return Err(error);
                }
            }
        };

        let current_buffer_index = unsafe { swap_chain.GetCurrentBackBufferIndex() } as usize;

        Ok(Self {
            dcomp,
            command_queue,
            swap_chain,
            surfaces: Some(surfaces),
            current_buffer_index,
            fence,
            fence_values: [0, 0],
            next_fence_value: 0,
            fence_event,
            device_lost: false,
            width: size.width,
            height: size.height,
        })
    }

    fn render_and_present(
        &mut self,
        callback: impl FnOnce(&mut skia_safe::Surface, &mut skia_safe::gpu::DirectContext, u8),
        pre_present_callback: &RefCell<Option<Box<dyn FnMut()>>>,
    ) -> Result<(), PlatformError> {
        if self.device_lost || self.surfaces.is_none() {
            return Ok(());
        }

        let buffer_index = unsafe { self.swap_chain.GetCurrentBackBufferIndex() } as usize;
        if buffer_index >= 2 {
            return Ok(());
        }

        self.wait_for_buffer(buffer_index)?;
        if self.device_lost {
            return Ok(());
        }
        self.current_buffer_index = buffer_index;

        let gr_context = Rc::clone(&self.dcomp.gr_context);
        let mut gr_context = match gr_context.try_borrow_mut() {
            Ok(context) => context,
            Err(_) => return Ok(()),
        };

        let Some(surfaces) = self.surfaces.as_mut() else {
            return Ok(());
        };
        let surface = &mut surfaces[buffer_index];

        // TODO: pass correct buffer age
        callback(surface, &mut gr_context, 0);

        let info = Default::default();
        gr_context.flush_surface_with_access(
            surface,
            skia_safe::surface::BackendSurfaceAccess::Present,
            &info,
        );
        gr_context.submit(None);

        if let Some(pre_present_callback) = pre_present_callback.borrow_mut().as_mut() {
            pre_present_callback();
        }

        // For a composition swap chain, DXGI_STATUS_OCCLUDED and S_OK are both
        // non-error results. Device removal/reset is handled gracefully by
        // pausing rendering instead of panicking.
        let present_result = unsafe { self.swap_chain.Present(1, DXGI_PRESENT(0)) };
        if present_result != S_OK && present_result != DXGI_STATUS_OCCLUDED {
            if is_device_lost_hr(present_result) {
                self.device_lost = true;
                i_slint_core::debug_log!(
                    "Skia D3D renderer: D3D12 device lost while presenting ({:#x}); pausing rendering until the surface is recreated",
                    present_result.0
                );
                return Ok(());
            }
            return Err(format!("Error presenting d3d swap chain: {:x}", present_result.0).into());
        }

        self.next_fence_value = self.next_fence_value.wrapping_add(1);
        let fence_value = self.next_fence_value;
        self.fence_values[buffer_index] = fence_value;
        if let Err(error) = unsafe { self.command_queue.Signal(&self.fence, fence_value) } {
            if is_device_lost(&error) {
                self.device_lost = true;
                i_slint_core::debug_log!(
                    "Skia D3D renderer: D3D12 device lost while signaling fence ({:#x}); pausing rendering",
                    error.code().0
                );
                return Ok(());
            }
            return Err(format!("error setting up completion signal for d3d12 command queue: {error}").into());
        }

        gr_context.perform_deferred_cleanup(GPU_CACHE_IDLE_CLEANUP, None);

        Ok(())
    }

    fn create_surfaces(
        swap_chain: &IDXGISwapChain3,
        gr_context: &mut skia_safe::gpu::DirectContext,
        width: i32,
        height: i32,
    ) -> Result<[skia_safe::Surface; 2], PlatformError> {
        let mut make_surface = |buffer_index| {
            let buffer: ID3D12Resource = unsafe { swap_chain.GetBuffer(buffer_index) }
                .map_err(|hr| format!("unable to retrieve swap chain back buffer: {hr}"))?;

            debug_assert_eq!(unsafe { buffer.GetDesc().Width }, width as u64);
            debug_assert_eq!(unsafe { buffer.GetDesc().Height }, height as u32);

            let texture_info = skia_safe::gpu::d3d::TextureResourceInfo {
                resource: buffer,
                alloc: None,
                resource_state: D3D12_RESOURCE_STATE_PRESENT,
                format: DEFAULT_SURFACE_FORMAT,
                sample_count: 1,
                level_count: 1,
                sample_quality_pattern: DXGI_STANDARD_MULTISAMPLE_QUALITY_PATTERN,
                protected: skia_safe::gpu::Protected::No,
            };
            let backend_texture =
                skia_safe::gpu::backend_render_targets::make_d3d((width, height), &texture_info);

            // DXGI_FORMAT_B8G8R8A8_UNORM requires ColorType::BGRA8888 so Skia's
            // channel order matches the DWM-native layout byte for byte.
            skia_safe::gpu::surfaces::wrap_backend_render_target(
                gr_context,
                &backend_texture,
                skia_safe::gpu::SurfaceOrigin::TopLeft,
                skia_safe::ColorType::BGRA8888,
                None,
                None,
            )
            .ok_or_else(|| format!("unable to create d3d skia backend render target"))
        };

        Ok([make_surface(0)?, make_surface(1)?])
    }

    fn resize(&mut self, width: u32, height: u32) -> Result<(), PlatformError> {
        // Minimized window: ignore 0x0 sizes cleanly and keep the current
        // swap chain buffers until a non-empty size arrives.
        if width == 0 || height == 0 {
            return Ok(());
        }
        if self.device_lost {
            return Ok(());
        }
        if width == self.width && height == self.height && self.surfaces.is_some() {
            return Ok(());
        }

        // Synchronize the GPU and both back buffers before dropping surfaces.
        {
            let gr_context = Rc::clone(&self.dcomp.gr_context);
            if let Ok(mut gr_context) = gr_context.try_borrow_mut() {
                gr_context.flush_submit_and_sync_cpu();
            }
        }
        self.wait_for_buffer(0)?;
        self.wait_for_buffer(1)?;

        drop(self.surfaces.take());

        if let Err(error) = unsafe {
            self.swap_chain.ResizeBuffers(
                0,
                width,
                height,
                DEFAULT_SURFACE_FORMAT,
                DXGI_SWAP_CHAIN_FLAG(0),
            )
        } {
            if is_device_lost(&error) {
                self.device_lost = true;
                i_slint_core::debug_log!(
                    "Skia D3D renderer: D3D12 device lost while resizing swap chain ({:#x}); pausing rendering",
                    error.code().0
                );
                return Ok(());
            }
            return Err(format!("Error resizing swap chain buffers: {:x}", error.code().0).into());
        }

        self.width = width;
        self.height = height;
        self.dcomp.window_size.set((width, height));
        self.current_buffer_index = unsafe { self.swap_chain.GetCurrentBackBufferIndex() } as usize;

        let created = {
            let gr_context = Rc::clone(&self.dcomp.gr_context);
            let mut gr_context = gr_context
                .try_borrow_mut()
                .map_err(|_| "Skia D3D renderer: rendering context is busy during resize".to_string())?;
            Self::create_surfaces(&self.swap_chain, &mut gr_context, width as i32, height as i32)
        };
        self.surfaces = Some(created?);

        unsafe {
            self.dcomp
                .dcomp_device
                .Commit()
                .map_platform_error("unable to commit DirectComposition after resize")?;
        }
        Ok(())
    }

    /// Releases Skia's cached GPU resources while the window is minimized.
    fn release_gpu_resources(&mut self) {
        let gr_context = Rc::clone(&self.dcomp.gr_context);
        if let Ok(mut gr_context) = gr_context.try_borrow_mut() {
            gr_context.flush_submit_and_sync_cpu();
            gr_context.free_gpu_resources();
            gr_context.perform_deferred_cleanup(
                Duration::from_secs(0),
                skia_safe::gpu::PurgeResourceOptions::AllResources,
            );
        }
    }

    fn wait_for_buffer(&mut self, buffer_index: usize) -> Result<(), PlatformError> {
        if self.device_lost {
            // A removed/reset device can never signal its fences; never block
            // teardown or resizing on a dead device.
            return Ok(());
        }
        if unsafe { self.fence.GetCompletedValue() } < self.fence_values[buffer_index] {
            if let Err(error) = unsafe {
                self.fence
                    .SetEventOnCompletion(self.fence_values[buffer_index], self.fence_event)
            } {
                if is_device_lost(&error) {
                    self.device_lost = true;
                    return Ok(());
                }
                return Err(format!("error setting event on command queue completion: {error}").into());
            }

            let wait_result = unsafe { WaitForSingleObjectEx(self.fence_event, INFINITE, false) };
            if wait_result != WAIT_OBJECT_0 {
                return Err(format!(
                    "error waiting for D3D12 command queue completion (wait result {:#x})",
                    wait_result.0
                )
                .into());
            }
        }
        Ok(())
    }
}

impl Drop for SwapChain {
    fn drop(&mut self) {
        // Flush and synchronize any pending Skia GPU work before tearing down.
        {
            let gr_context = Rc::clone(&self.dcomp.gr_context);
            if let Ok(mut gr_context) = gr_context.try_borrow_mut() {
                gr_context.flush_submit_and_sync_cpu();
            }
        }
        let _ = self.wait_for_buffer(0);
        let _ = self.wait_for_buffer(1);

        // Drop Skia's back-buffer wrappers before the swap chain is released.
        drop(self.surfaces.take());

        // Detach both visuals and wait for DirectComposition/DWM to process the
        // commit so no compositor reference outlives this surface.
        // SAFETY: Called on the UI thread that owns the DirectComposition
        // device and visuals.
        unsafe {
            let _ = self
                .dcomp
                .video_visual
                .SetContent(Option::<&IUnknown>::None);
            let _ = self
                .dcomp
                .ui_visual
                .SetContent(Option::<&IUnknown>::None);
            let _ = self.dcomp.dcomp_device.Commit();
            let _ = self.dcomp.dcomp_device.WaitForCommitCompletion();
            let _ = CloseHandle(self.fence_event);
        }
    }
}

/// This surface renders into the given window using Direct 3D 12 and presents
/// through a DirectComposition visual tree. The provided display argument is
/// ignored, as it has no meaning on Windows.
pub struct D3DSurface {
    swap_chain: RefCell<SwapChain>,
    _dcomp: Rc<DCompHandle>,
    minimized_cleared: Cell<bool>,
}

impl D3DSurface {
    fn create_dcomp_device(device: &ID3D12Device) -> Result<IDCompositionDevice, PlatformError> {
        let result: windows::core::Result<IDCompositionDevice> =
            unsafe { DCompositionCreateDevice(None::<&IDXGIDevice>) };
        match result {
            Ok(dcomp_device) => Ok(dcomp_device),
            Err(without_dxgi_error) => {
                let dxgi_device: IDXGIDevice = device.cast().map_err(|cast_error| {
                    format!("unable to query IDXGIDevice from ID3D12Device: {cast_error}")
                })?;
                unsafe { DCompositionCreateDevice(&dxgi_device) }.map_platform_error(&format!(
                    "unable to create DirectComposition device (without DXGI device: {:x})",
                    without_dxgi_error.code().0
                ))
            }
        }
    }

    fn render_internal(
        &self,
        window_minimized: bool,
        callback: &dyn Fn(
            &skia_safe::Canvas,
            Option<&mut skia_safe::gpu::DirectContext>,
            u8,
        ) -> Option<DirtyRegion>,
        pre_present_callback: &RefCell<Option<Box<dyn FnMut()>>>,
    ) -> Result<DrawOutcome, PlatformError> {
        let mut swap_chain = self.swap_chain.borrow_mut();

        if window_minimized {
            // A minimized window is not visible; release Skia's GPU resources
            // once and skip all rendering until it is restored.
            if !self.minimized_cleared.replace(true) {
                swap_chain.release_gpu_resources();
            }
            return Ok(DrawOutcome::Success);
        }
        self.minimized_cleared.set(false);

        swap_chain.render_and_present(
            |surface, gr_context, buffer_age| {
                callback(surface.canvas(), Some(gr_context), buffer_age);
            },
            pre_present_callback,
        )?;
        Ok(DrawOutcome::Success)
    }
}

impl super::Surface for D3DSurface {
    fn new(
        _shared_context: &SkiaSharedContext,
        window_handle: Arc<dyn raw_window_handle::HasWindowHandle + Send + Sync>,
        _display_handle: Arc<dyn raw_window_handle::HasDisplayHandle + Send + Sync>,
        size: PhysicalWindowSize,
        requested_graphics_api: Option<RequestedGraphicsAPI>,
    ) -> Result<Self, i_slint_core::platform::PlatformError> {
        if requested_graphics_api
            .map_or(false, |api| !matches!(api, RequestedGraphicsAPI::Direct3D))
        {
            return Err(format!("Requested non-Direct3D rendering with Direct3D renderer").into());
        }

        let factory_flags = 0;

        let dxgi_factory: IDXGIFactory4 =
            unsafe { CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(factory_flags)) }
                .map_platform_error("unable to create DXGIFactory4")?;

        let mut software_adapter_index = None;
        let use_warp = std::env::var("SLINT_D3D_USE_WARP").is_ok();

        let adapter = {
            let mut i = 0;
            loop {
                let adapter = match unsafe { dxgi_factory.EnumAdapters1(i) } {
                    Ok(adapter) => adapter,
                    Err(_) => break None,
                };

                let Ok(desc) = (unsafe { adapter.GetDesc1() }) else {
                    continue;
                };

                let adapter_is_warp = (DXGI_ADAPTER_FLAG(desc.Flags as i32)
                    & DXGI_ADAPTER_FLAG_SOFTWARE)
                    != DXGI_ADAPTER_FLAG_NONE;

                if adapter_is_warp {
                    if software_adapter_index.is_none() {
                        software_adapter_index = Some(i);
                    }

                    if !use_warp {
                        i += 1;
                        // Select warp only if explicitly opted in via SLINT_D3D_USE_WARP
                        continue;
                    }

                    // found warp adapter, requested warp? give it a try below
                } else if use_warp {
                    // Don't select a non-warp adapter when warp is requested
                    i += 1;
                    continue;
                }

                // Check to see whether the adapter supports Direct3D 12, but don't
                // create the actual device yet.
                if unsafe {
                    D3D12CreateDevice(
                        &adapter,
                        D3D_FEATURE_LEVEL_11_0,
                        std::ptr::null_mut::<Option<ID3D12Device>>(),
                    )
                }
                .is_ok()
                {
                    break Some(adapter);
                }

                i += 1;
            }
        };

        let adapter = adapter.map_or_else(
            || {
                let software_adapter_index = software_adapter_index
                    .ok_or_else(|| format!("unable to locate D3D software adapter"))?;
                unsafe { dxgi_factory.EnumAdapters1(software_adapter_index) }
                    .map_err(|hr| format!("unable to create D3D software adapter: {hr}"))
            },
            |adapter| Ok(adapter),
        )?;

        let mut device: Option<ID3D12Device> = None;
        unsafe { D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_11_0, &mut device) }
            .map_platform_error("error calling D3D12CreateDevice")?;
        let device = device.unwrap();

        let queue: ID3D12CommandQueue = {
            let desc = D3D12_COMMAND_QUEUE_DESC {
                Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                ..Default::default()
            };

            unsafe { device.CreateCommandQueue(&desc) }
                .map_platform_error("Creating command queue")?
        };

        let backend_context = skia_safe::gpu::d3d::BackendContext {
            adapter,
            device: device.clone(),
            queue: queue.clone(),
            memory_allocator: None,
            protected_context: skia_safe::gpu::Protected::No,
        };

        let mut gr_context =
            unsafe { skia_safe::gpu::direct_contexts::make_d3d(&backend_context, None) }
                .ok_or_else(|| format!("unable to create Skia D3D DirectContext"))?;
        gr_context.set_resource_cache_limit(GPU_RESOURCE_CACHE_LIMIT_BYTES);

        let window_handle = window_handle
            .window_handle()
            .map_err(|e| format!("error obtaining window handle for skia d3d renderer: {e}"))?;

        let hwnd = match window_handle.as_raw() {
            raw_window_handle::RawWindowHandle::Win32(raw_window_handle::Win32WindowHandle {
                hwnd,
                ..
            }) => HWND(hwnd.get() as _),
            _ => {
                return Err(format!("D3D surface is only supported with Win32WindowHandle").into());
            }
        };

        let gr_context = Rc::new(RefCell::new(gr_context));

        // Build the three-node DirectComposition visual tree on the host HWND:
        // root -> [video_visual (bottom), ui_visual (top, above video)].
        let dcomp_device = Self::create_dcomp_device(&device)?;
        let target = unsafe { dcomp_device.CreateTargetForHwnd(hwnd, true) }
            .map_platform_error("unable to create DirectComposition target for window")?;
        let root_visual = unsafe { dcomp_device.CreateVisual() }
            .map_platform_error("unable to create DirectComposition root visual")?;
        let video_visual = unsafe { dcomp_device.CreateVisual() }
            .map_platform_error("unable to create DirectComposition video visual")?;
        let ui_visual = unsafe { dcomp_device.CreateVisual() }
            .map_platform_error("unable to create DirectComposition UI visual")?;

        // SAFETY: All objects belong to this UI thread and remain alive until
        // the DirectComposition device is dropped. `video_visual` is added as
        // the bottom child and `ui_visual` strictly above it.
        unsafe {
            target
                .SetRoot(&root_visual)
                .map_platform_error("unable to set DirectComposition target root")?;
            root_visual
                .AddVisual(&video_visual, false, None::<&IDCompositionVisual>)
                .map_platform_error("unable to add DirectComposition video visual")?;
            root_visual
                .AddVisual(&ui_visual, true, Some(&video_visual))
                .map_platform_error("unable to add DirectComposition UI visual above video visual")?;
            video_visual
                .SetContent(None::<&IUnknown>)
                .map_platform_error("unable to initialize DirectComposition video visual")?;
            dcomp_device
                .Commit()
                .map_platform_error("unable to commit initial DirectComposition visual tree")?;
        }

        let dcomp = Rc::new(DCompHandle {
            dcomp_device,
            _target: target,
            _root_visual: root_visual,
            video_visual,
            ui_visual,
            gr_context,
            window_size: Cell::new((size.width, size.height)),
        });
        DCOMP_HANDLES.with(|handles| {
            let mut handles = handles.borrow_mut();
            handles.retain(|weak| weak.strong_count() > 0);
            handles.push(Rc::downgrade(&dcomp));
        });

        let swap_chain = RefCell::new(SwapChain::new(
            Rc::clone(&dcomp),
            queue,
            &device,
            size,
            &dxgi_factory,
        )?);

        Ok(Self {
            swap_chain,
            _dcomp: dcomp,
            minimized_cleared: Cell::new(false),
        })
    }

    fn name(&self) -> &'static str {
        "d3d"
    }

    fn resize_event(
        &self,
        size: PhysicalWindowSize,
    ) -> Result<(), i_slint_core::platform::PlatformError> {
        self.swap_chain.borrow_mut().resize(size.width, size.height)
    }

    fn render(
        &self,
        window: &Window,
        _size: PhysicalWindowSize,
        callback: &dyn Fn(
            &skia_safe::Canvas,
            Option<&mut skia_safe::gpu::DirectContext>,
            u8,
        ) -> Option<DirtyRegion>,
        pre_present_callback: &RefCell<Option<Box<dyn FnMut()>>>,
    ) -> Result<DrawOutcome, i_slint_core::platform::PlatformError> {
        self.render_internal(window.is_minimized(), callback, pre_present_callback)
    }

    fn bits_per_pixel(&self) -> Result<u8, i_slint_core::platform::PlatformError> {
        let desc = unsafe { self.swap_chain.borrow().swap_chain.GetDesc() }
            .map_platform_error("error getting swap chain description")?;
        Ok(match desc.BufferDesc.Format {
            DEFAULT_SURFACE_FORMAT => 32,
            fmt => {
                return Err(
                    format!("Skia D3D Renderer: Unsupported buffer format found {fmt:?}").into(),
                );
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Surface;
    use raw_window_handle::{
        DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle, RawDisplayHandle,
        RawWindowHandle, Win32WindowHandle, WindowHandle, WindowsDisplayHandle,
    };
    use std::num::NonZeroIsize;
    use windows::core::{w, PCWSTR};
    use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, DispatchMessageW, PeekMessageW, TranslateMessage, MSG,
        PM_REMOVE, WINDOW_EX_STYLE, WS_CLIPCHILDREN, WS_CLIPSIBLINGS, WS_EX_NOACTIVATE,
        WS_EX_TOOLWINDOW, WS_POPUP,
    };

    /// Invisible top-level window used as the DirectComposition target. It is
    /// created without `WS_VISIBLE`, so it never appears on the user's desktop.
    struct InvisibleWindow {
        hwnd: HWND,
    }

    // SAFETY: The HWND is only used as an opaque Win32 handle value; all D3D
    // and DirectComposition calls happen on the thread that owns the surface.
    unsafe impl Send for InvisibleWindow {}
    unsafe impl Sync for InvisibleWindow {}

    impl Drop for InvisibleWindow {
        fn drop(&mut self) {
            // SAFETY: Called on the creating thread (the test thread).
            unsafe {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }

    impl HasWindowHandle for InvisibleWindow {
        fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
            let handle = Win32WindowHandle::new(
                NonZeroIsize::new(self.hwnd.0 as isize).expect("non-zero HWND"),
            );
            // SAFETY: The raw handle is valid for the lifetime of `self`.
            Ok(unsafe { WindowHandle::borrow_raw(RawWindowHandle::Win32(handle)) })
        }
    }

    impl HasDisplayHandle for InvisibleWindow {
        fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
            // SAFETY: Windows has a single, always-available display handle.
            Ok(unsafe {
                DisplayHandle::borrow_raw(RawDisplayHandle::Windows(WindowsDisplayHandle::new()))
            })
        }
    }

    fn create_invisible_window(width: i32, height: i32) -> InvisibleWindow {
        // SAFETY: COM initialization is reference counted; a failure (e.g.
        // already initialized with another model) is harmless for this test.
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        // SAFETY: The predefined "STATIC" window class exists without
        // registration. `WS_POPUP` without `WS_VISIBLE` keeps the window hidden.
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0),
                w!("STATIC"),
                PCWSTR::null(),
                WS_POPUP | WS_CLIPCHILDREN | WS_CLIPSIBLINGS,
                0,
                0,
                width,
                height,
                None,
                None,
                None,
                None,
            )
        }
        .expect("failed to create invisible test window");
        InvisibleWindow { hwnd }
    }

    fn pump_messages() {
        let mut message = MSG::default();
        // SAFETY: Drains this thread's Win32 message queue without blocking.
        unsafe {
            while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
    }

    fn render_test_frame(surface: &D3DSurface) {
        let callback = |canvas: &skia_safe::Canvas,
                        _gr_context: Option<&mut skia_safe::gpu::DirectContext>,
                        _age: u8| {
            // Transparent background (premultiplied alpha) + opaque colored
            // rectangle: exactly the dual-plane case the compositor serves.
            canvas.clear(skia_safe::Color4f::new(0.0, 0.0, 0.0, 0.0));
            let mut paint = skia_safe::Paint::new(skia_safe::Color4f::new(0.9, 0.25, 0.1, 1.0), None);
            paint.set_anti_alias(true);
            canvas.draw_rect(skia_safe::Rect::from_xywh(80.0, 60.0, 640.0, 360.0), &paint);
            let mut accent = skia_safe::Paint::new(skia_safe::Color4f::new(0.1, 0.7, 0.9, 1.0), None);
            accent.set_anti_alias(true);
            canvas.draw_round_rect(
                skia_safe::Rect::from_xywh(160.0, 120.0, 320.0, 180.0),
                24.0,
                24.0,
                &accent,
            );
            None
        };
        let pre_present = RefCell::new(None);
        let _ = surface
            .render_internal(false, &callback, &pre_present)
            .expect("rendering a DirectComposition frame should succeed");
    }

    type TestCompositionSwapChain = (IDXGIFactory4, ID3D12Device, ID3D12CommandQueue, IDXGISwapChain3);

    fn create_test_composition_swapchain(
        width: u32,
        height: u32,
    ) -> TestCompositionSwapChain {
        // SAFETY: Local objects only; the test owns every COM reference.
        let dxgi_factory: IDXGIFactory4 = unsafe { CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)) }
            .expect("DXGIFactory4");
        let mut device: Option<ID3D12Device> = None;
        unsafe { D3D12CreateDevice(None::<&IUnknown>, D3D_FEATURE_LEVEL_11_0, &mut device) }
            .expect("D3D12Device");
        let device = device.expect("D3D12 device was not created");
        let queue: ID3D12CommandQueue = unsafe {
            device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                ..Default::default()
            })
        }
        .expect("command queue");
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: width,
            Height: height,
            Format: DEFAULT_SURFACE_FORMAT,
            BufferCount: 2,
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Scaling: DXGI_SCALING_STRETCH,
            AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
            ..Default::default()
        };
        let swap_chain1 = unsafe {
            dxgi_factory.CreateSwapChainForComposition(&queue, &desc, None::<&IDXGIOutput>)
        }
        .expect("composition swapchain");
        let swap_chain: IDXGISwapChain3 = swap_chain1.cast().expect("IDXGISwapChain3");
        (dxgi_factory, device, queue, swap_chain)
    }

    #[test]
    fn direct_composition_surface_renders_resizes_purges_and_drops_cleanly() {
        let window = Arc::new(create_invisible_window(1280, 720));
        let context = SkiaSharedContext::default();
        let size = PhysicalWindowSize::new(1280, 720);

        let surface = D3DSurface::new(
            &context,
            window.clone(),
            window.clone(),
            size,
            None,
        )
        .expect("D3DSurface::new should create the DirectComposition visual tree");

        assert!(super::is_direct_composition_active());
        assert!(crate::is_direct_composition_active());
        assert_eq!(surface.bits_per_pixel().expect("bits per pixel"), 32);

        // 1280x720 frame with transparent background + opaque rectangle.
        render_test_frame(&surface);
        pump_messages();

        // Resize up to 2560x1440 and render again.
        surface
            .resize_event(PhysicalWindowSize::new(2560, 1440))
            .expect("resize to 2560x1440 should succeed");
        render_test_frame(&surface);
        pump_messages();

        // Minimized (0x0): resize must be ignored cleanly and rendering must
        // release GPU resources once and skip the frame.
        surface
            .resize_event(PhysicalWindowSize::new(0, 0))
            .expect("0x0 resize should be ignored cleanly");
        let callback = |_canvas: &skia_safe::Canvas,
                        _gr_context: Option<&mut skia_safe::gpu::DirectContext>,
                        _age: u8| None;
        let pre_present = RefCell::new(None);
        let _ = surface
            .render_internal(true, &callback, &pre_present)
            .expect("minimized render should be a no-op");
        let _ = surface
            .render_internal(true, &callback, &pre_present)
            .expect("second minimized render should still be a no-op");

        // Restore to 1280x720, render, and purge caches while the surface lives.
        surface
            .resize_event(PhysicalWindowSize::new(1280, 720))
            .expect("resize back to 1280x720 should succeed");
        render_test_frame(&surface);
        pump_messages();
        crate::purge_gpu_caches();
        render_test_frame(&surface);

        // Viewport positioning/clipping API must accept sub-rects and full-window rects.
        super::set_video_viewport_rect(96.0, 54.0, 1088.0, 612.0);
        super::set_video_viewport_rect(0.0, 0.0, 1280.0, 720.0);
        super::set_video_viewport_rect(0.0, 0.0, 0.0, 0.0);

        // Null pointer must be rejected without touching COM.
        assert!(super::set_video_swapchain(0).is_err());

        // Attach a real composition swap chain as if it were libmpv's
        // `display-swapchain`, then release our own reference first and
        // detach via `clear_video_swapchain` (which must not double-free).
        {
            let (factory, device, queue, swap_chain) = create_test_composition_swapchain(1280, 720);
            let raw_swapchain = Interface::as_raw(&swap_chain) as usize;
            super::set_video_swapchain(raw_swapchain)
                .expect("attaching a live IDXGISwapChain1 pointer should succeed");
            drop(swap_chain);
            drop(queue);
            drop(device);
            drop(factory);
            super::clear_video_swapchain();
            // Clearing twice is a harmless no-op.
            super::clear_video_swapchain();
        }

        // Drop the surface: SwapChain::drop must flush, wait fences, detach
        // visuals, wait for the compositor commit and close the fence event.
        drop(surface);
        assert!(!super::is_direct_composition_active());
        assert!(!crate::is_direct_composition_active());
        pump_messages();
    }

    #[test]
    fn direct_composition_bgra_swapchain_preserves_red_and_blue_channels() {
        let window = Arc::new(create_invisible_window(64, 64));
        let context = SkiaSharedContext::default();
        let size = PhysicalWindowSize::new(64, 64);
        let surface = D3DSurface::new(
            &context,
            window.clone(),
            window.clone(),
            size,
            None,
        )
        .expect("D3DSurface::new should create the DirectComposition visual tree");

        let readback = RefCell::new([0u8; 4]);
        let read_ok = Cell::new(false);
        let callback = |canvas: &skia_safe::Canvas,
                        mut gr_context: Option<&mut skia_safe::gpu::DirectContext>,
                        _age: u8| {
            canvas.clear(skia_safe::Color4f::new(0.0, 0.0, 0.0, 0.0));
            // Pure red over the whole swap chain back buffer. If the surface's
            // ColorType disagreed with DXGI_FORMAT_B8G8R8A8_UNORM, Skia would
            // write red into the blue byte and readback would see pure blue.
            let paint = skia_safe::Paint::new(skia_safe::Color4f::new(1.0, 0.0, 0.0, 1.0), None);
            canvas.draw_rect(skia_safe::Rect::from_xywh(0.0, 0.0, 64.0, 64.0), &paint);
            if let Some(ctx) = gr_context.as_mut() {
                ctx.flush(None);
            }
            let info = skia_safe::ImageInfo::new(
                (1, 1),
                skia_safe::ColorType::RGBA8888,
                skia_safe::AlphaType::Unpremul,
                None,
            );
            let mut pixel = [0u8; 4];
            let ok = canvas.read_pixels(&info, &mut pixel, 4, (32, 32));
            *readback.borrow_mut() = pixel;
            read_ok.set(ok);
            None
        };
        let pre_present = RefCell::new(None);
        let _ = surface
            .render_internal(false, &callback, &pre_present)
            .expect("rendering the BGRA channel-order probe frame should succeed");
        assert!(
            read_ok.get(),
            "Skia should be able to read back from the D3D12 BGRA8 render target"
        );
        assert_eq!(
            *readback.borrow(),
            [255, 0, 0, 255],
            "pure red rgb(255,0,0) must not come back as blue rgb(0,0,255)"
        );
        drop(surface);
        pump_messages();
    }
}
