//! The connection to the driver of one graphics card.

use std::{
    ffi::{CStr, c_void},
    fs::{File, OpenOptions},
    mem,
    os::fd::AsRawFd,
    path::Path,
    ptr,
};

use libloading::Library;

use super::{Error, ffi::*};

const NONE: VAGenericID = FLOW_VA_INVALID_ID;

/// Everything that is made with it has to be gone before it is dropped.
pub struct Display {
    va: Va,
    display: VADisplay,
    // After the connection that uses them.
    _drm: Library,
    _card: File,
}

/// Data for the driver in the form that it has in C: a plain struct without pointers to
/// anything that we might have freed.
///
/// # Safety
///
/// Every byte of the type may be read by the driver, also as another struct with the same
/// start.
pub unsafe trait Plain: Copy {}

// SAFETY: these are structs from the driver's own headers, and bytes.
unsafe impl Plain for VAEncSequenceParameterBufferHEVC {}
// SAFETY: as above.
unsafe impl Plain for VAEncPictureParameterBufferHEVC {}
// SAFETY: as above.
unsafe impl Plain for VAEncSliceParameterBufferHEVC {}
// SAFETY: as above.
unsafe impl Plain for VAEncPackedHeaderParameterBuffer {}
// SAFETY: as above.
unsafe impl Plain for u8 {}

/// `VAEncMiscParameterBuffer` with its content, which C puts right behind it.
#[derive(Clone, Copy)]
#[repr(C)]
pub struct Misc<T: Copy> {
    pub kind: VAEncMiscParameterType,
    pub data: T,
}

// SAFETY: they have only fields of 32 bits, so there is no gap after `kind`.
unsafe impl Plain for Misc<VAEncMiscParameterRateControl> {}
// SAFETY: as above.
unsafe impl Plain for Misc<VAEncMiscParameterHRD> {}
// SAFETY: as above.
unsafe impl Plain for Misc<VAEncMiscParameterFrameRate> {}

impl Display {
    pub fn open(card: &Path) -> Result<Self, Error> {
        let missing = |e: libloading::Error| Error::Missing(e.to_string());
        let file = OpenOptions::new().read(true).write(true).open(card);
        let file = file.map_err(|e| Error::Card(card.to_owned(), e))?;
        // SAFETY: loading the libraries runs only their own start-up code. The types of the
        // functions come from their own headers.
        let (va, drm) = unsafe {
            (
                Va::from_library(Library::new("libva.so.2").map_err(missing)?).map_err(missing)?,
                Library::new("libva-drm.so.2").map_err(missing)?,
            )
        };
        // SAFETY: the type belongs to this name, and the card stays open longer than the
        // connection.
        let display = unsafe {
            let get = drm.get::<FlowGetDisplayDrm>(b"vaGetDisplayDRM\0");
            match *get.map_err(missing)? {
                Some(get) => get(file.as_raw_fd()),
                None => ptr::null_mut(),
            }
        };
        if display.is_null() {
            return Err(Error::CannotEncode("VA-API does not know it".into()));
        }
        // From here on, `Drop` cleans up after an error.
        let this = Self {
            va,
            display,
            _drm: drm,
            _card: file,
        };
        let (mut major, mut minor) = (0, 0);
        // SAFETY: the connection is valid, and the numbers are too. Without a callback, the
        // library does not write its news to the terminal; errors still appear there.
        let status = unsafe {
            this.va.vaSetInfoCallback(display, None, ptr::null_mut());
            this.va.vaInitialize(display, &mut major, &mut minor)
        };
        this.check("start its driver", status)?;
        Ok(this)
    }

    pub fn driver(&self) -> String {
        // SAFETY: the connection is open, and the text lives as long as it.
        unsafe {
            let text = self.va.vaQueryVendorString(self.display);
            match text.is_null() {
                true => "unknown driver".into(),
                false => CStr::from_ptr(text).to_string_lossy().into_owned(),
            }
        }
    }

    fn check(&self, what: &'static str, status: VAStatus) -> Result<(), Error> {
        if status == VA_STATUS_SUCCESS as VAStatus {
            return Ok(());
        }
        // SAFETY: the function takes any number and returns a fixed text.
        let text = unsafe {
            let text = self.va.vaErrorStr(status);
            (!text.is_null()).then(|| CStr::from_ptr(text).to_string_lossy().into_owned())
        };
        let why = format!("error {status:#x}, {}", text.unwrap_or_default());
        Err(Error::Driver(what, why))
    }

    /// The first of these ways to use the card that it has for a kind of video.
    pub fn first_of(&self, profile: VAProfile, wanted: &[VAEntrypoint]) -> Option<VAEntrypoint> {
        // SAFETY: the connection is open.
        let most = unsafe { self.va.vaMaxNumEntrypoints(self.display) };
        let mut all = vec![0; usize::try_from(most).ok()?];
        let mut count = 0;
        // SAFETY: the list has room for as many as there can be.
        let status = unsafe {
            let list = all.as_mut_ptr();
            self.va
                .vaQueryConfigEntrypoints(self.display, profile, list, &mut count)
        };
        // Also fails if the card does not know this kind of video.
        self.check("list the encoders", status).ok()?;
        all.truncate(usize::try_from(count).ok()?);
        wanted.iter().copied().find(|w| all.contains(w))
    }

    /// What the card says about one of its abilities, if it says anything.
    pub fn ability(
        &self,
        (profile, way): (VAProfile, VAEntrypoint),
        kind: VAConfigAttribType,
    ) -> Result<Option<u32>, Error> {
        let mut ability = VAConfigAttrib {
            type_: kind,
            value: VA_ATTRIB_NOT_SUPPORTED,
        };
        // SAFETY: the pointer is valid for the one that we ask for.
        let status = unsafe {
            self.va
                .vaGetConfigAttributes(self.display, profile, way, &mut ability, 1)
        };
        self.check("describe the card", status)?;
        Ok((ability.value != VA_ATTRIB_NOT_SUPPORTED).then_some(ability.value))
    }

    pub fn create_config(
        &self,
        (profile, way): (VAProfile, VAEntrypoint),
        wanted: &[(VAConfigAttribType, u32)],
    ) -> Result<VAConfigID, Error> {
        let mut list: Vec<_> = wanted
            .iter()
            .map(|&(type_, value)| VAConfigAttrib { type_, value })
            .collect();
        let mut id = NONE;
        // SAFETY: the list has the length given with it.
        let status = unsafe {
            let (list, count) = (list.as_mut_ptr(), list.len() as i32);
            self.va
                .vaCreateConfig(self.display, profile, way, list, count, &mut id)
        };
        self.check("use these settings", status)?;
        Ok(id)
    }

    /// The size of the blocks that images for the encoder have to be made of.
    pub fn alignment(&self, config: VAConfigID) -> Result<(u32, u32), Error> {
        let mut count = 0;
        // SAFETY: without a list, it only returns the length.
        let status = unsafe {
            self.va
                .vaQuerySurfaceAttributes(self.display, config, ptr::null_mut(), &mut count)
        };
        self.check("describe its images", status)?;
        let mut all = vec![VASurfaceAttrib::default(); count as usize];
        // SAFETY: the list has the length that it asked for.
        let status = unsafe {
            let list = all.as_mut_ptr();
            self.va
                .vaQuerySurfaceAttributes(self.display, config, list, &mut count)
        };
        self.check("describe its images", status)?;
        let sizes = all
            .iter()
            .take(count as usize)
            .find(|a| a.type_ == VASurfaceAttribAlignmentSize)
            // SAFETY: this attribute is a number. All members of the union are plain data.
            .map_or(0, |a| unsafe { a.value.value.i });
        // Two powers of two. Without them, the blocks of the encoder decide.
        Ok((1 << (sizes & 0xf), 1 << (sizes >> 4 & 0xf)))
    }

    pub fn create_images(&self, (w, h): (u32, u32), ids: &mut [VASurfaceID]) -> Result<(), Error> {
        let (format, none) = (VA_RT_FORMAT_YUV420, ptr::null_mut());
        // SAFETY: the list has the length given with it.
        let status = unsafe {
            let (list, count) = (ids.as_mut_ptr(), ids.len() as u32);
            self.va
                .vaCreateSurfaces(self.display, format, w, h, list, count, none, 0)
        };
        self.check("allocate its images", status)
    }

    /// Opens an image in red, green and blue that is already in the memory of the card.
    pub fn import(&self, image: &VADRMPRIMESurfaceDescriptor) -> Result<VASurfaceID, Error> {
        let mut image = *image;
        let attribute = |type_, kind, value| VASurfaceAttrib {
            type_,
            flags: VA_SURFACE_ATTRIB_SETTABLE,
            value: VAGenericValue { type_: kind, value },
        };
        let mut list = [
            attribute(
                VASurfaceAttribMemoryType,
                VAGenericValueTypeInteger,
                _VAGenericValue__bindgen_ty_1 {
                    i: VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2 as i32,
                },
            ),
            attribute(
                VASurfaceAttribExternalBufferDescriptor,
                VAGenericValueTypePointer,
                _VAGenericValue__bindgen_ty_1 {
                    p: ptr::from_mut(&mut image).cast::<c_void>(),
                },
            ),
        ];
        let (w, h) = (image.width, image.height);
        let (mut id, format) = (NONE, VA_RT_FORMAT_RGB32);
        // SAFETY: the description lives until the call returns. The driver does not take
        // the descriptors in it, and they are open during the call.
        let status = unsafe {
            let (list, count) = (list.as_mut_ptr(), list.len() as u32);
            self.va
                .vaCreateSurfaces(self.display, format, w, h, &mut id, 1, list, count)
        };
        self.check("open the captured buffer", status)?;
        Ok(id)
    }

    pub fn create_context(
        &self,
        config: VAConfigID,
        size: (u32, u32),
    ) -> Result<VAContextID, Error> {
        let (w, h) = (size.0 as i32, size.1 as i32);
        let (mut id, flags) = (NONE, VA_PROGRESSIVE as i32);
        // SAFETY: the settings are valid, and there is no list of images.
        let status = unsafe {
            let none = ptr::null_mut();
            self.va
                .vaCreateContext(self.display, config, w, h, flags, none, 0, &mut id)
        };
        self.check("start", status)?;
        Ok(id)
    }

    /// Memory for an encoded picture of at most `size` bytes.
    pub fn create_output(&self, context: VAContextID, size: u32) -> Result<VABufferID, Error> {
        let (mut id, kind) = (NONE, VAEncCodedBufferType);
        // SAFETY: the context is valid, and without data the driver only allocates.
        let status = unsafe {
            let none = ptr::null_mut();
            self.va
                .vaCreateBuffer(self.display, context, kind, size, 1, none, &mut id)
        };
        self.check("allocate its output", status)?;
        Ok(id)
    }

    /// Converts an image into the colours that the encoder wants, and waits for it.
    ///
    /// # Safety
    ///
    /// Every pointer in `job` has to be null or valid until this returns.
    pub unsafe fn convert(
        &self,
        context: VAContextID,
        to: VASurfaceID,
        job: &VAProcPipelineParameterBuffer,
    ) -> Result<(), Error> {
        let mut job = *job;
        let (mut id, kind) = (NONE, VAProcPipelineParameterBufferType);
        let size = mem::size_of_val(&job) as u32;
        // SAFETY: the driver copies the struct, and the caller promised the rest.
        let status = unsafe {
            let data = ptr::from_mut(&mut job).cast::<c_void>();
            self.va
                .vaCreateBuffer(self.display, context, kind, size, 1, data, &mut id)
        };
        self.check("prepare the colours", status)?;
        let result = self.run(context, to, &mut [id]);
        self.destroy_buffer(id);
        result.and_then(|()| self.wait(to))
    }

    /// Lets the card work on an image. Does not wait until it is done.
    fn run(
        &self,
        context: VAContextID,
        image: VASurfaceID,
        orders: &mut [VABufferID],
    ) -> Result<(), Error> {
        // SAFETY: context, image and orders are valid, and the list has the length given
        // with it.
        let (begun, given) = unsafe {
            let begun = self.va.vaBeginPicture(self.display, context, image);
            self.check("begin a picture", begun)?;
            let (list, count) = (orders.as_mut_ptr(), orders.len() as i32);
            let given = self.va.vaRenderPicture(self.display, context, list, count);
            // Also after an error, because the picture was begun.
            (self.va.vaEndPicture(self.display, context), given)
        };
        self.check("take the orders", given)?;
        self.check("work on the picture", begun)
    }

    /// Waits until the card is done with an image.
    pub fn wait(&self, image: VASurfaceID) -> Result<(), Error> {
        // SAFETY: the image is valid.
        let status = unsafe { self.va.vaSyncSurface(self.display, image) };
        self.check("finish the picture", status)
    }

    /// Appends what the encoder wrote to `data`. Waits until it is complete.
    pub fn read(&self, output: VABufferID, data: &mut Vec<u8>) -> Result<(), Error> {
        let mut start = ptr::null_mut();
        // SAFETY: the buffer is valid and not mapped.
        let status = unsafe { self.va.vaMapBuffer(self.display, output, &mut start) };
        self.check("open the output", status)?;
        let mut part = start.cast::<VACodedBufferSegment>();
        let mut too_large = false;
        while !part.is_null() {
            // SAFETY: the driver keeps this list, and the data in it, until the unmap below.
            unsafe {
                let segment = &*part;
                too_large |= segment.status & VA_CODED_BUF_STATUS_SLICE_OVERFLOW_MASK != 0;
                if !segment.buf.is_null() {
                    let bytes = segment.buf.cast::<u8>();
                    data.extend_from_slice(std::slice::from_raw_parts(
                        bytes,
                        segment.size as usize,
                    ));
                }
                part = segment.next.cast();
            }
        }
        // SAFETY: it was mapped above, and the data was copied.
        let status = unsafe { self.va.vaUnmapBuffer(self.display, output) };
        self.check("close the output", status)?;
        match too_large {
            true => Err(Error::Driver(
                "encode",
                "the picture became too large".into(),
            )),
            false => Ok(()),
        }
    }

    // Errors change nothing when something is given back.

    pub fn destroy_buffer(&self, id: VABufferID) {
        if id != NONE {
            // SAFETY: the buffer belongs to the caller, who does not use it after this.
            unsafe { self.va.vaDestroyBuffer(self.display, id) };
        }
    }

    pub fn destroy_image(&self, mut id: VASurfaceID) {
        if id != NONE {
            // SAFETY: as above, for one image.
            unsafe { self.va.vaDestroySurfaces(self.display, &mut id, 1) };
        }
    }

    pub fn destroy_context(&self, id: VAContextID) {
        if id != NONE {
            // SAFETY: as above.
            unsafe { self.va.vaDestroyContext(self.display, id) };
        }
    }

    pub fn destroy_config(&self, id: VAConfigID) {
        if id != NONE {
            // SAFETY: as above.
            unsafe { self.va.vaDestroyConfig(self.display, id) };
        }
    }
}

impl Drop for Display {
    fn drop(&mut self) {
        // SAFETY: nothing uses the connection after this.
        unsafe { self.va.vaTerminate(self.display) };
    }
}

/// What the card has to do for one picture, in this order.
pub struct Orders<'a> {
    display: &'a Display,
    context: VAContextID,
    list: Vec<VABufferID>,
}

impl<'a> Orders<'a> {
    pub fn new(display: &'a Display, context: VAContextID) -> Self {
        Self {
            display,
            context,
            list: Vec::new(),
        }
    }

    pub fn add<T: Plain>(&mut self, kind: VABufferType, data: &[T]) -> Result<(), Error> {
        let mut id = NONE;
        let size = mem::size_of_val(data) as u32;
        let start = data.as_ptr().cast::<c_void>().cast_mut();
        let Display { va, display, .. } = self.display;
        // SAFETY: the data is plain and has this size. The driver copies it.
        let status =
            unsafe { va.vaCreateBuffer(*display, self.context, kind, size, 1, start, &mut id) };
        self.display.check("take an order", status)?;
        self.list.push(id);
        Ok(())
    }

    /// Hands them all over for this image.
    pub fn run(mut self, image: VASurfaceID) -> Result<(), Error> {
        let mut list = std::mem::take(&mut self.list);
        let result = self.display.run(self.context, image, &mut list);
        self.list = list;
        result
    }
}

impl Drop for Orders<'_> {
    fn drop(&mut self) {
        for id in &self.list {
            self.display.destroy_buffer(*id);
        }
    }
}
