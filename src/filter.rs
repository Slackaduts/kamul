pub trait FrequencyFilter: Send + Sync {
    fn name(&self) -> &str;
    /// Weight for bar at log-frequency position (0.0 = bass, 1.0 = treble).
    fn weight(&self, position: f32) -> f32;
}

pub struct Flat;

impl FrequencyFilter for Flat {
    fn name(&self) -> &str {
        "flat"
    }

    fn weight(&self, _position: f32) -> f32 {
        1.0
    }
}

/// Gaussian humps at ~70Hz (kick), ~200Hz (snare), ~1.2kHz (vocal) with treble rolloff.
pub struct VocalBass;

impl FrequencyFilter for VocalBass {
    fn name(&self) -> &str {
        "vocal-bass"
    }

    fn weight(&self, p: f32) -> f32 {
        let kick = 0.4 * (-(p - 0.33).powi(2) / 0.03).exp();
        let snare = 0.25 * (-(p - 0.48).powi(2) / 0.02).exp();
        let vocal = 0.3 * (-(p - 0.72).powi(2) / 0.05).exp();
        let rolloff = if p > 0.88 {
            let t = ((p - 0.88) / 0.12).min(1.0);
            1.0 - 0.3 * (t * std::f32::consts::FRAC_PI_2).sin()
        } else {
            1.0
        };
        (1.0 + kick + snare + vocal) * rolloff
    }
}

pub fn from_name(name: &str) -> Box<dyn FrequencyFilter> {
    match name {
        "flat" => Box::new(Flat),
        "vocal-bass" => Box::new(VocalBass),
        _ => {
            log::warn!("Unknown filter '{}', falling back to flat", name);
            Box::new(Flat)
        }
    }
}
