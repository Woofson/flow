//! Drawing pictures into a window with Vulkan.

use std::sync::Arc;

use ash::{khr, util::read_spv, vk};

use crate::{
    colour::{Standard, fit, rows},
    decoder::{Picture, Vulkan},
    error::{Context, Error},
    player::Window,
    text::draw,
    upload::Upload,
};

/// How long the graphics chip or the desktop may take before we give up on a picture.
const PATIENCE: u64 = 1_000_000_000;
/// How long to wait for the desktop to give back an image. It keeps them while the
/// window cannot be seen.
const HIDDEN: u64 = 100_000_000;

const WHOLE: vk::ImageSubresourceRange = vk::ImageSubresourceRange {
    aspect_mask: vk::ImageAspectFlags::COLOR,
    base_mip_level: 0,
    level_count: 1,
    base_array_layer: 0,
    layer_count: 1,
};

/// What `video.wgsl` calls `Settings`, in the same order.
const SETTINGS: usize = 20;

pub struct Screen {
    surfaces: khr::surface::Instance,
    swapchains: khr::swapchain::Device,
    surface: vk::SurfaceKHR,
    format: vk::SurfaceFormatKHR,
    set_layout: vk::DescriptorSetLayout,
    layout: vk::PipelineLayout,
    pass: vk::RenderPass,
    pipeline: vk::Pipeline,
    sampler: vk::Sampler,
    descriptors: vk::DescriptorPool,
    /// For the picture and for the notice.
    sets: [vk::DescriptorSet; 2],
    notice: Option<Upload>,
    /// For pictures that the processor decoded.
    video: Option<Upload>,
    /// The desktop did not give us an image the last time.
    hidden: bool,
    commands: vk::CommandPool,
    buffer: vk::CommandBuffer,
    /// Signalled when the desktop has given us an image to draw into.
    free: vk::Semaphore,
    done: vk::Fence,
    swapchain: vk::SwapchainKHR,
    targets: Vec<Target>,
    size: vk::Extent2D,
    /// The size that was asked for when the swapchain was made.
    wanted: (u32, u32),
    stale: bool,
    chip: String,
    // Used last, in this order, when everything above is gone.
    vulkan: Vulkan,
    _window: Arc<dyn Window>,
}

/// One image of the window.
struct Target {
    view: vk::ImageView,
    framebuffer: vk::Framebuffer,
    /// Signalled when the drawing is done.
    drawn: vk::Semaphore,
}

impl Screen {
    pub fn new(vulkan: &Vulkan, window: Arc<dyn Window>, size: (u32, u32)) -> Result<Self, Error> {
        let vulkan = vulkan.another()?;
        let surfaces = khr::surface::Instance::new(&vulkan.entry, &vulkan.instance);
        let swapchains = khr::swapchain::Device::new(&vulkan.instance, &vulkan.device);
        // SAFETY: `chip` belongs to this instance.
        let about = unsafe { vulkan.instance.get_physical_device_properties(vulkan.chip) };
        let chip = about
            .device_name_as_c_str()
            .map(|name| name.to_string_lossy());
        let mut screen = Self {
            surfaces,
            swapchains,
            surface: vk::SurfaceKHR::null(),
            format: vk::SurfaceFormatKHR::default(),
            set_layout: vk::DescriptorSetLayout::null(),
            layout: vk::PipelineLayout::null(),
            pass: vk::RenderPass::null(),
            pipeline: vk::Pipeline::null(),
            sampler: vk::Sampler::null(),
            descriptors: vk::DescriptorPool::null(),
            sets: [vk::DescriptorSet::null(); 2],
            notice: None,
            video: None,
            hidden: false,
            commands: vk::CommandPool::null(),
            buffer: vk::CommandBuffer::null(),
            free: vk::Semaphore::null(),
            done: vk::Fence::null(),
            swapchain: vk::SwapchainKHR::null(),
            targets: Vec::new(),
            size: vk::Extent2D::default(),
            wanted: (0, 0),
            stale: true,
            chip: chip.map_or_else(|_| "unknown".into(), |name| name.into_owned()),
            vulkan,
            _window: window,
        };
        // If one of these fails, `Drop` removes what there is.
        screen.make_surface()?;
        screen.make_pipeline()?;
        screen.make_rest()?;
        screen.resize(size)?;
        Ok(screen)
    }

    pub fn chip(&self) -> &str {
        &self.chip
    }

    fn make_surface(&mut self) -> Result<(), Error> {
        let missing = |_| Error::Missing("the window is gone");
        let display = self._window.display_handle().map_err(missing)?.as_raw();
        let window = self._window.window_handle().map_err(missing)?.as_raw();
        let Vulkan {
            entry,
            instance,
            chip,
            ..
        } = &self.vulkan;
        // SAFETY: `_window` keeps the window and its display alive until the surface is
        // destroyed, and `chip` belongs to this instance.
        unsafe {
            self.surface = ash_window::create_surface(entry, instance, display, window, None)
                .context("a surface")?;
            let can = self
                .surfaces
                .get_physical_device_surface_support(*chip, self.vulkan.family, self.surface)
                .context("the window system")?;
            if !can {
                return Err(Error::Missing("the graphics chip cannot draw into windows"));
            }
            let formats = self
                .surfaces
                .get_physical_device_surface_formats(*chip, self.surface)
                .context("window formats")?;
            // Not the "SRGB" ones: they would brighten colours that are already right.
            let good = [vk::Format::B8G8R8A8_UNORM, vk::Format::R8G8B8A8_UNORM];
            self.format = formats
                .into_iter()
                .find(|f| {
                    good.contains(&f.format) && f.color_space == vk::ColorSpaceKHR::SRGB_NONLINEAR
                })
                .ok_or(Error::Missing("the window has no usual colour format"))?;
        }
        Ok(())
    }

    fn make_pipeline(&mut self) -> Result<(), Error> {
        let device = &self.vulkan.device;
        let attachments = [vk::AttachmentDescription::default()
            .format(self.format.format)
            .samples(vk::SampleCountFlags::TYPE_1)
            .load_op(vk::AttachmentLoadOp::CLEAR)
            .store_op(vk::AttachmentStoreOp::STORE)
            .stencil_load_op(vk::AttachmentLoadOp::DONT_CARE)
            .stencil_store_op(vk::AttachmentStoreOp::DONT_CARE)
            .initial_layout(vk::ImageLayout::UNDEFINED)
            .final_layout(vk::ImageLayout::PRESENT_SRC_KHR)];
        let colour = [
            vk::AttachmentReference::default().layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
        ];
        let subpasses = [vk::SubpassDescription::default()
            .pipeline_bind_point(vk::PipelineBindPoint::GRAPHICS)
            .color_attachments(&colour)];
        let output = vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT;
        // The image is ours only when the desktop has signalled `free`, at this stage.
        let dependencies = [vk::SubpassDependency::default()
            .src_subpass(vk::SUBPASS_EXTERNAL)
            .src_stage_mask(output)
            .dst_stage_mask(output)
            .dst_access_mask(vk::AccessFlags::COLOR_ATTACHMENT_WRITE)];
        let pass = vk::RenderPassCreateInfo::default()
            .attachments(&attachments)
            .subpasses(&subpasses)
            .dependencies(&dependencies);

        let pixel = vk::ShaderStageFlags::FRAGMENT;
        let binding = |number, kind| {
            vk::DescriptorSetLayoutBinding::default()
                .binding(number)
                .descriptor_type(kind)
                .descriptor_count(1)
                .stage_flags(pixel)
        };
        let bindings = [
            binding(0, vk::DescriptorType::SAMPLED_IMAGE),
            binding(1, vk::DescriptorType::SAMPLED_IMAGE),
            binding(2, vk::DescriptorType::SAMPLER),
        ];
        let set_layout = vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings);
        let ranges = [vk::PushConstantRange::default()
            .stage_flags(pixel)
            .size(4 * SETTINGS as u32)];

        let code = include_bytes!(concat!(env!("OUT_DIR"), "/video.spv"));
        let code = read_spv(&mut std::io::Cursor::new(&code[..]));
        let code = code.map_err(|_| Error::Missing("the shader is broken"))?;
        let module = vk::ShaderModuleCreateInfo::default().code(&code);

        let vertices = vk::PipelineVertexInputStateCreateInfo::default();
        let assembly = vk::PipelineInputAssemblyStateCreateInfo::default()
            .topology(vk::PrimitiveTopology::TRIANGLE_LIST);
        let viewport = vk::PipelineViewportStateCreateInfo::default()
            .viewport_count(1)
            .scissor_count(1);
        let raster = vk::PipelineRasterizationStateCreateInfo::default().line_width(1.0);
        let samples = vk::PipelineMultisampleStateCreateInfo::default()
            .rasterization_samples(vk::SampleCountFlags::TYPE_1);
        let blends = [vk::PipelineColorBlendAttachmentState::default()
            .color_write_mask(vk::ColorComponentFlags::RGBA)];
        let blend = vk::PipelineColorBlendStateCreateInfo::default().attachments(&blends);
        let changing = [vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR];
        let changing = vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&changing);

        // SAFETY: the descriptions above are complete and outlive the calls. The shader
        // has these two entry points, and its settings and bindings match the layout.
        unsafe {
            self.pass = device.create_render_pass(&pass, None).context("a pass")?;
            self.set_layout = device
                .create_descriptor_set_layout(&set_layout, None)
                .context("a layout")?;
            let sets = [self.set_layout];
            let layout = vk::PipelineLayoutCreateInfo::default()
                .set_layouts(&sets)
                .push_constant_ranges(&ranges);
            self.layout = device
                .create_pipeline_layout(&layout, None)
                .context("a layout")?;
            let module = device
                .create_shader_module(&module, None)
                .context("the shader")?;
            let stages = [
                vk::PipelineShaderStageCreateInfo::default()
                    .stage(vk::ShaderStageFlags::VERTEX)
                    .module(module)
                    .name(c"corner"),
                vk::PipelineShaderStageCreateInfo::default()
                    .stage(pixel)
                    .module(module)
                    .name(c"pixel"),
            ];
            let pipeline = vk::GraphicsPipelineCreateInfo::default()
                .stages(&stages)
                .vertex_input_state(&vertices)
                .input_assembly_state(&assembly)
                .viewport_state(&viewport)
                .rasterization_state(&raster)
                .multisample_state(&samples)
                .color_blend_state(&blend)
                .dynamic_state(&changing)
                .layout(self.layout)
                .render_pass(self.pass);
            let made =
                device.create_graphics_pipelines(vk::PipelineCache::null(), &[pipeline], None);
            device.destroy_shader_module(module, None);
            let made = made.map_err(|(_, e)| Error::Vulkan("the drawing program", e))?;
            self.pipeline = made[0];
        }
        Ok(())
    }

    fn make_rest(&mut self) -> Result<(), Error> {
        let device = &self.vulkan.device;
        let edge = vk::SamplerAddressMode::CLAMP_TO_EDGE;
        let sampler = vk::SamplerCreateInfo::default()
            .mag_filter(vk::Filter::LINEAR)
            .min_filter(vk::Filter::LINEAR)
            .address_mode_u(edge)
            .address_mode_v(edge)
            .address_mode_w(edge);
        let sizes = [
            vk::DescriptorPoolSize::default()
                .ty(vk::DescriptorType::SAMPLED_IMAGE)
                .descriptor_count(4),
            vk::DescriptorPoolSize::default()
                .ty(vk::DescriptorType::SAMPLER)
                .descriptor_count(2),
        ];
        let pool = vk::DescriptorPoolCreateInfo::default()
            .max_sets(2)
            .pool_sizes(&sizes);
        let commands = vk::CommandPoolCreateInfo::default()
            .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER)
            .queue_family_index(self.vulkan.family);
        let semaphore = vk::SemaphoreCreateInfo::default();
        let fence = vk::FenceCreateInfo::default();
        // SAFETY: the descriptions are complete, and everything belongs to this device.
        unsafe {
            self.sampler = device.create_sampler(&sampler, None).context("a sampler")?;
            self.descriptors = device
                .create_descriptor_pool(&pool, None)
                .context("descriptors")?;
            let layouts = [self.set_layout; 2];
            let sets = vk::DescriptorSetAllocateInfo::default()
                .descriptor_pool(self.descriptors)
                .set_layouts(&layouts);
            let sets = device
                .allocate_descriptor_sets(&sets)
                .context("descriptors")?;
            self.sets = [sets[0], sets[1]];
            self.commands = device
                .create_command_pool(&commands, None)
                .context("commands")?;
            let buffers = vk::CommandBufferAllocateInfo::default()
                .command_pool(self.commands)
                .level(vk::CommandBufferLevel::PRIMARY)
                .command_buffer_count(1);
            self.buffer = device
                .allocate_command_buffers(&buffers)
                .context("commands")?[0];
            self.free = device
                .create_semaphore(&semaphore, None)
                .context("a semaphore")?;
            self.done = device.create_fence(&fence, None).context("a fence")?;
        }
        Ok(())
    }

    /// Makes images for a window of this size.
    fn resize(&mut self, wanted: (u32, u32)) -> Result<(), Error> {
        let device = &self.vulkan.device;
        // SAFETY: everything belongs to this device. The old images are not in use any
        // more after the wait.
        unsafe {
            device.device_wait_idle().context("waiting")?;
            let about = self
                .surfaces
                .get_physical_device_surface_capabilities(self.vulkan.chip, self.surface)
                .context("the window")?;
            let mut size = about.current_extent;
            // Wayland lets us choose.
            if size.width == u32::MAX {
                let (min, max) = (about.min_image_extent, about.max_image_extent);
                size.width = wanted.0.clamp(min.width, max.width);
                size.height = wanted.1.clamp(min.height, max.height);
            }
            self.wanted = wanted;
            if size.width == 0 || size.height == 0 {
                return Ok(());
            }
            let modes = self
                .surfaces
                .get_physical_device_surface_present_modes(self.vulkan.chip, self.surface)
                .context("the window")?;
            // With this one, a newer picture replaces one that still waits for the
            // screen. The other one, which always exists, would let them queue up.
            let newest = vk::PresentModeKHR::MAILBOX;
            let mode = if modes.contains(&newest) {
                newest
            } else {
                vk::PresentModeKHR::FIFO
            };
            let mut images = (about.min_image_count + 1).max(3);
            if about.max_image_count > 0 {
                images = images.min(about.max_image_count);
            }
            let opaque = vk::CompositeAlphaFlagsKHR::OPAQUE;
            let alpha = if about.supported_composite_alpha.contains(opaque) {
                opaque
            } else {
                vk::CompositeAlphaFlagsKHR::INHERIT
            };
            let old = self.swapchain;
            let swapchain = vk::SwapchainCreateInfoKHR::default()
                .surface(self.surface)
                .min_image_count(images)
                .image_format(self.format.format)
                .image_color_space(self.format.color_space)
                .image_extent(size)
                .image_array_layers(1)
                .image_usage(vk::ImageUsageFlags::COLOR_ATTACHMENT)
                .image_sharing_mode(vk::SharingMode::EXCLUSIVE)
                .pre_transform(about.current_transform)
                .composite_alpha(alpha)
                .present_mode(mode)
                .clipped(true)
                .old_swapchain(old);
            let made = self.swapchains.create_swapchain(&swapchain, None);
            for target in self.targets.drain(..) {
                target.destroy(device);
            }
            self.swapchains.destroy_swapchain(old, None);
            self.swapchain = vk::SwapchainKHR::null();
            self.swapchain = made.context("images for the window")?;
            self.size = size;
            let images = self
                .swapchains
                .get_swapchain_images(self.swapchain)
                .context("images for the window")?;
            for image in images {
                self.targets.push(Target {
                    view: vk::ImageView::null(),
                    framebuffer: vk::Framebuffer::null(),
                    drawn: vk::Semaphore::null(),
                });
                let Some(target) = self.targets.last_mut() else {
                    continue;
                };
                let view = vk::ImageViewCreateInfo::default()
                    .image(image)
                    .view_type(vk::ImageViewType::TYPE_2D)
                    .format(self.format.format)
                    .subresource_range(WHOLE);
                target.view = device.create_image_view(&view, None).context("a view")?;
                let views = [target.view];
                let framebuffer = vk::FramebufferCreateInfo::default()
                    .render_pass(self.pass)
                    .attachments(&views)
                    .width(size.width)
                    .height(size.height)
                    .layers(1);
                target.framebuffer = device
                    .create_framebuffer(&framebuffer, None)
                    .context("a framebuffer")?;
                target.drawn = device
                    .create_semaphore(&vk::SemaphoreCreateInfo::default(), None)
                    .context("a semaphore")?;
            }
        }
        self.stale = false;
        Ok(())
    }

    /// Changes the text that is drawn on top of every picture from now on, for a window
    /// of this size.
    pub fn notice(&mut self, text: Option<&str>, window: (u32, u32)) -> Result<(), Error> {
        if let Some(old) = self.notice.take() {
            // SAFETY: every drawing was waited for, so the chip is done with it.
            unsafe { old.destroy(&self.vulkan.device) };
        }
        let Some(text) = text else {
            return Ok(());
        };
        let grey = draw(text, window);
        let size = (grey.width, grey.height);
        // The shader wants colour too. One neutral pixel is enough for all of it.
        let planes = [
            (size, vk::Format::R8_UNORM),
            ((1, 1), vk::Format::R8G8_UNORM),
        ];
        let mut upload = Upload::new(&self.vulkan, &planes)?;
        let views: Vec<_> = upload.views().collect();
        // SAFETY: the buffer and the views were just made, and no drawing is going on.
        unsafe {
            upload.fill(|planes| {
                planes[0].copy_from_slice(&grey.pixels);
                planes[1].fill(128);
            });
            self.describe(self.sets[1], &views);
        }
        self.notice = Some(upload);
        Ok(())
    }

    /// Puts a picture that is in normal memory where the graphics chip can reach it.
    fn load(&mut self, picture: &Picture) -> Result<(), Error> {
        let size = picture.size();
        if self.video.as_ref().is_none_or(|video| video.size() != size) {
            if let Some(old) = self.video.take() {
                // SAFETY: every drawing was waited for, so the chip is done with it.
                unsafe { old.destroy(&self.vulkan.device) };
            }
            let half = (size.0.div_ceil(2), size.1.div_ceil(2));
            let planes = [(size, vk::Format::R8_UNORM), (half, vk::Format::R8G8_UNORM)];
            self.video = Some(Upload::new(&self.vulkan, &planes)?);
        }
        if let Some(video) = &mut self.video {
            // SAFETY: as above.
            unsafe {
                video.fill(|planes| {
                    if let [luma, chroma] = planes {
                        picture.copy(luma, chroma);
                    }
                });
            }
        }
        Ok(())
    }

    /// Tells the shader where brightness and colour are.
    ///
    /// # Safety
    ///
    /// `set` must not be in use, and there must be two views, which live until the next
    /// drawing with `set` is over.
    unsafe fn describe(&self, set: vk::DescriptorSet, views: &[vk::ImageView]) {
        let image = |view: vk::ImageView| {
            [vk::DescriptorImageInfo::default()
                .image_view(view)
                .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)]
        };
        let (luma, chroma) = (image(views[0]), image(views[1]));
        let sampler = [vk::DescriptorImageInfo::default().sampler(self.sampler)];
        let write = |binding, kind| {
            vk::WriteDescriptorSet::default()
                .dst_set(set)
                .dst_binding(binding)
                .descriptor_type(kind)
        };
        let sampled = vk::DescriptorType::SAMPLED_IMAGE;
        let writes = [
            write(0, sampled).image_info(&luma),
            write(1, sampled).image_info(&chroma),
            write(2, vk::DescriptorType::SAMPLER).image_info(&sampler),
        ];
        // SAFETY: the caller promises that the set is free and the views are valid.
        unsafe { self.vulkan.device.update_descriptor_sets(&writes, &[]) };
    }

    /// Adds the drawing of one picture at this place.
    ///
    /// # Safety
    ///
    /// The command buffer must be recording inside of the render pass, and `set` must
    /// have been described.
    unsafe fn paint(
        &self,
        set: vk::DescriptorSet,
        [x, y, width, height]: [f32; 4],
        settings: [f32; SETTINGS],
    ) {
        let device = &self.vulkan.device;
        let viewport = vk::Viewport {
            x,
            y,
            width,
            height,
            min_depth: 0.0,
            max_depth: 1.0,
        };
        // The triangle is larger than the picture, so it is cut off here.
        let cut = vk::Rect2D {
            offset: vk::Offset2D {
                x: x as i32,
                y: y as i32,
            },
            extent: vk::Extent2D {
                width: width as u32,
                height: height as u32,
            },
        };
        let graphics = vk::PipelineBindPoint::GRAPHICS;
        let pixel = vk::ShaderStageFlags::FRAGMENT;
        let settings: Vec<u8> = settings.into_iter().flat_map(f32::to_ne_bytes).collect();
        // SAFETY: the caller promises that commands can be added here. The rest belongs
        // to this device, and the settings have the size that the layout says.
        unsafe {
            device.cmd_bind_pipeline(self.buffer, graphics, self.pipeline);
            device.cmd_set_viewport(self.buffer, 0, &[viewport]);
            device.cmd_set_scissor(self.buffer, 0, &[cut]);
            device.cmd_bind_descriptor_sets(self.buffer, graphics, self.layout, 0, &[set], &[]);
            device.cmd_push_constants(self.buffer, self.layout, pixel, 0, &settings);
            device.cmd_draw(self.buffer, 3, 1, 0, 0);
        }
    }

    /// Draws a picture, or black, and waits until the graphics chip is done. Returns
    /// false if the desktop did not take it.
    pub fn show(&mut self, picture: Option<&Picture>, size: (u32, u32)) -> Result<bool, Error> {
        // The second try is for a window that changed its size just now.
        for _ in 0..2 {
            if self.stale || self.wanted != size {
                self.resize(size)?;
            }
            if self.swapchain == vk::SwapchainKHR::null() || self.stale {
                return Ok(false);
            }
            // While the window cannot be seen, waiting again and again would hold up the
            // decoder, and frames would be lost.
            let patience = if self.hidden { 0 } else { HIDDEN };
            // SAFETY: the semaphore is not in use: every image we got so far was drawn
            // into, and that was waited for.
            let next = unsafe {
                self.swapchains.acquire_next_image(
                    self.swapchain,
                    patience,
                    self.free,
                    vk::Fence::null(),
                )
            };
            let index = match next {
                Ok((index, _)) => index,
                Err(vk::Result::TIMEOUT | vk::Result::NOT_READY) => {
                    self.hidden = true;
                    return Ok(false);
                }
                Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => {
                    self.stale = true;
                    continue;
                }
                Err(e) => return Err(Error::Vulkan("the next image", e)),
            };
            self.hidden = false;
            if let Some(picture) = picture.filter(|picture| picture.is_in_memory()) {
                self.load(picture)?;
            }
            return self.draw(picture, index).map(|()| true);
        }
        Ok(false)
    }

    fn draw(&mut self, picture: Option<&Picture>, index: u32) -> Result<(), Error> {
        let mut views = Vec::new();
        let result = self.draw_with(picture, index, &mut views);
        if result.is_err() {
            // Before the views go away, the graphics chip must be done with them.
            // SAFETY: always allowed for a device that is ours.
            let _ = unsafe { self.vulkan.device.device_wait_idle() };
        }
        for view in views {
            // SAFETY: made for this drawing, which is over.
            unsafe { self.vulkan.device.destroy_image_view(view, None) };
        }
        result
    }

    fn draw_with(
        &mut self,
        picture: Option<&Picture>,
        index: u32,
        views: &mut Vec<vk::ImageView>,
    ) -> Result<(), Error> {
        let device = &self.vulkan.device;
        let target = &self.targets[index as usize];
        let turns = picture.map(Picture::turns).unwrap_or_default();
        let readable = vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL;
        let pixels = vk::PipelineStageFlags::FRAGMENT_SHADER;
        // SAFETY: only one drawing happens at a time, and its fence is waited for below,
        // so the command buffer, the descriptors and `picture` are not in use elsewhere.
        // All handles belong to this device, and all descriptions outlive their calls.
        unsafe {
            let video = self.video.as_ref().filter(|_| turns.is_empty());
            if let Some(video) = video.filter(|_| picture.is_some()) {
                self.describe(self.sets[0], &video.views().collect::<Vec<_>>());
            } else if let Some(picture) = picture {
                let formats = [vk::Format::R8_UNORM, vk::Format::R8G8_UNORM];
                for (plane, format) in picture.planes().iter().zip(formats) {
                    let mut usage =
                        vk::ImageViewUsageCreateInfo::default().usage(vk::ImageUsageFlags::SAMPLED);
                    let view = vk::ImageViewCreateInfo::default()
                        .push_next(&mut usage)
                        .image(plane.image)
                        .view_type(vk::ImageViewType::TYPE_2D)
                        .format(format)
                        .subresource_range(WHOLE.aspect_mask(plane.aspect));
                    views.push(device.create_image_view(&view, None).context("a view")?);
                }
                self.describe(self.sets[0], views);
            }

            let once = vk::CommandBufferBeginInfo::default()
                .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
            device
                .begin_command_buffer(self.buffer, &once)
                .context("commands")?;
            for upload in [&self.notice, &self.video].into_iter().flatten() {
                if !upload.done {
                    upload.record(device, self.buffer);
                }
            }
            let barriers: Vec<_> = turns
                .iter()
                .map(|turn| {
                    // An image that belongs to one queue family is handed over to ours.
                    let ours = if turn.family == vk::QUEUE_FAMILY_IGNORED {
                        vk::QUEUE_FAMILY_IGNORED
                    } else {
                        self.vulkan.family
                    };
                    vk::ImageMemoryBarrier::default()
                        .dst_access_mask(vk::AccessFlags::SHADER_READ)
                        .old_layout(turn.layout)
                        .new_layout(readable)
                        .src_queue_family_index(turn.family)
                        .dst_queue_family_index(ours)
                        .image(turn.image)
                        .subresource_range(WHOLE)
                })
                .collect();
            if !barriers.is_empty() {
                device.cmd_pipeline_barrier(
                    self.buffer,
                    pixels,
                    pixels,
                    vk::DependencyFlags::empty(),
                    &[],
                    &[],
                    &barriers,
                );
            }
            let black = [vk::ClearValue {
                color: vk::ClearColorValue {
                    float32: [0.0, 0.0, 0.0, 1.0],
                },
            }];
            let area = vk::Rect2D::default().extent(self.size);
            let pass = vk::RenderPassBeginInfo::default()
                .render_pass(self.pass)
                .framebuffer(target.framebuffer)
                .render_area(area)
                .clear_values(&black);
            device.cmd_begin_render_pass(self.buffer, &pass, vk::SubpassContents::INLINE);
            if let Some(picture) = picture {
                let place = fit(picture.size(), (self.size.width, self.size.height));
                self.paint(self.sets[0], place, for_picture(picture));
            }
            if let Some(notice) = &self.notice {
                let place = place(notice.size(), self.size, picture.is_some());
                self.paint(self.sets[1], place, for_notice(notice.size()));
            }
            device.cmd_end_render_pass(self.buffer);
            device.end_command_buffer(self.buffer).context("commands")?;

            let output = vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT;
            let mut wait = vec![self.free];
            let mut wait_values = vec![0];
            let mut stages = vec![output];
            let mut signal = vec![target.drawn];
            let mut signal_values = vec![0];
            for turn in &turns {
                wait.push(turn.semaphore);
                wait_values.push(turn.value);
                stages.push(pixels);
                signal.push(turn.semaphore);
                signal_values.push(turn.value + 1);
            }
            let mut values = vk::TimelineSemaphoreSubmitInfo::default()
                .wait_semaphore_values(&wait_values)
                .signal_semaphore_values(&signal_values);
            let buffers = [self.buffer];
            let submit = vk::SubmitInfo::default()
                .push_next(&mut values)
                .wait_semaphores(&wait)
                .wait_dst_stage_mask(&stages)
                .command_buffers(&buffers)
                .signal_semaphores(&signal);
            device
                .queue_submit(self.vulkan.queue, &[submit], self.done)
                .context("drawing")?;
            if let Some(picture) = picture {
                picture.drawn(readable, self.vulkan.family);
            }

            let (drawn, chains, indices) = ([target.drawn], [self.swapchain], [index]);
            let present = vk::PresentInfoKHR::default()
                .wait_semaphores(&drawn)
                .swapchains(&chains)
                .image_indices(&indices);
            let shown = self.swapchains.queue_present(self.vulkan.queue, &present);
            device
                .wait_for_fences(&[self.done], true, PATIENCE)
                .context("drawing")?;
            device.reset_fences(&[self.done]).context("drawing")?;
            for upload in [&mut self.notice, &mut self.video].into_iter().flatten() {
                upload.done = true;
            }
            match shown {
                Ok(poor) => self.stale = poor,
                Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => self.stale = true,
                Err(e) => return Err(Error::Vulkan("showing", e)),
            }
        }
        Ok(())
    }
}

/// The numbers for the shader. `stored` is the size in memory, and `used` is how much of
/// it is picture. `last_chroma` is the middle of the last pixel with colour.
fn settings(
    used: (u32, u32),
    stored: (u32, u32),
    last_chroma: [f32; 2],
    colours: [[f32; 4]; 3],
) -> [f32; SETTINGS] {
    let (width, height) = (stored.0 as f32, stored.1 as f32);
    let (right, bottom) = (used.0 as f32, used.1 as f32);
    let mut settings = [0.0; SETTINGS];
    settings[..6].copy_from_slice(&[
        right / width,
        bottom / height,
        (right - 0.5) / width,
        (bottom - 0.5) / height,
        last_chroma[0],
        last_chroma[1],
    ]);
    let (parts, _) = settings[8..].as_chunks_mut::<4>();
    for (to, row) in parts.iter_mut().zip(colours) {
        *to = row;
    }
    settings
}

fn for_picture(picture: &Picture) -> [f32; SETTINGS] {
    let (size, stored) = (picture.size(), picture.stored());
    // Colour has half as many pixels in each direction.
    let last_chroma = [
        (size.0 as f32 - 1.0) / stored.0 as f32,
        (size.1 as f32 - 1.0) / stored.1 as f32,
    ];
    let (standard, full_range) = picture.colours();
    settings(size, stored, last_chroma, rows(standard, full_range))
}

fn for_notice(size: (u32, u32)) -> [f32; SETTINGS] {
    settings(size, size, [0.5; 2], rows(Standard::Bt709, true))
}

/// Where a notice goes: in the middle, or near the bottom if there is a picture. It is
/// only made smaller if the window is too small.
fn place(notice: (u32, u32), window: vk::Extent2D, picture: bool) -> [f32; 4] {
    let (right, bottom) = (window.width as f32, window.height as f32);
    let scale = (right / notice.0 as f32).min(bottom / notice.1 as f32);
    let scale = scale.min(1.0);
    let (width, height) = (
        (notice.0 as f32 * scale).floor(),
        (notice.1 as f32 * scale).floor(),
    );
    let down = if picture { 0.95 } else { 0.5 };
    [
        ((right - width) / 2.0).floor(),
        ((bottom - height) * down).floor(),
        width,
        height,
    ]
}

impl Target {
    /// # Safety
    ///
    /// The graphics chip must be done with it, and it must belong to `device`.
    unsafe fn destroy(self, device: &ash::Device) {
        // SAFETY: the caller promises it. Null handles are ignored.
        unsafe {
            device.destroy_framebuffer(self.framebuffer, None);
            device.destroy_image_view(self.view, None);
            device.destroy_semaphore(self.drawn, None);
        }
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        let device = &self.vulkan.device;
        // SAFETY: all of these are ours, and not in use after the wait. Null handles, for
        // things that were never made, are ignored. The device itself lives longer.
        unsafe {
            let _ = device.device_wait_idle();
            for upload in [self.notice.take(), self.video.take()]
                .into_iter()
                .flatten()
            {
                upload.destroy(device);
            }
            for target in self.targets.drain(..) {
                target.destroy(device);
            }
            self.swapchains.destroy_swapchain(self.swapchain, None);
            device.destroy_fence(self.done, None);
            device.destroy_semaphore(self.free, None);
            device.destroy_command_pool(self.commands, None);
            device.destroy_descriptor_pool(self.descriptors, None);
            device.destroy_sampler(self.sampler, None);
            device.destroy_pipeline(self.pipeline, None);
            device.destroy_pipeline_layout(self.layout, None);
            device.destroy_descriptor_set_layout(self.set_layout, None);
            device.destroy_render_pass(self.pass, None);
            self.surfaces.destroy_surface(self.surface, None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notices_stay_inside_the_window() {
        let window = |width, height| vk::Extent2D { width, height };
        assert_eq!(
            place((400, 100), window(1920, 1080), false),
            [760.0, 490.0, 400.0, 100.0]
        );
        assert_eq!(
            place((400, 100), window(1920, 1080), true),
            [760.0, 931.0, 400.0, 100.0]
        );
        assert_eq!(
            place((400, 100), window(200, 300), false),
            [0.0, 125.0, 200.0, 50.0]
        );
    }
}
