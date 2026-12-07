use crate::{Fingerprint, SIDE, cache, show_progress};
use image::{ImageBuffer, RgbImage, metadata::Orientation};
use std::{
    error::Error,
    fs::File,
    io::{self, BufRead, BufReader, IsTerminal},
    path::{Path, PathBuf},
};

// Four samples per axis in each of the final 32 × 8 cells.
const SAMPLES: usize = SIDE as usize * 4;
const BAND_ROWS: usize = SAMPLES / 4;

#[derive(Clone, Copy)]
pub enum Band {
    Top,
    SecondQuarter,
}

impl Band {
    fn start(self) -> usize {
        match self {
            Self::Top => 0,
            Self::SecondQuarter => SAMPLES / 4,
        }
    }
    fn fingerprint_rows(self, full_len: usize) -> std::ops::Range<usize> {
        let len = full_len / 4;
        match self {
            Self::Top => 0..len,
            Self::SecondQuarter => len..2 * len,
        }
    }
}

fn jpeg_band(input: BufReader<File>, pixels: &mut RgbImage, band: Band) -> Option<f64> {
    use mozjpeg::{Decompress, Marker};
    let mut decoder = Decompress::with_markers(&[Marker::APP(1)])
        .from_reader(input)
        .ok()?;
    let (w, h) = decoder.size();
    if w.checked_mul(h)? > 128 * 1024 * 1024
        || decoder.markers().any(|marker| {
            marker
                .data
                .strip_prefix(b"Exif\0\0")
                .and_then(Orientation::from_exif_chunk)
                .is_some_and(|o| o != Orientation::NoTransforms)
        })
    {
        return None;
    }
    decoder.scale(1); // JPEG scaled IDCT, one output sample per 8×8 block.
    decoder.do_fancy_upsampling(false);
    let mut decoder = decoder.rgb().ok()?;
    let mut line = vec![[0u8; 3]; decoder.width()];
    let mut next_y = 0;
    for (y, row) in pixels.rows_mut().enumerate() {
        let target = sample_position(y + band.start(), decoder.height());
        while next_y <= target {
            decoder.read_scanlines_into(&mut line).ok()?;
            next_y += 1;
        }
        for (x, p) in row.enumerate() {
            *p = image::Rgb(line[sample_position(x, decoder.width())]);
        }
    }
    Some(w as f64 / h as f64)
}

fn sample_position(index: usize, dimension: usize) -> usize {
    // u64 also covers large PNG scanlines on 32-bit platforms.
    (((2 * index + 1) as u64 * dimension as u64) / (2 * SAMPLES as u64)) as usize
}

fn png_band(input: BufReader<File>, pixels: &mut RgbImage, band: Band) -> Option<f64> {
    let mut decoder = png::Decoder::new(input);
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().ok()?;
    let info = reader.info();
    let (w, h) = (info.width as usize, info.height as usize);
    if info.interlaced
        || info.animation_control.is_some()
        || w < SAMPLES
        || h < SAMPLES
        || w.checked_mul(h)? > 128 * 1024 * 1024
        || info
            .exif_metadata
            .as_deref()
            .and_then(Orientation::from_exif_chunk)
            .is_some_and(|o| o != Orientation::NoTransforms)
    {
        return None;
    }
    let (color, depth) = reader.output_color_type();
    if depth != png::BitDepth::Eight || color == png::ColorType::Indexed {
        return None;
    }
    let channels = color.samples();
    let mut next_y = 0;
    for y in 0..BAND_ROWS {
        let target = sample_position(y + band.start(), h);
        while next_y < target {
            reader.next_row().ok()??;
            next_y += 1;
        }
        let row = reader.next_row().ok()??;
        next_y += 1;
        for x in 0..SAMPLES {
            let offset = sample_position(x, w) * channels;
            let p = &row.data()[offset..offset + channels];
            let rgb = if channels <= 2 {
                [p[0]; 3]
            } else {
                [p[0], p[1], p[2]]
            };
            let alpha = if channels.is_multiple_of(2) {
                u32::from(p[channels - 1])
            } else {
                255
            };
            pixels.put_pixel(
                x as u32,
                y as u32,
                image::Rgb(
                    rgb.map(|v| ((u32::from(v) * alpha + 255 * (255 - alpha) + 127) / 255) as u8),
                ),
            );
        }
    }
    Some(w as f64 / h as f64)
}

#[cfg(target_os = "macos")]
fn apple_webp(path: &Path, band: Band) -> Option<Fingerprint> {
    use std::{
        ffi::{CString, c_char},
        os::unix::ffi::OsStrExt,
    };
    unsafe extern "C" {
        fn apple_webp_thumbnail(
            path: *const c_char,
            side: usize,
            rgba: *mut u8,
            aspect: *mut f64,
        ) -> bool;
    }
    let path = CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut rgba = [0; (SIDE * SIDE * 4) as usize];
    let mut aspect = 0.;
    // The native function writes a side × side RGBA bitmap synchronously.
    let ok = unsafe {
        apple_webp_thumbnail(path.as_ptr(), SIDE as usize, rgba.as_mut_ptr(), &mut aspect)
    };
    ok.then(|| Fingerprint {
        pixels: rgba[band.fingerprint_rows(rgba.len())]
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|p| [p[0], p[1], p[2]])
            .collect(),
        aspect,
    })
}

fn read(path: &Path, band: Band) -> Result<Fingerprint, Box<dyn Error>> {
    let mut input = BufReader::new(File::open(path)?);
    let header = input.fill_buf()?;
    #[cfg(target_os = "macos")]
    if header.starts_with(b"RIFF")
        && header.get(8..12) == Some(b"WEBP")
        && let Some(f) = apple_webp(path, band)
    {
        return Ok(f);
    }
    let mut samples: RgbImage = ImageBuffer::new(SAMPLES as u32, BAND_ROWS as u32);
    let aspect = match header {
        [137, 80, 78, 71, 13, 10, 26, 10, ..] => png_band(input, &mut samples, band),
        // mozjpeg reports malformed streams by unwinding. Retry with the full decoder.
        [255, 216, 255, ..] => std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            jpeg_band(input, &mut samples, band)
        }))
        .ok()
        .flatten(),
        _ => None,
    };
    if let Some(aspect) = aspect {
        return Ok(Fingerprint {
            pixels: image::imageops::thumbnail(&samples, SIDE, SIDE / 4).into_raw(),
            aspect,
        });
    }
    let mut exact = Fingerprint::read(path)?;
    let range = band.fingerprint_rows(exact.pixels.len());
    exact.pixels.copy_within(range, 0);
    exact.pixels.truncate((SIDE * SIDE / 4 * 3) as usize);
    Ok(exact)
}

// Only retain a bit per candidate file, even when nearly every pair passes.
pub fn candidates(
    paths: &[PathBuf],
    pool: &rayon::ThreadPool,
    threshold: f64,
    band: Band,
) -> (Vec<PathBuf>, usize) {
    let mut db = cache::open(match band {
        Band::Top => "preview-bands-v1.sqlite3",
        Band::SecondQuarter => "preview-middle-v1.sqlite3",
    })
    .map_err(|e| eprintln!("预筛缓存不可用：{e}"))
    .ok();
    let mut keep = vec![false; paths.len()];
    let mut seen = Vec::<(usize, Fingerprint)>::new();
    let mut failures = 0;
    let mut hits = 0;
    let interactive = io::stderr().is_terminal();
    let cutoff = (threshold - 6.).max(0.);
    for (batch, chunk) in paths.chunks(64).enumerate() {
        let start = batch * 64;
        show_progress("查重", start, paths.len(), interactive);
        for (offset, item) in
            cache::load_batch(db.as_mut(), pool, chunk, |p| read(p, band), SIDE / 4)
                .into_iter()
                .enumerate()
        {
            let index = start + offset;
            hits += usize::from(item.reused);
            match item.fingerprint {
                Ok(f) => {
                    for (other, prior) in &seen {
                        if f.similarity(prior, cutoff).is_some() {
                            keep[*other] = true;
                            keep[index] = true;
                        }
                    }
                    seen.push((index, f));
                }
                Err(e) => {
                    failures += 1;
                    eprintln!("跳过 {}：{e}", paths[index].display());
                }
            }
        }
    }
    show_progress("查重", paths.len(), paths.len(), interactive);
    let selected: Vec<_> = paths
        .iter()
        .zip(keep)
        .filter(|(_, keep)| *keep)
        .map(|(p, _)| p.clone())
        .collect();
    let stage = match band {
        Band::Top => "预筛",
        Band::SecondQuarter => "二次筛选",
    };
    eprintln!(
        "{stage}成功 {} 张，复用 {hits} 张预筛指纹，进入下一阶段 {} 张",
        seen.len(),
        selected.len()
    );
    (selected, failures)
}
