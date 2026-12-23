//! Windowed GeoTIFF/COG reader.
//!
//! Opens local paths and remote `http(s)://` URLs. Remote objects are
//! read with HTTP Range requests (only header/IFD chunks and tiles that
//! intersect the requested bbox are fetched) via `geotiff-reader`'s
//! `cog-async` backend. Local files use the same decoder core.

use ndarray::Array2;

/// Geographic window (WGS84 degrees) to extract from a COG.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LonLatBBox {
    pub west: f64,
    pub south: f64,
    pub east: f64,
    pub north: f64,
}

/// Decoded single-band window, row-major `(height, width)`.
#[derive(Debug, Clone)]
pub struct CogWindow {
    pub data: Array2<f32>,
    pub width: usize,
    pub height: usize,
}

/// Hard cap on one edge of a bbox window so a continental bbox cannot
/// OOM the service. Farm-scale windows are far below this.
const MAX_WINDOW_EDGE: usize = 4096;

/// Copy a geotiff-reader `ArrayD<f32>` (ndarray 0.17) into our
/// `Array2<f32>` (ndarray 0.15) without naming the foreign type.
macro_rules! copy_window {
    ($arr:expr) => {{
        let arr = $arr;
        let shape: Vec<usize> = arr.shape().to_vec();
        let dims = match shape.len() {
            2 => Some((shape[0], shape[1])),
            3 if shape[2] == 1 => Some((shape[0], shape[1])),
            _ => None,
        };
        match dims {
            None => Err(format!("unexpected COG band shape {shape:?}")),
            Some((h, w)) if h == 0 || w == 0 => Err(format!("empty COG band shape {shape:?}")),
            Some((h, w)) => {
                let mut out = Array2::<f32>::zeros((h, w));
                for (i, v) in arr.iter().enumerate() {
                    out[[i / w, i % w]] = *v;
                }
                Ok(CogWindow {
                    data: out,
                    width: w,
                    height: h,
                })
            }
        }
    }};
}

#[derive(Default)]
pub struct CogReader {}

impl CogReader {
    pub fn new() -> Self {
        Self::default()
    }

    /// Read band 0 over `bbox` from a local path, `file://` URL, or
    /// `http(s)://` COG.
    ///
    /// Remote hrefs use asynchronous HTTP Range requests. Local hrefs
    /// run the same TIFF decoder on a blocking thread.
    pub async fn read_bbox(&self, href: &str, bbox: LonLatBBox) -> Result<CogWindow, String> {
        if href.starts_with("http://") || href.starts_with("https://") {
            read_remote_bbox(href, bbox).await
        } else {
            let path = href.strip_prefix("file://").unwrap_or(href).to_string();
            let path_for_err = path.clone();
            tokio::task::spawn_blocking(move || read_local_bbox(&path, bbox))
                .await
                .map_err(|err| format!("cog read task failed for {path_for_err}: {err}"))?
        }
    }
}

async fn read_remote_bbox(href: &str, bbox: LonLatBBox) -> Result<CogWindow, String> {
    let file = geotiff_reader::cog_async::AsyncHttpGeoTiffFile::open(href)
        .await
        .map_err(|err| format!("open remote COG {href}: {err}"))?;
    let (row_off, col_off, rows, cols) = bbox_to_window(file.inner(), bbox)?;

    // Prefer float layouts (typical RTC), then integer. mapv keeps the
    // geotiff ndarray 0.17 type until the conversion macro below.
    let arr = match file
        .read_band_window::<f32>(0, row_off, col_off, rows, cols)
        .await
    {
        Ok(arr) => arr,
        Err(first) => match file
            .read_band_window::<f64>(0, row_off, col_off, rows, cols)
            .await
        {
            Ok(arr) => arr.mapv(|v| v as f32),
            Err(_) => match file
                .read_band_window::<u16>(0, row_off, col_off, rows, cols)
                .await
            {
                Ok(arr) => arr.mapv(|v| v as f32),
                Err(_) => match file
                    .read_band_window::<u8>(0, row_off, col_off, rows, cols)
                    .await
                {
                    Ok(arr) => arr.mapv(|v| v as f32),
                    Err(err) => {
                        return Err(format!("read remote COG window {href}: {first} / {err}"));
                    }
                },
            },
        },
    };
    copy_window!(&arr)
}

fn read_local_bbox(path: &str, bbox: LonLatBBox) -> Result<CogWindow, String> {
    let file =
        geotiff_reader::GeoTiffFile::open(path).map_err(|err| format!("open COG {path}: {err}"))?;
    let (row_off, col_off, rows, cols) = bbox_to_window(&file, bbox)?;

    let arr = file
        .read_band_window::<f32>(0, row_off, col_off, rows, cols)
        .or_else(|first| {
            file.read_band_window::<f64>(0, row_off, col_off, rows, cols)
                .map(|a| a.mapv(|v| v as f32))
                .map_err(|err| format!("{first}; f64 fallback: {err}"))
        })
        .or_else(|prev| {
            file.read_band_window::<u16>(0, row_off, col_off, rows, cols)
                .map(|a| a.mapv(|v| v as f32))
                .map_err(|err| format!("{prev}; u16 fallback: {err}"))
        })
        .or_else(|prev| {
            file.read_band_window::<u8>(0, row_off, col_off, rows, cols)
                .map(|a| a.mapv(|v| v as f32))
                .map_err(|err| format!("{prev}; u8 fallback: {err}"))
        })
        .map_err(|err| format!("read COG window {path}: {err}"))?;
    copy_window!(&arr)
}

/// Map a lon/lat bbox onto a clipped pixel window via the GeoTIFF
/// affine transform.
fn bbox_to_window(
    file: &geotiff_reader::GeoTiffFile,
    bbox: LonLatBBox,
) -> Result<(usize, usize, usize, usize), String> {
    if file.transform().is_none() {
        return Err("COG has no geotransform; cannot map bbox to pixels".into());
    }
    if !(bbox.west.is_finite()
        && bbox.south.is_finite()
        && bbox.east.is_finite()
        && bbox.north.is_finite())
    {
        return Err("bbox coordinates must be finite".into());
    }
    if bbox.west > bbox.east || bbox.south > bbox.north {
        return Err("bbox must satisfy west <= east and south <= north".into());
    }

    // Corners in pixel space; min/max handles north-up and flipped axes.
    let corners = [
        file.geo_to_pixel(bbox.west, bbox.north),
        file.geo_to_pixel(bbox.east, bbox.north),
        file.geo_to_pixel(bbox.west, bbox.south),
        file.geo_to_pixel(bbox.east, bbox.south),
    ];
    let mut cols_f = Vec::with_capacity(4);
    let mut rows_f = Vec::with_capacity(4);
    for corner in corners {
        let (col, row) =
            corner.ok_or_else(|| "COG geotransform could not project bbox corners".to_string())?;
        cols_f.push(col);
        rows_f.push(row);
    }

    let img_w = file.width() as f64;
    let img_h = file.height() as f64;
    let col_min_raw = cols_f.iter().fold(f64::INFINITY, |a, &b| a.min(b)).floor();
    let col_max_raw = cols_f
        .iter()
        .fold(f64::NEG_INFINITY, |a, &b| a.max(b))
        .ceil();
    let row_min_raw = rows_f.iter().fold(f64::INFINITY, |a, &b| a.min(b)).floor();
    let row_max_raw = rows_f
        .iter()
        .fold(f64::NEG_INFINITY, |a, &b| a.max(b))
        .ceil();

    // No overlap with the raster extent (before clamping).
    if col_max_raw <= 0.0 || col_min_raw >= img_w || row_max_raw <= 0.0 || row_min_raw >= img_h {
        return Err("bbox does not intersect COG extent".into());
    }

    let col_min = col_min_raw.clamp(0.0, img_w);
    let col_max = col_max_raw.clamp(0.0, img_w);
    let row_min = row_min_raw.clamp(0.0, img_h);
    let row_max = row_max_raw.clamp(0.0, img_h);

    let mut col_off = col_min as usize;
    let mut row_off = row_min as usize;
    let mut cols = (col_max as usize).saturating_sub(col_off);
    let mut rows = (row_max as usize).saturating_sub(row_off);

    // Degenerate bbox (point / zero-area) → single pixel.
    if cols == 0 {
        col_off = col_off.saturating_sub(1);
        cols = 1;
    }
    if rows == 0 {
        row_off = row_off.saturating_sub(1);
        rows = 1;
    }

    if rows > MAX_WINDOW_EDGE || cols > MAX_WINDOW_EDGE {
        return Err(format!(
            "bbox window {rows}x{cols} exceeds max edge {MAX_WINDOW_EDGE}"
        ));
    }

    Ok((row_off, col_off, rows, cols))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Write a 64×64 float32 GeoTIFF covering lon [36, 36.64], lat [-0.64, 0].
    /// Pixel (0,0) is at (west=36, north=0); each step is 0.01°.
    fn write_fixture(path: &str) {
        let n = 64usize;
        let mut vals = vec![0.0f32; n * n];
        for r in 0..n {
            for c in 0..n {
                // Unique value per pixel: row * 1000 + col
                vals[r * n + c] = (r * 1000 + c) as f32;
            }
        }
        let data = ndarray17::Array2::from_shape_vec((n, n), vals).expect("fixture shape");
        geotiff_writer::GeoTiffBuilder::new(n as u32, n as u32)
            .epsg(4326)
            .pixel_scale(0.01, 0.01)
            .origin(36.0, 0.0)
            .write_2d(path, data.view())
            .expect("write fixture GeoTIFF");
    }

    fn fixture_path(name: &str) -> String {
        let dir = std::env::temp_dir().join("fip-cog-reader-tests");
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir.join(name).to_string_lossy().into_owned()
    }

    #[tokio::test]
    async fn reads_local_cog_window_for_bbox() {
        let path = fixture_path("fixture.tif");
        write_fixture(&path);

        let reader = CogReader::new();
        // Small bbox in the upper-left quadrant of the fixture:
        // lon 36.10–36.20, lat -0.10–0  → cols 10–20, rows 0–10.
        let bbox = LonLatBBox {
            west: 36.10,
            south: -0.10,
            east: 36.20,
            north: 0.0,
        };
        let win = reader
            .read_bbox(&path, bbox)
            .await
            .expect("read local COG window");

        assert!(win.width >= 10 && win.width <= 12, "width={}", win.width);
        assert!(
            win.height >= 10 && win.height <= 12,
            "height={}",
            win.height
        );
        // Pixel (row=0, col=10) has value 0*1000+10 = 10 — top-left of window
        // should be near col 10, row 0.
        let top_left = win.data[[0, 0]];
        assert!(
            (10.0..=12.0).contains(&top_left),
            "top-left value {top_left} should be near col 10"
        );
        // All finite, non-empty.
        assert!(win.data.iter().all(|v| v.is_finite()));
    }

    #[tokio::test]
    async fn file_url_scheme_works() {
        let path = fixture_path("fixture_url.tif");
        write_fixture(&path);
        let href = format!("file://{path}");
        let reader = CogReader::new();
        let bbox = LonLatBBox {
            west: 36.0,
            south: -0.64,
            east: 36.64,
            north: 0.0,
        };
        let win = reader.read_bbox(&href, bbox).await.expect("file:// read");
        assert_eq!(win.width, 64);
        assert_eq!(win.height, 64);
    }

    #[tokio::test]
    async fn missing_file_returns_error() {
        let reader = CogReader::new();
        let bbox = LonLatBBox {
            west: 0.0,
            south: 0.0,
            east: 1.0,
            north: 1.0,
        };
        let err = reader
            .read_bbox("/nonexistent/path/to/cog.tif", bbox)
            .await
            .expect_err("missing file must error");
        assert!(err.contains("open COG"), "unexpected error: {err}");
    }

    #[tokio::test]
    async fn bbox_outside_image_returns_error() {
        let path = fixture_path("fixture_outside.tif");
        write_fixture(&path);
        let reader = CogReader::new();
        // Entirely east of the fixture (fixture ends at lon 36.64).
        let bbox = LonLatBBox {
            west: 40.0,
            south: -1.0,
            east: 41.0,
            north: 0.0,
        };
        let err = reader
            .read_bbox(&path, bbox)
            .await
            .expect_err("outside bbox must error");
        assert!(
            err.contains("does not intersect"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn rejects_inverted_bbox() {
        let path = fixture_path("fixture_inverted.tif");
        write_fixture(&path);
        let file = geotiff_reader::GeoTiffFile::open(&path).expect("open");
        let bbox = LonLatBBox {
            west: 37.0,
            south: -1.0,
            east: 36.0,
            north: 0.0,
        };
        let err = bbox_to_window(&file, bbox).expect_err("inverted bbox");
        assert!(err.contains("west <= east"), "unexpected: {err}");
    }

    #[test]
    fn rejects_non_finite_bbox() {
        let path = fixture_path("fixture_nan.tif");
        write_fixture(&path);
        let file = geotiff_reader::GeoTiffFile::open(&path).expect("open");
        let bbox = LonLatBBox {
            west: f64::NAN,
            south: -1.0,
            east: 37.0,
            north: 0.0,
        };
        let err = bbox_to_window(&file, bbox).expect_err("NaN bbox");
        assert!(err.contains("finite"), "unexpected: {err}");
    }
}
