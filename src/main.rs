#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

mod audio;
mod cli;
mod dmabuf;
pub mod egl;
mod filter;
mod gpu;
mod wayland;

use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use clap::Parser;
use smithay_client_toolkit::{
    compositor::CompositorState,
    output::OutputState,
    registry::RegistryState,
    shell::{
        wlr_layer::{
            KeyboardInteractivity, Layer, LayerShell, LayerSurface,
        },
        WaylandSurface,
    },
    shm::{
        slot::{Buffer, SlotPool},
        Shm,
    },
};
use wayland_client::{
    globals::registry_queue_init,
    protocol::wl_shm,
    Connection, QueueHandle,
};
use wayland_protocols::wp::content_type::v1::client::{
    wp_content_type_manager_v1, wp_content_type_v1,
};
use wayland_protocols::wp::linux_dmabuf::zv1::client::zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1;

use audio::{Analyzer, AudioConnected, SharedAudioState, TripleBuffer};
use cli::{parse_hex_color, Args};

fn main() {
    env_logger::init();
    let args = Args::parse();

    let audio_state: SharedAudioState = Arc::new(TripleBuffer::new(4096));
    let (_audio_thread, audio_connected) =
        audio::start_capture_thread(audio_state.clone(), args.source.clone());

    let conn = Connection::connect_to_env().expect("Failed to connect to Wayland compositor");
    let (globals, event_queue) =
        registry_queue_init(&conn).expect("Failed to initialize Wayland registry");
    let qh = event_queue.handle();

    let compositor = CompositorState::bind(&globals, &qh).expect("wl_compositor not available");
    let layer_shell = LayerShell::bind(&globals, &qh).expect("wlr-layer-shell not available");
    let shm = Shm::bind(&globals, &qh).expect("wl_shm not available");

    let surface = compositor.create_surface(&qh);

    let layer_surface = layer_shell.create_layer_surface(
        &qh,
        surface,
        Layer::Bottom,
        Some("kamul"),
        None,
    );

    let _content_type = match globals
        .bind::<wp_content_type_manager_v1::WpContentTypeManagerV1, _, _>(&qh, 1..=1, ())
    {
        Ok(mgr) => {
            let ct = mgr.get_surface_content_type(layer_surface.wl_surface(), &qh, ());
            ct.set_content_type(wp_content_type_v1::Type::Game);
            log::info!("Set surface content type to Game");
            Some(ct)
        }
        Err(_) => {
            log::warn!("wp_content_type_manager_v1 not available, skipping content type hint");
            None
        }
    };

    let dmabuf_global = globals
        .bind::<ZwpLinuxDmabufV1, _, _>(&qh, 3..=3, ())
        .ok();

    let dmabuf_formats = if dmabuf_global.is_some() {
        log::info!("zwp_linux_dmabuf_v1 available, will attempt DMA-BUF presentation");
        Some(dmabuf::DmaBufFormats::default())
    } else {
        log::info!("zwp_linux_dmabuf_v1 not available, using SHM presentation");
        None
    };

    let auto_size = ((args.radius as f32 + args.max_bar * 200.0) * 2.0).ceil() as u32 + 16;
    let surface_size = args.size.max(auto_size);

    log::info!(
        "Starting visualizer: {}x{} surface, {} bars, radius {}, {}fps",
        surface_size,
        surface_size,
        args.bars,
        args.radius,
        args.framerate,
    );

    layer_surface.set_keyboard_interactivity(KeyboardInteractivity::None);
    layer_surface.set_size(surface_size, surface_size);
    layer_surface.set_exclusive_zone(-1);
    layer_surface.commit();

    let bars_per_channel = args.bars as usize / 2;

    let hamming_window: Arc<Vec<f32>> = Arc::new((0..4096)
        .map(|i| {
            let t = i as f64 / (4096 - 1) as f64;
            (0.53836 - 0.46164 * (2.0 * std::f64::consts::PI * t).cos()) as f32
        })
        .collect());

    let freq_filter = filter::from_name(&args.filter);
    log::info!("Using frequency filter: {}", freq_filter.name());
    let filter_weights: Vec<f32> = (0..bars_per_channel)
        .map(|i| freq_filter.weight(i as f32 / bars_per_channel as f32))
        .collect();

    let ring_len = bars_per_channel * 2;
    let smooth_radius = ((ring_len as f32) * 0.05).ceil().max(1.0) as usize;
    let smooth_kernel: Vec<f32> = (0..=smooth_radius)
        .map(|d| {
            let norm = 1.0 - d as f32 / smooth_radius as f32;
            0.5 * (std::f32::consts::PI * norm - std::f32::consts::FRAC_PI_2).sin() + 0.5
        })
        .collect();

    let framerate = args.framerate;
    let cached_color = parse_hex_color(&args.color);
    let low_cutoff = args.low_cutoff;
    let volume_target = args.volume_target;
    let fade_delay = args.fade_delay;
    let fade_duration = args.fade_duration;

    let mut app = App {
        args,
        registry_state: RegistryState::new(&globals),
        output_state: OutputState::new(&globals, &qh),
        shm,
        qh,
        frame_count: 0,
        last_fps_log: Instant::now(),
        pool: None,
        layer_surface,
        buffer: None,
        gpu_renderer: None,
        egl_context: None,
        gl: None,
        configured: false,
        width: surface_size,
        height: surface_size,
        audio_state,
        analyzer_left: Analyzer::new(4096, bars_per_channel, filter_weights.clone(), low_cutoff, 22050.0, volume_target, hamming_window.clone()),
        analyzer_right: Analyzer::new(4096, bars_per_channel, filter_weights, low_cutoff, 22050.0, volume_target, hamming_window),
        exit: false,
        dmabuf_global,
        dmabuf_formats,
        dmabuf_swapchain: None,
        use_dmabuf: false,
        scratch_left: vec![0.0; bars_per_channel],
        scratch_right: vec![0.0; bars_per_channel],
        scratch_ring: vec![0.0; bars_per_channel * 2],
        scratch_smoothed: vec![0.0; bars_per_channel * 2],
        cached_color,
        smooth_kernel,
        silence_start: None,
        fade_alpha: 1.0,
        fade_delay,
        fade_duration,
        audio_connected,
    };

    let mut event_queue = event_queue;
    if app.dmabuf_global.is_some() {
        if let Err(e) = event_queue.roundtrip(&mut app) {
            log::error!("Wayland roundtrip failed: {}", e);
        }

        if let Some(ref fmts) = app.dmabuf_formats {
            log::info!(
                "Compositor reports {} DMA-BUF format+modifier pairs",
                fmts.modifiers.len()
            );
        }
    }

    let wayland_source = calloop_wayland_source::WaylandSource::new(conn, event_queue);
    let mut event_loop: calloop::EventLoop<App> =
        calloop::EventLoop::try_new().expect("Failed to create calloop event loop");
    let loop_handle = event_loop.handle();

    loop_handle
        .insert_source(wayland_source, |_, queue, app| {
            queue.dispatch_pending(app)
        })
        .expect("Failed to insert Wayland source");

    let frame_interval = Duration::from_secs_f64(1.0 / framerate as f64);
    let timer = calloop::timer::Timer::from_duration(frame_interval);
    loop_handle
        .insert_source(timer, move |deadline, _, app: &mut App| {
            app.tick();
            calloop::timer::TimeoutAction::ToInstant(deadline + frame_interval)
        })
        .expect("Failed to insert render timer");

    while !app.exit {
        if let Err(e) = event_loop.dispatch(Duration::from_millis(1), &mut app) {
            log::warn!("Event loop error: {}", e);
            break;
        }
    }
}

pub struct App {
    args: Args,
    pub(crate) registry_state: RegistryState,
    pub(crate) output_state: OutputState,
    pub(crate) shm: Shm,
    qh: QueueHandle<App>,
    pub(crate) frame_count: u32,
    pub(crate) last_fps_log: Instant,
    pub(crate) pool: Option<SlotPool>,
    layer_surface: LayerSurface,
    buffer: Option<Buffer>,
    pub(crate) gpu_renderer: Option<gpu::GpuRenderer>,
    egl_context: Option<egl::EglContext>,
    gl: Option<Rc<glow::Context>>,
    pub(crate) configured: bool,
    pub(crate) width: u32,
    pub(crate) height: u32,
    audio_state: SharedAudioState,
    analyzer_left: Analyzer,
    analyzer_right: Analyzer,
    pub(crate) exit: bool,
    dmabuf_global: Option<ZwpLinuxDmabufV1>,
    pub dmabuf_formats: Option<dmabuf::DmaBufFormats>,
    pub dmabuf_swapchain: Option<dmabuf::DmaBufSwapchain>,
    use_dmabuf: bool,
    scratch_left: Vec<f32>,
    scratch_right: Vec<f32>,
    scratch_ring: Vec<f32>,
    scratch_smoothed: Vec<f32>,
    cached_color: [f32; 4],
    smooth_kernel: Vec<f32>,
    silence_start: Option<Instant>,
    fade_alpha: f32,
    fade_delay: f32,
    fade_duration: f32,
    audio_connected: AudioConnected,
}

impl App {
    fn init_renderer_shm(&self) -> gpu::GpuRenderer {
        let mut renderer = gpu::GpuRenderer::new(self.width, self.height);
        renderer.offset_x = self.args.offset_x as f32;
        renderer.offset_y = self.args.offset_y as f32;
        renderer.rotation = self.args.rotation.to_radians();
        renderer
    }

    fn tick(&mut self) {
        if !self.configured {
            return;
        }

        if self.gpu_renderer.is_none() {
            let have_modifiers = self
                .dmabuf_formats
                .as_ref()
                .map_or(false, |f| !f.modifiers.is_empty());
            if self.dmabuf_global.is_some() && have_modifiers {
                let (egl_ctx, gl, dmabuf_ok) = egl::EglContext::new();

                if dmabuf_ok {
                    let mut renderer =
                        gpu::GpuRenderer::new_dmabuf(gl.clone(), self.width, self.height);
                    renderer.offset_x = self.args.offset_x as f32;
                    renderer.offset_y = self.args.offset_y as f32;
                    renderer.rotation = self.args.rotation.to_radians();

                    let swapchain = dmabuf::create_swapchain(
                        &gl,
                        &egl_ctx,
                        self.width,
                        self.height,
                        self.dmabuf_formats.as_ref().unwrap(),
                        self.dmabuf_global.as_ref().unwrap(),
                        &self.qh,
                    );

                    if let Some(sc) = swapchain {
                        log::info!("DMA-BUF presentation active (zero-copy)");
                        self.dmabuf_swapchain = Some(sc);
                        self.use_dmabuf = true;
                        self.gpu_renderer = Some(renderer);
                        self.egl_context = Some(egl_ctx);
                        self.gl = Some(gl);
                    } else {
                        log::warn!("DMA-BUF swapchain creation failed, falling back to SHM");
                        self.gpu_renderer = Some(self.init_renderer_shm());
                    }
                } else {
                    log::warn!("EGL DMA-BUF export not available, falling back to SHM");
                    self.gpu_renderer = Some(self.init_renderer_shm());
                }
            } else {
                self.gpu_renderer = Some(self.init_renderer_shm());
            }
        }

        if self.audio_state.consume() {
            let left_samples = self.audio_state.read_left();
            let right_samples = self.audio_state.read_right();
            let render_rate = self.args.framerate as f32;

            for (analyzer, samples) in [
                (&mut self.analyzer_left, left_samples),
                (&mut self.analyzer_right, right_samples),
            ] {
                analyzer.update_targets(
                    samples,
                    self.args.amplify,
                    self.args.max_bar,
                    self.args.fft_scale,
                    self.args.fft_cutoff,
                    self.args.gravity,
                    render_rate,
                );
            }
        }

        let render_rate = self.args.framerate as f32;
        let attack = self.args.attack;
        let left_bars = self.analyzer_left.get_bars(attack, render_rate);
        self.scratch_left.copy_from_slice(left_bars);
        let right_bars = self.analyzer_right.get_bars(attack, render_rate);
        self.scratch_right.copy_from_slice(right_bars);
        let n = self.scratch_left.len();

        let ring_len = n * 2;
        let ring = &mut self.scratch_ring[..ring_len];
        ring[..n].copy_from_slice(&self.scratch_left);
        for i in 0..n {
            ring[n + i] = self.scratch_right[n - 1 - i];
        }

        let smooth_radius = self.smooth_kernel.len() - 1;
        let smoothed = &mut self.scratch_smoothed[..ring_len];
        for i in 0..ring_len {
            let mut wsum = 0.0f32;
            let mut wtotal = 0.0f32;
            for d in 0..=smooth_radius {
                let w = self.smooth_kernel[d];
                if d == 0 {
                    wsum += ring[i] * w;
                    wtotal += w;
                } else {
                    let left = (i + ring_len - d) % ring_len;
                    let right = (i + d) % ring_len;
                    wsum += (ring[left] + ring[right]) * w;
                    wtotal += 2.0 * w;
                }
            }
            smoothed[i] = wsum / wtotal;
        }

        for i in 0..ring_len {
            let prev = (i + ring_len - 1) % ring_len;
            let next = (i + 1) % ring_len;
            ring[i] = (smoothed[prev] + smoothed[i] + smoothed[next]) / 3.0;
        }

        self.scratch_left.copy_from_slice(&ring[..n]);
        for i in 0..n {
            self.scratch_right[i] = ring[ring_len - 1 - i];
        }

        let max_val = self.scratch_left.iter().chain(self.scratch_right.iter())
            .cloned().fold(0.0f32, f32::max);
        let is_silent = max_val < 0.001 || !self.audio_connected.load(Ordering::Acquire);

        if is_silent {
            let now = Instant::now();
            let silence_start = *self.silence_start.get_or_insert(now);
            let elapsed = now.duration_since(silence_start).as_secs_f32();
            if elapsed > self.fade_delay && self.fade_duration > 0.0 {
                let progress = ((elapsed - self.fade_delay) / self.fade_duration).min(1.0);
                self.fade_alpha = 1.0 - progress;
            }
        } else {
            self.silence_start = None;
            self.fade_alpha = 1.0;
        }

        if self.fade_alpha <= 0.0 {
            return;
        }

        let width = self.width;
        let height = self.height;
        let mut color = self.cached_color;
        color[3] *= self.fade_alpha;
        let renderer = self.gpu_renderer.as_mut().unwrap();

        let (target_fbo, dmabuf_slot_idx) = if self.use_dmabuf {
            let swapchain = self.dmabuf_swapchain.as_mut().unwrap();
            let idx = swapchain.slots.iter().position(|s| !s.in_use).unwrap_or_else(|| {
                log::debug!("All DMA-BUF slots in use, force-reclaiming slot 0");
                0
            });
            swapchain.slots[idx].in_use = false;
            (Some(swapchain.slots[idx].fbo), idx)
        } else {
            (None, 0)
        };

        match self.args.view.as_str() {
            "curve" => renderer.submit_curve(
                target_fbo,
                &self.scratch_left,
                &self.scratch_right,
                self.args.radius as f32,
                color,
                self.args.depth_divisor,
                self.args.line_width,
            ),
            _ => renderer.submit_bars(
                target_fbo,
                &self.scratch_left,
                &self.scratch_right,
                self.args.radius as f32,
                self.args.bar_width,
                color,
                self.args.depth_divisor,
            ),
        };

        if self.use_dmabuf {
            let slot = &mut self.dmabuf_swapchain.as_mut().unwrap().slots[dmabuf_slot_idx];
            let wl_surface = self.layer_surface.wl_surface();
            wl_surface.attach(Some(&slot.wl_buffer), 0, 0);
            wl_surface.frame(&self.qh, wl_surface.clone());
            wl_surface.damage_buffer(0, 0, width as i32, height as i32);
            self.layer_surface.commit();
            slot.in_use = true;
        } else {
            let stride = width as i32 * 4;

            if self.pool.is_none() {
                let pool_size = (self.width * self.height * 4) as usize;
                match SlotPool::new(pool_size, &self.shm) {
                    Ok(pool) => {
                        self.pool = Some(pool);
                        log::info!("SHM buffer pool created (deferred)");
                    }
                    Err(e) => {
                        log::error!("Failed to create SHM buffer pool: {}", e);
                        return;
                    }
                }
            }

            let (buffer, canvas) = match self
                .pool
                .as_mut()
                .unwrap()
                .create_buffer(width as i32, height as i32, stride, wl_shm::Format::Argb8888)
            {
                Ok(bc) => bc,
                Err(e) => {
                    log::error!("Failed to create buffer: {}", e);
                    return;
                }
            };

            renderer.readback(canvas);

            if let Err(e) = buffer.attach_to(self.layer_surface.wl_surface()) {
                log::error!("Failed to attach buffer: {}", e);
                return;
            }
            let wl_surface = self.layer_surface.wl_surface();
            wl_surface.frame(&self.qh, wl_surface.clone());
            wl_surface.damage_buffer(0, 0, width as i32, height as i32);
            self.layer_surface.commit();
            self.buffer = Some(buffer);
        }
    }
}

