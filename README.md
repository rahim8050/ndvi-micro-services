# NDVI Service (Rust microservices)

This repository hosts Rust microservices that back NDVI and weather endpoints. Django remains the public gateway; these services are internal backends with separate databases.

## What’s here

- **NDVI service** (default container/binary)
  - Postgres-backed ingestion API
  - Port `8081` by default
- **Weather service**
  - Weather APIs backed by Open-Meteo and NASA POWER
  - Port `8090` by default
- **Shared crate** for response envelope, auth, and throttling

## Repository layout

```
crates/common/        # shared envelope, auth, throttling
services/ndvi/        # NDVI service implementation
services/weather/     # Weather service implementation
src/main.rs           # root binary delegates to services/ndvi
db/init.sql           # NDVI schema
scripts/              # canary and smoke tooling
docs/                 # phase docs and contracts
config/               # API config
monitoring/           # Prometheus rules/SLO + Promtail config
reports/              # operational reports
run_ndvi.sh           # run NDVI release binary (sources .env)
run_weather.sh        # run Weather release binary (sources .env)
Dockerfile.weather    # weather service image
```

## API contract (current)

All endpoints return a consistent envelope:

```json
{
  "status": 0,
  "message": "OK",
  "data": {},
  "errors": null
}
```

### NDVI and SAR

- `POST /api/v1/ndvi` – ingest NDVI sample (201 Created)
- `POST /api/v1/preprocess` – calculate RVI and S1_SMI from Sentinel-1 SAR COGs: opens VV/VH hrefs (local path or `http(s)://`), maps the request `bbox` to a pixel window via the GeoTIFF geotransform, and reads only intersecting tiles (HTTP Range on remote COGs). Window edge is capped at 4096 px. Returns 400 when the COG cannot be opened, has no geotransform, the bbox misses the raster, or VV/VH shapes differ. Incidence angle falls back to the VV/VH-ratio estimate when the payload angle is the default 40°.
- `POST /api/v1/compute` – calculate an index from raw pixel arrays (used by Django `RustSarEngine` as the primary integration path): `RVI` / `S1_SMI` from VV/VH, `L_RVI` from HH+HV, `NISAR_FLOOD` scored from **HH only** — both `hh` and `hv` are still required in the payload (`vv`/`vh` empty for L-band): HV feeds only the incidence-angle estimate (HH/HV dB ratio when no STAC angle asset) and the nodata valid-mask, never the flood score
- `POST /api/v1/spectral` – optical/spectral index stats from named band arrays (e.g. `B04`, `B08`); supports cloud mask, nodata, and farm-polygon mask (used by Django `RustSpectralEngine`)
- `POST /api/v1/stats` – sample-level statistics (mode, counts) over a flat numeric series
- `POST /api/v1/lst` – LST zonal statistics (mean/min/max) over a temperature grid Django already downloaded and extracted (used by Django `rust_lst.py`)
- `POST /api/v1/sif` – SIF zonal statistics (mean/min/max) over a fluorescence grid Django already downloaded, `qa_value`-gated, and extracted (used by Django `rust_sif.py`)
- `GET /api/v1/` – API discovery
- `GET /healthz` – liveness
- `GET /metrics` – Prometheus metrics

**`POST /api/v1/compute` request:**

```json
{
  "vv": [0.1, 0.2, ...],
  "vh": [0.01, 0.02, ...],
  "width": 100,
  "height": 100,
  "inc_angle_deg": 40.0,
  "index_type": "RVI"
}
```

Response contains mean/min/max/sample_count/valid_pixel_fraction. SAR indices (`RVI`, `S1_SMI`, `L_RVI`, `NISAR_FLOOD`) run the shared preprocessing chain first — nodata mask (≤ 1e-10 → NaN) → 3×3 Refined-Lee speckle filter → incidence-angle resolution (the provided `inc_angle_deg` when set, otherwise estimated from the VV/VH or HH/HV ratio) → `cos θ_local / cos 40°` RTC normalization — then the index formula (dB conversion for `S1_SMI`, flood-threshold scoring on RTC-normalized HH for `NISAR_FLOOD`, ratios otherwise). `NISAR_FLOOD` enforces Lee + RTC even where open water is specular to the radar; the RTC scale is a bounded positive factor (≈0.91–1.14), so specular-dark water stays below the −20 dB water floor.

### Weather

- `GET /api/v1/weather/current/` – current conditions
- `GET /api/v1/weather/daily/` – daily forecasts
- `GET /api/v1/weather/hourly/` – hourly forecasts (Open-Meteo only; NASA POWER has no hourly data and returns empty)
- `GET /api/v1/weather/weekly/` – weekly aggregates
- `GET /healthz` – liveness
- `GET /metrics` – Prometheus metrics

## Auth + throttling

Auth is required for all endpoints (JWT or API key):

- `Authorization: Bearer <token>`
- `X-API-Key: <key>`

Environment variables:

Auth:

- `JWT_SIGNING_KEY` (required when auth enabled)
- `DJANGO_API_KEY_PEPPER` (required for API key validation)
- `JWT_ISSUER`, `JWT_AUDIENCE` (optional)
- `SERVICE_JWT_ISSUER`, `SERVICE_JWT_AUDIENCE` (optional, service-to-service JWTs)
- `AUTH_DISABLED=true` (local/dev or smoke tests only)
- `AUTH_BYPASS_PATHS=/healthz,/metrics` (optional allowlist)

Throttling:

- `THROTTLE_ENABLED`, `THROTTLE_ANON_RATE`, `THROTTLE_USER_RATE`
- `THROTTLE_SERVICE_RATE`, `API_KEY_THROTTLE_RATE`

Service:

- `PORT` (default `8081` NDVI / `8090` Weather)
- `DATABASE_URL` (NDVI Postgres), `MYSQL_DATABASE_URL` (Weather / API key validation)
- `PREPROCESS_CONCURRENCY_LIMIT` (max concurrent `/api/v1/preprocess` requests)

Weather providers:

- `WEATHER_PROVIDER_DEFAULT` (`open_meteo` or `nasa_power`)
- `OPEN_METEO_BASE_URL`, `OPEN_METEO_TIMEOUT_S`, `OPEN_METEO_MAX_RETRIES`, `OPEN_METEO_BACKOFF_S`
- `NASA_POWER_BASE_URL`, `NASA_POWER_TIMEOUT_S`, `NASA_POWER_DAILY_LAG_DAYS`
- `WEATHER_NASA_POWER_COMMUNITY` (fallback: `NASA_POWER_COMMUNITY`)
- `WEATHER_MAX_RANGE_DAYS`, `WEATHER_DEFAULT_TZ`
- `WEATHER_CACHE_TTL_CURRENT_S`, `WEATHER_CACHE_TTL_DAILY_S`, `WEATHER_CACHE_TTL_HOURLY_S`, `WEATHER_CACHE_TTL_WEEKLY_S`

## Local development

### NDVI service (Docker)

```sh
docker compose up --build
```

Notes:
- `docker-compose.yml` uses `AUTH_DISABLED=true` for local runs.
- Postgres is mapped to host port `5433`.
- The service listens on `8081` in-container; the host port is set by `NDVI_PORT` (see `.env.example`).

### Weather service (local)

```sh
export MYSQL_DATABASE_URL="mysql://user:pass@host:3306/db"
export DJANGO_API_KEY_PEPPER="(set securely)"
export JWT_SIGNING_KEY="(set securely)"
cargo run -p weather-service
```

### Compact pilot (NDVI + Weather + DBs)

```sh
cp .env.example .env
docker compose -f docker-compose.pilot.yml up --build
```

## CI

GitHub Actions:

- `CI`: Rust toolchain pinned to **1.99.1**; runs:

```sh
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test --all
```

- `ndvi-canary-deploy`: builds NDVI + Weather images, deploys a 10% canary, promotes 50% → 100% when healthy, rolls back on failure.

## Phase docs

- Phase 0: `docs/phase0_contract_freeze.md`
- Phase 1: `docs/phase1_multi_service.md`
- Phase 2: `docs/phase2_weather_migration.md`
- Phase 3: `docs/phase3_gateway_cutover.md`
- Overview: `docs/phases_overview.md`

## Contributing

- Read `AGENTS.md` for required behavior and safety rules.
- Do not log or commit secrets.
- Keep response contracts stable unless versioned.
