use std::f32::consts::PI;
use std::rc::Rc;

use bytemuck::{Pod, Zeroable};
use glow::HasContext;

#[repr(C)]
#[derive(Copy, Clone, Pod, Zeroable)]
struct Uniforms {
    size: f32,
    center_radius: f32,
    bar_width: f32,
    line_width: f32,
    color: [f32; 4],
    depth_divisor: f32,
    num_bars_per_side: u32,
    mode: u32,
    num_curve_points: u32,
    offset_x: f32,
    offset_y: f32,
    rotation: f32,
    _pad: f32,
}

const MAX_BARS: usize = 512;
const MAX_CURVE_POINTS: usize = 8192;

const VERTEX_SRC: &str = "#version 310 es\n#define VERTEX\n";
const FRAGMENT_SRC: &str = "#version 310 es\n#define FRAGMENT\n";

fn compile_shader(
    gl: &glow::Context,
    shader_type: u32,
    prefix: &str,
) -> glow::Shader {
    let source = include_str!("shaders/radial.glsl");
    let full = format!("{}{}", prefix, source);
    unsafe {
        let shader = gl.create_shader(shader_type).expect("create_shader failed");
        gl.shader_source(shader, &full);
        gl.compile_shader(shader);
        if !gl.get_shader_compile_status(shader) {
            let log = gl.get_shader_info_log(shader);
            panic!("Shader compile error:\n{}", log);
        }
        shader
    }
}

fn create_program(gl: &glow::Context) -> glow::Program {
    unsafe {
        let vs = compile_shader(gl, glow::VERTEX_SHADER, VERTEX_SRC);
        let fs = compile_shader(gl, glow::FRAGMENT_SHADER, FRAGMENT_SRC);
        let program = gl.create_program().expect("create_program failed");
        gl.attach_shader(program, vs);
        gl.attach_shader(program, fs);
        gl.link_program(program);
        if !gl.get_program_link_status(program) {
            let log = gl.get_program_info_log(program);
            panic!("Program link error:\n{}", log);
        }
        gl.delete_shader(vs);
        gl.delete_shader(fs);
        program
    }
}

enum Presentation {
    DmaBuf,
    Shm {
        fbo: glow::Framebuffer,
        rbo: glow::Renderbuffer,
        _egl: crate::egl::EglContext,
    },
}

pub struct GpuRenderer {
    gl: Rc<glow::Context>,
    program: glow::Program,
    vao: glow::VertexArray,
    uniform_buf: glow::Buffer,
    bar_buf: glow::Buffer,
    curve_buf: glow::Buffer,
    presentation: Presentation,
    has_bgra_readback: bool,
    width: u32,
    height: u32,
    pub offset_x: f32,
    pub offset_y: f32,
    pub rotation: f32,
    bar_data_scratch: Vec<f32>,
    tips_scratch: Vec<(f32, f32)>,
    curve_scratch: Vec<[f32; 2]>,
}

impl GpuRenderer {
    fn probe_bgra_readback(gl: &glow::Context) -> bool {
        let exts = unsafe { gl.get_parameter_string(glow::EXTENSIONS) };
        let supported = exts.contains("GL_EXT_read_format_bgra");
        if supported {
            log::info!("GL_EXT_read_format_bgra available, using native BGRA readback");
        } else {
            log::info!("GL_EXT_read_format_bgra not available, will swizzle RGBA→BGRA in CPU");
        }
        supported
    }

    pub fn new_dmabuf(gl: Rc<glow::Context>, width: u32, height: u32) -> Self {
        let (program, vao, uniform_buf, bar_buf, curve_buf) = Self::create_resources(&gl);

        log::info!("GPU renderer initialized (DMA-BUF): {}x{}", width, height);

        Self {
            gl,
            program,
            vao,
            uniform_buf,
            bar_buf,
            curve_buf,
            presentation: Presentation::DmaBuf,
            has_bgra_readback: false, // not used in DMA-BUF path
            width,
            height,
            offset_x: 0.0,
            offset_y: 0.0,
            rotation: 0.0,
            bar_data_scratch: vec![0.0; MAX_BARS * 2],
            tips_scratch: Vec::with_capacity(MAX_BARS * 2),
            curve_scratch: Vec::with_capacity(MAX_CURVE_POINTS),
        }
    }

    pub fn new(width: u32, height: u32) -> Self {
        let (egl_ctx, gl, _) = crate::egl::EglContext::new();

        let has_bgra_readback = Self::probe_bgra_readback(&gl);
        let (fbo, rbo) = Self::create_fbo_rbo(&gl, width, height);
        let (program, vao, uniform_buf, bar_buf, curve_buf) = Self::create_resources(&gl);

        log::info!("GPU renderer initialized (SHM): {}x{}", width, height);

        Self {
            gl,
            program,
            vao,
            uniform_buf,
            bar_buf,
            curve_buf,
            presentation: Presentation::Shm { fbo, rbo, _egl: egl_ctx },
            has_bgra_readback,
            width,
            height,
            offset_x: 0.0,
            offset_y: 0.0,
            rotation: 0.0,
            bar_data_scratch: vec![0.0; MAX_BARS * 2],
            tips_scratch: Vec::with_capacity(MAX_BARS * 2),
            curve_scratch: Vec::with_capacity(MAX_CURVE_POINTS),
        }
    }

    fn create_fbo_rbo(
        gl: &glow::Context,
        width: u32,
        height: u32,
    ) -> (glow::Framebuffer, glow::Renderbuffer) {
        unsafe {
            let rbo = gl.create_renderbuffer().expect("create_renderbuffer failed");
            gl.bind_renderbuffer(glow::RENDERBUFFER, Some(rbo));
            gl.renderbuffer_storage(glow::RENDERBUFFER, glow::RGBA8, width as i32, height as i32);

            let fbo = gl.create_framebuffer().expect("create_framebuffer failed");
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
            gl.framebuffer_renderbuffer(
                glow::FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::RENDERBUFFER,
                Some(rbo),
            );

            let status = gl.check_framebuffer_status(glow::FRAMEBUFFER);
            assert_eq!(status, glow::FRAMEBUFFER_COMPLETE, "FBO incomplete: 0x{:x}", status);

            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            gl.bind_renderbuffer(glow::RENDERBUFFER, None);

            (fbo, rbo)
        }
    }

    fn create_resources(
        gl: &glow::Context,
    ) -> (
        glow::Program,
        glow::VertexArray,
        glow::Buffer,
        glow::Buffer,
        glow::Buffer,
    ) {
        let program = create_program(gl);

        unsafe {
            let vao = gl.create_vertex_array().expect("create_vertex_array failed");

            let uniform_buf = gl.create_buffer().expect("create_buffer failed");
            gl.bind_buffer(glow::UNIFORM_BUFFER, Some(uniform_buf));
            gl.buffer_data_size(
                glow::UNIFORM_BUFFER,
                std::mem::size_of::<Uniforms>() as i32,
                glow::DYNAMIC_DRAW,
            );
            gl.bind_buffer_base(glow::UNIFORM_BUFFER, 0, Some(uniform_buf));

            let bar_buf = gl.create_buffer().expect("create_buffer failed");
            gl.bind_buffer(glow::SHADER_STORAGE_BUFFER, Some(bar_buf));
            gl.buffer_data_size(
                glow::SHADER_STORAGE_BUFFER,
                (MAX_BARS * 2 * std::mem::size_of::<f32>()) as i32,
                glow::DYNAMIC_DRAW,
            );
            gl.bind_buffer_base(glow::SHADER_STORAGE_BUFFER, 1, Some(bar_buf));

            let curve_buf = gl.create_buffer().expect("create_buffer failed");
            gl.bind_buffer(glow::SHADER_STORAGE_BUFFER, Some(curve_buf));
            gl.buffer_data_size(
                glow::SHADER_STORAGE_BUFFER,
                (MAX_CURVE_POINTS * 2 * std::mem::size_of::<f32>()) as i32,
                glow::DYNAMIC_DRAW,
            );
            gl.bind_buffer_base(glow::SHADER_STORAGE_BUFFER, 2, Some(curve_buf));

            gl.bind_buffer(glow::SHADER_STORAGE_BUFFER, None);
            gl.bind_buffer(glow::UNIFORM_BUFFER, None);

            (program, vao, uniform_buf, bar_buf, curve_buf)
        }
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        if width == 0 || height == 0 || (width == self.width && height == self.height) {
            return;
        }
        self.width = width;
        self.height = height;

        if let Presentation::Shm {
            ref mut fbo,
            ref mut rbo,
            ..
        } = self.presentation
        {
            unsafe {
                self.gl.delete_framebuffer(*fbo);
                self.gl.delete_renderbuffer(*rbo);
            }
            let (new_fbo, new_rbo) = Self::create_fbo_rbo(&self.gl, width, height);
            *fbo = new_fbo;
            *rbo = new_rbo;
        }

        log::info!("GPU renderer resized: {}x{}", width, height);
    }

    fn prepare_bars(
        &mut self,
        left_bars: &[f32],
        right_bars: &[f32],
        center_radius: f32,
        bar_width: f32,
        color: [f32; 4],
        depth_divisor: f32,
    ) {
        let n = right_bars.len().min(MAX_BARS);

        let uniforms = Uniforms {
            size: self.width as f32,
            center_radius,
            bar_width,
            line_width: 0.0,
            color,
            depth_divisor,
            num_bars_per_side: n as u32,
            mode: 0,
            num_curve_points: 0,
            offset_x: self.offset_x,
            offset_y: self.offset_y,
            rotation: self.rotation,
            _pad: 0.0,
        };

        unsafe {
            self.gl.bind_buffer(glow::UNIFORM_BUFFER, Some(self.uniform_buf));
            self.gl.buffer_sub_data_u8_slice(
                glow::UNIFORM_BUFFER,
                0,
                bytemuck::bytes_of(&uniforms),
            );
        }

        let bd = &mut self.bar_data_scratch[..n * 2];
        bd[..n].copy_from_slice(&right_bars[..n]);
        let left_n = left_bars.len().min(n);
        bd[n..n + left_n].copy_from_slice(&left_bars[..left_n]);
        for v in &mut bd[n + left_n..] {
            *v = 0.0;
        }

        unsafe {
            self.gl.bind_buffer(glow::SHADER_STORAGE_BUFFER, Some(self.bar_buf));
            self.gl.buffer_sub_data_u8_slice(
                glow::SHADER_STORAGE_BUFFER,
                0,
                bytemuck::cast_slice(bd),
            );
        }
    }

    fn prepare_curve(
        &mut self,
        left_bars: &[f32],
        right_bars: &[f32],
        center_radius: f32,
        color: [f32; 4],
        depth_divisor: f32,
        line_width: f32,
    ) -> bool {
        let size = self.width as f32;
        let cx = size / 2.0;
        let cy = size / 2.0;

        let n_left = left_bars.len();
        let n_right = right_bars.len();

        if n_left == 0 && n_right == 0 {
            return false;
        }

        let total = n_right + n_left;
        let full_step = 2.0 * PI / total as f32;
        self.tips_scratch.clear();

        for i in 0..n_right {
            let angle = -PI / 2.0 + i as f32 * full_step;
            let r = center_radius + right_bars[i] * 200.0;
            self.tips_scratch
                .push((cx + r * angle.cos(), cy + r * angle.sin()));
        }

        for i in (0..n_left).rev() {
            let angle = -PI / 2.0 + (n_right + (n_left - 1 - i)) as f32 * full_step;
            let r = center_radius + left_bars[i] * 200.0;
            self.tips_scratch
                .push((cx + r * angle.cos(), cy + r * angle.sin()));
        }

        let n = self.tips_scratch.len();
        if n < 4 {
            return false;
        }

        let subdivisions = 6;
        let total_points = n * subdivisions;
        let capped = total_points.min(MAX_CURVE_POINTS);
        self.curve_scratch.clear();

        for i in 0..n {
            let p0 = self.tips_scratch[(i + n - 1) % n];
            let p1 = self.tips_scratch[i];
            let p2 = self.tips_scratch[(i + 1) % n];
            let p3 = self.tips_scratch[(i + 2) % n];

            for s in 0..subdivisions {
                if self.curve_scratch.len() >= capped {
                    break;
                }
                let t = s as f32 / subdivisions as f32;
                let t2 = t * t;
                let t3 = t2 * t;

                let x = 0.5
                    * ((2.0 * p1.0)
                        + (-p0.0 + p2.0) * t
                        + (2.0 * p0.0 - 5.0 * p1.0 + 4.0 * p2.0 - p3.0) * t2
                        + (-p0.0 + 3.0 * p1.0 - 3.0 * p2.0 + p3.0) * t3);
                let y = 0.5
                    * ((2.0 * p1.1)
                        + (-p0.1 + p2.1) * t
                        + (2.0 * p0.1 - 5.0 * p1.1 + 4.0 * p2.1 - p3.1) * t2
                        + (-p0.1 + 3.0 * p1.1 - 3.0 * p2.1 + p3.1) * t3);

                self.curve_scratch.push([x, y]);
            }
        }

        let num_curve_points = self.curve_scratch.len() as u32;

        let uniforms = Uniforms {
            size,
            center_radius,
            bar_width: 0.0,
            line_width,
            color,
            depth_divisor,
            num_bars_per_side: 0,
            mode: 1,
            num_curve_points,
            offset_x: self.offset_x,
            offset_y: self.offset_y,
            rotation: self.rotation,
            _pad: 0.0,
        };

        unsafe {
            self.gl.bind_buffer(glow::UNIFORM_BUFFER, Some(self.uniform_buf));
            self.gl.buffer_sub_data_u8_slice(
                glow::UNIFORM_BUFFER,
                0,
                bytemuck::bytes_of(&uniforms),
            );

            self.gl.bind_buffer(glow::SHADER_STORAGE_BUFFER, Some(self.curve_buf));
            self.gl.buffer_sub_data_u8_slice(
                glow::SHADER_STORAGE_BUFFER,
                0,
                bytemuck::cast_slice(&self.curve_scratch),
            );
        }

        true
    }

    fn render_to_fbo(&self, fbo: glow::Framebuffer) {
        unsafe {
            self.gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
            self.gl.viewport(0, 0, self.width as i32, self.height as i32);
            self.gl.clear_color(0.0, 0.0, 0.0, 0.0);
            self.gl.clear(glow::COLOR_BUFFER_BIT);

            self.gl.enable(glow::BLEND);
            self.gl.blend_func_separate(
                glow::ONE,
                glow::ONE_MINUS_SRC_ALPHA,
                glow::ONE,
                glow::ONE_MINUS_SRC_ALPHA,
            );

            self.gl.use_program(Some(self.program));
            self.gl.bind_vertex_array(Some(self.vao));

            self.gl.bind_buffer_base(glow::UNIFORM_BUFFER, 0, Some(self.uniform_buf));
            self.gl.bind_buffer_base(glow::SHADER_STORAGE_BUFFER, 1, Some(self.bar_buf));
            self.gl.bind_buffer_base(glow::SHADER_STORAGE_BUFFER, 2, Some(self.curve_buf));

            self.gl.draw_arrays(glow::TRIANGLES, 0, 3);

            self.gl.bind_vertex_array(None);
            self.gl.use_program(None);
            self.gl.disable(glow::BLEND);
            self.gl.bind_framebuffer(glow::FRAMEBUFFER, None);
        }
    }

    pub fn submit_bars(
        &mut self,
        target_fbo: Option<glow::Framebuffer>,
        left_bars: &[f32],
        right_bars: &[f32],
        center_radius: f32,
        bar_width: f32,
        color: [f32; 4],
        depth_divisor: f32,
    ) {
        self.prepare_bars(left_bars, right_bars, center_radius, bar_width, color, depth_divisor);
        let fbo = target_fbo.unwrap_or_else(|| match self.presentation {
            Presentation::Shm { fbo, .. } => fbo,
            Presentation::DmaBuf => panic!("submit_bars: no target_fbo and renderer is DMA-BUF"),
        });
        self.render_to_fbo(fbo);
        if target_fbo.is_some() {
            unsafe { self.gl.finish(); }
        }
    }

    pub fn submit_curve(
        &mut self,
        target_fbo: Option<glow::Framebuffer>,
        left_bars: &[f32],
        right_bars: &[f32],
        center_radius: f32,
        color: [f32; 4],
        depth_divisor: f32,
        line_width: f32,
    ) {
        if self.prepare_curve(left_bars, right_bars, center_radius, color, depth_divisor, line_width)
        {
            let fbo = target_fbo.unwrap_or_else(|| match self.presentation {
                Presentation::Shm { fbo, .. } => fbo,
                Presentation::DmaBuf => panic!("submit_curve: no target_fbo and renderer is DMA-BUF"),
            });
            self.render_to_fbo(fbo);
            if target_fbo.is_some() {
                unsafe { self.gl.finish(); }
            }
        }
    }

    /// Readback as BGRA8 (Wayland ARGB8888). No row flip needed — vertex shader flips UV.y.
    pub fn readback(&self, output: &mut [u8]) {
        let fbo = match self.presentation {
            Presentation::Shm { fbo, .. } => fbo,
            Presentation::DmaBuf => panic!("readback called on DMA-BUF renderer"),
        };

        unsafe {
            self.gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));

            if self.has_bgra_readback {
                self.gl.read_pixels(
                    0,
                    0,
                    self.width as i32,
                    self.height as i32,
                    glow::BGRA,
                    glow::UNSIGNED_BYTE,
                    glow::PixelPackData::Slice(Some(output)),
                );
            } else {
                self.gl.read_pixels(
                    0,
                    0,
                    self.width as i32,
                    self.height as i32,
                    glow::RGBA,
                    glow::UNSIGNED_BYTE,
                    glow::PixelPackData::Slice(Some(output)),
                );

                let total = self.width as usize * self.height as usize * 4;
                for pixel in output[..total].chunks_exact_mut(4) {
                    pixel.swap(0, 2);
                }
            }

            self.gl.bind_framebuffer(glow::FRAMEBUFFER, None);
        }
    }
}
