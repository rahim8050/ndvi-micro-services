use axum::{body::Body, extract::MatchedPath, http::Request, middleware::Next, response::Response};
use once_cell::sync::Lazy;
use prometheus::{Encoder, Histogram, HistogramOpts, IntCounterVec, Opts, TextEncoder};

pub const METRICS_CONTENT_TYPE: &str = "text/plain; version=0.0.4";

static HTTP_REQUESTS: Lazy<IntCounterVec> = Lazy::new(|| {
    let opts = Opts::new("http_requests_total", "Total HTTP requests");
    let counter = IntCounterVec::new(opts, &["method", "path", "status"])
        .expect("http_requests_total metric can be created");
    prometheus::default_registry()
        .register(Box::new(counter.clone()))
        .expect("http_requests_total can be registered");
    counter
});

static SPECTRAL_PROCESSING_SECONDS: Lazy<Histogram> = Lazy::new(|| {
    let opts = HistogramOpts::new(
        "ndvi_spectral_compute_seconds",
        "Rust spectral index computation time (seconds)",
    )
    .buckets(vec![
        0.001, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0,
    ]);
    let histogram =
        Histogram::with_opts(opts).expect("ndvi_spectral_compute_seconds metric can be created");
    prometheus::default_registry()
        .register(Box::new(histogram.clone()))
        .expect("ndvi_spectral_compute_seconds can be registered");
    histogram
});

static SAR_PROCESSING_SECONDS: Lazy<Histogram> = Lazy::new(|| {
    let opts = HistogramOpts::new(
        "ndvi_sar_compute_seconds",
        "Rust SAR index computation time (seconds)",
    )
    .buckets(vec![
        0.001, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0,
    ]);
    let histogram =
        Histogram::with_opts(opts).expect("ndvi_sar_compute_seconds metric can be created");
    prometheus::default_registry()
        .register(Box::new(histogram.clone()))
        .expect("ndvi_sar_compute_seconds can be registered");
    histogram
});

static LST_PROCESSING_SECONDS: Lazy<Histogram> = Lazy::new(|| {
    let opts = HistogramOpts::new(
        "ndvi_lst_compute_seconds",
        "Rust LST zonal stats computation time (seconds)",
    )
    .buckets(vec![
        0.001, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0,
    ]);
    let histogram =
        Histogram::with_opts(opts).expect("ndvi_lst_compute_seconds metric can be created");
    prometheus::default_registry()
        .register(Box::new(histogram.clone()))
        .expect("ndvi_lst_compute_seconds can be registered");
    histogram
});

static SIF_PROCESSING_SECONDS: Lazy<Histogram> = Lazy::new(|| {
    let opts = HistogramOpts::new(
        "ndvi_sif_compute_seconds",
        "Rust SIF zonal stats computation time (seconds)",
    )
    .buckets(vec![
        0.001, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0,
    ]);
    let histogram =
        Histogram::with_opts(opts).expect("ndvi_sif_compute_seconds metric can be created");
    prometheus::default_registry()
        .register(Box::new(histogram.clone()))
        .expect("ndvi_sif_compute_seconds can be registered");
    histogram
});

static PREPROCESS_SECONDS: Lazy<Histogram> = Lazy::new(|| {
    let opts = HistogramOpts::new(
        "ndvi_preprocess_seconds",
        "Rust preprocess (S1 SAR) computation time (seconds)",
    )
    .buckets(vec![
        0.001, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0,
    ]);
    let histogram =
        Histogram::with_opts(opts).expect("ndvi_preprocess_seconds metric can be created");
    prometheus::default_registry()
        .register(Box::new(histogram.clone()))
        .expect("ndvi_preprocess_seconds can be registered");
    histogram
});

pub fn observe_spectral(seconds: f64) {
    SPECTRAL_PROCESSING_SECONDS.observe(seconds);
}

pub fn observe_lst(seconds: f64) {
    LST_PROCESSING_SECONDS.observe(seconds);
}

pub fn observe_sif(seconds: f64) {
    SIF_PROCESSING_SECONDS.observe(seconds);
}

pub fn observe_sar(seconds: f64) {
    SAR_PROCESSING_SECONDS.observe(seconds);
}

pub fn observe_preprocess(seconds: f64) {
    PREPROCESS_SECONDS.observe(seconds);
}

pub async fn metrics_middleware(req: Request<Body>, next: Next) -> Response {
    let method = req.method().as_str().to_owned();
    let path = req
        .extensions()
        .get::<MatchedPath>()
        .map(|matched| matched.as_str().to_owned())
        .unwrap_or_else(|| req.uri().path().to_owned());
    let started = std::time::Instant::now();
    let response = next.run(req).await;
    let status = response.status().as_u16();
    let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;

    HTTP_REQUESTS
        .with_label_values(&[method.as_str(), path.as_str(), status.to_string().as_str()])
        .inc();

    tracing::info!(
        method = %method,
        path = %path,
        status,
        elapsed_ms = format!("{elapsed_ms:.2}"),
        "request"
    );

    response
}

pub fn render_metrics() -> Result<String, prometheus::Error> {
    let encoder = TextEncoder::new();
    let metric_families = prometheus::gather();
    let mut buffer = Vec::new();
    encoder.encode(&metric_families, &mut buffer)?;
    Ok(String::from_utf8(buffer).unwrap_or_default())
}
