use clap::Parser;

/// Wayland-native radial audio visualizer
#[derive(Parser, Debug, Clone)]
#[command(name = "kamul", version, about)]
pub struct Args {
    /// Visualizer surface size in pixels (square, should be > 2 * (radius + max_bar_height))
    #[arg(long, default_value_t = 800)]
    pub size: u32,

    /// Primary bar color as hex (e.g. "#d4bbfc")
    #[arg(long, default_value = "#d4bbfc")]
    pub color: String,

    /// Frequency emphasis filter: "flat" (default) or "vocal-bass"
    #[arg(long, default_value = "flat")]
    pub filter: String,

    /// View mode: "bars" (individual radial bars) or "curve" (smooth bezier through tips)
    #[arg(long, default_value = "bars")]
    pub view: String,

    /// Line thickness for curve view mode
    #[arg(long, default_value_t = 2.5)]
    pub line_width: f32,

    /// X offset from center of surface in pixels (positive = right)
    #[arg(long, default_value_t = 0)]
    pub offset_x: i32,

    /// Y offset from center of surface in pixels (positive = down)
    #[arg(long, default_value_t = 0)]
    pub offset_y: i32,

    /// Rotation of the visualizer in degrees (clockwise)
    #[arg(long, default_value_t = 0.0)]
    pub rotation: f32,

    /// Center circle radius in pixels
    #[arg(long, default_value_t = 231)]
    pub radius: u32,

    /// Number of radial bars
    #[arg(long, default_value_t = 144)]
    pub bars: u32,

    /// Bar width in pixels
    #[arg(long, default_value_t = 3.5)]
    pub bar_width: f32,

    /// Post-log amplitude scale (applied after log compression)
    #[arg(long, default_value_t = 300.0)]
    pub amplify: f32,

    /// Maximum bar height (clamps loud transients; in same units as amplified output)
    #[arg(long, default_value_t = 1.125)]
    pub max_bar: f32,

    /// Target framerate
    #[arg(long, default_value_t = 144)]
    pub framerate: u32,

    /// Gravity step for bar decay (lower = slower fall; 2.0 is smooth, 4.2 is glava default)
    #[arg(long, default_value_t = 4.2)]
    pub gravity: f32,

    /// Bar rise speed (higher = snappier; 60 is smooth, 100 is balanced, 200+ is fast)
    #[arg(long, default_value_t = 100.0)]
    pub attack: f32,

    /// FFT frequency-dependent scale (boosts high frequencies; glava default: 10.2)
    #[arg(long, default_value_t = 10.2)]
    pub fft_scale: f32,

    /// FFT frequency-dependent cutoff (glava default: 0.3)
    #[arg(long, default_value_t = 0.3)]
    pub fft_cutoff: f32,

    /// Volume normalization target RMS (higher = more active visualizer)
    #[arg(long, default_value_t = 0.3)]
    pub volume_target: f32,

    /// Lowest displayed frequency in Hz (below this is sub-bass silence)
    #[arg(long, default_value_t = 30.0)]
    pub low_cutoff: f32,

    /// Wayland output name to render on (empty = all outputs)
    #[arg(long, default_value = "")]
    pub output: String,

    /// Depth-based color intensity: bars further from center get brighter
    /// Formula: color * ((distance / divisor) + 1.0)
    #[arg(long, default_value_t = 60.0)]
    pub depth_divisor: f32,

    /// PulseAudio/PipeWire source device name for audio capture.
    /// Use "<sink_name>.monitor" to capture from a specific sink's output.
    /// Empty string uses the default source.
    #[arg(long, default_value = "")]
    pub source: String,

    /// Seconds of silence before fade-out begins
    #[arg(long, default_value_t = 1.0)]
    pub fade_delay: f32,

    /// Seconds for the fade-out/in transition
    #[arg(long, default_value_t = 0.5)]
    pub fade_duration: f32,
}

/// Parse a hex color string like "#rrggbb" or "#rrggbbaa" into [f32; 4] RGBA
pub fn parse_hex_color(hex: &str) -> [f32; 4] {
    let hex = hex.trim_start_matches('#');
    let len = hex.len();

    let (r, g, b, a) = match len {
        6 => {
            let r = u8::from_str_radix(&hex[0..2], 16).unwrap_or(255);
            let g = u8::from_str_radix(&hex[2..4], 16).unwrap_or(255);
            let b = u8::from_str_radix(&hex[4..6], 16).unwrap_or(255);
            (r, g, b, 255u8)
        }
        8 => {
            let r = u8::from_str_radix(&hex[0..2], 16).unwrap_or(255);
            let g = u8::from_str_radix(&hex[2..4], 16).unwrap_or(255);
            let b = u8::from_str_radix(&hex[4..6], 16).unwrap_or(255);
            let a = u8::from_str_radix(&hex[6..8], 16).unwrap_or(255);
            (r, g, b, a)
        }
        _ => {
            log::warn!("Invalid hex color '{}', using white", hex);
            (255, 255, 255, 255)
        }
    };

    [
        r as f32 / 255.0,
        g as f32 / 255.0,
        b as f32 / 255.0,
        a as f32 / 255.0,
    ]
}
