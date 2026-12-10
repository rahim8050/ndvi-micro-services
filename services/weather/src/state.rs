use sqlx::MySqlPool;

use crate::cache::WeatherResponseCache;
use crate::config::WeatherConfig;
use crate::providers::Providers;

#[derive(Clone)]
pub struct AppState {
    pub pool: MySqlPool,
    /// Django DB pool for soil-moisture persistence (None when
    /// DJANGO_DATABASE_URL is unset or unreachable at startup).
    pub django_pool: Option<MySqlPool>,
    pub config: WeatherConfig,
    pub providers: Providers,
    pub cache: WeatherResponseCache,
}
