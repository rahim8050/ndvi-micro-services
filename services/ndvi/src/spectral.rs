use std::collections::HashMap;

use ndarray::Array2;

use crate::models::{SpectralRequest, SpectralResponse};

/// Run the optical/spectral compute pipeline.
///
/// Given named band arrays, a target index type, and an optional cloud mask,
/// compute the spectral index pixel-by-pixel and return tile-level statistics.
pub fn run_pipeline_spectral(req: &SpectralRequest) -> Result<SpectralResponse, String> {
    let expected = req.width * req.height;

    let nodata = req.nodata.unwrap_or(0.0);

    // Build per-band arrays, validating dimensions.
    let mut bands: HashMap<String, Array2<f32>> = HashMap::new();
    for (name, values) in &req.bands {
        if values.len() != expected {
            return Err(format!(
                "band '{}': expected {} elements ({}x{}), got {}",
                name,
                expected,
                req.width,
                req.height,
                values.len()
            ));
        }
        let arr = Array2::from_shape_vec((req.height, req.width), values.clone())
            .map_err(|e| format!("band '{}': shape error: {}", name, e))?;
        bands.insert(name.clone(), arr);
    }

    // Build cloud mask (true = cloudy / invalid).
    let cloud_mask = match &req.cloud_mask {
        Some(vals) => {
            if vals.len() != expected {
                return Err(format!(
                    "cloud_mask: expected {} elements, got {}",
                    expected,
                    vals.len()
                ));
            }
            Array2::from_shape_vec((req.height, req.width), vals.clone())
                .map_err(|e| format!("cloud_mask: shape error: {}", e))?
                .mapv(|v| v > 0.0)
        }
        None => Array2::from_elem((req.height, req.width), false),
    };

    // Build nodata mask: pixel is nodata if ANY band value <= nodata threshold.
    let nodata_mask = {
        let mut mask = Array2::from_elem((req.height, req.width), false);
        for band_arr in bands.values() {
            ndarray::azip!((m in &mut mask, &v in band_arr) {
                if v <= nodata { *m = true; }
            });
        }
        mask
    };

    // Combined valid mask: not nodata AND not cloud AND inside farm.
    let geometry_mask = match &req.mask {
        Some(vals) => {
            if vals.len() != expected {
                return Err(format!(
                    "mask: expected {} elements, got {}",
                    expected,
                    vals.len()
                ));
            }
            Array2::from_shape_vec((req.height, req.width), vals.clone())
                .map_err(|e| format!("mask: shape error: {}", e))?
        }
        None => Array2::from_elem((req.height, req.width), true),
    };
    let mut valid_mask = cloud_mask.mapv(|c| !c);
    ndarray::azip!((v in &mut valid_mask, &n in &nodata_mask) *v = *v && !n);
    ndarray::azip!((v in &mut valid_mask, &m in &geometry_mask) *v = *v && m);

    // Normalise reflectance bands from 0–10000 to 0–1 when needed.
    // Sentinel-2 L2A surface reflectance is stored as uint16 in the
    // 0–10000 range.  Ratio-based indices (NDVI, NDWI, NDMI, NDRE,
    // iron oxide) are scale-invariant, but indices with additive
    // constants in the denominator (EVI: +1.0, biomass: –10.3) require
    // 0–1 reflectance to produce correct values.
    normalize_bands_if_needed(&mut bands);

    // Compute index.
    let index = compute_spectral_index(&bands, &req.index_type)?;

    // Compute statistics.
    let total_pixels = expected as f64;
    let (sum, min, max, count) = compute_stats_par(&index, &valid_mask);
    let cloud_count = cloud_mask.iter().filter(|&&v| v).count() as f64;
    let cloud_fraction = cloud_count / total_pixels;
    // When a geometry mask is present, report coverage against the farm
    // footprint (same denominator as pipeline.rs) — not the padded raster
    // window — so thin polygons are not spuriously flagged as low-coverage.
    let coverage_pixels = if req.mask.is_some() {
        geometry_mask.iter().filter(|&&inside| inside).count() as f64
    } else {
        total_pixels
    };
    let valid_pixel_fraction = if coverage_pixels > 0.0 {
        (count as f64) / coverage_pixels
    } else {
        0.0
    };

    Ok(SpectralResponse {
        mean: if count > 0 {
            Some(sum / count as f64)
        } else {
            None
        },
        min: if count > 0 { Some(min as f64) } else { None },
        max: if count > 0 { Some(max as f64) } else { None },
        sample_count: count,
        cloud_fraction,
        valid_pixel_fraction,
        processing_ms: 0.0,
    })
}

/// If any band has a value > 1.0, assume 0–10000 reflectance and
/// normalise all bands to 0–1 by dividing by 10000.  Ratio-based
/// indices (NDVI, etc.) are scale-invariant so this is a no-op for
/// them; indices with additive constants (EVI, biomass) require it.
fn normalize_bands_if_needed(bands: &mut HashMap<String, Array2<f32>>) {
    let needs_normalization = bands.values().any(|arr| arr.iter().any(|v| *v > 1.0));
    if needs_normalization {
        for arr in bands.values_mut() {
            arr.mapv_inplace(|v| v / 10000.0);
        }
    }
}

/// Look up a required band without panicking on missing keys.
fn require_band<'a>(
    bands: &'a HashMap<String, Array2<f32>>,
    name: &str,
) -> Result<&'a Array2<f32>, String> {
    bands
        .get(name)
        .ok_or_else(|| format!("missing required band '{}'", name))
}

/// Dispatch to the correct per-index formula.
fn compute_spectral_index(
    bands: &HashMap<String, Array2<f32>>,
    index_type: &str,
) -> Result<Array2<f32>, String> {
    match index_type {
        "NDVI" => ndvi(bands),
        "NDWI" => ndwi(bands),
        "NDMI" => ndmi(bands),
        "NDRE" => ndre(bands),
        "EVI" => evi(bands),
        "IRON_OXIDE" => iron_oxide(bands),
        "BIOMASS" => biomass(bands),
        _ => Err(format!("unsupported spectral index: {}", index_type)),
    }
}

/// NDVI = (B08 − B04) / (B08 + B04)
/// Uses Sentinel-2 bands: B08 (NIR), B04 (Red).
fn ndvi(bands: &HashMap<String, Array2<f32>>) -> Result<Array2<f32>, String> {
    let nir = require_band(bands, "B08")?;
    let red = require_band(bands, "B04")?;
    let mut out = nir.clone();
    ndarray::azip!((out in &mut out, &n in nir, &r in red) {
        let denom = n + r;
        *out = if denom.abs() > 1e-10 { (n - r) / denom } else { f32::NAN };
    });
    Ok(out)
}

/// NDWI = (B03 − B08) / (B03 + B08)
/// Uses Sentinel-2 bands: B03 (Green), B08 (NIR).
fn ndwi(bands: &HashMap<String, Array2<f32>>) -> Result<Array2<f32>, String> {
    let green = require_band(bands, "B03")?;
    let nir = require_band(bands, "B08")?;
    let mut out = green.clone();
    ndarray::azip!((out in &mut out, &g in green, &n in nir) {
        let denom = g + n;
        *out = if denom.abs() > 1e-10 { (g - n) / denom } else { f32::NAN };
    });
    Ok(out)
}

/// NDMI = (B08 − B11) / (B08 + B11)
/// Uses Sentinel-2 bands: B08 (NIR), B11 (SWIR1).
fn ndmi(bands: &HashMap<String, Array2<f32>>) -> Result<Array2<f32>, String> {
    let nir = require_band(bands, "B08")?;
    let swir = require_band(bands, "B11")?;
    let mut out = nir.clone();
    ndarray::azip!((out in &mut out, &n in nir, &s in swir) {
        let denom = n + s;
        *out = if denom.abs() > 1e-10 { (n - s) / denom } else { f32::NAN };
    });
    Ok(out)
}

/// NDRE = (B08 − B05) / (B08 + B05)
/// Uses Sentinel-2 bands: B08 (NIR), B05 (Red Edge).
fn ndre(bands: &HashMap<String, Array2<f32>>) -> Result<Array2<f32>, String> {
    let nir = require_band(bands, "B08")?;
    let rededge = require_band(bands, "B05")?;
    let mut out = nir.clone();
    ndarray::azip!((out in &mut out, &n in nir, &r in rededge) {
        let denom = n + r;
        *out = if denom.abs() > 1e-10 { (n - r) / denom } else { f32::NAN };
    });
    Ok(out)
}

/// EVI = 2.5 × (B08 − B04) / (B08 + 6×B04 − 7.5×B02 + 1)
/// Uses Sentinel-2 bands: B08 (NIR), B04 (Red), B02 (Blue).
fn evi(bands: &HashMap<String, Array2<f32>>) -> Result<Array2<f32>, String> {
    let nir = require_band(bands, "B08")?;
    let red = require_band(bands, "B04")?;
    let blue = require_band(bands, "B02")?;
    let mut out = nir.clone();
    ndarray::azip!((out in &mut out, &n in nir, &r in red, &b in blue) {
        let denom = n + 6.0 * r - 7.5 * b + 1.0;
        *out = if denom.abs() > 1e-10 { 2.5 * (n - r) / denom } else { f32::NAN };
    });
    Ok(out)
}

/// Iron Oxide = B04 / B02
/// Uses Sentinel-2 bands: B04 (Red), B02 (Blue).
/// Highlights ferric iron oxide absorption of blue light in bare soil.
fn iron_oxide(bands: &HashMap<String, Array2<f32>>) -> Result<Array2<f32>, String> {
    let red = require_band(bands, "B04")?;
    let blue = require_band(bands, "B02")?;
    let mut out = red.clone();
    ndarray::azip!((out in &mut out, &r in red, &b in blue) {
        *out = if b.abs() > 1e-10 { r / b } else { f32::NAN };
    });
    Ok(out)
}

/// BIOMASS = 68.67 × NDVI − 10.3
/// AGB (kg/m²) derived from Sentinel-2 NDVI.
fn biomass(bands: &HashMap<String, Array2<f32>>) -> Result<Array2<f32>, String> {
    let nir = require_band(bands, "B08")?;
    let red = require_band(bands, "B04")?;
    let mut out = nir.clone();
    ndarray::azip!((out in &mut out, &n in nir, &r in red) {
        let denom = n + r;
        let ndvi = if denom.abs() > 1e-10 { (n - r) / denom } else { f32::NAN };
        *out = if ndvi.is_finite() { 68.67 * ndvi - 10.3 } else { f32::NAN };
    });
    Ok(out)
}

/// Parallel stats computation: sum, min, max, count of valid pixels.
fn compute_stats_par(index: &Array2<f32>, mask: &Array2<bool>) -> (f64, f32, f32, u64) {
    let mut sum = 0.0_f64;
    let mut min = f32::MAX;
    let mut max = f32::MIN;
    let mut count = 0_u64;

    ndarray::azip!((&v in index, &m in mask) {
        if m && v.is_finite() {
            sum += v as f64;
            if v < min { min = v; }
            if v > max { max = v; }
            count += 1;
        }
    });

    (sum, min, max, count)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_2x2(_band: &str, v: [f32; 4]) -> Array2<f32> {
        Array2::from_shape_vec((2, 2), v.to_vec()).unwrap()
    }

    fn base_request(index_type: &str, bands: HashMap<String, Vec<f32>>) -> SpectralRequest {
        SpectralRequest {
            bands,
            width: 2,
            height: 2,
            index_type: index_type.to_string(),
            cloud_mask: None,
            cloud_threshold: None,
            nodata: None,
            mask: None,
        }
    }

    #[test]
    fn test_ndvi() {
        let mut bands = HashMap::new();
        bands.insert("B08".into(), vec![0.5, 0.6, 0.3, 0.4]); // NIR
        bands.insert("B04".into(), vec![0.2, 0.2, 0.1, 0.1]); // Red
        let req = base_request("NDVI", bands);
        let res = run_pipeline_spectral(&req).unwrap();
        assert!(res.mean.is_some());
        let mean = res.mean.unwrap();
        // (0.5-0.2)/(0.5+0.2) = 0.4286, (0.6-0.2)/(0.6+0.2) = 0.5, etc.
        assert!(mean > 0.3 && mean < 0.6, "NDVI mean={}", mean);
        assert_eq!(res.sample_count, 4);
    }

    #[test]
    fn test_ndwi() {
        let mut bands = HashMap::new();
        bands.insert("B03".into(), vec![0.4, 0.5, 0.3, 0.6]);
        bands.insert("B08".into(), vec![0.3, 0.4, 0.2, 0.5]);
        let req = base_request("NDWI", bands);
        let res = run_pipeline_spectral(&req).unwrap();
        assert!(res.mean.is_some());
    }

    #[test]
    fn test_cloud_mask() {
        let mut bands = HashMap::new();
        bands.insert("B08".into(), vec![0.5, 0.6, 0.3, 0.4]);
        bands.insert("B04".into(), vec![0.2, 0.2, 0.1, 0.1]);
        let mut req = base_request("NDVI", bands);
        req.cloud_mask = Some(vec![0.0, 1.0, 0.0, 0.0]); // pixel 1 is cloudy
        let res = run_pipeline_spectral(&req).unwrap();
        assert_eq!(res.sample_count, 3); // 1 cloud pixel excluded
        assert!(res.cloud_fraction > 0.2 && res.cloud_fraction < 0.3);
    }

    #[test]
    fn test_nodata_masking() {
        let mut bands = HashMap::new();
        bands.insert("B08".into(), vec![0.5, -0.01, 0.3, 0.4]);
        bands.insert("B04".into(), vec![0.2, 0.2, 0.1, 0.1]);
        let mut req = base_request("NDVI", bands);
        req.nodata = Some(0.0);
        let res = run_pipeline_spectral(&req).unwrap();
        assert_eq!(res.sample_count, 3); // 1 nodata pixel excluded
    }

    #[test]
    fn test_unsupported_index() {
        let mut bands = HashMap::new();
        bands.insert("B08".into(), vec![0.5]);
        bands.insert("B04".into(), vec![0.2]);
        let mut req = base_request("FAKE_INDEX", bands);
        req.width = 1;
        req.height = 1;
        let res = run_pipeline_spectral(&req);
        assert!(res.is_err());
    }

    #[test]
    fn test_missing_band_errors_instead_of_panicking() {
        let mut bands = HashMap::new();
        bands.insert("B08".into(), vec![0.5, 0.6, 0.3, 0.4]);
        // B04 intentionally omitted — must return Err, not panic.
        let req = base_request("NDVI", bands);
        let res = run_pipeline_spectral(&req);
        let err = res.expect_err("missing B04 must be an error");
        assert!(
            err.contains("missing required band 'B04'"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn test_non_finite_values_excluded_from_stats() {
        let mut bands = HashMap::new();
        bands.insert(
            "B08".into(),
            vec![0.5, f32::INFINITY, 0.3, f32::NEG_INFINITY],
        );
        bands.insert("B04".into(), vec![0.2, 0.2, 0.1, 0.1]);
        let req = base_request("NDVI", bands);
        let res = run_pipeline_spectral(&req).unwrap();
        // Only the two finite pixels contribute.
        assert_eq!(res.sample_count, 2);
        assert!(res.mean.unwrap().is_finite());
        assert!(res.max.unwrap().is_finite());
        assert!(res.min.unwrap().is_finite());
    }

    #[test]
    fn test_dimension_mismatch() {
        let mut bands = HashMap::new();
        bands.insert("B08".into(), vec![0.5, 0.6]); // 2 elements, but 2x2=4 expected
        bands.insert("B04".into(), vec![0.2, 0.2, 0.1, 0.1]);
        let req = base_request("NDVI", bands);
        let res = run_pipeline_spectral(&req);
        assert!(res.is_err());
    }

    #[test]
    fn test_geometry_mask_excludes_outside_pixels() {
        let mut bands = HashMap::new();
        bands.insert("B08".into(), vec![0.5, 0.6, 0.3, 0.4]);
        bands.insert("B04".into(), vec![0.2, 0.2, 0.1, 0.1]);
        let mut req = base_request("NDVI", bands);
        req.mask = Some(vec![true, false, true, false]); // left column inside
        let res = run_pipeline_spectral(&req).unwrap();
        assert_eq!(res.sample_count, 2);
        // Denominator is the farm footprint (2 inside pixels), not the
        // full 2×2 window — both farm pixels are valid → 1.0.
        assert!((res.valid_pixel_fraction - 1.0).abs() < 1e-6);
        // Geometry must not leak into cloud_fraction (cloud-only metric).
        assert_eq!(res.cloud_fraction, 0.0);
    }

    #[test]
    fn test_valid_pixel_fraction_without_mask_uses_full_window() {
        let mut bands = HashMap::new();
        bands.insert("B08".into(), vec![0.5, 0.6, f32::NAN, 0.4]);
        bands.insert("B04".into(), vec![0.2, 0.2, 0.1, 0.1]);
        let req = base_request("NDVI", bands);
        let res = run_pipeline_spectral(&req).unwrap();
        // No geometry mask → denominator is the full 2×2 window.
        assert!((res.valid_pixel_fraction - 0.75).abs() < 1e-6);
    }

    #[test]
    fn test_geometry_mask_none_keeps_whole_tile() {
        let mut bands = HashMap::new();
        bands.insert("B08".into(), vec![0.5, 0.6, 0.3, 0.4]);
        bands.insert("B04".into(), vec![0.2, 0.2, 0.1, 0.1]);
        let req = base_request("NDVI", bands);
        let res = run_pipeline_spectral(&req).unwrap();
        assert_eq!(res.sample_count, 4);
    }

    #[test]
    fn test_geometry_mask_length_mismatch_errors() {
        let mut bands = HashMap::new();
        bands.insert("B08".into(), vec![0.5, 0.6, 0.3, 0.4]);
        bands.insert("B04".into(), vec![0.2, 0.2, 0.1, 0.1]);
        let mut req = base_request("NDVI", bands);
        req.mask = Some(vec![true, false]);
        let res = run_pipeline_spectral(&req);
        assert!(res.is_err());
    }

    #[test]
    fn test_evi_with_reflectance_10000() {
        let mut bands = HashMap::new();
        // Sentinel-2 0–10000 reflectance values
        bands.insert("B08".into(), vec![3646.0, 4376.0, 3100.0, 4200.0]);
        bands.insert("B04".into(), vec![1540.0, 1894.0, 1400.0, 1700.0]);
        bands.insert("B02".into(), vec![1394.0, 1497.0, 1350.0, 1450.0]);
        let req = base_request("EVI", bands);
        let res = run_pipeline_spectral(&req).unwrap();
        let mean = res.mean.unwrap();
        // With normalisation, EVI should be in 0–1 range.
        // Without normalisation it would be ~2.5.
        assert!(
            mean > -0.5 && mean < 1.0,
            "EVI mean={} should be in [-0.5, 1.0] after normalisation",
            mean
        );
    }

    #[test]
    fn test_evi_already_normalised() {
        let mut bands = HashMap::new();
        // Already normalised 0–1 reflectance
        bands.insert("B08".into(), vec![0.3646, 0.4376, 0.3100, 0.4200]);
        bands.insert("B04".into(), vec![0.1540, 0.1894, 0.1400, 0.1700]);
        bands.insert("B02".into(), vec![0.1394, 0.1497, 0.1350, 0.1450]);
        let req = base_request("EVI", bands);
        let res = run_pipeline_spectral(&req).unwrap();
        let mean = res.mean.unwrap();
        assert!(
            mean > 0.3 && mean < 0.6,
            "EVI mean={} should be ~0.42 for 0–1 input",
            mean
        );
    }
}
