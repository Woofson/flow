//! Copies DMA-BUF images into an ordinary OpenGL texture.

use std::{ffi::CStr, mem, os::fd::AsRawFd, ptr, sync::Arc};

use flow_platform_linux::capture::DmaBuf;
use libloading::Library;

use super::{Error, ffi::*};

/// Captures reuse a few buffers. More than this means the capture was restarted.
const MAX_IMPORTS: usize = 8;

pub struct Gl {
    egl: Egl,
    api: Api,
    display: EGLDisplay,
    context: EGLContext,
    texture: GLuint,
    framebuffer: GLuint,
    size: (GLint, GLint),
    imports: Vec<Import>,
    // Last, so that the code stays loaded while the driver is shut down.
    _library: Library,
}

/// A buffer that OpenGL can read. Holding the `Arc` makes sure that the address
/// is not reused, so comparing pointers is enough to recognise the buffer.
struct Import {
    buffer: Arc<DmaBuf>,
    image: EGLImage,
    texture: GLuint,
    framebuffer: GLuint,
}

struct Egl {
    get_error: PFNEGLGETERRORPROC,
    initialize: PFNEGLINITIALIZEPROC,
    terminate: PFNEGLTERMINATEPROC,
    bind_api: PFNEGLBINDAPIPROC,
    create_context: PFNEGLCREATECONTEXTPROC,
    destroy_context: PFNEGLDESTROYCONTEXTPROC,
    make_current: PFNEGLMAKECURRENTPROC,
    get_platform_display: PFNEGLGETPLATFORMDISPLAYPROC,
    create_image: PFNEGLCREATEIMAGEPROC,
    destroy_image: PFNEGLDESTROYIMAGEPROC,
    query_devices: PFNEGLQUERYDEVICESEXTPROC,
    query_device: PFNEGLQUERYDEVICEATTRIBEXTPROC,
}

struct Api {
    get_error: GlGetError,
    gen_textures: PFNGLGENTEXTURESEXTPROC,
    delete_textures: PFNGLDELETETEXTURESEXTPROC,
    bind_texture: PFNGLBINDTEXTUREEXTPROC,
    create_textures: PFNGLCREATETEXTURESPROC,
    texture_storage: PFNGLTEXTURESTORAGE2DPROC,
    texture_from_image: PFNGLEGLIMAGETARGETTEXTURE2DOESPROC,
    create_framebuffers: PFNGLCREATEFRAMEBUFFERSPROC,
    delete_framebuffers: PFNGLDELETEFRAMEBUFFERSPROC,
    framebuffer_texture: PFNGLNAMEDFRAMEBUFFERTEXTUREPROC,
    framebuffer_status: PFNGLCHECKNAMEDFRAMEBUFFERSTATUSPROC,
    blit: PFNGLBLITNAMEDFRAMEBUFFERPROC,
}

/// `glGetError`. It is as old as OpenGL itself, so the headers have no type for it.
type GlGetError = Option<unsafe extern "C" fn() -> GLenum>;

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
unsafe fn load<T>(get: PFNEGLGETPROCADDRESSPROC, name: &CStr) -> Result<T, Error> {
    const { assert!(size_of::<T>() == size_of::<Option<unsafe extern "C" fn()>>()) };
    let get = get.ok_or_else(|| Error::Missing("eglGetProcAddress".into()))?;
    // SAFETY: `name` is a C string.
    let function = unsafe { get(name.as_ptr()) };
    if function.is_none() {
        return Err(Error::Missing(name.to_string_lossy().into_owned()));
    }
    // SAFETY: both are nullable function pointers, and the caller vouches for the type.
    Ok(unsafe { mem::transmute_copy(&function) })
}

impl Gl {
    /// Opens the first NVIDIA card. Also returns its CUDA device number.
    pub fn new(size: (u32, u32)) -> Result<(Self, i32), Error> {
        // SAFETY: loading the system's EGL library runs only its own start-up code.
        let library =
            unsafe { Library::new("libEGL.so.1") }.map_err(|e| Error::Missing(e.to_string()))?;
        // SAFETY: the type is the one from the EGL header.
        let get = unsafe { library.get::<PFNEGLGETPROCADDRESSPROC>(b"eglGetProcAddress\0") }
            .map_err(|e| Error::Missing(e.to_string()))?;
        let get = *get;
        // SAFETY: every field has the header's type for the function of that name.
        let (egl, api) = unsafe {
            let egl = Egl {
                get_error: load(get, c"eglGetError")?,
                initialize: load(get, c"eglInitialize")?,
                terminate: load(get, c"eglTerminate")?,
                bind_api: load(get, c"eglBindAPI")?,
                create_context: load(get, c"eglCreateContext")?,
                destroy_context: load(get, c"eglDestroyContext")?,
                make_current: load(get, c"eglMakeCurrent")?,
                get_platform_display: load(get, c"eglGetPlatformDisplay")?,
                create_image: load(get, c"eglCreateImage")?,
                destroy_image: load(get, c"eglDestroyImage")?,
                query_devices: load(get, c"eglQueryDevicesEXT")?,
                query_device: load(get, c"eglQueryDeviceAttribEXT")?,
            };
            let api = Api {
                get_error: load(get, c"glGetError")?,
                gen_textures: load(get, c"glGenTextures")?,
                delete_textures: load(get, c"glDeleteTextures")?,
                bind_texture: load(get, c"glBindTexture")?,
                create_textures: load(get, c"glCreateTextures")?,
                texture_storage: load(get, c"glTextureStorage2D")?,
                texture_from_image: load(get, c"glEGLImageTargetTexture2DOES")?,
                create_framebuffers: load(get, c"glCreateFramebuffers")?,
                delete_framebuffers: load(get, c"glDeleteFramebuffers")?,
                framebuffer_texture: load(get, c"glNamedFramebufferTexture")?,
                framebuffer_status: load(get, c"glCheckNamedFramebufferStatus")?,
                blit: load(get, c"glBlitNamedFramebuffer")?,
            };
            (egl, api)
        };

        let (device, cuda_device) = egl.nvidia_device()?;
        // SAFETY: `device` comes from EGL, and no attributes are allowed.
        let display = unsafe {
            call!(
                egl,
                get_platform_display(EGL_PLATFORM_DEVICE_EXT, device, ptr::null())
            )
        };
        if display.is_null() {
            return Err(egl.error("open the graphics card"));
        }
        let none = ptr::null_mut();
        // SAFETY: the display is valid, and both version pointers may be null.
        if unsafe { call!(egl, initialize(display, none, none)) } == 0 {
            return Err(egl.error("open the graphics card"));
        }
        // From here on, `Drop` cleans up after an error.
        let mut gl = Self {
            egl,
            api,
            display,
            context: ptr::null_mut(),
            texture: 0,
            framebuffer: 0,
            size: (size.0 as GLint, size.1 as GLint),
            imports: Vec::new(),
            _library: library,
        };
        gl.set_up()?;
        Ok((gl, cuda_device))
    }

    fn set_up(&mut self) -> Result<(), Error> {
        let version = [
            EGL_CONTEXT_MAJOR_VERSION as EGLint,
            4,
            EGL_CONTEXT_MINOR_VERSION as EGLint,
            5,
            EGL_NONE as EGLint,
        ];
        let (none, no_config) = (ptr::null_mut(), ptr::null_mut());
        // SAFETY: the display is initialized, the list ends with EGL_NONE, and a
        // context without a surface is allowed because we only draw to textures.
        let current = unsafe {
            call!(self.egl, bind_api(EGL_OPENGL_API));
            self.context = call!(
                self.egl,
                create_context(self.display, no_config, none, version.as_ptr())
            );
            !self.context.is_null()
                && call!(
                    self.egl,
                    make_current(self.display, none, none, self.context)
                ) != 0
        };
        if !current {
            return Err(self.egl.error("start OpenGL 4.5"));
        }
        self.create_texture()
    }

    /// Makes another [`Self::texture`] with this size. Nothing may use the old one.
    pub fn resize(&mut self, size: (u32, u32)) -> Result<(), Error> {
        self.forget_imports();
        self.delete_texture();
        self.size = (size.0 as GLint, size.1 as GLint);
        self.create_texture()
    }

    fn create_texture(&mut self) -> Result<(), Error> {
        // SAFETY: the context is current, and the pointers are valid for one name.
        unsafe {
            call!(
                self.api,
                create_textures(GL_TEXTURE_2D, 1, &mut self.texture)
            );
            let (w, h) = self.size;
            call!(self.api, texture_storage(self.texture, 1, GL_RGBA8, w, h));
        }
        self.framebuffer = self.framebuffer_for(self.texture)?;
        self.check("create a texture")
    }

    pub fn texture(&self) -> GLuint {
        self.texture
    }

    /// Copies an image into [`Self::texture`].
    pub fn copy_from(&mut self, buffer: &Arc<DmaBuf>) -> Result<(), Error> {
        let known = self
            .imports
            .iter()
            .position(|i| Arc::ptr_eq(&i.buffer, buffer));
        let index = match known {
            Some(index) => index,
            None => {
                if self.imports.len() >= MAX_IMPORTS {
                    self.forget_imports();
                }
                let import = self.import(buffer)?;
                self.imports.push(import);
                self.imports.len() - 1
            }
        };
        let from = self.imports[index].framebuffer;
        let (w, h) = self.size;
        // SAFETY: the context is current and both framebuffers are complete.
        unsafe {
            call!(
                self.api,
                blit(
                    from,
                    self.framebuffer,
                    0,
                    0,
                    w,
                    h,
                    0,
                    0,
                    w,
                    h,
                    GL_COLOR_BUFFER_BIT,
                    GL_NEAREST
                )
            );
        }
        self.check("copy the image")
    }

    fn import(&self, buffer: &Arc<DmaBuf>) -> Result<Import, Error> {
        let attributes = [
            (EGL_WIDTH, buffer.width as EGLAttrib),
            (EGL_HEIGHT, buffer.height as EGLAttrib),
            (EGL_LINUX_DRM_FOURCC_EXT, buffer.fourcc as EGLAttrib),
            (
                EGL_DMA_BUF_PLANE0_FD_EXT,
                buffer.fd.as_raw_fd() as EGLAttrib,
            ),
            (EGL_DMA_BUF_PLANE0_OFFSET_EXT, buffer.offset as EGLAttrib),
            (EGL_DMA_BUF_PLANE0_PITCH_EXT, buffer.stride as EGLAttrib),
            (
                EGL_DMA_BUF_PLANE0_MODIFIER_LO_EXT,
                (buffer.modifier & 0xffff_ffff) as EGLAttrib,
            ),
            (
                EGL_DMA_BUF_PLANE0_MODIFIER_HI_EXT,
                (buffer.modifier >> 32) as EGLAttrib,
            ),
        ];
        let mut list: Vec<EGLAttrib> = Vec::new();
        for (name, value) in attributes {
            list.extend([name as EGLAttrib, value]);
        }
        list.push(EGL_NONE as EGLAttrib);
        let none = ptr::null_mut();
        // SAFETY: the list describes the buffer and ends with EGL_NONE. EGL does
        // not take the descriptor, and it is open during the call.
        let image = unsafe {
            call!(
                self.egl,
                create_image(
                    self.display,
                    none,
                    EGL_LINUX_DMA_BUF_EXT,
                    none,
                    list.as_ptr()
                )
            )
        };
        if image.is_null() {
            return Err(self.egl.error("open the captured buffer"));
        }
        let mut import = Import {
            buffer: Arc::clone(buffer),
            image,
            texture: 0,
            framebuffer: 0,
        };
        // SAFETY: the context is current and the image is valid.
        unsafe {
            call!(self.api, gen_textures(1, &mut import.texture));
            call!(self.api, bind_texture(GL_TEXTURE_2D, import.texture));
            call!(self.api, texture_from_image(GL_TEXTURE_2D, image));
            call!(self.api, bind_texture(GL_TEXTURE_2D, 0));
        }
        let framebuffer = self
            .check("use the captured buffer")
            .and_then(|()| self.framebuffer_for(import.texture));
        match framebuffer {
            Ok(framebuffer) => {
                import.framebuffer = framebuffer;
                Ok(import)
            }
            Err(e) => {
                self.delete(&import);
                Err(e)
            }
        }
    }

    fn framebuffer_for(&self, texture: GLuint) -> Result<GLuint, Error> {
        let mut framebuffer = 0;
        // SAFETY: the context is current and the pointer is valid for one name.
        let status = unsafe {
            call!(self.api, create_framebuffers(1, &mut framebuffer));
            call!(
                self.api,
                framebuffer_texture(framebuffer, GL_COLOR_ATTACHMENT0, texture, 0)
            );
            call!(
                self.api,
                framebuffer_status(framebuffer, GL_READ_FRAMEBUFFER)
            )
        };
        if status == GL_FRAMEBUFFER_COMPLETE {
            return Ok(framebuffer);
        }
        // SAFETY: the name was created above.
        unsafe { call!(self.api, delete_framebuffers(1, &framebuffer)) };
        Err(Error::OpenGl("read a texture", status))
    }

    fn check(&self, what: &'static str) -> Result<(), Error> {
        // SAFETY: the context is current.
        match unsafe { call!(self.api, get_error()) } {
            GL_NO_ERROR => Ok(()),
            code => Err(Error::OpenGl(what, code)),
        }
    }

    fn delete_texture(&mut self) {
        // SAFETY: the context is current, the names are ours or zero, and nothing uses
        // them any more.
        unsafe {
            call!(self.api, delete_framebuffers(1, &self.framebuffer));
            call!(self.api, delete_textures(1, &self.texture));
        }
        (self.framebuffer, self.texture) = (0, 0);
    }

    fn forget_imports(&mut self) {
        for import in mem::take(&mut self.imports) {
            self.delete(&import);
        }
    }

    fn delete(&self, import: &Import) {
        // SAFETY: the context is current, the names and the image are ours, and
        // OpenGL ignores names that are zero.
        unsafe {
            call!(self.api, delete_framebuffers(1, &import.framebuffer));
            call!(self.api, delete_textures(1, &import.texture));
            call!(self.egl, destroy_image(self.display, import.image));
        }
    }
}

impl Drop for Gl {
    fn drop(&mut self) {
        let none = ptr::null_mut();
        if !self.context.is_null() {
            self.forget_imports();
            self.delete_texture();
            // SAFETY: the context is ours and not used after this.
            unsafe {
                call!(self.egl, make_current(self.display, none, none, none));
                call!(self.egl, destroy_context(self.display, self.context));
            }
        }
        // SAFETY: the display was initialized by us and is not used after this.
        unsafe { call!(self.egl, terminate(self.display)) };
    }
}

impl Egl {
    fn error(&self, what: &'static str) -> Error {
        // SAFETY: has no requirements.
        Error::Egl(what, unsafe { call!(self, get_error()) })
    }

    /// Finds the first card that CUDA can use, and its CUDA device number.
    fn nvidia_device(&self) -> Result<(EGLDeviceEXT, i32), Error> {
        let mut devices = [ptr::null_mut(); 16];
        let mut count = 0;
        // SAFETY: the array has room for the number of devices we ask for.
        let ok = unsafe {
            call!(
                self,
                query_devices(devices.len() as EGLint, devices.as_mut_ptr(), &mut count)
            )
        };
        if ok == 0 {
            return Err(self.error("list the graphics cards"));
        }
        for device in devices.into_iter().take(count.max(0) as usize) {
            let mut number: EGLAttrib = 0;
            // SAFETY: the device was just listed and the pointer is valid. Cards of
            // other makers do not know this attribute and return false.
            let ok = unsafe {
                call!(
                    self,
                    query_device(device, EGL_CUDA_DEVICE_NV as EGLint, &mut number)
                )
            };
            if ok != 0 {
                return Ok((device, number as i32));
            }
        }
        Err(Error::Missing("no NVIDIA graphics card found".into()))
    }
}
