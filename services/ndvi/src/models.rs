use std::collections::HashMap;

use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::Value;
use uuid::Uuid;

#[derive(Debug, Deserialize)]
pub struct NdviInput {
    pub farm_id: Uuid,
    pub timestamp: DateTime<Utc>,
    pub mean: f64,
    pub min: f64,
    pub max: f64,
    pub source: Option<String>,
    pub geometry: Option<Value>,
}

impl NdviInput {
    pub fn validate(&self) -> Result<(), String> {
        fn in_range(value: f64) -> bool {
            value.is_finite() && (0.0..=1.0).contains(&value)
        }

        if !in_range(self.min) || !in_range(self.mean) || !in_range(self.max) {
            return Err("ndvi values must be finite and in range 0.0..=1.0".to_string());
        }

        if self.min > self.mean || self.mean > self.max {
            return Err("ndvi values must satisfy min <= mean <= max".to_string());
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::NdviInput;
    use chrono::Utc;
    use uuid::Uuid;

    fn sample() -> NdviInput {
        NdviInput {
            farm_id: Uuid::new_v4(),
            timestamp: Utc::now(),
            mean: 0.6,
            min: 0.4,
            max: 0.8,
            source: None,
            geometry: None,
        }
    }

    #[test]
    fn validate_ok() {
        let input = sample();
        assert!(input.validate().is_ok());
    }

    #[test]
    fn validate_range_error() {
        let mut input = sample();
        input.mean = 1.5;
        assert!(input.validate().is_err());
    }

    #[test]
    fn validate_order_error() {
        let mut input = sample();
        input.min = 0.7;
        input.mean = 0.6;
        assert!(input.validate().is_err());
    }
}

#[derive(Debug, Deserialize)]
pub struct PreprocessRequest {
    pub bbox: Bbox,
    pub vv_href: String,
    pub vh_href: String,
    pub orbit: String,
    pub index_type: String,
    pub crop_type: Option<String>,
    pub soil_type: Option<String>,
    pub coefficients: Option<CalibrationCoefficients>,
}

#[derive(Debug, Deserialize)]
pub struct Bbox {
    pub south: f64,
    pub west: f64,
    pub north: f64,
    pub east: f64,
}

#[derive(Debug, Deserialize)]
pub struct CalibrationCoefficients {
    pub alpha: f32,
    pub beta: f32,
    pub gamma: f32,
}

#[derive(Debug, serde::Serialize)]
pub struct PreprocessResponse {
    pub mean: Option<f64>,
    pub min: Option<f64>,
    pub max: Option<f64>,
    pub sample_count: u64,
    pub valid_pixel_fraction: f64,
    pub quality_flags: Vec<String>,
    pub processing_ms: f64,
}

#[derive(Debug, Deserialize)]
pub struct ComputeRequest {
    pub vv: Vec<f32>,
    pub vh: Vec<f32>,
    #[serde(default)]
    pub hh: Option<Vec<f32>>,
    #[serde(default)]
    pub hv: Option<Vec<f32>>,
    pub width: usize,
    pub height: usize,
    pub inc_angle_deg: Option<f32>,
    pub index_type: String,
    #[serde(default)]
    pub alpha: Option<f32>,
    #[serde(default)]
    pub beta: Option<f32>,
    #[serde(default)]
    pub gamma: Option<f32>,
    #[serde(default)]
    pub orbit_state: Option<String>,
    /// Optional farm-polygon mask (`true` = pixel inside the farm).
    /// When present its length must equal `width * height`; pixels
    /// outside the polygon are excluded from statistics exactly like
    /// nodata. Sent by Django so Rust-side stats match the Python
    /// `apply_geometry_mask` fallback path.
    #[serde(default)]
    pub mask: Option<Vec<bool>>,
}

// ── Optical / spectral index models ──────────────────────────────────

#[derive(Debug, Deserialize)]
pub struct SpectralRequest {
    /// Named band arrays keyed by band name (e.g. "B04", "B08").
    pub bands: HashMap<String, Vec<f32>>,
    pub width: usize,
    pub height: usize,
    pub index_type: String,
    /// Optional QA/cloud mask band. Pixels where this band is non-zero are
    /// treated as cloud/shadow and excluded from statistics.
    #[serde(default)]
    pub cloud_mask: Option<Vec<f32>>,
    /// Maximum allowed cloud fraction (0.0–1.0). If the computed cloud
    /// fraction exceeds this, `cloud_fraction` is still returned but the
    /// caller can decide to reject the result.
    #[serde(default)]
    pub cloud_threshold: Option<f32>,
    /// Nodata value (pixels at or below this are masked). Default 0.0.
    #[serde(default)]
    pub nodata: Option<f32>,
    /// Optional farm-polygon mask (`true` = pixel inside the farm).
    /// When present its length must equal `width * height`; pixels
    /// outside the polygon are excluded from statistics. Sent by
    /// Django so Rust-side stats match the Python apply_geometry_mask
    /// fallback path.
    #[serde(default)]
    pub mask: Option<Vec<bool>>,
}

#[derive(Debug, serde::Serialize)]
pub struct SpectralResponse {
    pub mean: Option<f64>,
    pub min: Option<f64>,
    pub max: Option<f64>,
    pub sample_count: u64,
    pub cloud_fraction: f64,
    pub valid_pixel_fraction: f64,
    pub processing_ms: f64,
}

// ── Land Surface Temperature (LST) zonal stats ───────────────────────

/// Request for LST zonal statistics over a flat temperature grid.
/// Python downloads/opens the product and ships the extracted LST
/// array; Rust only computes mean/min/max over valid pixels.
#[derive(Debug, Deserialize)]
pub struct LstRequest {
    /// Flattened LST values (row-major, Kelvin). `null` (or NaN)
    /// marks invalid pixels — JSON has no NaN token, so Django sends
    /// nulls for non-finite samples.
    pub values: Vec<Option<f32>>,
    pub width: usize,
    pub height: usize,
    /// Optional farm-polygon mask (`true` = pixel inside the farm).
    /// Length must equal `width * height` when present.
    #[serde(default)]
    pub mask: Option<Vec<bool>>,
}

#[derive(Debug, serde::Serialize)]
pub struct LstResponse {
    pub mean: Option<f64>,
    pub min: Option<f64>,
    pub max: Option<f64>,
    pub sample_count: u64,
    pub processing_ms: f64,
}

// ── Sun-Induced Fluorescence (SIF) zonal stats ───────────────────────

/// Request for SIF zonal statistics over a flat fluorescence grid.
/// Python downloads/opens the TROPOSIF product, applies the NASA
/// `qa_value` gate and the farm-polygon mask, then ships the extracted
/// SIF array; Rust only computes mean/min/max over valid pixels.
#[derive(Debug, Deserialize)]
pub struct SifRequest {
    /// Flattened SIF values (row-major, mW/m²/sr/nm). `null` (or NaN)
    /// marks invalid pixels — JSON has no NaN token, so Django sends
    /// nulls for QA-gated or non-finite samples.
    pub values: Vec<Option<f32>>,
    pub width: usize,
    pub height: usize,
    /// Optional farm-polygon mask (`true` = pixel inside the farm).
    /// Length must equal `width * height` when present.
    #[serde(default)]
    pub mask: Option<Vec<bool>>,
}

#[derive(Debug, serde::Serialize)]
pub struct SifResponse {
    pub mean: Option<f64>,
    pub min: Option<f64>,
    pub max: Option<f64>,
    pub sample_count: u64,
    pub processing_ms: f64,
}

// ── Sample statistics (mode etc.) ────────────────────────────────────

/// Request for sample-level statistics over a flat numeric series
/// (e.g. S1_SMI observation means for one farm).
#[derive(Debug, Deserialize)]
pub struct StatsRequest {
    /// Sample values. Non-finite entries are ignored.
    pub values: Vec<f64>,
    /// Round each value to this many decimal places before counting
    /// frequencies (float series rarely match exactly). `None` = exact.
    #[serde(default)]
    pub round_decimals: Option<u32>,
}

#[derive(Debug, serde::Serialize)]
pub struct StatsResponse {
    /// Most frequent value after optional rounding.
    pub mode: Option<f64>,
    /// How many times `mode` occurred.
    pub mode_count: u64,
    /// Finite samples used.
    pub sample_count: u64,
    /// Distinct values after optional rounding.
    pub unique_count: u64,
    /// True when multiple values tie for highest frequency.
    pub multimodal: bool,
    /// All modes (ties), ascending — empty when no samples.
    pub modes: Vec<f64>,
    pub processing_ms: f64,
}
