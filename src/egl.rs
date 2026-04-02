use std::os::fd::{FromRawFd, OwnedFd};
use std::rc::Rc;

use khronos_egl as egl;

const EGL_PLATFORM_SURFACELESS_MESA: egl::Enum = 0x31DD;
const EGL_GL_RENDERBUFFER_KHR: egl::Enum = 0x30B9;

type ExportQueryFn = unsafe extern "C" fn(
    egl::EGLDisplay,
    egl::EGLImage,
    *mut i32,        // fourcc
    *mut i32,        // num_planes
    *mut u64,        // modifiers
) -> egl::Boolean;

type ExportFn = unsafe extern "C" fn(
    egl::EGLDisplay,
    egl::EGLImage,
    *mut i32,        // fds
    *mut i32,        // strides  (EGLint = i32)
    *mut i32,        // offsets  (EGLint = i32)
) -> egl::Boolean;

pub struct EglContext {
    egl: egl::DynamicInstance<egl::EGL1_5>,
    display: egl::Display,
    context: egl::Context,
    export_query_fn: Option<ExportQueryFn>,
    export_fn: Option<ExportFn>,
}

impl EglContext {
    pub fn new() -> (Self, Rc<glow::Context>, bool) {
        let egl = unsafe {
            egl::DynamicInstance::<egl::EGL1_5>::load_required()
                .or_else(|_| {
                    egl::DynamicInstance::<egl::EGL1_5>::load_required_from_filename("libEGL.so.1")
                })
                .expect("Failed to load EGL library (tried libEGL.so and libEGL.so.1)")
        };

        let display = unsafe {
            egl.get_platform_display(
                EGL_PLATFORM_SURFACELESS_MESA,
                egl::DEFAULT_DISPLAY,
                &[egl::NONE as usize],
            )
            .expect("Failed to get EGL surfaceless display")
        };

        egl.initialize(display)
            .expect("Failed to initialize EGL display");

        let config = egl
            .choose_first_config(
                display,
                &[
                    egl::RENDERABLE_TYPE, egl::OPENGL_ES3_BIT,
                    egl::SURFACE_TYPE, 0,
                    egl::RED_SIZE, 8,
                    egl::GREEN_SIZE, 8,
                    egl::BLUE_SIZE, 8,
                    egl::ALPHA_SIZE, 8,
                    egl::NONE,
                ],
            )
            .expect("eglChooseConfig failed")
            .expect("No matching EGL config found");

        egl.bind_api(egl::OPENGL_ES_API)
            .expect("Failed to bind GLES API");

        let context = egl
            .create_context(
                display,
                config,
                None,
                &[
                    egl::CONTEXT_MAJOR_VERSION, 3,
                    egl::CONTEXT_MINOR_VERSION, 1,
                    egl::NONE,
                ],
            )
            .expect("Failed to create GLES 3.1 context");

        egl.make_current(display, None, None, Some(context))
            .expect("eglMakeCurrent failed (surfaceless)");

        let gl = unsafe {
            glow::Context::from_loader_function_cstr(|name| {
                let s = name.to_str().unwrap_or("");
                egl.get_proc_address(s)
                    .map_or(std::ptr::null(), |p| p as *const _)
            })
        };
        let gl = Rc::new(gl);

        let extensions = egl
            .query_string(Some(display), egl::EXTENSIONS)
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();

        let has_dmabuf_export = extensions.contains("EGL_MESA_image_dma_buf_export");

        let (export_query_fn, export_fn) = if has_dmabuf_export {
            let q: Option<ExportQueryFn> = unsafe {
                egl.get_proc_address("eglExportDMABUFImageQueryMESA")
                    .map(|p| std::mem::transmute(p))
            };
            let e: Option<ExportFn> = unsafe {
                egl.get_proc_address("eglExportDMABUFImageMESA")
                    .map(|p| std::mem::transmute(p))
            };
            if q.is_some() && e.is_some() {
                log::info!("EGL_MESA_image_dma_buf_export available");
                (q, e)
            } else {
                log::warn!("DMA-BUF export extension advertised but function pointers missing");
                (None, None)
            }
        } else {
            log::info!("EGL_MESA_image_dma_buf_export not available");
            (None, None)
        };

        let dmabuf_ok = export_query_fn.is_some() && export_fn.is_some();

        (
            Self {
                egl,
                display,
                context,
                export_query_fn,
                export_fn,
            },
            gl,
            dmabuf_ok,
        )
    }

    pub fn create_image_from_renderbuffer(&self, renderbuffer_id: u32) -> egl::Image {
        let client_buffer =
            unsafe { egl::ClientBuffer::from_ptr(renderbuffer_id as usize as *mut _) };
        self.egl
            .create_image(
                self.display,
                self.context,
                EGL_GL_RENDERBUFFER_KHR,
                client_buffer,
                &[egl::NONE as usize],
            )
            .expect("eglCreateImage for renderbuffer failed")
    }

    pub fn export_dmabuf(&self, image: egl::Image) -> (OwnedFd, u32, u32, u32, u64) {
        let export_query = self.export_query_fn.expect("no export query fn");
        let export = self.export_fn.expect("no export fn");

        let mut fourcc: i32 = 0;
        let mut num_planes: i32 = 0;
        let mut modifier: u64 = 0;

        let ok = unsafe {
            export_query(
                self.display.as_ptr(),
                image.as_ptr() as _,
                &mut fourcc,
                &mut num_planes,
                &mut modifier,
            )
        };
        assert!(ok != 0, "eglExportDMABUFImageQueryMESA failed");
        assert!(num_planes >= 1, "DMA-BUF has 0 planes");

        let mut fd: i32 = -1;
        let mut stride: i32 = 0;
        let mut offset: i32 = 0;

        let ok = unsafe {
            export(
                self.display.as_ptr(),
                image.as_ptr() as _,
                &mut fd,
                &mut stride,
                &mut offset,
            )
        };
        assert!(ok != 0, "eglExportDMABUFImageMESA failed");
        assert!(fd >= 0, "DMA-BUF export returned invalid fd");

        let owned_fd = unsafe { OwnedFd::from_raw_fd(fd) };

        (owned_fd, stride as u32, offset as u32, fourcc as u32, modifier)
    }
}

impl Drop for EglContext {
    fn drop(&mut self) {
        let _ = self.egl.make_current(self.display, None, None, None);
        let _ = self.egl.destroy_context(self.display, self.context);
    }
}
