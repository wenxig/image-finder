mod cache;
mod preview;
mod thumbnail;
use image::{DynamicImage, ImageDecoder, ImageReader, metadata::Orientation};
use serde_json::json;
use std::{
    env,
    error::Error,
    fs,
    io::{self, IsTerminal, Write},
    path::Path,
    process::ExitCode,
};

const SIDE: u32 = 32;

struct Fingerprint {
    pixels: Vec<u8>,
    aspect: f64,
}

impl Fingerprint {
    fn read(path: &Path) -> Result<Self, Box<dyn Error>> {
        let mut decoder = ImageReader::open(path)?
            .with_guessed_format()?
            .into_decoder()?;
        let orientation = decoder.orientation()?;
        let image = DynamicImage::from_decoder(decoder)?;
        let (w, h) = (image.width(), image.height());
        let thumb = match &image {
            DynamicImage::ImageRgb8(rgb) if w >= SIDE && h >= SIDE => {
                thumbnail::reduce::<3>(rgb, w, h)
            }
            DynamicImage::ImageRgba8(rgba) if w >= SIDE && h >= SIDE => {
                thumbnail::reduce::<4>(rgba, w, h)
            }
            _ => Self::general_thumbnail(image),
        };
        Ok(Self::from_thumbnail(thumb, w, h, orientation))
    }

    fn general_thumbnail(mut image: DynamicImage) -> DynamicImage {
        // Composite before averaging so invisible RGB values cannot affect matches.
        if image.color().has_alpha() {
            let mut rgba = image.into_rgba8();
            for pixel in rgba.pixels_mut() {
                let alpha = u32::from(pixel[3]);
                for channel in &mut pixel.0[..3] {
                    *channel =
                        ((u32::from(*channel) * alpha + 255 * (255 - alpha) + 127) / 255) as u8;
                }
                pixel[3] = 255;
            }
            image = DynamicImage::ImageRgba8(rgba);
        }
        image.thumbnail_exact(SIDE, SIDE)
    }

    fn from_thumbnail(mut thumb: DynamicImage, w: u32, h: u32, orientation: Orientation) -> Self {
        thumb.apply_orientation(orientation);
        use image::metadata::Orientation::*;
        let aspect = match orientation {
            Rotate90 | Rotate270 | Rotate90FlipH | Rotate270FlipH => h as f64 / w as f64,
            _ => w as f64 / h as f64,
        };
        Self {
            pixels: thumb.into_rgb8().into_raw(),
            aspect,
        }
    }

    fn similarity(&self, other: &Self, threshold: f64) -> Option<f64> {
        let shape = self.aspect.min(other.aspect) / self.aspect.max(other.aspect);
        if 100.0 * shape < threshold {
            return None;
        }
        let difference: u32 = self
            .pixels
            .iter()
            .zip(&other.pixels)
            .map(|(a, b)| u32::from(a.abs_diff(*b)))
            .sum();
        let score = 100.0 * shape * (1.0 - difference as f64 / (255.0 * self.pixels.len() as f64));
        (score >= threshold).then_some(score)
    }
}

fn show_progress(done: usize, total: usize, interactive: bool) {
    // Keep redirected logs readable on large scans.
    if !interactive && done != total && !done.is_multiple_of(128) {
        return;
    }
    const WIDTH: usize = 20;
    let percent = (done * 100).checked_div(total).unwrap_or(100);
    let filled = percent * WIDTH / 100;
    let bar = format!("{}{}", "#".repeat(filled), "-".repeat(WIDTH - filled));
    let line = format!("查重 [{bar}] {percent:>3}% {done}/{total}");
    if interactive {
        eprint!("\r{line}");
        if done == total {
            eprintln!();
        }
    } else {
        eprintln!("{line}");
    }
}

fn scan(directory: &Path, threshold: f64, fast: bool) -> Result<ExitCode, Box<dyn Error>> {
    let mut paths = Vec::new();
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        if entry.file_type()?.is_file() {
            paths.push(entry.path());
        }
    }
    paths.sort_unstable();
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get().min(4));
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(threads)
        .build()?;
    let (paths, mut failures) = if fast {
        let (paths, failed) = preview::candidates(&paths, &pool, threshold, preview::Band::Top);
        let (paths, skipped) =
            preview::candidates(&paths, &pool, threshold, preview::Band::SecondQuarter);
        (paths, failed + skipped)
    } else {
        (paths, 0)
    };
    let mut db = cache::open("fingerprints-v1.sqlite3")
        .map_err(|err| eprintln!("指纹缓存不可用：{err}"))
        .ok();
    let mut images: Vec<(&Path, Fingerprint)> = Vec::with_capacity(paths.len());
    let mut matches = 0u64;
    let total = paths.len();
    let mut out = io::BufWriter::new(io::stdout().lock());

    let interactive = io::stderr().is_terminal();
    let results_on_terminal = interactive && io::stdout().is_terminal();
    let mut hits = 0;
    let mut done = 0;
    for batch in paths.chunks(64) {
        show_progress(done, total, interactive);
        for (path, loaded) in batch.iter().zip(cache::load_batch(
            db.as_mut(),
            &pool,
            batch,
            Fingerprint::read,
            SIDE,
        )) {
            hits += usize::from(loaded.reused);
            done += 1;
            let fingerprint = match loaded.fingerprint {
                Ok(value) => value,
                Err(err) => {
                    if interactive {
                        eprint!("\r\x1b[2K");
                    }
                    eprintln!("跳过 {}：{err}", path.display());
                    failures += 1;
                    continue;
                }
            };
            for (previous, other) in &images {
                if let Some(score) = fingerprint.similarity(other, threshold) {
                    let pair = json!({
                        "left": previous.display().to_string(), "right": path.display().to_string(),
                        "similarity": (score * 100.0).round() / 100.0,
                    });
                    if results_on_terminal {
                        eprint!("\r\x1b[2K");
                    }
                    writeln!(out, "{pair}")?;
                    if results_on_terminal {
                        out.flush()?;
                    }
                    matches += 1;
                }
            }
            images.push((path, fingerprint));
        }
    }
    out.flush()?;
    eprintln!("复用 {hits} 张图片的指纹");
    show_progress(total, total, interactive);
    eprintln!(
        "已读取 {} 张，找到 {matches} 对，跳过 {failures} 个文件",
        images.len()
    );
    Ok(if failures == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(2)
    })
}

fn main() -> Result<ExitCode, Box<dyn Error>> {
    let mut args = env::args_os().skip(1);
    let directory = args.next().ok_or("missing directory")?;
    let threshold: f64 = args
        .next()
        .ok_or("missing threshold")?
        .to_str()
        .ok_or("invalid threshold")?
        .parse()?;
    if !(0.0..=100.0).contains(&threshold) {
        return Err("threshold outside 0..=100".into());
    }
    let fast = match args.next().as_deref() {
        None => false,
        Some(v) if v == "--fast" => true,
        _ => return Err("unknown option".into()),
    };
    scan(Path::new(&directory), threshold, fast)
}
