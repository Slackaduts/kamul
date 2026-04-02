use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Arc;

use rustfft::{num_complex::Complex, Fft, FftPlanner};

/// Lock-free triple buffer for sharing deinterleaved stereo audio [L|R] between threads.
pub struct TripleBuffer {
    buffers: UnsafeCell<[Vec<f32>; 3]>,
    indices: AtomicU8,
    capacity: usize,
    slide_buffer: UnsafeCell<Vec<f32>>,
}

const NEW_DATA_FLAG: u8 = 0b0100_0000;

fn pack(write: u8, ready: u8, read: u8) -> u8 {
    write | (ready << 2) | (read << 4)
}
fn unpack_write(v: u8) -> u8 {
    v & 0x03
}
fn unpack_ready(v: u8) -> u8 {
    (v >> 2) & 0x03
}
fn unpack_read(v: u8) -> u8 {
    (v >> 4) & 0x03
}

impl TripleBuffer {
    pub fn new(capacity: usize) -> Self {
        Self {
            buffers: UnsafeCell::new([
                vec![0.0; capacity * 2],
                vec![0.0; capacity * 2],
                vec![0.0; capacity * 2],
            ]),
            indices: AtomicU8::new(pack(0, 1, 2)),
            capacity,
            slide_buffer: UnsafeCell::new(vec![0.0; capacity * 2]),
        }
    }

    /// SAFETY: Must only be called from the single writer thread.
    pub fn push_samples(&self, data: &[f32], channels: u32) {
        if channels == 0 || data.is_empty() {
            return;
        }
        let ch = channels as usize;
        let cap = self.capacity;
        let new_frames = (data.len() / ch).min(cap);

        let slide_buffer = unsafe { &mut *self.slide_buffer.get() };

        slide_buffer.copy_within(new_frames..cap, 0);
        slide_buffer.copy_within(cap + new_frames..cap * 2, cap);

        for (i, frame) in data.chunks(ch).take(new_frames).enumerate() {
            slide_buffer[cap - new_frames + i] = frame[0];
            slide_buffer[cap * 2 - new_frames + i] =
                if ch >= 2 { frame[1] } else { frame[0] };
        }

        let idx = unpack_write(self.indices.load(Ordering::Relaxed)) as usize;
        let buffers = unsafe { &mut *self.buffers.get() };
        buffers[idx].copy_from_slice(slide_buffer);
    }

    pub fn publish(&self) {
        loop {
            let current = self.indices.load(Ordering::Acquire);
            let w = unpack_write(current);
            let r = unpack_ready(current);
            let rd = unpack_read(current);
            let new = pack(r, w, rd) | NEW_DATA_FLAG;
            if self
                .indices
                .compare_exchange_weak(current, new, Ordering::AcqRel, Ordering::Relaxed)
                .is_ok()
            {
                break;
            }
        }
    }

    pub fn consume(&self) -> bool {
        loop {
            let current = self.indices.load(Ordering::Acquire);
            if current & NEW_DATA_FLAG == 0 {
                return false;
            }
            let w = unpack_write(current);
            let r = unpack_ready(current);
            let rd = unpack_read(current);
            let new = pack(w, rd, r) & !NEW_DATA_FLAG;
            if self
                .indices
                .compare_exchange_weak(current, new, Ordering::AcqRel, Ordering::Relaxed)
                .is_ok()
            {
                return true;
            }
        }
    }

    pub fn read_left(&self) -> &[f32] {
        let idx = unpack_read(self.indices.load(Ordering::Acquire)) as usize;
        let buffers = unsafe { &*self.buffers.get() };
        &buffers[idx][..self.capacity]
    }

    pub fn read_right(&self) -> &[f32] {
        let idx = unpack_read(self.indices.load(Ordering::Acquire)) as usize;
        let buffers = unsafe { &*self.buffers.get() };
        &buffers[idx][self.capacity..]
    }
}

unsafe impl Send for TripleBuffer {}
unsafe impl Sync for TripleBuffer {}

pub type SharedAudioState = Arc<TripleBuffer>;

/// Single-channel frequency analyzer. One instance per channel (L/R).
///
/// Per audio update: Hamming window → FFT → log compress → bin-to-bar → filter → AGC → gravity → temporal avg
/// Per render frame: exponential interpolation toward targets
pub struct Analyzer {
    fft_size: usize,
    fft: Arc<dyn Fft<f32>>,
    window: Arc<Vec<f32>>,
    num_bars: usize,
    min_bin: usize,
    fft_buffer: Vec<Complex<f32>>,
    magnitudes: Vec<f32>,
    raw_bars: Vec<f32>,
    gravity_applied: Vec<f32>,
    avg_ring: Vec<Vec<f32>>,
    avg_weights: Vec<f32>,
    avg_frames: usize,
    avg_pos: usize,
    avg_filled: usize,
    targets: Vec<f32>,
    display: Vec<f32>,
    frames_since_update: u32,
    estimated_update_interval: f32,
    peak: f32,
    rms_level: f32,
    volume_target: f32,
    filter_weights: Vec<f32>,
}

const AVG_FRAMES: usize = 3;

impl Analyzer {
    pub fn new(fft_size: usize, num_bars: usize, filter_weights: Vec<f32>, low_cutoff: f32, sample_rate: f32, volume_target: f32, window: Arc<Vec<f32>>) -> Self {
        let min_bin = ((low_cutoff * fft_size as f32 / sample_rate).round() as usize).max(1);

        let avg_weights: Vec<f32> = (0..AVG_FRAMES)
            .map(|f| {
                let t = f as f64 / (AVG_FRAMES - 1).max(1) as f64;
                (0.6 - 0.4 * (2.0 * std::f64::consts::PI * t).cos()) as f32
            })
            .collect();

        let mut planner = FftPlanner::new();
        let fft = planner.plan_fft_forward(fft_size);

        Self {
            fft_size,
            fft,
            window,
            num_bars,
            min_bin,
            fft_buffer: vec![Complex::new(0.0, 0.0); fft_size],
            magnitudes: vec![0.0; fft_size / 2],
            raw_bars: vec![0.0; num_bars],
            gravity_applied: vec![0.0; num_bars],
            avg_ring: (0..AVG_FRAMES).map(|_| vec![0.0; num_bars]).collect(),
            avg_weights,
            avg_frames: AVG_FRAMES,
            avg_pos: 0,
            avg_filled: 0,
            targets: vec![0.0; num_bars],
            display: vec![0.0; num_bars],
            frames_since_update: 0,
            estimated_update_interval: 3.0,
            peak: 1.0,
            rms_level: volume_target,
            volume_target,
            filter_weights,
        }
    }

    pub fn update_targets(
        &mut self,
        samples: &[f32],
        amplify: f32,
        max_bar: f32,
        fft_scale: f32,
        fft_cutoff: f32,
        gravity_step: f32,
        render_rate: f32,
    ) {
        if self.frames_since_update > 0 {
            let new_interval = self.frames_since_update as f32;
            self.estimated_update_interval =
                self.estimated_update_interval * 0.7 + new_interval * 0.3;
        }
        self.frames_since_update = 0;

        let n = self.fft_size;
        let rms = (samples.iter().take(n).map(|s| s * s).sum::<f32>() / n as f32).sqrt();

        // Fast attack, slow release
        if rms > self.rms_level {
            self.rms_level = self.rms_level * 0.7 + rms * 0.3;
        } else {
            self.rms_level = self.rms_level * 0.995 + rms * 0.005;
        }

        let gain = if self.rms_level > 0.0001 {
            (self.volume_target / self.rms_level).min(100.0)
        } else {
            1.0
        };

        for (i, &s) in samples.iter().take(n).enumerate() {
            self.fft_buffer[i] = Complex::new(s * gain * self.window[i], 0.0);
        }
        for i in samples.len()..n {
            self.fft_buffer[i] = Complex::new(0.0, 0.0);
        }

        self.fft.process(&mut self.fft_buffer);

        let half = n / 2;
        for i in 0..half {
            let c = &self.fft_buffer[i];
            let mag = c.norm() / half as f32;
            let eq = (i.max(1) as f32).sqrt();
            let compressed = (mag * eq + 1.0).ln() / 3.0;
            let freq_boost =
                ((i as f32 / half as f32) * fft_scale + (1.0 - fft_cutoff)).max(1.0);
            self.magnitudes[i] = compressed * freq_boost;
        }

        let min_bin = self.min_bin;
        let max_bin = half.min(self.magnitudes.len());
        let log_min = (min_bin as f32).ln();
        let log_max = (max_bin as f32).ln();

        for bar_idx in 0..self.num_bars {
            let t0 = bar_idx as f32 / self.num_bars as f32;
            let t1 = (bar_idx + 1) as f32 / self.num_bars as f32;

            let bin_start = (log_min + t0 * (log_max - log_min)).exp() as usize;
            let bin_end = (log_min + t1 * (log_max - log_min)).exp() as usize;
            let bin_start = bin_start.max(min_bin).min(max_bin - 1);
            let bin_end = bin_end.max(bin_start + 1).min(max_bin);

            let mut peak = 0.0f32;
            for bin in bin_start..bin_end {
                if bin < self.magnitudes.len() {
                    peak = peak.max(self.magnitudes[bin]);
                }
            }
            self.raw_bars[bar_idx] = peak * amplify;
        }

        for (bar, w) in self.raw_bars.iter_mut().zip(&self.filter_weights) {
            *bar *= w;
        }

        let current_max = self.raw_bars.iter().cloned().fold(0.0f32, f32::max);
        if current_max > self.peak {
            self.peak = current_max;
        } else {
            self.peak = self.peak * 0.97 + current_max * 0.03;
        }

        let effective_peak = self.peak.max(max_bar * 0.1);
        let scale = max_bar / effective_peak;
        for bar in self.raw_bars.iter_mut() {
            *bar *= scale;
        }

        let g = gravity_step * self.estimated_update_interval / render_rate;
        for i in 0..self.num_bars {
            if self.raw_bars[i] >= self.gravity_applied[i] {
                self.gravity_applied[i] = self.raw_bars[i] - g;
            } else {
                self.gravity_applied[i] -= g;
            }
            if self.gravity_applied[i] < 0.0 {
                self.gravity_applied[i] = 0.0;
            }
        }

        let frame = &mut self.avg_ring[self.avg_pos];
        frame.copy_from_slice(&self.gravity_applied);

        self.avg_pos = (self.avg_pos + 1) % self.avg_frames;
        if self.avg_filled < self.avg_frames {
            self.avg_filled += 1;
        }

        for bar_idx in 0..self.num_bars {
            let mut weighted_sum = 0.0;
            let mut weight_sum = 0.0;
            for f in 0..self.avg_filled {
                let ring_idx =
                    (self.avg_pos + self.avg_frames - self.avg_filled + f) % self.avg_frames;
                let w = self.avg_weights[f % self.avg_weights.len()];
                weighted_sum += self.avg_ring[ring_idx][bar_idx] * w;
                weight_sum += w;
            }
            self.targets[bar_idx] = if weight_sum > 0.0 {
                weighted_sum / weight_sum
            } else {
                0.0
            };
        }
    }

    pub fn get_bars(&mut self, attack: f32, render_rate: f32) -> &[f32] {
        self.frames_since_update += 1;

        let rise_factor = 1.0 - (-attack / render_rate).exp();
        let fall_factor = 1.0 - (-attack * 0.4 / render_rate).exp();

        for i in 0..self.num_bars {
            let target = self.targets[i];
            let current = self.display[i];
            let factor = if target > current {
                rise_factor
            } else {
                fall_factor
            };
            self.display[i] = current + (target - current) * factor;
        }

        &self.display
    }
}

use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};

pub type AudioConnected = Arc<AtomicBool>;

pub fn start_capture_thread(
    audio_state: SharedAudioState,
    source: String,
) -> (std::thread::JoinHandle<()>, AudioConnected) {
    let connected = Arc::new(AtomicBool::new(false));
    let connected_clone = connected.clone();
    let handle = std::thread::Builder::new()
        .stack_size(512 * 1024)
        .spawn(move || {
            run_pipewire_capture_loop(audio_state, &source, connected_clone);
        })
        .expect("Failed to spawn audio capture thread");
    (handle, connected)
}

fn run_pipewire_capture_loop(
    audio_state: SharedAudioState,
    source: &str,
    connected: AudioConnected,
) {
    loop {
        run_pipewire_capture(&audio_state, source, &connected);
        connected.store(false, AtomicOrdering::Release);
        log::warn!("PipeWire disconnected, retrying in 1s...");
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
}

fn run_pipewire_capture(
    audio_state: &SharedAudioState,
    source: &str,
    connected: &AudioConnected,
) {
    use pipewire as pw;
    use pw::spa;
    use pw::spa::pod::serialize::PodSerializer;
    use pw::spa::pod::Pod;
    use std::io::Cursor;

    pw::init();

    let mainloop = match pw::main_loop::MainLoop::new(None) {
        Ok(ml) => ml,
        Err(e) => {
            log::error!("Failed to create PipeWire main loop: {}", e);
            return;
        }
    };

    let context = match pw::context::Context::new(&mainloop) {
        Ok(ctx) => ctx,
        Err(e) => {
            log::error!("Failed to create PipeWire context: {}", e);
            return;
        }
    };

    let core = match context.connect(None) {
        Ok(c) => c,
        Err(e) => {
            log::error!("Failed to connect to PipeWire: {}", e);
            return;
        }
    };

    let mut props = pw::properties::properties! {
        *pw::keys::MEDIA_TYPE => "Audio",
        *pw::keys::MEDIA_CATEGORY => "Capture",
        *pw::keys::MEDIA_ROLE => "Music",
        *pw::keys::NODE_NAME => "kamul",
        *pw::keys::APP_NAME => "kamul",
        "stream.capture.sink" => "true",
        *pw::keys::NODE_LATENCY => "256/22050",
        "node.force-quantum" => "256",
    };

    if !source.is_empty() {
        props.insert("target.object", source);
    }

    let stream = match pw::stream::Stream::new(&core, "audio-capture", props) {
        Ok(s) => s,
        Err(e) => {
            log::error!("Failed to create PipeWire stream: {}", e);
            return;
        }
    };

    let state_usize = Arc::as_ptr(audio_state) as usize;
    let connected_for_state = connected.clone();

    let _listener = stream
        .add_local_listener_with_user_data(())
        .state_changed(move |_stream, _user_data, _old, new| {
            match new {
                pw::stream::StreamState::Streaming => {
                    connected_for_state.store(true, AtomicOrdering::Release);
                    log::info!("PipeWire stream: Streaming");
                }
                pw::stream::StreamState::Error(_) => {
                    connected_for_state.store(false, AtomicOrdering::Release);
                    log::error!("PipeWire stream error: {:?}", new);
                }
                pw::stream::StreamState::Unconnected => {
                    connected_for_state.store(false, AtomicOrdering::Release);
                }
                _ => {}
            }
        })
        .param_changed(|_, _, _id, _param| {})
        .process(move |stream, _| {
            if let Some(mut buffer) = stream.dequeue_buffer() {
                let datas = buffer.datas_mut();
                if let Some(d) = datas.first_mut() {
                    let n_bytes = d.chunk().size() as usize;
                    let n_samples = n_bytes / std::mem::size_of::<f32>();
                    if let Some(slice) = d.data() {
                        let samples: &[f32] = unsafe {
                            std::slice::from_raw_parts(
                                slice.as_ptr() as *const f32,
                                n_samples,
                            )
                        };

                        let state = unsafe { &*(state_usize as *const TripleBuffer) };
                        state.push_samples(samples, 2);
                        state.publish();
                    }
                }
            }
        })
        .register()
        .expect("Failed to register PipeWire stream listener");

    let obj = spa::pod::object!(
        spa::utils::SpaTypes::ObjectParamFormat,
        spa::param::ParamType::EnumFormat,
        spa::pod::property!(
            spa::param::format::FormatProperties::MediaType,
            Id,
            spa::param::format::MediaType::Audio
        ),
        spa::pod::property!(
            spa::param::format::FormatProperties::MediaSubtype,
            Id,
            spa::param::format::MediaSubtype::Raw
        ),
        spa::pod::property!(
            spa::param::format::FormatProperties::AudioFormat,
            Id,
            spa::param::audio::AudioFormat::F32LE
        ),
        spa::pod::property!(
            spa::param::format::FormatProperties::AudioRate,
            Int,
            22050i32
        ),
        spa::pod::property!(
            spa::param::format::FormatProperties::AudioChannels,
            Int,
            2i32
        ),
    );

    let obj_value = spa::pod::Value::Object(obj);
    let values: Vec<u8> = PodSerializer::serialize(Cursor::new(Vec::new()), &obj_value)
        .unwrap()
        .0
        .into_inner();

    let mut params = [Pod::from_bytes(&values).unwrap()];

    if let Err(e) = stream.connect(
        spa::utils::Direction::Input,
        None,
        pw::stream::StreamFlags::AUTOCONNECT
            | pw::stream::StreamFlags::MAP_BUFFERS
            | pw::stream::StreamFlags::RT_PROCESS,
        &mut params,
    ) {
        log::error!("Failed to connect PipeWire stream: {}", e);
        return;
    }

    log::info!("PipeWire audio capture started (F32LE stereo 22050Hz)");

    mainloop.run();
}
