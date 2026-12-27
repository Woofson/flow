//! Bringing pictures from normal memory to the graphics chip: text, and video that the
//! processor had to decode. Other video is on the chip already.

use std::{ops::Range, ptr, slice};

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

/// One image: width, height, and what a pixel is.
pub type Plane = ((u32, u32), vk::Format);

#[derive(Default)]
struct Part {
    image: vk::Image,
    memory: vk::DeviceMemory,
    view: vk::ImageView,
    size: (u32, u32),
    /// Where its pixels are in the buffer.
    bytes: Range<usize>,
}

/// Images on the chip, and a buffer that both can reach. A drawing copies from one to the
/// other.
pub struct Upload {
    buffer: vk::Buffer,
    memory: vk::DeviceMemory,
    /// The buffer, as this program sees it.
    start: *mut u8,
    parts: Vec<Part>,
    /// Whether the images have what is in the buffer.
    pub done: bool,
}

impl Upload {
    /// Has to be freed with `destroy`.
    pub fn new(vulkan: &Vulkan, planes: &[Plane]) -> Result<Self, Error> {
        let mut upload = Self {
            buffer: vk::Buffer::null(),
            memory: vk::DeviceMemory::null(),
            start: ptr::null_mut(),
            parts: Vec::new(),
            done: false,
        };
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
        // SAFETY: the chip belongs to this instance.
        let about = unsafe { vulkan.instance.get_physical_device_properties(vulkan.chip) };
        // The size of video comes from the host, so it can be anything.
        let most = about.limits.max_image_dimension2_d;
        if !planes.iter().all(|(size, _)| fits(*size, most)) {
            return Err(Error::Missing(
                "the picture is too large for the graphics chip",
            ));
        }
        let mut len = 0;
        // SAFETY: the descriptions are complete, everything belongs to this device, and
        // `self` keeps what was made so that it is freed after an error.
        unsafe {
            for (size, format) in planes.iter().copied() {
                let pixel = match format {
                    vk::Format::R8G8B8A8_UNORM => 4,
                    vk::Format::R8G8_UNORM => 2,
                    _ => 1,
                };
                let bytes = len..len + pixel * size.0 as usize * size.1 as usize;
                // Copies have to start at a whole pixel.
                len = bytes.end.next_multiple_of(4);
                let image = vk::ImageCreateInfo::default()
                    .image_type(vk::ImageType::TYPE_2D)
                    .format(format)
                    .extent(extent(size))
                    .mip_levels(1)
                    .array_layers(1)
                    .samples(vk::SampleCountFlags::TYPE_1)
                    .tiling(vk::ImageTiling::OPTIMAL)
                    .usage(vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST);
                self.parts.push(Part {
                    size,
                    bytes,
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
                    .format(format)
                    .subresource_range(WHOLE);
                part.view = device.create_image_view(&view, None).context("a view")?;
            }
            let buffer = vk::BufferCreateInfo::default()
                .size(len as u64)
                .usage(vk::BufferUsageFlags::TRANSFER_SRC);
            self.buffer = device.create_buffer(&buffer, None).context("a buffer")?;
            let needs = device.get_buffer_memory_requirements(self.buffer);
            let shared =
                vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT;
            self.memory = allocate(vulkan, needs, shared)?;
            device
                .bind_buffer_memory(self.buffer, self.memory, 0)
                .context("a buffer")?;
            let none = vk::MemoryMapFlags::empty();
            let start = device.map_memory(self.memory, 0, len as u64, none);
            self.start = start.context("a buffer")?.cast();
            // So that all of it has a value, which `fill` relies on.
            ptr::write_bytes(self.start, 0, len);
        }
        Ok(())
    }

    /// Changes the pixels, which the next `record` copies. `write` gets them for one plane
    /// after the other.
    ///
    /// # Safety
    ///
    /// The graphics chip must be done with the copy before.
    pub unsafe fn fill(&mut self, write: impl FnOnce(&mut [&mut [u8]])) {
        let planes = self.parts.iter().map(|part| {
            // SAFETY: the buffer stays mapped until `destroy` and is at least this large.
            // The parts do not overlap, and the caller promises that nobody reads it.
            unsafe { slice::from_raw_parts_mut(self.start.add(part.bytes.start), part.bytes.len()) }
        });
        write(&mut planes.collect::<Vec<_>>());
        self.done = false;
    }

    /// The size of the first image.
    pub fn size(&self) -> (u32, u32) {
        self.parts.first().map_or((0, 0), |part| part.size)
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
                .buffer_offset(part.bytes.start as u64)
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
            // This also ends the mapping.
            device.free_memory(self.memory, None);
        }
    }
}

/// Whether the graphics chip can have an image of this size.
fn fits((width, height): (u32, u32), most: u32) -> bool {
    (1..=most).contains(&width) && (1..=most).contains(&height)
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
pub unsafe fn allocate(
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn images_have_to_fit_the_chip() {
        assert!(fits((1, 1), 16384));
        assert!(fits((16384, 16384), 16384));
        for size in [(0, 1), (1, 0), (16385, 1), (1, 16385), (u32::MAX, u32::MAX)] {
            assert!(!fits(size, 16384), "{size:?}");
        }
    }
}
