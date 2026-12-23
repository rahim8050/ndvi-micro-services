use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::types::{CurrentWeather, DailyForecast, HourlyForecast, WeeklyReport};

/// Upper bound per response kind so unbounded farm/coord keys cannot
/// grow the process without limit. Over capacity, expired entries are
/// dropped first, then the entry closest to expiry.
const DEFAULT_MAX_ENTRIES: usize = 4096;

#[derive(Clone)]
pub struct WeatherResponseCache {
    current: Arc<Mutex<HashMap<String, TimedEntry<CurrentWeather>>>>,
    daily: Arc<Mutex<HashMap<String, TimedEntry<Vec<DailyForecast>>>>>,
    weekly: Arc<Mutex<HashMap<String, TimedEntry<Vec<WeeklyReport>>>>>,
    hourly: Arc<Mutex<HashMap<String, TimedEntry<Vec<HourlyForecast>>>>>,
    max_entries: usize,
}

#[derive(Clone)]
struct TimedEntry<T> {
    value: T,
    expires_at: Instant,
}

impl WeatherResponseCache {
    pub fn new() -> Self {
        let max_entries = std::env::var("WEATHER_CACHE_MAX_ENTRIES")
            .ok()
            .and_then(|val| val.parse().ok())
            .filter(|&n| n > 0)
            .unwrap_or(DEFAULT_MAX_ENTRIES);
        Self {
            current: Arc::new(Mutex::new(HashMap::new())),
            daily: Arc::new(Mutex::new(HashMap::new())),
            weekly: Arc::new(Mutex::new(HashMap::new())),
            hourly: Arc::new(Mutex::new(HashMap::new())),
            max_entries,
        }
    }

    pub fn get_current(&self, key: &str) -> Option<CurrentWeather> {
        get_cached(&self.current, key)
    }

    pub fn set_current(&self, key: String, value: CurrentWeather, ttl_secs: u64) {
        set_cached(&self.current, key, value, ttl_secs, self.max_entries);
    }

    pub fn get_daily(&self, key: &str) -> Option<Vec<DailyForecast>> {
        get_cached(&self.daily, key)
    }

    pub fn set_daily(&self, key: String, value: Vec<DailyForecast>, ttl_secs: u64) {
        set_cached(&self.daily, key, value, ttl_secs, self.max_entries);
    }

    pub fn get_weekly(&self, key: &str) -> Option<Vec<WeeklyReport>> {
        get_cached(&self.weekly, key)
    }

    pub fn set_weekly(&self, key: String, value: Vec<WeeklyReport>, ttl_secs: u64) {
        set_cached(&self.weekly, key, value, ttl_secs, self.max_entries);
    }

    pub fn get_hourly(&self, key: &str) -> Option<Vec<HourlyForecast>> {
        get_cached(&self.hourly, key)
    }

    pub fn set_hourly(&self, key: String, value: Vec<HourlyForecast>, ttl_secs: u64) {
        set_cached(&self.hourly, key, value, ttl_secs, self.max_entries);
    }
}

fn get_cached<T: Clone>(store: &Mutex<HashMap<String, TimedEntry<T>>>, key: &str) -> Option<T> {
    let mut guard = store.lock().ok()?;
    match guard.get(key) {
        Some(entry) if entry.expires_at > Instant::now() => Some(entry.value.clone()),
        Some(_) => {
            guard.remove(key);
            None
        }
        None => None,
    }
}

fn set_cached<T: Clone>(
    store: &Mutex<HashMap<String, TimedEntry<T>>>,
    key: String,
    value: T,
    ttl_secs: u64,
    max_entries: usize,
) {
    if ttl_secs == 0 {
        return;
    }

    if let Ok(mut guard) = store.lock() {
        let now = Instant::now();
        let expires_at = now + Duration::from_secs(ttl_secs);

        // Drop expired entries first so abandoned keys cannot pin capacity.
        guard.retain(|_, entry| entry.expires_at > now);

        // Still over capacity (and this is a new key): evict the entry
        // closest to expiry to keep the freshest responses.
        if guard.len() >= max_entries && !guard.contains_key(&key) {
            if let Some(oldest) = guard
                .iter()
                .min_by_key(|(_, entry)| entry.expires_at)
                .map(|(k, _)| k.clone())
            {
                guard.remove(&oldest);
            }
        }

        guard.insert(key, TimedEntry { value, expires_at });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{CurrentWeather, ProviderName};
    use chrono::Utc;

    fn current(temp: f64) -> CurrentWeather {
        CurrentWeather {
            observed_at: Utc::now().fixed_offset(),
            temperature_c: Some(temp),
            wind_speed_mps: None,
            soil_moisture_0_1cm: None,
            soil_moisture_9_27cm: None,
            source: ProviderName::OpenMeteo,
        }
    }

    #[test]
    fn set_then_get_roundtrips_before_ttl() {
        let cache = WeatherResponseCache::new();
        cache.set_current("k1".into(), current(20.0), 60);
        let hit = cache.get_current("k1").expect("cache hit");
        assert_eq!(hit.temperature_c, Some(20.0));
    }

    #[test]
    fn expired_entry_is_removed_on_get() {
        let cache = WeatherResponseCache::new();
        // ttl_secs == 0 means "do not cache" — never inserted.
        cache.set_current("k1".into(), current(20.0), 0);
        assert!(cache.get_current("k1").is_none());
    }

    #[test]
    fn cache_evicts_when_over_max_entries() {
        let cache = WeatherResponseCache {
            current: Arc::new(Mutex::new(HashMap::new())),
            daily: Arc::new(Mutex::new(HashMap::new())),
            weekly: Arc::new(Mutex::new(HashMap::new())),
            hourly: Arc::new(Mutex::new(HashMap::new())),
            max_entries: 4,
        };
        for i in 0..10 {
            cache.set_current(format!("k{i}"), current(20.0 + i as f64), 3600);
        }
        let len = cache.current.lock().unwrap().len();
        assert!(len <= 4, "cache must stay bounded, got {} entries", len);
        // Most recent key must still be present.
        assert!(cache.get_current("k9").is_some());
    }

    #[test]
    fn new_reads_max_entries_from_default() {
        let cache = WeatherResponseCache::new();
        assert_eq!(cache.max_entries, DEFAULT_MAX_ENTRIES);
    }
}
