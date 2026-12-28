use std::ffi::CStr;
use std::mem::ManuallyDrop;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ash::vk;
use raw_window_handle::{HasDisplayHandle, HasWindowHandle};

use super::framegen::{self, FrameGen, FrameGenOptions};
use super::lateness::{self, Lateness, ScreenTimes};
use super::vulkan_overlay::OverlayPainter;
use super::{place_configured, GpuScreen, Overlay, PictureEffect, PresentError, Presenter, ScreenFilter, ScreenImage, ScreenLayout, ScreenOrientation, ScreenSpacing, Shown, Stereo, StereoMode, Viewport};
use crate::raster::hardware::{can_render, render_device};
use crate::SharedDevice;
use zakuro_common::display_lock::Held;

const VERTEX_SPIRV: &[u8] = include_bytes!("../../shaders/present.vert.spv");
const FRAGMENT_SPIRV: &[u8] = include_bytes!("../../shaders/present.frag.spv");
const STEREO_FRAGMENT_SPIRV: &[u8] = include_bytes!("../../shaders/present_stereo.frag.spv");

// push constant layout must match present.vert and present.frag
const VERT_CONSTANTS_OFFSET: u32 = 0;

const FRAG_CONSTANTS_OFFSET: u32 = 16;

const CONSTANTS: u32 = 44;
const STEREO_CONSTANTS: u32 = 88;

fn frames_in_flight(third: bool, deep: bool) -> usize {
    2 + usize::from(third) + usize::from(deep)
}

fn image_count(capabilities: &vk::SurfaceCapabilitiesKHR, spare: bool, third_frame: bool, deep: bool) -> u32 {
    let wanted = capabilities.min_image_count + u32::from(spare) + u32::from(third_frame) + 2 * u32::from(deep);
    if capabilities.max_image_count > 0 { wanted.min(capabilities.max_image_count) } else { wanted }
}

const REFRESH_EVERY: u32 = 64;

#[derive(Debug, Clone, Default)]
pub struct PresentWaits {
    pub gpu_fence: Duration,
    pub swapchain_image: Duration,
}

#[derive(Clone, Copy)]
pub(super) struct Turn {
    quarters: u32,
    pub(super) canvas: vk::Extent2D,
}

impl Turn {
    fn new(transform: vk::SurfaceTransformFlagsKHR, canvas: vk::Extent2D) -> Turn {
        let quarters = match transform {
            vk::SurfaceTransformFlagsKHR::ROTATE_90 => 1,
            vk::SurfaceTransformFlagsKHR::ROTATE_180 => 2,
            vk::SurfaceTransformFlagsKHR::ROTATE_270 => 3,
            _ => 0,
        };
        Turn { quarters, canvas }
    }

    fn degrees(self) -> i32 {
        self.quarters as i32 * 90
    }

    pub(super) fn target(self) -> vk::Extent2D {
        let vk::Extent2D { width, height } = self.canvas;
        if self.quarters % 2 == 1 { vk::Extent2D { width: height, height: width } } else { self.canvas }
    }

    pub(super) fn point(self, [x, y]: [f32; 2]) -> [f32; 2] {
        let (width, height) = (self.canvas.width as f32, self.canvas.height as f32);
        match self.quarters {
            1 => [height - y, x],
            2 => [width - x, height - y],
            3 => [y, width - x],
            _ => [x, y],
        }
    }

    fn viewport(self, viewport: Viewport) -> Viewport {
        let (canvas_width, canvas_height) = (self.canvas.width as f32, self.canvas.height as f32);
        let Viewport { x, y, width, height } = viewport;
        match self.quarters {
            1 => Viewport { x: canvas_height - y - height, y: x, width: height, height: width },
            2 => Viewport { x: canvas_width - x - width, y: canvas_height - y - height, width, height },
            3 => Viewport { x: y, y: canvas_width - x - width, width: height, height: width },
            _ => viewport,
        }
    }

    pub(super) fn scissor(self, [left, top, right, bottom]: [u32; 4]) -> vk::Rect2D {
        let vk::Extent2D { width, height } = self.canvas;
        let [left, top, right, bottom] = match self.quarters {
            1 => [height - bottom, left, height - top, right],
            2 => [width - right, height - bottom, width - left, height - top],
            3 => [top, width - right, bottom, width - left],
            _ => [left, top, right, bottom],
        };
        vk::Rect2D {
            offset: vk::Offset2D { x: left as i32, y: top as i32 },
            extent: vk::Extent2D { width: right - left, height: bottom - top },
        }
    }
}

fn presentation_transform(capabilities: &vk::SurfaceCapabilitiesKHR, turns: bool) -> vk::SurfaceTransformFlagsKHR {
    let turned = Turn::new(capabilities.current_transform, vk::Extent2D::default()).quarters != 0;
    if turns && turned && capabilities.supported_transforms.contains(capabilities.current_transform) {
        capabilities.current_transform
    } else if capabilities.supported_transforms.contains(vk::SurfaceTransformFlagsKHR::IDENTITY) {
        vk::SurfaceTransformFlagsKHR::IDENTITY
    } else {
        capabilities.current_transform
    }
}

fn surface_extent(capabilities: &vk::SurfaceCapabilitiesKHR, window: (u32, u32)) -> vk::Extent2D {
    if capabilities.current_extent.width != u32::MAX {
        return capabilities.current_extent;
    }
    let (least, most) = (capabilities.min_image_extent, capabilities.max_image_extent);
    vk::Extent2D { width: window.0.clamp(least.width, most.width), height: window.1.clamp(least.height, most.height) }
}

fn swapchain_fits(
    capabilities: &vk::SurfaceCapabilitiesKHR,
    window: (u32, u32),
    extent: vk::Extent2D,
    transform: vk::SurfaceTransformFlagsKHR,
) -> bool {
    surface_extent(capabilities, window) == extent && capabilities.current_transform == transform
}

#[cfg(test)]
mod resize_tests {
    use super::*;

    #[test]
    fn only_a_changed_size_or_transform_rebuilds() {
        let turned = vk::SurfaceTransformFlagsKHR::ROTATE_90;
        let size = vk::Extent2D { width: 1920, height: 1080 };
        let surface = vk::SurfaceCapabilitiesKHR { current_extent: size, current_transform: turned, ..Default::default() };
        assert!(swapchain_fits(&surface, (1920, 1080), size, turned));
        assert!(!swapchain_fits(&surface, (1920, 1080), vk::Extent2D { width: 1920, height: 1000 }, turned));
        assert!(!swapchain_fits(&surface, (1920, 1080), size, vk::SurfaceTransformFlagsKHR::ROTATE_270));
        let follows = vk::SurfaceCapabilitiesKHR {
            current_extent: vk::Extent2D { width: u32::MAX, height: u32::MAX },
            max_image_extent: vk::Extent2D { width: 4096, height: 4096 },
            current_transform: turned,
            ..Default::default()
        };
        assert!(swapchain_fits(&follows, (1920, 1080), size, turned));
        assert!(!swapchain_fits(&follows, (1280, 720), size, turned));
    }
}

#[cfg(test)]
mod rotation_tests {
    use super::*;

    #[test]
    fn window_coordinates_leave_panel_rotation_to_compositor() {
        for rotation in [
            vk::SurfaceTransformFlagsKHR::IDENTITY,
            vk::SurfaceTransformFlagsKHR::ROTATE_90,
            vk::SurfaceTransformFlagsKHR::ROTATE_180,
            vk::SurfaceTransformFlagsKHR::ROTATE_270,
        ] {
            let capabilities = vk::SurfaceCapabilitiesKHR::default()
                .supported_transforms(vk::SurfaceTransformFlagsKHR::IDENTITY | rotation)
                .current_transform(rotation);
            assert!(presentation_transform(&capabilities, false) == vk::SurfaceTransformFlagsKHR::IDENTITY);
            assert!(presentation_transform(&capabilities, true) == rotation);
        }
    }

    #[test]
    fn does_not_request_an_unsupported_transform() {
        let capabilities = vk::SurfaceCapabilitiesKHR::default()
            .supported_transforms(vk::SurfaceTransformFlagsKHR::INHERIT)
            .current_transform(vk::SurfaceTransformFlagsKHR::INHERIT);
        for turns in [false, true] {
            assert!(presentation_transform(&capabilities, turns) == vk::SurfaceTransformFlagsKHR::INHERIT);
        }
        let upright_only = vk::SurfaceCapabilitiesKHR::default()
            .supported_transforms(vk::SurfaceTransformFlagsKHR::IDENTITY)
            .current_transform(vk::SurfaceTransformFlagsKHR::ROTATE_90);
        assert!(presentation_transform(&upright_only, true) == vk::SurfaceTransformFlagsKHR::IDENTITY);
    }
}

const WHOLE: [f32; 8] = [0.0, 0.0, 1.0, 1.0, 0.0, 0.0, 1.0, 1.0];

#[derive(Clone, Copy)]
enum Source {
    Nothing,
    Own,
    Gpu(GpuScreen),
}

pub(super) fn fail(message: impl Into<String>) -> PresentError {
    PresentError::Backend(message.into())
}

pub(super) fn vk_fail(context: &str) -> impl Fn(vk::Result) -> PresentError + '_ {
    move |error| PresentError::Backend(format!("{context}: {error}"))
}

struct Screen {
    width: u32,
    height: u32,
    image: vk::Image,
    memory: vk::DeviceMemory,
    view: vk::ImageView,
    staging: vk::Buffer,
    staging_memory: vk::DeviceMemory,
    staging_mapping: *mut u8,
    staging_size: vk::DeviceSize,
    descriptor: vk::DescriptorSet,
    initialized: bool,
    dirty: bool,
    showing: bool,
}

pub struct VulkanPresenter {
    _entry: ash::Entry,
    instance: ash::Instance,
    surface_instance: ash::khr::surface::Instance,
    surface: vk::SurfaceKHR,

    physical_device: vk::PhysicalDevice,
    memory_properties: vk::PhysicalDeviceMemoryProperties,
    device: ash::Device,
    queue_family: u32,
    queue: vk::Queue,

    swapchain_device: ash::khr::swapchain::Device,
    timing: Option<ash::google::display_timing::Device>,
    present_id: u32,
    shown_at: Vec<u64>,
    lateness: Lateness,
    screen_times: ScreenTimes,
    refresh_ns: u64,
    ask_refresh: bool,
    swapchain: vk::SwapchainKHR,
    surface_format: vk::SurfaceFormatKHR,
    extent: vk::Extent2D,
    image_views: Vec<vk::ImageView>,
    framebuffers: Vec<vk::Framebuffer>,

    render_pass: vk::RenderPass,
    descriptor_layout: vk::DescriptorSetLayout,
    descriptor_pool: vk::DescriptorPool,
    pipeline_layout: vk::PipelineLayout,
    pipeline: vk::Pipeline,
    stereo_layout: vk::DescriptorSetLayout,
    stereo_pipeline_layout: vk::PipelineLayout,
    stereo_pipeline: vk::Pipeline,
    faded_pipeline_layout: vk::PipelineLayout,
    faded_pipeline: vk::Pipeline,
    stereo_sets: Vec<vk::DescriptorSet>,
    sampler: vk::Sampler,
    gpu_sets: Vec<[vk::DescriptorSet; 3]>,
    shared: Option<Arc<SharedDevice>>,
    waits: bool,
    vsync: bool,
    short_queue: bool,
    third_frame: bool,
    deep_queue: bool,
    rotated: bool,
    pre_rotate: bool,
    built_turning: bool,
    turn: Turn,

    command_pool: vk::CommandPool,
    command_buffers: Vec<vk::CommandBuffer>,
    image_available: Vec<vk::Semaphore>,
    render_finished: Vec<vk::Semaphore>,
    in_flight: Vec<vk::Fence>,
    frame: usize,
    frames: usize,
    waited: PresentWaits,

    screens: [Screen; 3],
    overlay: Option<OverlayPainter>,
    window: (u32, u32),
    arrangement: ScreenLayout,
    orientation: ScreenOrientation,
    top_width: f32,
    filter: ScreenFilter,
    integer: bool,
    effect: PictureEffect,
    effect_strength: f32,
    background: [f32; 3],
    custom: Option<(vk::PipelineLayout, vk::Pipeline)>,
    stereo: Stereo,
    stretch: bool,
    swap_screens: bool,
    spacing: ScreenSpacing,
    stale: bool,
    resized: bool,
    built_transform: vk::SurfaceTransformFlagsKHR,
    frame_generation: Option<FrameGenOptions>,
    framegen: Option<FrameGen>,
    framegen_failed: bool,
    framegen_prebuilt: bool,
}

impl VulkanPresenter {
    pub fn set_geometry(&mut self, stretch: bool, swap_screens: bool, spacing: ScreenSpacing) {
        self.stretch = stretch;
        self.swap_screens = swap_screens;
        self.spacing = spacing;
    }

    pub fn set_picture_effect(&mut self, effect: PictureEffect, strength: f32) {
        self.effect = effect;
        self.effect_strength = if strength.is_finite() { strength.clamp(0.0, 1.0) } else { 0.0 };
    }
    pub fn set_background(&mut self, rgb: [f32; 3]) {
        self.background = rgb.map(|c| if c.is_finite() { c.clamp(0.0, 1.0) } else { 0.0 });
    }
    pub fn set_custom_shader(&mut self, spirv: Option<&[u32]>) -> Result<(), PresentError> {
        let custom = match spirv {
            Some(words) => {
                let bytes: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
                Some(create_pipeline(&self.device, self.render_pass, self.descriptor_layout, &bytes, CONSTANTS, false)?)
            }
            None => None,
        };
        if let Some((layout, pipeline)) = std::mem::replace(&mut self.custom, custom) {
            unsafe {
                let _ = self.device.device_wait_idle();
                self.device.destroy_pipeline(pipeline, None);
                self.device.destroy_pipeline_layout(layout, None);
            }
        }
        Ok(())
    }
    pub fn new(
        window: &(impl HasDisplayHandle + HasWindowHandle),
        size: (u32, u32),
    ) -> Result<VulkanPresenter, PresentError> {
        let entry = crate::instance::entry()
            .map_err(|e| fail(format!("no Vulkan loader: {e}")))?;
        Self::with_entry(window, size, entry)
    }

    // the caller must keep the external library behind the entry until every presenter and renderer is gone
    pub fn with_entry(
        window: &(impl HasDisplayHandle + HasWindowHandle),
        size: (u32, u32),
        entry: ash::Entry,
    ) -> Result<VulkanPresenter, PresentError> {
        Self::build(window, size, entry, None)
    }

    pub fn with_device(
        window: &(impl HasDisplayHandle + HasWindowHandle),
        size: (u32, u32),
        device: Arc<SharedDevice>,
    ) -> Result<VulkanPresenter, PresentError> {
        Self::build(window, size, device._entry.clone(), Some(device))
    }

    fn build(
        window: &(impl HasDisplayHandle + HasWindowHandle),
        size: (u32, u32),
        entry: ash::Entry,
        given: Option<Arc<SharedDevice>>,
    ) -> Result<VulkanPresenter, PresentError> {
        let display = window
            .display_handle()
            .map_err(|e| fail(format!("no display handle: {e}")))?;
        let window_handle = window
            .window_handle()
            .map_err(|e| fail(format!("no window handle: {e}")))?;

        let application = vk::ApplicationInfo::default()
            .application_name(c"Zakuro")
            .application_version(vk::make_api_version(0, 0, 1, 0))
            .engine_name(c"Zakuro")
            .api_version(vk::API_VERSION_1_3);

        let extensions = ash_window::enumerate_required_extensions(display.as_raw())
            .map_err(vk_fail("querying surface extensions"))?
            .to_vec();

        let instance = match given.as_deref() {
            Some(given) => given.instance.clone(),
            None => crate::instance::new(&entry, &application, &extensions)
                .map_err(vk_fail("creating the instance"))?,
        };

        let surface_instance = ash::khr::surface::Instance::new(&entry, &instance);
        let surface = unsafe {
            ash_window::create_surface(
                &entry,
                &instance,
                display.as_raw(),
                window_handle.as_raw(),
                None,
            )
        }
        .map_err(vk_fail("creating the surface"))?;

        let (physical_device, queue_family) = match given.as_deref() {
            Some(given) => {
                let supported = unsafe {
                    surface_instance.get_physical_device_surface_support(given.physical, given.family, surface)
                };
                if !supported.unwrap_or(false) {
                    unsafe { surface_instance.destroy_surface(surface, None) };
                    return Err(fail("the device cannot present to this window"));
                }
                (given.physical, given.family)
            }
            None => pick_device(&instance, &surface_instance, surface)?,
        };

        let properties = unsafe { instance.get_physical_device_properties(physical_device) };
        let name = unsafe { CStr::from_ptr(properties.device_name.as_ptr()) };

        let memory_properties =
            unsafe { instance.get_physical_device_memory_properties(physical_device) };

        let copy = std::env::var_os("ZAKURO_COPY_SCREENS").is_some();
        let swapchain_extension = [ash::khr::swapchain::NAME.as_ptr()];
        let shared = if given.is_some() {
            given
        } else if copy || !can_render(&instance, physical_device, queue_family) {
            None
        } else {
            render_device(&entry, &instance, physical_device, queue_family, &swapchain_extension)
                .inspect_err(|error| log::warn!("could not make a device to share with the renderer, {error}"))
                .ok()
                .map(Arc::new)
        };
        let shared = ManuallyDrop::new(shared);
        let device = match shared.as_deref() {
            Some(shared) => shared.device.clone(),
            None => {
                let priorities = [1.0f32];
                let queue_info = [vk::DeviceQueueCreateInfo::default()
                    .queue_family_index(queue_family)
                    .queue_priorities(&priorities)];
                let mut extensions = swapchain_extension.to_vec();
                extensions.extend(crate::instance::portability_subset(&instance, physical_device).map(CStr::as_ptr));
                extensions.extend(crate::instance::display_timing(&instance, physical_device).map(CStr::as_ptr));
                let device_info = vk::DeviceCreateInfo::default()
                    .queue_create_infos(&queue_info)
                    .enabled_extension_names(&extensions);
                unsafe { instance.create_device(physical_device, &device_info, None) }
                    .map_err(vk_fail("creating the device"))?
            }
        };
        let queue = unsafe { device.get_device_queue(queue_family, 0) };
        let sharing = if shared.is_some() { ", the renderer's device too" } else { "" };
        log::info!("Vulkan on {}{sharing}", name.to_string_lossy());

        let swapchain_device = ash::khr::swapchain::Device::new(&instance, &device);
        let timing = crate::instance::display_timing(&instance, physical_device).map(|_| ash::google::display_timing::Device::new(&instance, &device));
        let surface_format = choose_format(&surface_instance, physical_device, surface)?;
        let render_pass = create_render_pass(&device, surface_format.format)?;

        let descriptor_layout = create_descriptor_layout(&device, 1)?;
        let (pipeline_layout, pipeline) =
            create_pipeline(&device, render_pass, descriptor_layout, FRAGMENT_SPIRV, CONSTANTS, false)?;
        let (faded_pipeline_layout, faded_pipeline) =
            create_pipeline(&device, render_pass, descriptor_layout, FRAGMENT_SPIRV, CONSTANTS, true)?;
        let stereo_layout = create_descriptor_layout(&device, 2)?;
        let (stereo_pipeline_layout, stereo_pipeline) =
            create_pipeline(&device, render_pass, stereo_layout, STEREO_FRAGMENT_SPIRV, STEREO_CONSTANTS, false)?;
        let srgb = matches!(surface_format.format, vk::Format::B8G8R8A8_SRGB | vk::Format::R8G8B8A8_SRGB);
        let third_frame = crate::perf::third_frame_in_flight();
        let frames = frames_in_flight(third_frame, true);
        let overlay = OverlayPainter::new(&device, render_pass, frames, srgb)?;

        let sampler = unsafe {
            device.create_sampler(
                &vk::SamplerCreateInfo::default()
                    .mag_filter(vk::Filter::LINEAR)
                    .min_filter(vk::Filter::LINEAR)
                    .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE),
                None,
            )
        }
        .map_err(vk_fail("creating the sampler"))?;

        let (descriptor_pool, gpu_sets, stereo_sets) = create_frame_sets(&device, descriptor_layout, stereo_layout, frames)?;

        let command_pool = unsafe {
            device.create_command_pool(
                &vk::CommandPoolCreateInfo::default()
                    .queue_family_index(queue_family)
                    .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER),
                None,
            )
        }
        .map_err(vk_fail("creating the command pool"))?;

        let command_buffers = unsafe {
            device.allocate_command_buffers(
                &vk::CommandBufferAllocateInfo::default()
                    .command_pool(command_pool)
                    .level(vk::CommandBufferLevel::PRIMARY)
                    .command_buffer_count(frames as u32),
            )
        }
        .map_err(vk_fail("allocating command buffers"))?;

        let mut image_available = Vec::with_capacity(frames);
        let mut render_finished = Vec::with_capacity(frames);
        let mut in_flight = Vec::with_capacity(frames);
        for _ in 0..frames {
            let semaphore_info = vk::SemaphoreCreateInfo::default();
            image_available.push(
                unsafe { device.create_semaphore(&semaphore_info, None) }
                    .map_err(vk_fail("creating a semaphore"))?,
            );
            render_finished.push(
                unsafe { device.create_semaphore(&semaphore_info, None) }
                    .map_err(vk_fail("creating a semaphore"))?,
            );
            in_flight.push(
                unsafe {
                    device.create_fence(
                        &vk::FenceCreateInfo::default().flags(vk::FenceCreateFlags::SIGNALED),
                        None,
                    )
                }
                .map_err(vk_fail("creating a fence"))?,
            );
        }

        let screens = [
            Screen::new(
                &device,
                &memory_properties,
                descriptor_pool,
                descriptor_layout,
                sampler,
                frames,
                400,
                240,
            )?,
            Screen::new(
                &device,
                &memory_properties,
                descriptor_pool,
                descriptor_layout,
                sampler,
                frames,
                320,
                240,
            )?,
            Screen::new(
                &device,
                &memory_properties,
                descriptor_pool,
                descriptor_layout,
                sampler,
                frames,
                400,
                240,
            )?,
        ];

        let mut presenter = VulkanPresenter {
            _entry: entry,
            instance,
            surface_instance,
            surface,
            physical_device,
            memory_properties,
            device,
            queue_family,
            queue,
            swapchain_device,
            timing,
            present_id: 0,
            shown_at: Vec::new(),
            lateness: Lateness::default(),
            screen_times: ScreenTimes::default(),
            refresh_ns: 0,
            ask_refresh: false,
            swapchain: vk::SwapchainKHR::null(),
            surface_format,
            extent: vk::Extent2D {
                width: size.0,
                height: size.1,
            },
            image_views: Vec::new(),
            framebuffers: Vec::new(),
            render_pass,
            descriptor_layout,
            descriptor_pool,
            pipeline_layout,
            pipeline,
            stereo_layout,
            stereo_pipeline_layout,
            stereo_pipeline,
            faded_pipeline_layout,
            faded_pipeline,
            stereo_sets,
            sampler,
            gpu_sets,
            shared: ManuallyDrop::into_inner(shared),
            waits: true,
            vsync: false,
            short_queue: false,
            third_frame,
            deep_queue: false,
            rotated: false,
            pre_rotate: crate::perf::pre_rotate(),
            built_turning: false,
            turn: Turn::new(vk::SurfaceTransformFlagsKHR::IDENTITY, vk::Extent2D::default()),
            command_pool,
            command_buffers,
            image_available,
            render_finished,
            in_flight,
            frame: 0,
            frames: frames_in_flight(third_frame, false),
            waited: PresentWaits::default(),
            screens,
            overlay: Some(overlay),
            window: size,
            arrangement: ScreenLayout::default(),
            orientation: ScreenOrientation::default(),
            top_width: super::TOP_WIDTH,
            filter: ScreenFilter::default(),
            integer: false,
            effect: PictureEffect::None,
            effect_strength: 0.0,
            background: [0.0; 3],
            custom: None,
            stereo: Stereo::default(),
            stretch: false,
            swap_screens: false,
            spacing: ScreenSpacing::default(),
            stale: false,
            resized: false,
            built_transform: vk::SurfaceTransformFlagsKHR::default(),
            frame_generation: None,
            framegen: None,
            framegen_failed: false,
            framegen_prebuilt: false,
        };

        presenter.build_swapchain()?;
        Ok(presenter)
    }

    fn build_swapchain(&mut self) -> Result<(), PresentError> {
        let capabilities = unsafe {
            self.surface_instance
                .get_physical_device_surface_capabilities(self.physical_device, self.surface)
        }
        .map_err(vk_fail("querying surface capabilities"))?;

        let extent = surface_extent(&capabilities, self.window);

        if extent.width == 0 || extent.height == 0 {
            self.extent = extent;
            return Ok(());
        }

        let frames = frames_in_flight(self.third_frame, self.deep_queue);
        let image_count = image_count(&capabilities, !(self.vsync && self.short_queue), self.third_frame, self.deep_queue);
        let transform = presentation_transform(&capabilities, self.turning());
        let turn = Turn::new(transform, extent);
        let target = turn.target();

        let present_modes = unsafe {
            self.surface_instance
                .get_physical_device_surface_present_modes(self.physical_device, self.surface)
        }
        .map_err(vk_fail("querying present modes"))?;
        let wanted = match std::env::var("ZAKURO_PRESENT_MODE").as_deref() {
            Ok("fifo") => vec![vk::PresentModeKHR::FIFO],
            Ok("immediate") => vec![vk::PresentModeKHR::IMMEDIATE],
            Ok("mailbox") => vec![vk::PresentModeKHR::MAILBOX],
            _ if self.vsync => vec![vk::PresentModeKHR::FIFO],
            _ => vec![vk::PresentModeKHR::MAILBOX, vk::PresentModeKHR::FIFO],
        };
        let present_mode = wanted.into_iter().find(|mode| present_modes.contains(mode)).unwrap_or(vk::PresentModeKHR::FIFO);
        self.waits = present_mode == vk::PresentModeKHR::FIFO;
        {
            let name = |mode: vk::PresentModeKHR| match mode {
                vk::PresentModeKHR::FIFO => "fifo".to_owned(),
                vk::PresentModeKHR::MAILBOX => "mailbox".to_owned(),
                vk::PresentModeKHR::IMMEDIATE => "immediate".to_owned(),
                vk::PresentModeKHR::FIFO_RELAXED => "fifo relaxed".to_owned(),
                other => format!("mode {}", other.as_raw()),
            };
            let all: Vec<String> = present_modes.iter().copied().map(name).collect();
            log::info!("presenting in {} mode, of {}, {} images (min {}), {} frames in flight, turned {} degrees", name(present_mode), all.join(", "), image_count, capabilities.min_image_count, frames, turn.degrees());
        }

        let old = self.swapchain;
        let info = vk::SwapchainCreateInfoKHR::default()
            .surface(self.surface)
            .min_image_count(image_count)
            .image_format(self.surface_format.format)
            .image_color_space(self.surface_format.color_space)
            .image_extent(target)
            .image_array_layers(1)
            .image_usage(vk::ImageUsageFlags::COLOR_ATTACHMENT)
            .image_sharing_mode(vk::SharingMode::EXCLUSIVE)
            .pre_transform(transform)
            .composite_alpha(vk::CompositeAlphaFlagsKHR::OPAQUE)
            .present_mode(present_mode)
            .clipped(true)
            .old_swapchain(old);

        let swapchain = unsafe { self.swapchain_device.create_swapchain(&info, None) }
            .map_err(vk_fail("creating the swapchain"))?;

        self.destroy_swapchain_resources();
        if old != vk::SwapchainKHR::null() {
            unsafe { self.swapchain_device.destroy_swapchain(old, None) };
        }

        self.swapchain = swapchain;
        self.frames = frames;
        self.frame %= frames;
        self.extent = extent;
        self.built_transform = capabilities.current_transform;
        self.rotated = transform != capabilities.current_transform;
        self.built_turning = self.turning();
        self.turn = turn;

        let images = unsafe { self.swapchain_device.get_swapchain_images(swapchain) }
            .map_err(vk_fail("getting swapchain images"))?;

        for image in images {
            let view = unsafe {
                self.device.create_image_view(
                    &vk::ImageViewCreateInfo::default()
                        .image(image)
                        .view_type(vk::ImageViewType::TYPE_2D)
                        .format(self.surface_format.format)
                        .subresource_range(
                            vk::ImageSubresourceRange::default()
                                .aspect_mask(vk::ImageAspectFlags::COLOR)
                                .level_count(1)
                                .layer_count(1),
                        ),
                    None,
                )
            }
            .map_err(vk_fail("creating a swapchain image view"))?;

            let attachments = [view];
            let framebuffer = unsafe {
                self.device.create_framebuffer(
                    &vk::FramebufferCreateInfo::default()
                        .render_pass(self.render_pass)
                        .attachments(&attachments)
                        .width(target.width)
                        .height(target.height)
                        .layers(1),
                    None,
                )
            }
            .map_err(vk_fail("creating a framebuffer"))?;

            self.image_views.push(view);
            self.framebuffers.push(framebuffer);
        }

        self.stale = false;
        Ok(())
    }

    fn turning(&self) -> bool {
        self.pre_rotate && self.stereo.mode != StereoMode::Interlaced && self.effect != PictureEffect::Custom
    }

    pub fn take_waits(&mut self) -> PresentWaits {
        std::mem::take(&mut self.waited)
    }

    fn destroy_swapchain_resources(&mut self) {
        unsafe {
            for framebuffer in self.framebuffers.drain(..) {
                self.device.destroy_framebuffer(framebuffer, None);
            }
            for view in self.image_views.drain(..) {
                self.device.destroy_image_view(view, None);
            }
        }
    }

    fn upload(&mut self, index: usize, image: &ScreenImage<'_>) -> Result<(), PresentError> {
        if self.screens[index].width != image.width || self.screens[index].height != image.height
        {
            unsafe { self.device.device_wait_idle() }.map_err(vk_fail("waiting for idle"))?;
            let old = std::mem::replace(
                &mut self.screens[index],
                Screen::new(
                    &self.device,
                    &self.memory_properties,
                    self.descriptor_pool,
                    self.descriptor_layout,
                    self.sampler,
                    self.in_flight.len(),
                    image.width,
                    image.height,
                )?,
            );
            old.destroy(&self.device, self.descriptor_pool);
        }

        let screen = &mut self.screens[index];
        let bytes = (image.width * image.height * 4) as usize;
        let count = bytes.min(image.pixels.len());
        // SAFETY: this frame's part of the staging buffer is free: its fence was waited on first
        unsafe {
            std::ptr::copy_nonoverlapping(image.pixels.as_ptr(), screen.staging_mapping.add(self.frame * bytes), count);
        }
        screen.dirty = true;
        screen.showing = true;
        Ok(())
    }

    pub fn shared_device(&self) -> Option<Arc<SharedDevice>> {
        self.shared.clone()
    }

    pub fn detach_surface(&mut self) {
        unsafe {
            let _ = self.device.device_wait_idle();
            self.destroy_swapchain_resources();
            if self.swapchain != vk::SwapchainKHR::null() {
                self.swapchain_device.destroy_swapchain(self.swapchain, None);
                self.swapchain = vk::SwapchainKHR::null();
            }
            self.surface_instance.destroy_surface(self.surface, None);
            self.surface = vk::SurfaceKHR::null();
        }
        self.stale = true;
    }

    pub fn attach_surface(
        &mut self,
        window: &(impl HasDisplayHandle + HasWindowHandle),
        size: (u32, u32),
    ) -> Result<(), PresentError> {
        let display = window.display_handle().map_err(|e| fail(format!("no display handle: {e}")))?;
        let handle = window.window_handle().map_err(|e| fail(format!("no window handle: {e}")))?;
        let surface = unsafe {
            ash_window::create_surface(&self._entry, &self.instance, display.as_raw(), handle.as_raw(), None)
        }
        .map_err(vk_fail("creating the surface"))?;
        let supported = unsafe {
            self.surface_instance.get_physical_device_surface_support(self.physical_device, self.queue_family, surface)
        }
        .unwrap_or(false);
        let format = choose_format(&self.surface_instance, self.physical_device, surface);
        let same = format.is_ok_and(|f| f.format == self.surface_format.format && f.color_space == self.surface_format.color_space);
        if !supported || !same {
            unsafe { self.surface_instance.destroy_surface(surface, None) };
            return Err(fail("the new window needs a different device or format"));
        }
        self.surface = surface;
        self.window = (size.0.max(1), size.1.max(1));
        self.stale = true;
        Ok(())
    }

    pub fn set_vsync(&mut self, vsync: bool) {
        if self.vsync != vsync {
            self.vsync = vsync;
            self.stale = true;
        }
    }

    pub fn set_short_queue(&mut self, short: bool) {
        if self.short_queue != short {
            self.short_queue = short;
            self.stale = true;
        }
    }

    pub fn set_deep_queue(&mut self, deep: bool) {
        if self.deep_queue != deep {
            self.deep_queue = deep;
            self.stale = true;
        }
    }

    pub fn panel_hz(&self) -> Option<f64> {
        self.screen_times.panel_hz()
    }

    pub fn take_held(&mut self) -> Held {
        self.screen_times.take_held()
    }

    pub fn refresh_hz(&self) -> Option<f64> {
        (self.refresh_ns > 0).then(|| 1e9 / self.refresh_ns as f64)
    }

    pub fn set_period(&mut self, period: Option<std::time::Duration>) {
        self.lateness.set_period(period.filter(|_| self.waits), self.present_id);
    }

    pub fn set_frame_generation(&mut self, options: Option<&FrameGenOptions>) {
        if self.frame_generation.as_ref() != options {
            self.frame_generation = options.cloned();
        }
    }

    pub fn frame_generation_failed(&self) -> bool {
        self.framegen_failed
    }

    fn make_framegen(&self, options: &FrameGenOptions, width: u32, height: u32) -> Result<FrameGen, String> {
        let on = framegen::Device {
            entry: &self._entry,
            instance: &self.instance,
            physical: self.physical_device,
            device: &self.device,
            family: self.queue_family,
            queue: self.queue,
            memory: &self.memory_properties,
        };
        FrameGen::new(on, options, width, height)
    }

    pub fn prebuild_frame_generation(&mut self, options: &FrameGenOptions, width: u32, height: u32) {
        if self.framegen.is_some() || self.framegen_failed || self.shared.is_none() {
            return;
        }
        let started = std::time::Instant::now();
        match self.make_framegen(options, width, height) {
            Ok(made) => {
                log::info!("frame generation: prebuilt before the first frame in {:.1} ms", started.elapsed().as_secs_f64() * 1e3);
                (self.framegen, self.framegen_prebuilt) = (Some(made), true);
            }
            Err(error) => {
                log::error!("frame generation is off: {error}");
                self.framegen_failed = true;
            }
        }
    }

    fn generated_pictures(&mut self, top: &ScreenImage<'_>, right: &ScreenImage<'_>) -> Option<Vec<(GpuScreen, bool)>> {
        let options = self.frame_generation.as_ref()?;
        let gpu = top.gpu?;
        if !right.is_empty() || self.framegen_failed || self.shared.is_none() {
            return None;
        }
        let prebuilt = std::mem::take(&mut self.framegen_prebuilt);
        if self.framegen.as_ref().is_some_and(|made| !made.follows(options) || (prebuilt && !made.fits(&gpu))) {
            if prebuilt {
                log::warn!("frame generation: the first picture is {}x{}, rebuilding the prebuilt graph", gpu.rect[2], gpu.rect[3]);
            }
            self.framegen = None;
        }
        if self.framegen.is_none() {
            match self.make_framegen(options, gpu.rect[2], gpu.rect[3]) {
                Ok(made) => self.framegen = Some(made),
                Err(error) => {
                    log::error!("frame generation is off: {error}");
                    self.framegen_failed = true;
                    return None;
                }
            }
        }
        let made = self.framegen.as_mut()?;
        if !made.fits(&gpu) {
            return None;
        }
        match made.tick(gpu) {
            Ok(pictures) if !pictures.is_empty() => Some(pictures),
            Ok(_) => None,
            Err(error) => {
                log::error!("frame generation stopped: {error}");
                self.framegen_failed = true;
                None
            }
        }
    }

    pub fn waits_for_display(&self) -> bool {
        self.waits
    }

    fn source(&mut self, index: usize, image: &ScreenImage<'_>) -> Result<Source, PresentError> {
        if let Some(gpu) = image.gpu {
            self.screens[index].showing = false;
            let info = [vk::DescriptorImageInfo::default()
                .sampler(self.sampler)
                .image_view(gpu.view)
                .image_layout(vk::ImageLayout::GENERAL)];
            let write = vk::WriteDescriptorSet::default()
                .dst_set(self.gpu_sets[self.frame][index])
                .dst_binding(0)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(&info);
            unsafe { self.device.update_descriptor_sets(&[write], &[]) };
            return Ok(Source::Gpu(gpu));
        }
        if !image.is_empty() {
            self.upload(index, image)?;
            return Ok(Source::Own);
        }
        let screen = &self.screens[index];
        Ok(if screen.initialized && screen.showing { Source::Own } else { Source::Nothing })
    }

    fn write_stereo_set(&self, sources: &[Source; 3]) {
        let view = |index: usize| match sources[index] {
            Source::Gpu(gpu) => Some((gpu.view, vk::ImageLayout::GENERAL)),
            Source::Own => Some((self.screens[index].view, vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)),
            Source::Nothing => None,
        };
        let (Some(left), Some(right)) = (view(0), view(2)) else { return };
        let infos = [left, right]
            .map(|(view, layout)| [vk::DescriptorImageInfo::default().sampler(self.sampler).image_view(view).image_layout(layout)]);
        let writes = [0, 1].map(|binding| {
            vk::WriteDescriptorSet::default()
                .dst_set(self.stereo_sets[self.frame])
                .dst_binding(binding as u32)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(&infos[binding])
        });
        unsafe { self.device.update_descriptor_sets(&writes, &[]) };
    }

    fn defer(&mut self, overlay: &Overlay) {
        if let Some(painter) = &mut self.overlay {
            painter.defer(overlay);
        }
    }

    fn record(
        &self,
        command_buffer: vk::CommandBuffer,
        framebuffer: vk::Framebuffer,
        painter: &mut OverlayPainter,
        overlay: &Overlay,
        sources: [Source; 3],
        right: bool,
    ) -> Result<(), PresentError> {
        let device = &self.device;
        unsafe {
            device
                .begin_command_buffer(
                    command_buffer,
                    &vk::CommandBufferBeginInfo::default()
                        .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                )
                .map_err(vk_fail("beginning a command buffer"))?;
        }
        painter.upload(device, &self.memory_properties, command_buffer, self.frame, overlay, self.turn)?;
        unsafe {

            for screen in &self.screens {
                if !screen.dirty {
                    continue;
                }
                let old_layout = if screen.initialized {
                    vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL
                } else {
                    vk::ImageLayout::UNDEFINED
                };
                transition(
                    device,
                    command_buffer,
                    screen.image,
                    old_layout,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                );

                device.cmd_copy_buffer_to_image(
                    command_buffer,
                    screen.staging,
                    screen.image,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    &[vk::BufferImageCopy::default()
                        .buffer_offset(self.frame as u64 * u64::from(screen.width * screen.height * 4))
                        .image_subresource(
                            vk::ImageSubresourceLayers::default()
                                .aspect_mask(vk::ImageAspectFlags::COLOR)
                                .layer_count(1),
                        )
                        .image_extent(vk::Extent3D {
                            width: screen.width,
                            height: screen.height,
                            depth: 1,
                        })],
                );

                transition(
                    device,
                    command_buffer,
                    screen.image,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                );
            }

            if sources.iter().any(|source| matches!(source, Source::Gpu(_))) {
                let barrier = vk::MemoryBarrier::default()
                    .src_access_mask(vk::AccessFlags::MEMORY_WRITE)
                    .dst_access_mask(vk::AccessFlags::SHADER_READ);
                device.cmd_pipeline_barrier(
                    command_buffer,
                    vk::PipelineStageFlags::ALL_COMMANDS,
                    vk::PipelineStageFlags::FRAGMENT_SHADER,
                    vk::DependencyFlags::empty(),
                    &[barrier],
                    &[],
                    &[],
                );
            }

            let clear = [vk::ClearValue {
                color: vk::ClearColorValue {
                    float32: [self.background[0], self.background[1], self.background[2], 1.0],
                },
            }];
            device.cmd_begin_render_pass(
                command_buffer,
                &vk::RenderPassBeginInfo::default()
                    .render_pass(self.render_pass)
                    .framebuffer(framebuffer)
                    .render_area(vk::Rect2D {
                        offset: vk::Offset2D { x: 0, y: 0 },
                        extent: self.turn.target(),
                    })
                    .clear_values(&clear),
                vk::SubpassContents::INLINE,
            );
            let crop = |index: usize| match sources[index] {
                Source::Nothing => None,
                Source::Own => Some((self.screens[index].descriptor, WHOLE)),
                Source::Gpu(gpu) => {
                    let [x, y, width, height] = gpu.area;
                    let [left, top, right, bottom] = gpu.bounds;
                    Some((self.gpu_sets[self.frame][index], [x, y, width, height, left, top, right, bottom]))
                }
            };
            let places = place_configured(self.extent.width, self.extent.height, self.arrangement, self.orientation, self.top_width, self.integer, self.stereo, right, self.stretch, self.swap_screens, self.spacing);
            for (place, (viewport, shown)) in places.into_iter().enumerate() {
                let index = match shown {
                    Shown::Top | Shown::Both => 0,
                    Shown::Bottom => 1,
                    Shown::Right => 2,
                };
                let Some((descriptor, area)) = crop(index) else { continue };
                let (mut constants, mut used) = ([0u8; STEREO_CONSTANTS as usize], 0);
                let mut put = |word: [u8; 4]| {
                    constants[used..used + 4].copy_from_slice(&word);
                    used += 4;
                };
                area.iter().for_each(|c| put(c.to_le_bytes()));
                put(self.filter.mode().to_le_bytes());
                let (pipeline, layout, set) = if shown == Shown::Both {
                    let Some((_, right)) = crop(2) else { continue };
                    let stereo = if self.stereo.mode == StereoMode::Anaglyph { 1i32 } else { 2 };
                    for word in [stereo, self.stereo.swap as i32, 0] {
                        put(word.to_le_bytes());
                    }
                    right.iter().for_each(|c| put(c.to_le_bytes()));
                    (self.stereo_pipeline, self.stereo_pipeline_layout, self.stereo_sets[self.frame])
                } else if let (PictureEffect::Custom, Some((layout, pipeline))) = (self.effect, self.custom) {
                    (pipeline, layout, descriptor)
                } else {
                    (self.pipeline, self.pipeline_layout, descriptor)
                };
                let opacity = self.spacing.inset.opacity;
                let faded = self.arrangement == ScreenLayout::Inset && place % 2 == 1 && opacity < 1.0 && pipeline == self.pipeline;
                let (pipeline, layout) = if faded { (self.faded_pipeline, self.faded_pipeline_layout) } else { (pipeline, layout) };
                put(self.effect.mode().to_le_bytes());
                put(self.effect_strength.to_le_bytes());
                let constants = &constants[..used];
                debug_assert_eq!(constants.len() as u32, if shown == Shown::Both { STEREO_CONSTANTS } else { CONSTANTS });
                set_viewport(device, command_buffer, viewport, self.turn);
                device.cmd_bind_pipeline(command_buffer, vk::PipelineBindPoint::GRAPHICS, pipeline);
                device.cmd_bind_descriptor_sets(command_buffer, vk::PipelineBindPoint::GRAPHICS, layout, 0, &[set], &[]);
                device.cmd_push_constants(command_buffer, layout, vk::ShaderStageFlags::VERTEX, VERT_CONSTANTS_OFFSET, &((self.orientation.clockwise_angle() + self.turn.degrees()) % 360).to_le_bytes());
                device.cmd_push_constants(command_buffer, layout, vk::ShaderStageFlags::FRAGMENT, FRAG_CONSTANTS_OFFSET, &constants);
                if faded {
                    device.cmd_set_blend_constants(command_buffer, &[0.0, 0.0, 0.0, opacity]);
                }
                device.cmd_draw(command_buffer, 3, 1, 0, 0);
            }

            painter.draw(device, command_buffer, self.frame, overlay, self.turn);
            device.cmd_end_render_pass(command_buffer);
            device.end_command_buffer(command_buffer).map_err(vk_fail("ending a command buffer"))?;
        }
        Ok(())
    }
}

impl VulkanPresenter {
    fn present_one(
        &mut self,
        top: ScreenImage<'_>,
        bottom: ScreenImage<'_>,
        right: ScreenImage<'_>,
        overlay: &Overlay,
    ) -> Result<(), PresentError> {
        if std::mem::take(&mut self.resized) && !self.stale {
            let capabilities = unsafe { self.surface_instance.get_physical_device_surface_capabilities(self.physical_device, self.surface) };
            self.stale = !capabilities.is_ok_and(|now| swapchain_fits(&now, self.window, self.extent, self.built_transform));
        }
        self.stale |= self.turning() != self.built_turning;
        if self.stale {
            self.defer(overlay);
            unsafe { self.device.device_wait_idle() }.map_err(vk_fail("waiting for idle"))?;
            self.build_swapchain()?;
            if self.extent.width == 0 || self.extent.height == 0 {
                return Ok(());
            }
            return Err(PresentError::OutOfDate);
        }
        if self.extent.width == 0 || self.extent.height == 0 {
            self.defer(overlay);
            return Ok(());
        }

        let frame = self.frame;
        let fence = self.in_flight[frame];
        let started = Instant::now();
        unsafe {
            self.device
                .wait_for_fences(&[fence], true, u64::MAX)
                .map_err(vk_fail("waiting for a fence"))?;
        }
        let fence_done = Instant::now();
        self.waited.gpu_fence += fence_done - started;

        let acquired = unsafe {
            self.swapchain_device.acquire_next_image(
                self.swapchain,
                u64::MAX,
                self.image_available[frame],
                vk::Fence::null(),
            )
        };
        self.waited.swapchain_image += fence_done.elapsed();
        let (image_index, suboptimal) = match acquired {
            Ok(result) => result,
            Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => {
                self.stale = true;
                self.defer(overlay);
                return Err(PresentError::OutOfDate);
            }
            Err(error) => {
                self.defer(overlay);
                return Err(vk_fail("acquiring an image")(error));
            }
        };

        for screen in &mut self.screens {
            screen.dirty = false;
        }
        let has_right = !right.is_empty();
        let sources = [self.source(0, &top)?, self.source(1, &bottom)?, self.source(2, &right)?];
        if has_right && matches!(self.stereo.mode, StereoMode::Anaglyph | StereoMode::Interlaced) {
            self.write_stereo_set(&sources);
        }

        let command_buffer = self.command_buffers[frame];
        unsafe {
            self.device
                .reset_command_buffer(command_buffer, vk::CommandBufferResetFlags::empty())
                .map_err(vk_fail("resetting a command buffer"))?;
        }
        let mut painter = self.overlay.take().expect("the overlay painter lives as long as the presenter");
        painter.begin_frame(&self.device, frame);
        let recorded = self.record(command_buffer, self.framebuffers[image_index as usize], &mut painter, overlay, sources, has_right);
        painter.free(frame, overlay);
        self.overlay = Some(painter);
        recorded?;

        for screen in &mut self.screens {
            if screen.dirty {
                screen.initialized = true;
            }
        }

        let wait = [self.image_available[frame]];
        let signal = [self.render_finished[frame]];
        let stages = [vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT];
        let buffers = [command_buffer];
        let submit = vk::SubmitInfo::default()
            .wait_semaphores(&wait)
            .wait_dst_stage_mask(&stages)
            .command_buffers(&buffers)
            .signal_semaphores(&signal);
        // reset only here, past everything that can fail: waiting on a reset, unsubmitted fence never ends
        unsafe {
            self.device
                .reset_fences(&[fence])
                .map_err(vk_fail("resetting a fence"))?;
            self.device
                .queue_submit(self.queue, &[submit], fence)
                .map_err(vk_fail("submitting"))?;
        }

        let swapchains = [self.swapchain];
        let indices = [image_index];
        let mut present = vk::PresentInfoKHR::default()
            .wait_semaphores(&signal)
            .swapchains(&swapchains)
            .image_indices(&indices);
        self.present_id = self.present_id.wrapping_add(1);
        if let Some(timing) = self.timing.as_ref().filter(|_| self.present_id % REFRESH_EVERY == 1 || self.ask_refresh) {
            self.ask_refresh = false;
            self.refresh_ns = unsafe { timing.get_refresh_cycle_duration(self.swapchain) }.map_or(0, |cycle| cycle.refresh_duration);
            self.screen_times.refresh_reported(self.refresh_ns);
        }
        let times = [vk::PresentTimeGOOGLE { present_id: self.present_id, desired_present_time: 0 }];
        let mut timed = vk::PresentTimesInfoGOOGLE::default().times(&times);
        if self.timing.is_some() {
            present = present.push_next(&mut timed);
        }
        let result = unsafe { self.swapchain_device.queue_present(self.queue, &present) };

        self.frame = (self.frame + 1) % self.frames;
        if let Some(timing) = &self.timing {
            let past = unsafe { timing.get_past_presentation_timing(self.swapchain) }.unwrap_or_default();
            if self.shown_at.len() > 4096 {
                self.shown_at.clear();
            }
            for shown in past {
                self.shown_at.push(shown.actual_present_time);
                let wanted = self.lateness.wanted_refreshes(shown.present_id, self.refresh_ns);
                self.screen_times.shown(shown.present_id, shown.actual_present_time, wanted);
                if let Some((gap, late)) = self.lateness.shown(shown.present_id, shown.actual_present_time, self.refresh_ns) {
                    lateness::count(gap, late);
                    self.ask_refresh |= late;
                }
            }
        }

        match result {
            Ok(late) if !((late || suboptimal) && !self.rotated) => Ok(()),
            Ok(_) => {
                self.stale = true;
                Ok(())
            }
            Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => {
                self.stale = true;
                Err(PresentError::OutOfDate)
            }
            Err(error) => Err(vk_fail("presenting")(error)),
        }
    }
}

impl Presenter for VulkanPresenter {
    fn name(&self) -> &'static str {
        "vulkan"
    }

    fn present(
        &mut self,
        top: ScreenImage<'_>,
        bottom: ScreenImage<'_>,
        right: ScreenImage<'_>,
        overlay: &Overlay,
    ) -> Result<(), PresentError> {
        let Some(pictures) = self.generated_pictures(&top, &right) else {
            if let Some(made) = &mut self.framegen {
                made.skipped();
            }
            return self.present_one(top, bottom, right, overlay);
        };
        let nothing_over = Overlay::default();
        for (index, (gpu, generated)) in pictures.into_iter().enumerate() {
            let shown = ScreenImage { width: top.width, height: top.height, pixels: &[], gpu: Some(gpu) };
            let under = ScreenImage { width: bottom.width, height: bottom.height, pixels: bottom.pixels, gpu: bottom.gpu };
            let none = ScreenImage { width: 0, height: 0, pixels: &[], gpu: None };
            self.present_one(shown, under, none, if index == 0 { overlay } else { &nothing_over })?;
            use std::sync::atomic::Ordering::Relaxed;
            if index > 0 {
                framegen::EXTRA_PRESENTS.fetch_add(1, Relaxed);
            }
            if generated {
                framegen::GENERATED_SHOWN.fetch_add(1, Relaxed);
            }
        }
        Ok(())
    }

    fn take_present_times(&mut self) -> (Vec<u64>, Option<u64>) {
        let refresh = self.timing.as_ref().and_then(|timing| unsafe { timing.get_refresh_cycle_duration(self.swapchain) }.ok());
        (std::mem::take(&mut self.shown_at), refresh.map(|refresh| refresh.refresh_duration))
    }

    fn resize(&mut self, width: u32, height: u32) {
        self.window = (width.max(1), height.max(1));
        self.resized = true;
    }

    fn set_layout(&mut self, arrangement: ScreenLayout) {
        self.arrangement = arrangement;
    }

    fn set_orientation(&mut self, orientation: ScreenOrientation) {
        self.orientation = orientation;
    }

    fn set_top_width(&mut self, width: f32) {
        self.top_width = width;
    }

    fn set_scaling(&mut self, filter: ScreenFilter, integer: bool) {
        self.filter = filter;
        self.integer = integer;
    }

    fn set_stereo(&mut self, stereo: Stereo) {
        self.stereo = stereo;
    }
}

impl Drop for VulkanPresenter {
    fn drop(&mut self) {
        self.framegen = None;
        unsafe {
            let _ = self.device.device_wait_idle();
            for screen in std::mem::replace(&mut self.screens, [Screen::null(), Screen::null(), Screen::null()]) {
                screen.destroy(&self.device, self.descriptor_pool);
            }
            self.destroy_swapchain_resources();
            if self.swapchain != vk::SwapchainKHR::null() {
                self.swapchain_device.destroy_swapchain(self.swapchain, None);
            }
            for semaphore in self.image_available.drain(..) {
                self.device.destroy_semaphore(semaphore, None);
            }
            for semaphore in self.render_finished.drain(..) {
                self.device.destroy_semaphore(semaphore, None);
            }
            for fence in self.in_flight.drain(..) {
                self.device.destroy_fence(fence, None);
            }
            if let Some(mut painter) = self.overlay.take() {
                painter.destroy(&self.device);
            }
            self.device.destroy_command_pool(self.command_pool, None);
            self.device.destroy_sampler(self.sampler, None);
            self.device.destroy_pipeline(self.pipeline, None);
            self.device.destroy_pipeline_layout(self.pipeline_layout, None);
            if let Some((layout, pipeline)) = self.custom.take() {
                self.device.destroy_pipeline(pipeline, None);
                self.device.destroy_pipeline_layout(layout, None);
            }
            self.device.destroy_pipeline(self.faded_pipeline, None);
            self.device.destroy_pipeline_layout(self.faded_pipeline_layout, None);
            self.device.destroy_pipeline(self.stereo_pipeline, None);
            self.device.destroy_pipeline_layout(self.stereo_pipeline_layout, None);
            self.device.destroy_descriptor_set_layout(self.stereo_layout, None);
            self.device
                .destroy_descriptor_pool(self.descriptor_pool, None);
            self.device
                .destroy_descriptor_set_layout(self.descriptor_layout, None);
            self.device.destroy_render_pass(self.render_pass, None);
            if self.shared.is_none() {
                self.device.destroy_device(None);
            }
            self.surface_instance.destroy_surface(self.surface, None);
            if self.shared.is_none() {
                self.instance.destroy_instance(None);
            }
        }
        let _ = self.queue_family;
    }
}

fn pick_device(
    instance: &ash::Instance,
    surface_instance: &ash::khr::surface::Instance,
    surface: vk::SurfaceKHR,
) -> Result<(vk::PhysicalDevice, u32), PresentError> {
    let devices = unsafe { instance.enumerate_physical_devices() }
        .map_err(vk_fail("enumerating devices"))?;

    let mut best: Option<(vk::PhysicalDevice, u32, u32)> = None;
    for device in devices {
        let families = unsafe { instance.get_physical_device_queue_family_properties(device) };
        for (index, family) in families.iter().enumerate() {
            if !family.queue_flags.contains(vk::QueueFlags::GRAPHICS) {
                continue;
            }
            let supported = unsafe {
                surface_instance.get_physical_device_surface_support(
                    device,
                    index as u32,
                    surface,
                )
            }
            .unwrap_or(false);
            if !supported {
                continue;
            }
            let properties = unsafe { instance.get_physical_device_properties(device) };
            let score = match properties.device_type {
                vk::PhysicalDeviceType::DISCRETE_GPU => 3,
                vk::PhysicalDeviceType::INTEGRATED_GPU => 2,
                _ => 1,
            };
            if best.is_none_or(|(_, _, current)| score > current) {
                best = Some((device, index as u32, score));
            }
            break;
        }
    }

    best.map(|(device, family, _)| (device, family))
        .ok_or_else(|| fail("no Vulkan device can present to this window"))
}

fn choose_format(
    surface_instance: &ash::khr::surface::Instance,
    physical_device: vk::PhysicalDevice,
    surface: vk::SurfaceKHR,
) -> Result<vk::SurfaceFormatKHR, PresentError> {
    let formats = unsafe {
        surface_instance.get_physical_device_surface_formats(physical_device, surface)
    }
    .map_err(vk_fail("querying surface formats"))?;

    formats
        .iter()
        .copied()
        .find(|f| {
            f.format == vk::Format::B8G8R8A8_UNORM
                && f.color_space == vk::ColorSpaceKHR::SRGB_NONLINEAR
        })
        .or_else(|| formats.first().copied())
        .ok_or_else(|| fail("the surface reports no formats"))
}

fn create_render_pass(
    device: &ash::Device,
    format: vk::Format,
) -> Result<vk::RenderPass, PresentError> {
    let attachments = [vk::AttachmentDescription::default()
        .format(format)
        .samples(vk::SampleCountFlags::TYPE_1)
        .load_op(vk::AttachmentLoadOp::CLEAR)
        .store_op(vk::AttachmentStoreOp::STORE)
        .stencil_load_op(vk::AttachmentLoadOp::DONT_CARE)
        .stencil_store_op(vk::AttachmentStoreOp::DONT_CARE)
        .initial_layout(vk::ImageLayout::UNDEFINED)
        .final_layout(vk::ImageLayout::PRESENT_SRC_KHR)];

    let color = [vk::AttachmentReference::default()
        .attachment(0)
        .layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)];
    let subpasses = [vk::SubpassDescription::default()
        .pipeline_bind_point(vk::PipelineBindPoint::GRAPHICS)
        .color_attachments(&color)];

    let dependencies = [vk::SubpassDependency::default()
        .src_subpass(vk::SUBPASS_EXTERNAL)
        .dst_subpass(0)
        .src_stage_mask(vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT)
        .dst_stage_mask(vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT)
        .dst_access_mask(vk::AccessFlags::COLOR_ATTACHMENT_WRITE)];

    unsafe {
        device.create_render_pass(
            &vk::RenderPassCreateInfo::default()
                .attachments(&attachments)
                .subpasses(&subpasses)
                .dependencies(&dependencies),
            None,
        )
    }
    .map_err(vk_fail("creating the render pass"))
}

type FrameSets = (vk::DescriptorPool, Vec<[vk::DescriptorSet; 3]>, Vec<vk::DescriptorSet>);

fn create_frame_sets(
    device: &ash::Device,
    layout: vk::DescriptorSetLayout,
    stereo_layout: vk::DescriptorSetLayout,
    frames: usize,
) -> Result<FrameSets, PresentError> {
    let sizes = [vk::DescriptorPoolSize::default()
        .ty(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
        .descriptor_count(6 + 5 * frames as u32)];
    let pool = unsafe {
        device.create_descriptor_pool(
            &vk::DescriptorPoolCreateInfo::default()
                .flags(vk::DescriptorPoolCreateFlags::FREE_DESCRIPTOR_SET)
                .pool_sizes(&sizes)
                .max_sets(6 + 4 * frames as u32),
            None,
        )
    }
    .map_err(vk_fail("creating the descriptor pool"))?;
    let allocate = |layout: vk::DescriptorSetLayout, count: usize| {
        let layouts = vec![layout; count];
        unsafe { device.allocate_descriptor_sets(&vk::DescriptorSetAllocateInfo::default().descriptor_pool(pool).set_layouts(&layouts)) }
            .map_err(vk_fail("allocating descriptor sets"))
    };
    let gpu_sets = allocate(layout, 3 * frames)?.chunks(3).map(|sets| [sets[0], sets[1], sets[2]]).collect();
    Ok((pool, gpu_sets, allocate(stereo_layout, frames)?))
}

fn create_descriptor_layout(
    device: &ash::Device,
    pictures: u32,
) -> Result<vk::DescriptorSetLayout, PresentError> {
    let bindings: Vec<vk::DescriptorSetLayoutBinding> = (0..pictures)
        .map(|binding| {
            vk::DescriptorSetLayoutBinding::default()
                .binding(binding)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT)
        })
        .collect();
    unsafe {
        device.create_descriptor_set_layout(
            &vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings),
            None,
        )
    }
    .map_err(vk_fail("creating the descriptor set layout"))
}

fn create_pipeline(
    device: &ash::Device,
    render_pass: vk::RenderPass,
    descriptor_layout: vk::DescriptorSetLayout,
    fragment_spirv: &[u8],
    constants_size: u32,
    faded: bool,
) -> Result<(vk::PipelineLayout, vk::Pipeline), PresentError> {
    let vertex = create_shader_module(device, VERTEX_SPIRV)?;
    let fragment = create_shader_module(device, fragment_spirv)?;

    let layouts = [descriptor_layout];
    let constants = [
        vk::PushConstantRange::default()
        .stage_flags(vk::ShaderStageFlags::VERTEX)
        .offset(VERT_CONSTANTS_OFFSET)
        .size(4),
        vk::PushConstantRange::default()
        .stage_flags(vk::ShaderStageFlags::FRAGMENT)
        .offset(FRAG_CONSTANTS_OFFSET)
        .size(constants_size)];
    let pipeline_layout = unsafe {
        device.create_pipeline_layout(
            &vk::PipelineLayoutCreateInfo::default()
                .set_layouts(&layouts)
                .push_constant_ranges(&constants),
            None,
        )
    }
    .map_err(vk_fail("creating the pipeline layout"))?;

    let stages = [
        vk::PipelineShaderStageCreateInfo::default()
            .stage(vk::ShaderStageFlags::VERTEX)
            .module(vertex)
            .name(c"main"),
        vk::PipelineShaderStageCreateInfo::default()
            .stage(vk::ShaderStageFlags::FRAGMENT)
            .module(fragment)
            .name(c"main"),
    ];

    let vertex_input = vk::PipelineVertexInputStateCreateInfo::default();
    let assembly = vk::PipelineInputAssemblyStateCreateInfo::default()
        .topology(vk::PrimitiveTopology::TRIANGLE_LIST);
    let viewport_state = vk::PipelineViewportStateCreateInfo::default()
        .viewport_count(1)
        .scissor_count(1);
    let rasterization = vk::PipelineRasterizationStateCreateInfo::default()
        .polygon_mode(vk::PolygonMode::FILL)
        .cull_mode(vk::CullModeFlags::NONE)
        .front_face(vk::FrontFace::COUNTER_CLOCKWISE)
        .line_width(1.0);
    let multisample = vk::PipelineMultisampleStateCreateInfo::default()
        .rasterization_samples(vk::SampleCountFlags::TYPE_1);
    let blend_attachments = [vk::PipelineColorBlendAttachmentState::default()
        .color_write_mask(vk::ColorComponentFlags::RGBA)
        .blend_enable(faded)
        .src_color_blend_factor(vk::BlendFactor::CONSTANT_ALPHA)
        .dst_color_blend_factor(vk::BlendFactor::ONE_MINUS_CONSTANT_ALPHA)
        .src_alpha_blend_factor(vk::BlendFactor::ONE)];
    let blend =
        vk::PipelineColorBlendStateCreateInfo::default().attachments(&blend_attachments);
    let dynamic_states = [vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR, vk::DynamicState::BLEND_CONSTANTS];
    let dynamic = vk::PipelineDynamicStateCreateInfo::default()
        .dynamic_states(&dynamic_states[..if faded { 3 } else { 2 }]);

    let info = vk::GraphicsPipelineCreateInfo::default()
        .stages(&stages)
        .vertex_input_state(&vertex_input)
        .input_assembly_state(&assembly)
        .viewport_state(&viewport_state)
        .rasterization_state(&rasterization)
        .multisample_state(&multisample)
        .color_blend_state(&blend)
        .dynamic_state(&dynamic)
        .layout(pipeline_layout)
        .render_pass(render_pass)
        .subpass(0);

    let pipelines = unsafe {
        device.create_graphics_pipelines(vk::PipelineCache::null(), &[info], None)
    }
    .map_err(|(_, error)| vk_fail("creating the pipeline")(error))?;

    unsafe {
        device.destroy_shader_module(vertex, None);
        device.destroy_shader_module(fragment, None);
    }

    Ok((pipeline_layout, pipelines[0]))
}

pub(super) fn create_shader_module(
    device: &ash::Device,
    spirv: &[u8],
) -> Result<vk::ShaderModule, PresentError> {
    if !spirv.len().is_multiple_of(4) {
        return Err(fail("SPIR-V is not a whole number of words"));
    }
    let words: Vec<u32> = spirv
        .as_chunks::<4>().0.iter()
        .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect();
    unsafe {
        device.create_shader_module(
            &vk::ShaderModuleCreateInfo::default().code(&words),
            None,
        )
    }
    .map_err(vk_fail("creating a shader module"))
}

pub(super) fn find_memory_type(
    properties: &vk::PhysicalDeviceMemoryProperties,
    type_bits: u32,
    wanted: vk::MemoryPropertyFlags,
) -> Option<u32> {
    (0..properties.memory_type_count).find(|&i| {
        type_bits & (1 << i) != 0
            && properties.memory_types[i as usize]
                .property_flags
                .contains(wanted)
    })
}

pub(super) fn transition(
    device: &ash::Device,
    command_buffer: vk::CommandBuffer,
    image: vk::Image,
    from: vk::ImageLayout,
    to: vk::ImageLayout,
) {
    let (src_access, dst_access, src_stage, dst_stage) = match (from, to) {
        (vk::ImageLayout::UNDEFINED, vk::ImageLayout::TRANSFER_DST_OPTIMAL) => (
            vk::AccessFlags::empty(),
            vk::AccessFlags::TRANSFER_WRITE,
            vk::PipelineStageFlags::TOP_OF_PIPE,
            vk::PipelineStageFlags::TRANSFER,
        ),
        (vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL, vk::ImageLayout::TRANSFER_DST_OPTIMAL) => (
            vk::AccessFlags::SHADER_READ,
            vk::AccessFlags::TRANSFER_WRITE,
            vk::PipelineStageFlags::FRAGMENT_SHADER,
            vk::PipelineStageFlags::TRANSFER,
        ),
        _ => (
            vk::AccessFlags::TRANSFER_WRITE,
            vk::AccessFlags::SHADER_READ,
            vk::PipelineStageFlags::TRANSFER,
            vk::PipelineStageFlags::FRAGMENT_SHADER,
        ),
    };

    let barrier = vk::ImageMemoryBarrier::default()
        .old_layout(from)
        .new_layout(to)
        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .image(image)
        .subresource_range(
            vk::ImageSubresourceRange::default()
                .aspect_mask(vk::ImageAspectFlags::COLOR)
                .level_count(1)
                .layer_count(1),
        )
        .src_access_mask(src_access)
        .dst_access_mask(dst_access);

    unsafe {
        device.cmd_pipeline_barrier(
            command_buffer,
            src_stage,
            dst_stage,
            vk::DependencyFlags::empty(),
            &[],
            &[],
            &[barrier],
        );
    }
}

fn set_viewport(
    device: &ash::Device,
    command_buffer: vk::CommandBuffer,
    viewport: Viewport,
    turn: Turn,
) {
    let x = (viewport.x.max(0.0) as u32).min(turn.canvas.width);
    let y = (viewport.y.max(0.0) as u32).min(turn.canvas.height);
    let width = (viewport.width as u32).min(turn.canvas.width - x);
    let height = (viewport.height as u32).min(turn.canvas.height - y);
    let viewport = turn.viewport(viewport);
    unsafe {
        device.cmd_set_viewport(
            command_buffer,
            0,
            &[vk::Viewport {
                x: viewport.x,
                y: viewport.y,
                width: viewport.width,
                height: viewport.height,
                min_depth: 0.0,
                max_depth: 1.0,
            }],
        );
        device.cmd_set_scissor(command_buffer, 0, &[turn.scissor([x, y, x + width, y + height])]);
    }
}

impl Screen {
    fn null() -> Screen {
        Screen {
            width: 0,
            height: 0,
            image: vk::Image::null(),
            memory: vk::DeviceMemory::null(),
            view: vk::ImageView::null(),
            staging: vk::Buffer::null(),
            staging_memory: vk::DeviceMemory::null(),
            staging_mapping: std::ptr::null_mut(),
            staging_size: 0,
            descriptor: vk::DescriptorSet::null(),
            initialized: false,
            dirty: false,
            showing: false,
        }
    }

    fn new(
        device: &ash::Device,
        memory_properties: &vk::PhysicalDeviceMemoryProperties,
        pool: vk::DescriptorPool,
        layout: vk::DescriptorSetLayout,
        sampler: vk::Sampler,
        frames: usize,
        width: u32,
        height: u32,
    ) -> Result<Screen, PresentError> {
        let size = (width as vk::DeviceSize) * (height as vk::DeviceSize) * 4 * frames as vk::DeviceSize;

        let image = unsafe {
            device.create_image(
                &vk::ImageCreateInfo::default()
                    .image_type(vk::ImageType::TYPE_2D)
                    .format(vk::Format::R8G8B8A8_UNORM)
                    .extent(vk::Extent3D {
                        width,
                        height,
                        depth: 1,
                    })
                    .mip_levels(1)
                    .array_layers(1)
                    .samples(vk::SampleCountFlags::TYPE_1)
                    .tiling(vk::ImageTiling::OPTIMAL)
                    .usage(vk::ImageUsageFlags::TRANSFER_DST | vk::ImageUsageFlags::SAMPLED)
                    .sharing_mode(vk::SharingMode::EXCLUSIVE)
                    .initial_layout(vk::ImageLayout::UNDEFINED),
                None,
            )
        }
        .map_err(vk_fail("creating a screen image"))?;

        let requirements = unsafe { device.get_image_memory_requirements(image) };
        let type_index = find_memory_type(
            memory_properties,
            requirements.memory_type_bits,
            vk::MemoryPropertyFlags::DEVICE_LOCAL,
        )
        .ok_or_else(|| fail("no device-local memory for a screen image"))?;
        let memory = unsafe {
            device.allocate_memory(
                &vk::MemoryAllocateInfo::default()
                    .allocation_size(requirements.size)
                    .memory_type_index(type_index),
                None,
            )
        }
        .map_err(vk_fail("allocating image memory"))?;
        unsafe { device.bind_image_memory(image, memory, 0) }
            .map_err(vk_fail("binding image memory"))?;

        let view = unsafe {
            device.create_image_view(
                &vk::ImageViewCreateInfo::default()
                    .image(image)
                    .view_type(vk::ImageViewType::TYPE_2D)
                    .format(vk::Format::R8G8B8A8_UNORM)
                    .subresource_range(
                        vk::ImageSubresourceRange::default()
                            .aspect_mask(vk::ImageAspectFlags::COLOR)
                            .level_count(1)
                            .layer_count(1),
                    ),
                None,
            )
        }
        .map_err(vk_fail("creating a screen image view"))?;

        let staging = unsafe {
            device.create_buffer(
                &vk::BufferCreateInfo::default()
                    .size(size)
                    .usage(vk::BufferUsageFlags::TRANSFER_SRC)
                    .sharing_mode(vk::SharingMode::EXCLUSIVE),
                None,
            )
        }
        .map_err(vk_fail("creating a staging buffer"))?;

        let staging_requirements = unsafe { device.get_buffer_memory_requirements(staging) };
        let staging_type = find_memory_type(
            memory_properties,
            staging_requirements.memory_type_bits,
            vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT,
        )
        .ok_or_else(|| fail("no host-visible memory for a staging buffer"))?;
        let staging_memory = unsafe {
            device.allocate_memory(
                &vk::MemoryAllocateInfo::default()
                    .allocation_size(staging_requirements.size)
                    .memory_type_index(staging_type),
                None,
            )
        }
        .map_err(vk_fail("allocating staging memory"))?;
        unsafe { device.bind_buffer_memory(staging, staging_memory, 0) }
            .map_err(vk_fail("binding staging memory"))?;

        let staging_mapping = unsafe {
            device.map_memory(
                staging_memory,
                0,
                staging_requirements.size,
                vk::MemoryMapFlags::empty(),
            )
        }
        .map_err(vk_fail("mapping staging memory"))? as *mut u8;

        let layouts = [layout];
        let descriptors = unsafe {
            device.allocate_descriptor_sets(
                &vk::DescriptorSetAllocateInfo::default()
                    .descriptor_pool(pool)
                    .set_layouts(&layouts),
            )
        }
        .map_err(vk_fail("allocating a descriptor set"))?;
        let descriptor = descriptors[0];

        let image_info = [vk::DescriptorImageInfo::default()
            .sampler(sampler)
            .image_view(view)
            .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
        unsafe {
            device.update_descriptor_sets(
                &[vk::WriteDescriptorSet::default()
                    .dst_set(descriptor)
                    .dst_binding(0)
                    .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                    .image_info(&image_info)],
                &[],
            );
        }

        Ok(Screen {
            width,
            height,
            image,
            memory,
            view,
            staging,
            staging_memory,
            staging_mapping,
            staging_size: staging_requirements.size,
            descriptor,
            initialized: false,
            dirty: false,
            showing: false,
        })
    }

    fn destroy(self, device: &ash::Device, pool: vk::DescriptorPool) {
        if self.image == vk::Image::null() {
            return;
        }
        unsafe {
            let _ = device.free_descriptor_sets(pool, &[self.descriptor]);
            device.destroy_image_view(self.view, None);
            device.destroy_image(self.image, None);
            device.free_memory(self.memory, None);
            device.unmap_memory(self.staging_memory);
            device.destroy_buffer(self.staging, None);
            device.free_memory(self.staging_memory, None);
        }
        let _ = self.staging_size;
    }
}

#[cfg(test)]
mod present_shader_tests {
    use super::*;

    const UPRIGHT: vk::SurfaceTransformFlagsKHR = vk::SurfaceTransformFlagsKHR::IDENTITY;
    const TURNS: [vk::SurfaceTransformFlagsKHR; 3] =
        [vk::SurfaceTransformFlagsKHR::ROTATE_90, vk::SurfaceTransformFlagsKHR::ROTATE_180, vk::SurfaceTransformFlagsKHR::ROTATE_270];

    fn shown(spirv: &[u8], pixels: &[[u8; 4]], (width, height): (u32, u32), canvas: (u32, u32), transform: vk::SurfaceTransformFlagsKHR, effect: i32, strength: f32) -> Option<Vec<[u8; 4]>> {
        let turn = Turn::new(transform, vk::Extent2D { width: canvas.0, height: canvas.1 });
        let target = (turn.target().width, turn.target().height);
        const FORMAT: vk::Format = vk::Format::R8G8B8A8_UNORM;
        let shared = crate::raster::hardware::own_device().ok()?;
        let device = &shared.device;
        let whole = vk::ImageSubresourceRange::default().aspect_mask(vk::ImageAspectFlags::COLOR).level_count(1).layer_count(1);
        let layers = vk::ImageSubresourceLayers::default().aspect_mask(vk::ImageAspectFlags::COLOR).layer_count(1);
        unsafe {
            let types = shared.instance.get_physical_device_memory_properties(shared.physical);
            let allocate = |needs: vk::MemoryRequirements, flags| {
                let index = find_memory_type(&types, needs.memory_type_bits, flags).unwrap();
                device.allocate_memory(&vk::MemoryAllocateInfo::default().allocation_size(needs.size).memory_type_index(index), None).unwrap()
            };
            let image = |(width, height): (u32, u32), usage| {
                let info = vk::ImageCreateInfo::default()
                    .image_type(vk::ImageType::TYPE_2D)
                    .format(FORMAT)
                    .extent(vk::Extent3D { width, height, depth: 1 })
                    .mip_levels(1)
                    .array_layers(1)
                    .samples(vk::SampleCountFlags::TYPE_1)
                    .usage(usage);
                let image = device.create_image(&info, None).unwrap();
                let memory = allocate(device.get_image_memory_requirements(image), vk::MemoryPropertyFlags::DEVICE_LOCAL);
                device.bind_image_memory(image, memory, 0).unwrap();
                let info = vk::ImageViewCreateInfo::default().image(image).view_type(vk::ImageViewType::TYPE_2D).format(FORMAT).subresource_range(whole);
                (image, memory, device.create_image_view(&info, None).unwrap())
            };
            let (picture, picture_memory, picture_view) = image((width, height), vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST);
            let (out, out_memory, out_view) = image(target, vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::TRANSFER_SRC);
            let size = pixels.len().max((target.0 * target.1) as usize) * 4;
            let usage = vk::BufferUsageFlags::TRANSFER_SRC | vk::BufferUsageFlags::TRANSFER_DST;
            let buffer = device.create_buffer(&vk::BufferCreateInfo::default().size(size as u64).usage(usage), None).unwrap();
            let buffer_memory =
                allocate(device.get_buffer_memory_requirements(buffer), vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT);
            device.bind_buffer_memory(buffer, buffer_memory, 0).unwrap();
            let mapped = device.map_memory(buffer_memory, 0, vk::WHOLE_SIZE, vk::MemoryMapFlags::empty()).unwrap() as *mut [u8; 4];
            std::ptr::copy_nonoverlapping(pixels.as_ptr(), mapped, pixels.len());

            let attachments = [vk::AttachmentDescription::default()
                .format(FORMAT)
                .samples(vk::SampleCountFlags::TYPE_1)
                .load_op(vk::AttachmentLoadOp::CLEAR)
                .final_layout(vk::ImageLayout::GENERAL)];
            let color = [vk::AttachmentReference::default().layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)];
            let passes = [vk::SubpassDescription::default().color_attachments(&color)];
            let render_pass = device.create_render_pass(&vk::RenderPassCreateInfo::default().attachments(&attachments).subpasses(&passes), None).unwrap();
            let views = [out_view];
            let framebuffer = vk::FramebufferCreateInfo::default().render_pass(render_pass).attachments(&views).width(target.0).height(target.1).layers(1);
            let framebuffer = device.create_framebuffer(&framebuffer, None).unwrap();
            let set_layout = create_descriptor_layout(device, 1).unwrap();
            let (layout, pipeline) = create_pipeline(device, render_pass, set_layout, spirv, CONSTANTS, false).unwrap();
            let clamp = vk::SamplerAddressMode::CLAMP_TO_EDGE;
            let sampler = vk::SamplerCreateInfo::default().mag_filter(vk::Filter::LINEAR).min_filter(vk::Filter::LINEAR).address_mode_u(clamp).address_mode_v(clamp);
            let sampler = device.create_sampler(&sampler, None).unwrap();
            let sizes = [vk::DescriptorPoolSize { ty: vk::DescriptorType::COMBINED_IMAGE_SAMPLER, descriptor_count: 1 }];
            let sets = device.create_descriptor_pool(&vk::DescriptorPoolCreateInfo::default().max_sets(1).pool_sizes(&sizes), None).unwrap();
            let layouts = [set_layout];
            let set = device.allocate_descriptor_sets(&vk::DescriptorSetAllocateInfo::default().descriptor_pool(sets).set_layouts(&layouts)).unwrap()[0];
            let sampled = [vk::DescriptorImageInfo { sampler, image_view: picture_view, image_layout: vk::ImageLayout::GENERAL }];
            let write = vk::WriteDescriptorSet::default().dst_set(set).descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER).image_info(&sampled);
            device.update_descriptor_sets(&[write], &[]);

            let pool = device.create_command_pool(&vk::CommandPoolCreateInfo::default().queue_family_index(shared.family), None).unwrap();
            let commands = device.allocate_command_buffers(&vk::CommandBufferAllocateInfo::default().command_pool(pool).command_buffer_count(1)).unwrap()[0];
            device.begin_command_buffer(commands, &vk::CommandBufferBeginInfo::default()).unwrap();
            let everything = vk::PipelineStageFlags::ALL_COMMANDS;
            let access = vk::AccessFlags::MEMORY_READ | vk::AccessFlags::MEMORY_WRITE;
            let barrier = |image, from| {
                let barrier = vk::ImageMemoryBarrier::default()
                    .src_access_mask(access)
                    .dst_access_mask(access)
                    .old_layout(from)
                    .new_layout(vk::ImageLayout::GENERAL)
                    .image(image)
                    .subresource_range(whole);
                device.cmd_pipeline_barrier(commands, everything, everything, vk::DependencyFlags::empty(), &[], &[], &[barrier]);
            };
            let region = |(width, height): (u32, u32)| vk::BufferImageCopy::default().image_subresource(layers).image_extent(vk::Extent3D { width, height, depth: 1 });
            barrier(picture, vk::ImageLayout::UNDEFINED);
            device.cmd_copy_buffer_to_image(commands, buffer, picture, vk::ImageLayout::GENERAL, &[region((width, height))]);
            barrier(picture, vk::ImageLayout::GENERAL);
            let extent = vk::Extent2D { width: target.0, height: target.1 };
            let clear = [vk::ClearValue::default()];
            let begin = vk::RenderPassBeginInfo::default().render_pass(render_pass).framebuffer(framebuffer).render_area(extent.into()).clear_values(&clear);
            device.cmd_begin_render_pass(commands, &begin, vk::SubpassContents::INLINE);
            set_viewport(device, commands, Viewport { x: 0.0, y: 0.0, width: canvas.0 as f32, height: canvas.1 as f32 }, turn);
            device.cmd_bind_pipeline(commands, vk::PipelineBindPoint::GRAPHICS, pipeline);
            device.cmd_bind_descriptor_sets(commands, vk::PipelineBindPoint::GRAPHICS, layout, 0, &[set], &[]);
            let mut constants: Vec<u8> = WHOLE.iter().flat_map(|c| c.to_le_bytes()).collect();
            constants.extend([0i32.to_le_bytes(), effect.to_le_bytes(), strength.to_le_bytes()].concat());
            device.cmd_push_constants(commands, layout, vk::ShaderStageFlags::VERTEX, VERT_CONSTANTS_OFFSET, &turn.degrees().to_le_bytes());
            device.cmd_push_constants(commands, layout, vk::ShaderStageFlags::FRAGMENT, FRAG_CONSTANTS_OFFSET, &constants);
            device.cmd_draw(commands, 3, 1, 0, 0);
            device.cmd_end_render_pass(commands);
            barrier(out, vk::ImageLayout::GENERAL);
            device.cmd_copy_image_to_buffer(commands, out, vk::ImageLayout::GENERAL, buffer, &[region(target)]);
            device.end_command_buffer(commands).unwrap();
            let recorded = [commands];
            device.queue_submit(shared.queue, &[vk::SubmitInfo::default().command_buffers(&recorded)], vk::Fence::null()).unwrap();
            device.queue_wait_idle(shared.queue).unwrap();
            let drawn = std::slice::from_raw_parts(mapped, (target.0 * target.1) as usize).to_vec();

            device.destroy_command_pool(pool, None);
            device.destroy_descriptor_pool(sets, None);
            device.destroy_sampler(sampler, None);
            device.destroy_pipeline(pipeline, None);
            device.destroy_pipeline_layout(layout, None);
            device.destroy_descriptor_set_layout(set_layout, None);
            device.destroy_framebuffer(framebuffer, None);
            device.destroy_render_pass(render_pass, None);
            for (image, memory, view) in [(picture, picture_memory, picture_view), (out, out_memory, out_view)] {
                device.destroy_image_view(view, None);
                device.destroy_image(image, None);
                device.free_memory(memory, None);
            }
            device.destroy_buffer(buffer, None);
            device.free_memory(buffer_memory, None);
            Some(drawn)
        }
    }

    #[test]
    fn the_upscaler_keeps_edges_and_leaves_a_screen_at_its_size_alone() {
        const SIZE: (u32, u32) = (40, 24);
        let edge = |scale: u32| -> Vec<[u8; 4]> {
            let (width, height) = (SIZE.0 * scale, SIZE.1 * scale);
            let covered = |x: u32, y: u32| {
                let inside = (0..64).filter(|i| {
                    let (x, y) = (x as f32 + (i % 8) as f32 / 8.0 + 0.0625, y as f32 + (i / 8) as f32 / 8.0 + 0.0625);
                    x / scale as f32 > 8.3 + y / scale as f32 * 0.7
                });
                220 - (inside.count() * 180 / 64) as u8
            };
            (0..width * height).map(|i| covered(i % width, i / width)).map(|light| [light, light, light, 255]).collect()
        };
        let small = edge(1);
        let effect = |pixels: &[[u8; 4]], scale: u32, effect: PictureEffect, strength| {
            shown(FRAGMENT_SPIRV, pixels, SIZE, (SIZE.0 * scale, SIZE.1 * scale), UPRIGHT, effect.mode(), strength)
        };
        let Some(plain) = effect(&small, 3, PictureEffect::None, 0.5) else { return };
        let wanted = edge(3);
        let error = |pixels: &[[u8; 4]]| pixels.iter().zip(&wanted).map(|(a, b)| (a[0].abs_diff(b[0]) as u32).pow(2)).sum::<u32>();
        for strength in [0.0, 0.5, 1.0] {
            let drawn = effect(&small, 3, PictureEffect::Upscale, strength).unwrap();
            assert!(error(&drawn) < error(&plain) * 4 / 5, "strength {strength}: {} against {}", error(&drawn), error(&plain));
            assert!(drawn.iter().all(|pixel| (40..=220).contains(&pixel[0])));
            let flat = [[17, 130, 201, 255]; (SIZE.0 * SIZE.1) as usize];
            assert!(effect(&flat, 3, PictureEffect::Upscale, strength).unwrap().iter().all(|pixel| *pixel == flat[0]));
            assert!(effect(&small, 1, PictureEffect::Upscale, strength) == effect(&small, 1, PictureEffect::None, strength));
        }
        let half = |effect: PictureEffect| shown(FRAGMENT_SPIRV, &small, SIZE, (SIZE.0 / 2, SIZE.1 / 2), UPRIGHT, effect.mode(), 0.5);
        assert!(half(PictureEffect::Upscale) == half(PictureEffect::None));
    }

    #[test]
    fn a_turned_picture_is_the_upright_one_turned_clockwise() {
        const SIZE: (u32, u32) = (24, 16);
        let pixels: Vec<[u8; 4]> = (0..SIZE.0 * SIZE.1).map(|i| [(i % SIZE.0 * 10) as u8, (i / SIZE.0 * 15) as u8, ((i % SIZE.0) * (i / SIZE.0) * 5 / 7) as u8, 255]).collect();
        let any_size = [(72, 48), (60, 34), (14, 10)];
        let between_texel_centres = [(96, 64), (48, 32)];
        for (effect, canvases) in [
            (PictureEffect::None, &any_size[..]),
            (PictureEffect::Sharpen, &any_size[..]),
            (PictureEffect::Scanlines, &any_size[..]),
            (PictureEffect::Upscale, &between_texel_centres[..]),
        ] {
            for &canvas in canvases {
                let drawn = |transform| shown(FRAGMENT_SPIRV, &pixels, SIZE, canvas, transform, effect.mode(), 0.5);
                let Some(upright) = drawn(UPRIGHT) else { return };
                for transform in TURNS {
                    let turned = drawn(transform).unwrap();
                    let turn = Turn::new(transform, vk::Extent2D { width: canvas.0, height: canvas.1 });
                    for (i, pixel) in upright.iter().enumerate() {
                        let [x, y] = turn.point([(i as u32 % canvas.0) as f32 + 0.5, (i as u32 / canvas.0) as f32 + 0.5]);
                        let other = turned[(y as u32 * turn.target().width + x as u32) as usize];
                        assert!(pixel.iter().zip(other).all(|(a, b)| a.abs_diff(b) <= 3), "{canvas:?} {effect:?} turned {} pixel {i}: {pixel:?} against {other:?}", turn.degrees());
                    }
                }
            }
        }
    }

    #[test]
    fn a_turned_overlay_lands_where_its_picture_does() {
        let canvas = vk::Extent2D { width: 1920, height: 1080 };
        assert_eq!(Turn::new(vk::SurfaceTransformFlagsKHR::ROTATE_90, canvas).point([0.0, 0.0]), [1080.0, 0.0]);
        assert_eq!(Turn::new(vk::SurfaceTransformFlagsKHR::ROTATE_270, canvas).point([0.0, 0.0]), [0.0, 1920.0]);
        for transform in TURNS.into_iter().chain([UPRIGHT]) {
            let turn = Turn::new(transform, canvas);
            let place = turn.viewport(Viewport { x: 100.0, y: 40.0, width: 800.0, height: 480.0 });
            let corners = [turn.point([100.0, 40.0]), turn.point([900.0, 520.0])];
            let least = [corners[0][0].min(corners[1][0]), corners[0][1].min(corners[1][1])];
            let most = [corners[0][0].max(corners[1][0]), corners[0][1].max(corners[1][1])];
            assert_eq!((least, most), ([place.x, place.y], [place.x + place.width, place.y + place.height]));
            let clip = turn.scissor([100, 40, 900, 520]);
            assert_eq!((clip.offset.x as f32, clip.offset.y as f32), (place.x, place.y));
            assert_eq!((clip.extent.width as f32, clip.extent.height as f32), (place.width, place.height));
            assert!(most[0] <= turn.target().width as f32 && most[1] <= turn.target().height as f32);
        }
    }
}

#[cfg(test)]
mod third_frame_tests {
    use super::*;

    #[test]
    fn every_frame_in_flight_has_its_own_sets_and_memory() {
        let Ok(shared) = crate::raster::hardware::own_device() else { return };
        let device = &shared.device;
        for third in [false, true] {
            let frames = frames_in_flight(third, true);
            let layout = create_descriptor_layout(device, 1).unwrap();
            let stereo_layout = create_descriptor_layout(device, 2).unwrap();
            let (pool, gpu_sets, stereo_sets) = create_frame_sets(device, layout, stereo_layout, frames).unwrap();
            let distinct: std::collections::HashSet<_> = gpu_sets.iter().flatten().chain(&stereo_sets).collect();
            assert_eq!((gpu_sets.len(), stereo_sets.len(), distinct.len()), (frames, frames, 4 * frames));
            let render_pass = create_render_pass(device, vk::Format::R8G8B8A8_UNORM).unwrap();
            let mut painter = OverlayPainter::new(device, render_pass, frames, false).unwrap();
            unsafe {
                let memory = shared.instance.get_physical_device_memory_properties(shared.physical);
                let sampler = device.create_sampler(&vk::SamplerCreateInfo::default(), None).unwrap();
                let screens = [400, 320, 400].map(|width| Screen::new(device, &memory, pool, layout, sampler, frames, width, 240).unwrap());
                for screen in screens {
                    assert!(screen.staging_size >= u64::from(screen.width * screen.height * 4) * frames as u64);
                    screen.destroy(device, pool);
                }
                (0..frames).for_each(|frame| painter.begin_frame(device, frame));
                painter.destroy(device);
                device.destroy_sampler(sampler, None);
                device.destroy_render_pass(render_pass, None);
                device.destroy_descriptor_pool(pool, None);
                device.destroy_descriptor_set_layout(layout, None);
                device.destroy_descriptor_set_layout(stereo_layout, None);
            }
        }
    }

    #[test]
    fn a_third_frame_brings_one_more_image_within_the_limit() {
        let surface = vk::SurfaceCapabilitiesKHR { min_image_count: 3, ..Default::default() };
        let count = |spare, third| image_count(&surface, spare, third, false);
        assert_eq!((count(true, false), count(false, false), count(true, true), count(false, true)), (4, 3, 5, 4));
        assert_eq!(image_count(&vk::SurfaceCapabilitiesKHR { max_image_count: 4, ..surface }, true, true, false), 4);
        assert_eq!((frames_in_flight(false, false), frames_in_flight(true, false)), (2, 3));
    }

    #[test]
    fn a_deep_queue_adds_two_images_and_one_frame_within_the_limit() {
        for third in [false, true] {
            assert_eq!(frames_in_flight(third, true), frames_in_flight(third, false) + 1);
            for (least, spare) in [(2, false), (3, true), (4, true)] {
                let surface = |most| vk::SurfaceCapabilitiesKHR { min_image_count: least, max_image_count: most, ..Default::default() };
                let normal = image_count(&surface(0), spare, third, false);
                assert_eq!(image_count(&surface(0), spare, third, true), normal + 2);
                for most in least..=normal + 3 {
                    let deep = image_count(&surface(most), spare, third, true);
                    assert_eq!(deep, (normal + 2).min(most));
                    assert!(deep >= image_count(&surface(most), spare, third, false));
                }
            }
        }
        let handheld = vk::SurfaceCapabilitiesKHR { min_image_count: 3, max_image_count: 64, ..Default::default() };
        assert_eq!([false, true].map(|deep| (image_count(&handheld, true, false, deep), frames_in_flight(false, deep))), [(4, 2), (6, 3)]);
    }

    struct Pace {
        waited: f64,
        late_per_minute: f64,
        delay: f64,
    }

    struct Display {
        refresh: f64,
        tick: f64,
        composition: f64,
        release_lag: f64,
    }

    fn paced(third: bool, core: [f64; 2], gpu: [f64; 2], display: &Display) -> Pace {
        const FRAMES: usize = 3600;
        let surface = vk::SurfaceCapabilitiesKHR { min_image_count: 3, ..Default::default() };
        let (frames, images) = (frames_in_flight(third, false), image_count(&surface, true, third, false) as usize);
        let (mut rendered, mut shown): (Vec<f64>, Vec<f64>) = Default::default();
        let (mut waited, mut late, mut delay) = (0.0, 0, 0.0);
        let (mut gpu_free, mut now, mut deadline) = (0.0f64, 0.0f64, 0.0f64);
        for i in 0..FRAMES {
            let start = now.max(deadline);
            let ready = start + core[i % 2] * [0.88, 1.07, 1.12, 0.93, 1.0][i % 5] + if i % 53 == 0 { 6.0 } else { 0.0 };
            let fence = i.checked_sub(frames).map_or(0.0, |older| rendered[older]);
            let replaced = (i + 1).checked_sub(images).map_or(0.0, |newer| shown[newer]);
            let submitted = ready.max(fence).max(replaced) + 0.7;
            waited += submitted - 0.7 - ready;
            gpu_free = gpu_free.max(submitted).max(replaced + display.release_lag) + gpu[i % 2] * [1.1, 0.9, 1.0][i % 3];
            rendered.push(gpu_free);
            let refresh = (((gpu_free + display.composition) / display.refresh).floor() + 1.0) * display.refresh;
            let before = shown.last().copied().unwrap_or(f64::MIN);
            let at = refresh.max(before + display.refresh);
            late += u32::from(i > 0 && at > before + 1.5 * display.refresh);
            shown.push(at);
            delay += at - start;
            now = submitted;
            deadline = (deadline + display.tick).max(now - display.tick);
        }
        Pace { waited: waited / FRAMES as f64, late_per_minute: f64::from(late) * 60_000.0 / now, delay: delay / FRAMES as f64 }
    }

    #[test]
    fn a_third_frame_adds_at_most_one_frame_of_delay() {
        const LOADS: [([f64; 2], [f64; 2]); 7] = [
            ([18.0, 1.2], [22.5, 0.8]),
            ([18.0, 1.2], [16.0, 0.8]),
            ([18.0, 1.2], [6.0, 0.8]),
            ([9.8, 9.8], [11.6, 11.6]),
            ([9.0, 9.0], [20.0, 20.0]),
            ([19.0, 19.0], [8.0, 8.0]),
            ([18.0, 1.2], [34.0, 0.8]),
        ];
        for (refresh, tick) in [(1000.0 / 60.23, 1000.0 / 60.0), (1000.0 / 60.0, 1000.0 / 61.0)] {
            for (composition, release_lag) in [(2.0, 0.0), (12.0, 17.0)] {
                let display = Display { refresh, tick, composition, release_lag };
                for (core, gpu) in LOADS {
                    let (two, three) = (paced(false, core, gpu, &display), paced(true, core, gpu, &display));
                    let one_frame = refresh.max((gpu[0] + gpu[1]) / 2.0) + 0.5;
                    let load = format!("{core:?} {gpu:?} refresh {refresh:.2} lag {release_lag}");
                    assert!(three.delay - two.delay <= one_frame, "{load}: {:.1} to {:.1} ms", two.delay, three.delay);
                    assert!(three.late_per_minute <= two.late_per_minute + 1.0, "{load}: {:.0} to {:.0}", two.late_per_minute, three.late_per_minute);
                    assert!(three.waited <= two.waited + 0.1, "{load}: {:.2} to {:.2} ms", two.waited, three.waited);
                }
            }
        }
    }

    #[test]
    fn a_third_frame_ends_the_wait_when_the_gpu_keeps_up() {
        let display = Display { refresh: 1000.0 / 60.23, tick: 1000.0 / 60.0, composition: 2.0, release_lag: 0.0 };
        let (two, three) = (paced(false, [18.0, 1.2], [22.5, 0.8], &display), paced(true, [18.0, 1.2], [22.5, 0.8], &display));
        assert!(two.waited > 1.0 && three.waited < 0.1, "{:.2} to {:.2} ms", two.waited, three.waited);
    }
}
