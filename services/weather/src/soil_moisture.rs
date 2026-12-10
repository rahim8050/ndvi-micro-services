//! Persist model soil-moisture samples into the Django weather database.
//!
//! Writes are idempotent (unique on farm/lat/lon/layer/observed_at) and
//! mirror Django's `weather.soil_moisture.persist_soil_moisture_samples`.
//! Never used as Cal/Val ground truth.

use chrono::Utc;
use sqlx::MySqlPool;

use crate::types::CurrentWeather;

// Must match weather.models.SoilMoistureTimeSeries.Layer choices.
const LAYER_SURFACE_0_1CM: &str = "0_1cm";
const LAYER_ROOT_9_27CM: &str = "9_27cm";

// Must match weather.models.SoilMoistureTimeSeries.Kind.MODEL.
const KIND_MODEL: &str = "model";

// Duplicate-key error code for the unique index on
// (farm_id, lat, lon, layer, observed_at).
const ER_DUP_ENTRY: &str = "1062";

/// Round coordinates so float jitter does not create duplicate series keys.
fn round_coord(value: f64) -> f64 {
    (value * 10_000.0).round() / 10_000.0
}

struct SoilSample {
    layer: &'static str,
    moisture_frac: f64,
}

fn layer_pairs(current: &CurrentWeather) -> Vec<SoilSample> {
    let mut pairs = Vec::new();
    if let Some(value) = current.soil_moisture_0_1cm {
        pairs.push(SoilSample {
            layer: LAYER_SURFACE_0_1CM,
            moisture_frac: value,
        });
    }
    if let Some(value) = current.soil_moisture_9_27cm {
        pairs.push(SoilSample {
            layer: LAYER_ROOT_9_27CM,
            moisture_frac: value,
        });
    }
    pairs
}

/// Upsert model soil-moisture samples from a current-weather fetch.
///
/// Returns the number of rows created (0 when no soil moisture or
/// samples already existed). Failures are the caller's to log; this
/// never panics.
pub async fn persist_samples(
    pool: &MySqlPool,
    farm_id: Option<i64>,
    lat: f64,
    lon: f64,
    current: &CurrentWeather,
) -> Result<u64, sqlx::Error> {
    let pairs = layer_pairs(current);
    if pairs.is_empty() {
        return Ok(0);
    }

    let lat_r = round_coord(lat);
    let lon_r = round_coord(lon);
    // Django stores aware datetimes as UTC naive in MySQL.
    let observed_at = current.observed_at.with_timezone(&Utc).naive_utc();
    let created_at = Utc::now().naive_utc();
    let source = current.source.as_str();

    let mut created = 0u64;
    for sample in pairs {
        // Null-safe farm match: MySQL unique keys do not dedupe NULL
        // farm_id, so an explicit existence check is required.
        let existing: Option<i64> = sqlx::query_scalar(
            "SELECT id FROM weather_soilmoisturetimeseries \
             WHERE farm_id <=> ? AND lat = ? AND lon = ? AND layer = ? \
             AND observed_at = ? LIMIT 1",
        )
        .bind(farm_id)
        .bind(lat_r)
        .bind(lon_r)
        .bind(sample.layer)
        .bind(observed_at)
        .fetch_optional(pool)
        .await?;
        if existing.is_some() {
            continue;
        }

        let result = sqlx::query(
            "INSERT INTO weather_soilmoisturetimeseries \
             (farm_id, lat, lon, layer, observed_at, moisture_frac, source, \
              kind, created_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(farm_id)
        .bind(lat_r)
        .bind(lon_r)
        .bind(sample.layer)
        .bind(observed_at)
        .bind(sample.moisture_frac)
        .bind(source)
        .bind(KIND_MODEL)
        .bind(created_at)
        .execute(pool)
        .await;

        match result {
            Ok(_) => created += 1,
            // Concurrent request inserted the same row first — success.
            Err(sqlx::Error::Database(err)) if err.code().as_deref() == Some(ER_DUP_ENTRY) => {}
            Err(err) => return Err(err),
        }
    }

    if created > 0 {
        tracing::info!(
            count = created,
            farm_id,
            lat = lat_r,
            lon = lon_r,
            "soil_moisture.persisted"
        );
    }
    Ok(created)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{FixedOffset, TimeZone, Utc};

    fn current_with(sm01: Option<f64>, sm927: Option<f64>) -> CurrentWeather {
        CurrentWeather {
            observed_at: Utc
                .with_ymd_and_hms(2026, 12, 10, 12, 0, 0)
                .unwrap()
                .fixed_offset(),
            temperature_c: Some(20.0),
            wind_speed_mps: Some(3.0),
            soil_moisture_0_1cm: sm01,
            soil_moisture_9_27cm: sm927,
            source: crate::types::ProviderName::OpenMeteo,
        }
    }

    #[test]
    fn round_coord_matches_four_decimals() {
        assert_eq!(round_coord(1.23456), 1.2346);
        assert_eq!(round_coord(-0.92129), -0.9213);
        assert_eq!(round_coord(36.78), 36.78);
    }

    #[test]
    fn layer_pairs_skips_missing_values() {
        let pairs = layer_pairs(&current_with(Some(0.42), None));
        assert_eq!(pairs.len(), 1);
        assert_eq!(pairs[0].layer, "0_1cm");
        assert_eq!(pairs[0].moisture_frac, 0.42);

        let pairs = layer_pairs(&current_with(None, Some(0.31)));
        assert_eq!(pairs.len(), 1);
        assert_eq!(pairs[0].layer, "9_27cm");

        let pairs = layer_pairs(&current_with(None, None));
        assert!(pairs.is_empty());
    }

    #[test]
    fn layer_pairs_includes_both_layers() {
        let pairs = layer_pairs(&current_with(Some(0.42), Some(0.31)));
        assert_eq!(pairs.len(), 2);
        assert_eq!(pairs[0].layer, "0_1cm");
        assert_eq!(pairs[1].layer, "9_27cm");
    }

    #[test]
    fn observed_at_is_stored_as_utc_naive() {
        // +03:00 offset must be converted, not reinterpreted.
        let offset = FixedOffset::east_opt(3 * 3600).unwrap();
        let observed_at = offset.with_ymd_and_hms(2026, 12, 10, 15, 30, 0).unwrap();
        let current = CurrentWeather {
            observed_at,
            temperature_c: None,
            wind_speed_mps: None,
            soil_moisture_0_1cm: Some(0.4),
            soil_moisture_9_27cm: None,
            source: crate::types::ProviderName::OpenMeteo,
        };
        let utc_naive = current.observed_at.with_timezone(&Utc).naive_utc();
        assert_eq!(
            utc_naive,
            Utc.with_ymd_and_hms(2026, 12, 10, 12, 30, 0)
                .unwrap()
                .naive_utc()
        );
    }
}
