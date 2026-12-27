//! Reads one pixel of the window back, to measure when something can be seen.

use ash::vk;

use crate::{
    decoder::Vulkan,
    error::{Context, Error},
    upload::allocate,
};

/// The window's formats all have four bytes for one pixel.
const PIXEL: usize = 4;

pub struct Eye {
    buffer: vk::Buffer,
    memory: vk::DeviceMemory,
    /// The buffer, as this program sees it. Null until everything is ready.
    start: *const u8,
}

impl Eye {
    /// Has to be freed with `destroy`.
    pub fn new(vulkan: &Vulkan) -> Result<Self, Error> {
        let mut eye = Self {
            buffer: vk::Buffer::null(),
            memory: vk::DeviceMemory::null(),
            start: std::ptr::null(),
        };
        let result = eye.make(vulkan);
        if let Err(e) = result {
            // SAFETY: the chip has not used any of it.
            unsafe { eye.destroy(&vulkan.device) };
            return Err(e);
        }
        Ok(eye)
    }

    fn make(&mut self, vulkan: &Vulkan) -> Result<(), Error> {
        let device = &vulkan.device;
        let buffer = vk::BufferCreateInfo::default()
            .size(PIXEL as u64)
            .usage(vk::BufferUsageFlags::TRANSFER_DST);
        // SAFETY: the description is complete, everything belongs to this device, and
        // `self` keeps what was made so that it is freed after an error.
        unsafe {
            self.buffer = device.create_buffer(&buffer, None).context("a buffer")?;
            let needs = device.get_buffer_memory_requirements(self.buffer);
            let shared =
                vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT;
            self.memory = allocate(vulkan, needs, shared)?;
            device
                .bind_buffer_memory(self.buffer, self.memory, 0)
                .context("a buffer")?;
            let none = vk::MemoryMapFlags::empty();
            let start = device.map_memory(self.memory, 0, vk::WHOLE_SIZE, none);
            let start = start.context("a buffer")?.cast::<u8>();
            // So that it has a value before the first picture.
            start.write_bytes(0, PIXEL);
            self.start = start;
        }
        Ok(())
    }

    /// Adds the reading of the pixel at `at` to `commands`.
    ///
    /// # Safety
    ///
    /// `commands` must be recording outside of a render pass, and belong to `device`.
    /// `image` must be one of a swapchain that can be copied from, ready to be shown, and
    /// have a pixel at `at`.
    pub unsafe fn record(
        &self,
        device: &ash::Device,
        commands: vk::CommandBuffer,
        image: vk::Image,
        at: (u32, u32),
    ) {
        let (show, read) = (
            vk::ImageLayout::PRESENT_SRC_KHR,
            vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
        );
        let change = vk::ImageMemoryBarrier::default()
            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .image(image)
            .subresource_range(vk::ImageSubresourceRange {
                aspect_mask: vk::ImageAspectFlags::COLOR,
                base_mip_level: 0,
                level_count: 1,
                base_array_layer: 0,
                layer_count: 1,
            });
        let before = change
            .src_access_mask(vk::AccessFlags::MEMORY_WRITE)
            .dst_access_mask(vk::AccessFlags::TRANSFER_READ)
            .old_layout(show)
            .new_layout(read);
        let after = change.old_layout(read).new_layout(show);
        let written = vk::BufferMemoryBarrier::default()
            .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
            .dst_access_mask(vk::AccessFlags::HOST_READ)
            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .buffer(self.buffer)
            .size(vk::WHOLE_SIZE);
        let region = vk::BufferImageCopy::default()
            .image_subresource(vk::ImageSubresourceLayers {
                aspect_mask: vk::ImageAspectFlags::COLOR,
                mip_level: 0,
                base_array_layer: 0,
                layer_count: 1,
            })
            .image_offset(vk::Offset3D {
                x: at.0 as i32,
                y: at.1 as i32,
                z: 0,
            })
            .image_extent(vk::Extent3D {
                width: 1,
                height: 1,
                depth: 1,
            });
        let (all, copy) = (
            vk::PipelineStageFlags::ALL_COMMANDS,
            vk::PipelineStageFlags::TRANSFER,
        );
        let end = vk::PipelineStageFlags::HOST | vk::PipelineStageFlags::BOTTOM_OF_PIPE;
        let none = vk::DependencyFlags::empty();
        // SAFETY: the caller promises that commands can be added and that the image fits.
        // The buffer has room for one pixel.
        unsafe {
            device.cmd_pipeline_barrier(commands, all, copy, none, &[], &[], &[before]);
            device.cmd_copy_image_to_buffer(commands, image, read, self.buffer, &[region]);
            device.cmd_pipeline_barrier(commands, copy, end, none, &[], &[written], &[after]);
        }
    }

    /// How bright the pixel was, from 0 to 255. The drawing has to be waited for before.
    pub fn brightness(&self) -> Option<u8> {
        if self.start.is_null() {
            return None;
        }
        // SAFETY: the buffer stays mapped until `destroy` and has this many bytes, which
        // `make` has written. A volatile read, because the chip changes them.
        let pixel = unsafe { self.start.cast::<[u8; PIXEL]>().read_volatile() };
        // Which colour is which does not matter for black and white.
        let sum: u16 = pixel[..3].iter().map(|part| u16::from(*part)).sum();
        Some((sum / 3) as u8)
    }

    /// # Safety
    ///
    /// The graphics chip must be done with it, and it must belong to `device`.
    pub unsafe fn destroy(self, device: &ash::Device) {
        // SAFETY: the caller promises it. Null handles are ignored, and freeing the memory
        // also ends the mapping.
        unsafe {
            device.destroy_buffer(self.buffer, None);
            device.free_memory(self.memory, None);
        }
    }
}
