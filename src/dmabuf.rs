use std::os::fd::AsFd;
use std::rc::Rc;

use glow::HasContext;
use wayland_client::protocol::wl_buffer::WlBuffer;
use wayland_client::{Connection, Dispatch, QueueHandle};
use wayland_protocols::wp::linux_dmabuf::zv1::client::{
    zwp_linux_buffer_params_v1::{self, ZwpLinuxBufferParamsV1},
    zwp_linux_dmabuf_v1::{self, ZwpLinuxDmabufV1},
};

use crate::egl::EglContext;
use crate::App;

pub struct DmaBufSlot {
    pub wl_buffer: WlBuffer,
    pub fbo: glow::Framebuffer,
    pub in_use: bool,
    _rbo: glow::Renderbuffer,
    _egl_image: khronos_egl::Image,
}

/// Triple-buffered DMA-BUF swapchain.
pub struct DmaBufSwapchain {
    pub slots: [DmaBufSlot; 3],
}

impl DmaBufSwapchain {
    /// Acquire a slot not currently held by the compositor.
    pub fn acquire(&mut self) -> &mut DmaBufSlot {
        let idx = self.slots.iter().position(|s| !s.in_use).unwrap_or_else(|| {
            log::debug!("All DMA-BUF slots in use, force-reclaiming slot 0");
            0
        });
        self.slots[idx].in_use = false;
        &mut self.slots[idx]
    }
}

#[derive(Default)]
pub struct DmaBufFormats {
    pub modifiers: Vec<(u32, u64)>,
}

fn create_slot(
    gl: &Rc<glow::Context>,
    egl: &EglContext,
    width: u32,
    height: u32,
    compositor_formats: &DmaBufFormats,
    dmabuf: &ZwpLinuxDmabufV1,
    qh: &QueueHandle<App>,
) -> Option<DmaBufSlot> {
    unsafe {
        let rbo = gl.create_renderbuffer().expect("create_renderbuffer failed");
        gl.bind_renderbuffer(glow::RENDERBUFFER, Some(rbo));
        gl.renderbuffer_storage(glow::RENDERBUFFER, glow::RGBA8, width as i32, height as i32);
        gl.bind_renderbuffer(glow::RENDERBUFFER, None);

        let rbo_id = std::mem::transmute::<_, std::num::NonZeroU32>(rbo).get();
        let egl_image = egl.create_image_from_renderbuffer(rbo_id);

        let (fd, stride, offset, fourcc, modifier) = egl.export_dmabuf(egl_image);
        log::info!(
            "DMA-BUF slot: fourcc=0x{:x}, modifier=0x{:x}, stride={}, offset={}",
            fourcc, modifier, stride, offset
        );

        let accepted = compositor_formats.modifiers.iter().any(|(fmt, m)| {
            *fmt == fourcc && *m == modifier
        });

        if !accepted {
            log::warn!(
                "Exported DMA-BUF fourcc=0x{:x} modifier=0x{:x} not in {} compositor pairs",
                fourcc, modifier, compositor_formats.modifiers.len(),
            );
            gl.delete_renderbuffer(rbo);
            return None;
        }

        let params: ZwpLinuxBufferParamsV1 = dmabuf.create_params(qh, ());
        params.add(
            fd.as_fd(),
            0,
            offset,
            stride,
            (modifier >> 32) as u32,
            (modifier & 0xFFFF_FFFF) as u32,
        );

        let wl_buffer: WlBuffer = params.create_immed(
            width as i32,
            height as i32,
            fourcc,
            zwp_linux_buffer_params_v1::Flags::empty(),
            qh,
            (),
        );

        let fbo = gl.create_framebuffer().expect("create_framebuffer failed");
        gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
        gl.framebuffer_renderbuffer(
            glow::FRAMEBUFFER,
            glow::COLOR_ATTACHMENT0,
            glow::RENDERBUFFER,
            Some(rbo),
        );
        let status = gl.check_framebuffer_status(glow::FRAMEBUFFER);
        assert_eq!(status, glow::FRAMEBUFFER_COMPLETE, "DMA-BUF FBO incomplete: 0x{:x}", status);
        gl.bind_framebuffer(glow::FRAMEBUFFER, None);

        Some(DmaBufSlot {
            wl_buffer,
            fbo,
            in_use: false,
            _rbo: rbo,
            _egl_image: egl_image,
        })
    }
}

pub fn create_swapchain(
    gl: &Rc<glow::Context>,
    egl: &EglContext,
    width: u32,
    height: u32,
    compositor_formats: &DmaBufFormats,
    dmabuf: &ZwpLinuxDmabufV1,
    qh: &QueueHandle<App>,
) -> Option<DmaBufSwapchain> {
    let slot0 = create_slot(gl, egl, width, height, compositor_formats, dmabuf, qh)?;
    let slot1 = create_slot(gl, egl, width, height, compositor_formats, dmabuf, qh)?;
    let slot2 = create_slot(gl, egl, width, height, compositor_formats, dmabuf, qh)?;

    Some(DmaBufSwapchain {
        slots: [slot0, slot1, slot2],
    })
}

impl Dispatch<ZwpLinuxDmabufV1, ()> for App {
    fn event(
        state: &mut Self,
        _proxy: &ZwpLinuxDmabufV1,
        event: zwp_linux_dmabuf_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        match event {
            zwp_linux_dmabuf_v1::Event::Format { format } => {
                if let Some(ref mut fmts) = state.dmabuf_formats {
                    fmts.modifiers.push((format, 0));
                }
            }
            zwp_linux_dmabuf_v1::Event::Modifier {
                format,
                modifier_hi,
                modifier_lo,
            } => {
                if let Some(ref mut fmts) = state.dmabuf_formats {
                    let modifier = ((modifier_hi as u64) << 32) | (modifier_lo as u64);
                    fmts.modifiers.push((format, modifier));
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwpLinuxBufferParamsV1, ()> for App {
    fn event(
        _state: &mut Self,
        _proxy: &ZwpLinuxBufferParamsV1,
        event: zwp_linux_buffer_params_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        match event {
            zwp_linux_buffer_params_v1::Event::Created { .. } => {}
            zwp_linux_buffer_params_v1::Event::Failed => {
                log::error!("zwp_linux_buffer_params_v1 creation failed");
            }
            _ => {}
        }
    }
}

impl Dispatch<WlBuffer, ()> for App {
    fn event(
        state: &mut Self,
        proxy: &WlBuffer,
        event: wayland_client::protocol::wl_buffer::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let wayland_client::protocol::wl_buffer::Event::Release = event {
            if let Some(ref mut swapchain) = state.dmabuf_swapchain {
                for slot in &mut swapchain.slots {
                    if slot.wl_buffer == *proxy {
                        slot.in_use = false;
                        break;
                    }
                }
            }
        }
    }
}
