//! SIF zonal statistics pipeline.
//!
//! Python engines download TROPOSIF products (NetCDF / GeoTIFF), apply
//! the NASA `qa_value` gate and the farm-polygon mask, then POST the
//! extracted SIF grid here. This module computes mean / min / max over
//! finite pixels (optionally restricted to a farm-polygon mask),
//! mirroring the Python `np.mean` / `np.min` / `np.max` fallback.

use ndarray::Array2;

use crate::models::{SifRequest, SifResponse};

/// Compute SIF zonal stats for a flat fluorescence grid.
///
/// Valid pixels are those that are present (`Some` and finite) and,
/// when a mask is provided, marked `true` (inside the farm). Returns
/// an error when dimensions do not match `width * height`.
pub fn run_pipeline_sif(req: &SifRequest) -> Result<SifResponse, String> {
    let expected = req.width * req.height;
    if req.values.len() != expected {
        return Err(format!(
            "values: expected {} elements ({}x{}), got {}",
            expected,
            req.width,
            req.height,
            req.values.len()
        ));
    }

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

    // JSON null → None → treated as invalid (same as NaN).
    let values = Array2::from_shape_vec(
        (req.height, req.width),
        req.values
            .iter()
            .map(|v| v.unwrap_or(f32::NAN))
            .collect::<Vec<_>>(),
    )
    .map_err(|e| format!("values: shape error: {}", e))?;

    let (sum, min, max, count) = compute_sif_stats(&values, &geometry_mask);

    Ok(SifResponse {
        mean: if count > 0 {
            Some(sum / count as f64)
        } else {
            None
        },
        min: if count > 0 { Some(min as f64) } else { None },
        max: if count > 0 { Some(max as f64) } else { None },
        sample_count: count,
        processing_ms: 0.0,
    })
}

/// Sum / min / max / count of finite pixels inside the mask.
fn compute_sif_stats(values: &Array2<f32>, mask: &Array2<bool>) -> (f64, f32, f32, u64) {
    let mut sum = 0.0_f64;
    let mut min = f32::MAX;
    let mut max = f32::MIN;
    let mut count = 0_u64;

    ndarray::azip!((&v in values, &m in mask) {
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

    fn base_request(values: Vec<Option<f32>>, width: usize, height: usize) -> SifRequest {
        SifRequest {
            values,
            width,
            height,
            mask: None,
        }
    }

    /// f32 grid values are promoted to f64 — compare with tolerance.
    fn assert_close(actual: Option<f64>, expected: f64) {
        let value = actual.expect("expected a value");
        assert!(
            (value - expected).abs() < 1e-5,
            "expected {}, got {}",
            expected,
            value
        );
    }

    #[test]
    fn test_basic_stats() {
        // 2x2 SIF grid (mW/m²/sr/nm)
        let req = base_request(vec![Some(1.2), Some(1.4), Some(0.8), Some(1.6)], 2, 2);
        let res = run_pipeline_sif(&req).unwrap();
        assert_eq!(res.sample_count, 4);
        assert_close(res.mean, 1.25);
        assert_close(res.min, 0.8);
        assert_close(res.max, 1.6);
    }

    #[test]
    fn test_qa_gated_nulls_excluded() {
        let req = base_request(vec![Some(1.2), None, Some(1.4), None], 2, 2);
        let res = run_pipeline_sif(&req).unwrap();
        assert_eq!(res.sample_count, 2);
        assert_close(res.mean, 1.3);
        assert_close(res.min, 1.2);
        assert_close(res.max, 1.4);
    }

    #[test]
    fn test_geometry_mask_excludes_outside() {
        let mut req = base_request(vec![Some(1.0), Some(1.2), Some(1.4), Some(1.6)], 2, 2);
        req.mask = Some(vec![true, false, true, false]);
        let res = run_pipeline_sif(&req).unwrap();
        assert_eq!(res.sample_count, 2);
        assert_close(res.mean, 1.2);
        assert_close(res.min, 1.0);
        assert_close(res.max, 1.4);
    }

    #[test]
    fn test_all_null_returns_none_stats() {
        let req = base_request(vec![None, None], 2, 1);
        let res = run_pipeline_sif(&req).unwrap();
        assert_eq!(res.sample_count, 0);
        assert!(res.mean.is_none());
        assert!(res.min.is_none());
        assert!(res.max.is_none());
    }

    #[test]
    fn test_dimension_mismatch_errors() {
        let req = base_request(vec![Some(1.2), Some(1.4)], 2, 2);
        let res = run_pipeline_sif(&req);
        assert!(res.is_err());
    }

    #[test]
    fn test_mask_length_mismatch_errors() {
        let mut req = base_request(vec![Some(1.0), Some(1.2), Some(1.4), Some(1.6)], 2, 2);
        req.mask = Some(vec![true, false]);
        let res = run_pipeline_sif(&req);
        assert!(res.is_err());
    }

    #[test]
    fn test_mask_and_qa_nulls_combined() {
        // Geometry enforced together with the QA gate: only pixels
        // inside the farm AND present in the grid are counted.
        let mut req = base_request(vec![Some(1.2), None, Some(1.4), Some(1.6)], 2, 2);
        req.mask = Some(vec![true, true, false, true]);
        let res = run_pipeline_sif(&req).unwrap();
        assert_eq!(res.sample_count, 2);
        assert_close(res.mean, 1.4);
        assert_close(res.min, 1.2);
        assert_close(res.max, 1.6);
    }

    #[test]
    fn test_infinity_excluded() {
        let req = base_request(
            vec![
                Some(1.2),
                Some(f32::INFINITY),
                Some(1.4),
                Some(f32::NEG_INFINITY),
            ],
            2,
            2,
        );
        let res = run_pipeline_sif(&req).unwrap();
        assert_eq!(res.sample_count, 2);
    }

    #[test]
    fn test_negative_sif_values_counted() {
        // Retrievals can be slightly negative after background
        // subtraction; finite negatives are valid samples (parity with
        // the QA-gated Python path, which only rejects non-finite).
        let req = base_request(vec![Some(-0.1), Some(0.3)], 2, 1);
        let res = run_pipeline_sif(&req).unwrap();
        assert_eq!(res.sample_count, 2);
        assert_close(res.mean, 0.1);
        assert_close(res.min, -0.1);
    }
}
