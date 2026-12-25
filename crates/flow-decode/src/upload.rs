//! Bringing a small picture from normal memory to the graphics chip. Video does not go
//! this way: it is on the chip already.

use ash::vk;

use crate::{
    decoder::Vulkan,
    error::{Context, Error},
};

const WHOLE: vk::ImageSubresourceRange = vk::ImageSubresourceRange {
    aspect_mask: vk::ImageAspectFlags::COLOR,
    base_mip_level: 0,
    level_count: 1,
    base_array_layer: 0,
    layer_count: 1,
};

/// Pixels for one image: one byte each for brightness, two for colour.
pub struct Plane<'a> {
    pub size: (u32, u32),
    pub format: vk::Format,
    pub bytes: &'a [u8],
}

#[derive(Default)]
struct Part {
    image: vk::Image,
    memory: vk::DeviceMemory,
    view: vk::ImageView,
    size: (u32, u32),
    offset: u64,
}

/// Images on the chip that are filled by the next drawing.
#[derive(Default)]
pub struct Upload {
    buffer: vk::Buffer,
    memory: vk::DeviceMemory,
    parts: Vec<Part>,
    pub done: bool,
}

impl Upload {
    /// Has to be freed with `destroy`.
    pub fn new(vulkan: &Vulkan, planes: &[Plane]) -> Result<Self, Error> {
        let mut upload = Self::default();
        let result = upload.make(vulkan, planes);
        if let Err(e) = result {
            // SAFETY: the chip has not used any of it.
            unsafe { upload.destroy(&vulkan.device) };
            return Err(e);
        }
        Ok(upload)
    }

    fn make(&mut self, vulkan: &Vulkan, planes: &[Plane]) -> Result<(), Error> {
        let device = &vulkan.device;
        let mut bytes = Vec::new();
        // SAFETY: the descriptions are complete, everything belongs to this device, and
        // `self` keeps what was made so that it is freed after an error. The memory is
        // mapped with the size of `bytes`, which is copied there.
        unsafe {
            for plane in planes {
                let image = vk::ImageCreateInfo::default()
                    .image_type(vk::ImageType::TYPE_2D)
                    .format(plane.format)
                    .extent(extent(plane.size))
                    .mip_levels(1)
                    .array_layers(1)
                    .samples(vk::SampleCountFlags::TYPE_1)
                    .tiling(vk::ImageTiling::OPTIMAL)
                    .usage(vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST);
                self.parts.push(Part {
                    size: plane.size,
                    offset: bytes.len() as u64,
                    ..Part::default()
                });
                let Some(part) = self.parts.last_mut() else {
                    continue;
                };
                part.image = device.create_image(&image, None).context("an image")?;
                let needs = device.get_image_memory_requirements(part.image);
                part.memory = allocate(vulkan, needs, vk::MemoryPropertyFlags::DEVICE_LOCAL)?;
                device
                    .bind_image_memory(part.image, part.memory, 0)
                    .context("an image")?;
                let view = vk::ImageViewCreateInfo::default()
                    .image(part.image)
                    .view_type(vk::ImageViewType::TYPE_2D)
                    .format(plane.format)
                    .subresource_range(WHOLE);
                part.view = device.create_image_view(&view, None).context("a view")?;
                bytes.extend_from_slice(plane.bytes);
                // Copies have to start at a whole pixel.
                bytes.resize(bytes.len().next_multiple_of(4), 0);
            }
            let buffer = vk::BufferCreateInfo::default()
                .size(bytes.len() as u64)
                .usage(vk::BufferUsageFlags::TRANSFER_SRC);
            self.buffer = device.create_buffer(&buffer, None).context("a buffer")?;
            let needs = device.get_buffer_memory_requirements(self.buffer);
            let shared =
                vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT;
            self.memory = allocate(vulkan, needs, shared)?;
            device
                .bind_buffer_memory(self.buffer, self.memory, 0)
                .context("a buffer")?;
            let to = device
                .map_memory(
                    self.memory,
                    0,
                    bytes.len() as u64,
                    vk::MemoryMapFlags::empty(),
                )
                .context("a buffer")?;
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), to.cast::<u8>(), bytes.len());
            device.unmap_memory(self.memory);
        }
        Ok(())
    }

    pub fn views(&self) -> impl Iterator<Item = vk::ImageView> {
        self.parts.iter().map(|part| part.view)
    }

    /// Adds the copy to `commands`. The images can be read by shaders after it.
    ///
    /// # Safety
    ///
    /// `commands` must be recording outside of a render pass, and belong to `device`.
    pub unsafe fn record(&self, device: &ash::Device, commands: vk::CommandBuffer) {
        let (copy, pixels) = (
            vk::PipelineStageFlags::TRANSFER,
            vk::PipelineStageFlags::FRAGMENT_SHADER,
        );
        let to = vk::ImageLayout::TRANSFER_DST_OPTIMAL;
        for part in &self.parts {
            let change = vk::ImageMemoryBarrier::default()
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .image(part.image)
                .subresource_range(WHOLE);
            let before = change
                .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                .old_layout(vk::ImageLayout::UNDEFINED)
                .new_layout(to);
            let after = change
                .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                .dst_access_mask(vk::AccessFlags::SHADER_READ)
                .old_layout(to)
                .new_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL);
            let region = vk::BufferImageCopy::default()
                .buffer_offset(part.offset)
                .image_subresource(vk::ImageSubresourceLayers {
                    aspect_mask: vk::ImageAspectFlags::COLOR,
                    mip_level: 0,
                    base_array_layer: 0,
                    layer_count: 1,
                })
                .image_extent(extent(part.size));
            let none = vk::DependencyFlags::empty();
            let start = vk::PipelineStageFlags::TOP_OF_PIPE;
            // SAFETY: the caller promises that commands can be added, and the buffer has
            // the pixels of every part at its offset.
            unsafe {
                device.cmd_pipeline_barrier(commands, start, copy, none, &[], &[], &[before]);
                device.cmd_copy_buffer_to_image(commands, self.buffer, part.image, to, &[region]);
                device.cmd_pipeline_barrier(commands, copy, pixels, none, &[], &[], &[after]);
            }
        }
    }

    /// # Safety
    ///
    /// The graphics chip must be done with it, and it must belong to `device`.
    pub unsafe fn destroy(self, device: &ash::Device) {
        // SAFETY: the caller promises it. Null handles are ignored.
        unsafe {
            for part in self.parts {
                device.destroy_image_view(part.view, None);
                device.destroy_image(part.image, None);
                device.free_memory(part.memory, None);
            }
            device.destroy_buffer(self.buffer, None);
            device.free_memory(self.memory, None);
        }
    }
}

fn extent((width, height): (u32, u32)) -> vk::Extent3D {
    vk::Extent3D {
        width,
        height,
        depth: 1,
    }
}

/// # Safety
///
/// `needs` must come from the device of `vulkan`.
unsafe fn allocate(
    vulkan: &Vulkan,
    needs: vk::MemoryRequirements,
    wanted: vk::MemoryPropertyFlags,
) -> Result<vk::DeviceMemory, Error> {
    // SAFETY: the chip belongs to this instance, and the caller promises the rest.
    unsafe {
        let about = vulkan
            .instance
            .get_physical_device_memory_properties(vulkan.chip);
        let kind = about
            .memory_types_as_slice()
            .iter()
            .enumerate()
            .find(|(i, kind)| {
                needs.memory_type_bits & (1 << i) != 0 && kind.property_flags.contains(wanted)
            });
        let (kind, _) = kind.ok_or(Error::Missing("the graphics chip has no such memory"))?;
        let about = vk::MemoryAllocateInfo::default()
            .allocation_size(needs.size)
            .memory_type_index(kind as u32);
        vulkan
            .device
            .allocate_memory(&about, None)
            .context("graphics memory")
    }
}
