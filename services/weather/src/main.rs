use std::{env, net::SocketAddr, sync::Arc};

use axum::{middleware, Router};
use dotenvy::dotenv;
use ndvi_common::auth::{ApiKeyConfig, AuthState, MySqlApiKeyValidator};
use ndvi_common::throttle::ThrottleLayer;
use tokio::net::TcpListener;
use tower::ServiceBuilder;
use tracing_subscriber::{fmt, EnvFilter};

mod cache;
mod config;
mod db;
mod metrics;
mod providers;
mod routes;
mod services;
mod soil_moisture;
mod state;
mod types;

#[tokio::main]
async fn main() {
    dotenv().ok();

    fmt().with_env_filter(EnvFilter::from_default_env()).init();

    let database_url = env::var("MYSQL_DATABASE_URL").expect("MYSQL_DATABASE_URL must be set");
    let pool = db::create_pool(&database_url)
        .await
        .expect("failed to connect to database");

    // Optional second pool for soil-moisture persistence into the Django
    // DB. Unset/unreachable disables persistence without failing startup.
    let django_pool = match env::var("DJANGO_DATABASE_URL") {
        Ok(url) if !url.trim().is_empty() => match db::create_pool(&url).await {
            Ok(django_pool) => Some(django_pool),
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "django db connect failed; soil moisture persistence disabled"
                );
                None
            }
        },
        _ => {
            tracing::info!("DJANGO_DATABASE_URL not set; soil moisture persistence disabled");
            None
        }
    };

    let weather_config = config::WeatherConfig::from_env().expect("invalid weather configuration");
    let providers = providers::Providers::from_env();

    let auth_disabled = env::var("AUTH_DISABLED")
        .map(|value| value == "1" || value.to_lowercase() == "true")
        .unwrap_or(false);
    let api_key_validator: Option<Arc<dyn ndvi_common::auth::ApiKeyValidator>> = if auth_disabled {
        None
    } else {
        let config = ApiKeyConfig::from_env().expect("DJANGO_API_KEY_PEPPER must be set");
        Some(Arc::new(MySqlApiKeyValidator {
            pool: pool.clone(),
            config,
        }) as Arc<dyn ndvi_common::auth::ApiKeyValidator>)
    };
    let auth_state = AuthState::from_env(api_key_validator).expect("failed to configure auth");
    let throttle_layer = ThrottleLayer::from_env();

    let state = state::AppState {
        pool,
        django_pool,
        config: weather_config,
        providers,
        cache: cache::WeatherResponseCache::new(),
    };
    // Auth must be the outer layer so the throttle layer can see AuthContext
    // (otherwise everything falls into the anon/IP bucket).
    let app: Router = routes::router(state).layer(
        ServiceBuilder::new()
            .layer(middleware::from_fn_with_state(
                auth_state,
                ndvi_common::auth::auth_middleware,
            ))
            .layer(throttle_layer),
    );

    let port: u16 = env::var("PORT")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(8090);
    let addr = SocketAddr::from(([0, 0, 0, 0], port));
    tracing::info!(%addr, "starting weather service");

    let listener = TcpListener::bind(addr)
        .await
        .expect("failed to bind address");
    axum::serve(listener, app).await.expect("server failed");
}
