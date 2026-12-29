//! Copies an OpenGL texture into linear GPU memory that NVENC can read.

use std::{ffi::CStr, ptr};

use libloading::Library;

use super::{Error, ffi::*};

pub struct Cuda {
    api: Api,
    context: CUcontext,
    texture: CUgraphicsResource,
    memory: Memory,
    // Last, so that the code stays loaded while the driver is shut down.
    _library: Library,
}

/// An image in linear GPU memory, four bytes per pixel.
#[derive(Clone, Copy)]
pub struct Memory {
    pub address: CUdeviceptr,
    /// Bytes from one row to the next.
    pub pitch: usize,
    pub width: u32,
    pub height: u32,
}

struct Api {
    error_name: tcuGetErrorName,
    init: tcuInit,
    device: tcuDeviceGet,
    create_context: tcuCtxCreate_v2,
    destroy_context: tcuCtxDestroy_v2,
    allocate: tcuMemAllocPitch_v2,
    free: tcuMemFree_v2,
    copy: tcuMemcpy2D_v2,
    synchronize: tcuStreamSynchronize,
    register: tcuGraphicsGLRegisterImage,
    unregister: tcuGraphicsUnregisterResource,
    map: tcuGraphicsMapResources,
    unmap: tcuGraphicsUnmapResources,
    mapped_array: tcuGraphicsSubResourceGetMappedArray,
}

/// Calls a driver function. All of them are checked when they are loaded.
macro_rules! call {
    ($api:expr, $name:ident ( $($arg:expr),* $(,)? )) => {
        ($api.$name.expect("checked when loading"))($($arg),*)
    };
}

/// Looks up a function.
///
/// # Safety
///
/// `T` must be the `Option` of the function's real type.
unsafe fn load<T: Copy>(library: &Library, name: &str) -> Result<T, Error> {
    // SAFETY: the caller vouches for the type.
    let symbol = unsafe { library.get::<T>(name.as_bytes()) };
    symbol
        .map(|s| *s)
        .map_err(|e| Error::Missing(e.to_string()))
}

impl Cuda {
    /// Prepares copies from `texture`, which must belong to the OpenGL context of
    /// this thread and outlive the result.
    pub fn new(device: i32, texture: GLuint, size: (u32, u32)) -> Result<Self, Error> {
        // SAFETY: loading the driver's library runs only its own start-up code.
        let library =
            unsafe { Library::new("libcuda.so.1") }.map_err(|e| Error::Missing(e.to_string()))?;
        let l = &library;
        // SAFETY: each type belongs to the name, as paired in dynlink_loader.h.
        let api = unsafe {
            Api {
                error_name: load(l, "cuGetErrorName")?,
                init: load(l, "cuInit")?,
                device: load(l, "cuDeviceGet")?,
                create_context: load(l, "cuCtxCreate_v2")?,
                destroy_context: load(l, "cuCtxDestroy_v2")?,
                allocate: load(l, "cuMemAllocPitch_v2")?,
                free: load(l, "cuMemFree_v2")?,
                copy: load(l, "cuMemcpy2D_v2")?,
                synchronize: load(l, "cuStreamSynchronize")?,
                register: load(l, "cuGraphicsGLRegisterImage")?,
                unregister: load(l, "cuGraphicsUnregisterResource")?,
                map: load(l, "cuGraphicsMapResources")?,
                unmap: load(l, "cuGraphicsUnmapResources")?,
                mapped_array: load(l, "cuGraphicsSubResourceGetMappedArray")?,
            }
        };
        let mut context = ptr::null_mut();
        // SAFETY: the pointers are valid, and CUDA is initialized first.
        unsafe {
            let mut handle = 0;
            api.check("start", call!(api, init(0)))?;
            api.check(
                "open the graphics card",
                call!(api, device(&mut handle, device)),
            )?;
            api.check("start", call!(api, create_context(&mut context, 0, handle)))?;
        }
        // From here on, `Drop` cleans up after an error.
        let mut cuda = Self {
            api,
            context,
            texture: ptr::null_mut(),
            memory: Memory {
                address: 0,
                pitch: 0,
                width: 0,
                height: 0,
            },
            _library: library,
        };
        cuda.prepare(texture, size)?;
        Ok(cuda)
    }

    /// Prepares copies from this texture, for which the same is true as in [`Self::new`],
    /// after [`Self::release`]. Opening the card again would take 0.1 s.
    pub fn prepare(&mut self, texture: GLuint, size: (u32, u32)) -> Result<(), Error> {
        (self.memory.width, self.memory.height) = size;
        let (api, memory) = (&self.api, &mut self.memory);
        // SAFETY: creating the context made it current on this thread, the pointers
        // are valid, and the caller vouches for the texture.
        unsafe {
            let (row, rows) = (size.0 as usize * 4, size.1 as usize);
            let result = call!(
                api,
                allocate(&mut memory.address, &mut memory.pitch, row, rows, 16)
            );
            api.check("allocate memory", result)?;
            let flags = CU_GRAPHICS_REGISTER_FLAGS_READ_ONLY;
            let result = call!(
                api,
                register(&mut self.texture, texture, GL_TEXTURE_2D, flags)
            );
            api.check("use the OpenGL texture", result)
        }
    }

    /// Gives the texture and the memory back. No encoder session may use them any more.
    pub fn release(&mut self) {
        // SAFETY: both are ours and nothing uses them. Errors change nothing at this
        // point.
        unsafe {
            if !self.texture.is_null() {
                call!(self.api, unregister(self.texture));
            }
            if self.memory.address != 0 {
                call!(self.api, free(self.memory.address));
            }
        }
        self.texture = ptr::null_mut();
        self.memory.address = 0;
    }

    pub fn context(&self) -> CUcontext {
        self.context
    }

    pub fn memory(&self) -> Memory {
        self.memory
    }

    /// Copies the texture into the memory, and waits until that is done.
    pub fn copy_from_texture(&mut self) -> Result<(), Error> {
        let (api, stream) = (&self.api, ptr::null_mut());
        // SAFETY: the texture is registered. Mapping also waits for OpenGL.
        api.check("map the texture", unsafe {
            call!(api, map(1, &mut self.texture, stream))
        })?;
        let copied = self.copy_mapped();
        // SAFETY: it was mapped above.
        let unmapped = unsafe { call!(self.api, unmap(1, &mut self.texture, stream)) };
        copied?;
        self.api.check("unmap the texture", unmapped)?;
        // Copies inside the GPU return early, and NVENC does not wait for them.
        // SAFETY: null is the default stream, which the copy ran on.
        self.api.check("finish the copy", unsafe {
            call!(self.api, synchronize(stream))
        })
    }

    fn copy_mapped(&self) -> Result<(), Error> {
        let mut array = ptr::null_mut();
        // SAFETY: the texture is mapped, and has one layer and one level.
        self.api.check("read the texture", unsafe {
            call!(self.api, mapped_array(&mut array, self.texture, 0, 0))
        })?;
        let copy = CUDA_MEMCPY2D {
            srcMemoryType: CU_MEMORYTYPE_ARRAY,
            srcArray: array,
            dstMemoryType: CU_MEMORYTYPE_DEVICE,
            dstDevice: self.memory.address,
            dstPitch: self.memory.pitch,
            WidthInBytes: self.memory.width as usize * 4,
            Height: self.memory.height as usize,
            ..Default::default()
        };
        // SAFETY: the texture and the memory both have this size.
        self.api
            .check("copy the image", unsafe { call!(self.api, copy(&copy)) })
    }
}

impl Drop for Cuda {
    fn drop(&mut self) {
        self.release();
        // SAFETY: the context is ours, and the encoder session that used it is already
        // gone. Errors change nothing at this point.
        unsafe { call!(self.api, destroy_context(self.context)) };
    }
}

impl Api {
    fn check(&self, what: &'static str, result: CUresult) -> Result<(), Error> {
        if result == 0 {
            return Ok(());
        }
        let mut name = ptr::null();
        // SAFETY: the pointer is valid. On success it points to a constant string.
        let name = unsafe {
            if call!(self, error_name(result, &mut name)) == 0 && !name.is_null() {
                CStr::from_ptr(name).to_string_lossy().into_owned()
            } else {
                format!("error {result}")
            }
        };
        Err(Error::Cuda(what, name))
    }
}
