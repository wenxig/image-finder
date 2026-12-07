mod cache;
mod review;
mod similar;
use clap::{Parser, Subcommand};
use review::Pair;
use std::path::PathBuf;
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

    fn score(&self, other: &Self) -> f64 {
        self.score_with_shape(other, self.shape(other))
    }

    fn shape(&self, other: &Self) -> f64 {
        self.aspect.min(other.aspect) / self.aspect.max(other.aspect)
    }

    fn score_with_shape(&self, other: &Self, shape: f64) -> f64 {
        let difference: u32 = self
            .pixels
            .iter()
            .zip(&other.pixels)
            .map(|(a, b)| u32::from(a.abs_diff(*b)))
            .sum();
        100.0 * shape * (1.0 - difference as f64 / (255.0 * self.pixels.len() as f64))
    }

    fn similarity(&self, other: &Self, threshold: f64) -> Option<f64> {
        let shape = self.shape(other);
        if 100.0 * shape < threshold {
            return None;
        }
        let score = self.score_with_shape(other, shape);
        (score >= threshold).then_some(score)
    }
}

fn show_progress(label: &str, done: usize, total: usize, interactive: bool) {
    // Keep redirected logs readable on large scans.
    if !interactive && done != total && !done.is_multiple_of(total.div_ceil(100).clamp(1, 128)) {
        return;
    }
    const WIDTH: usize = 20;
    let percent = (done * 100).checked_div(total).unwrap_or(100);
    let filled = percent * WIDTH / 100;
    let bar = format!("{}{}", "#".repeat(filled), "-".repeat(WIDTH - filled));
    let line = format!("{label} [{bar}] {percent:>3}% {done}/{total}");
    if interactive {
        eprint!("\r{line}");
        if done == total {
            eprintln!();
        }
    } else {
        eprintln!("{line}");
    }
}

fn scan(
    directory: &Path,
    threshold: f64,
    fast: bool,
    mut matched: impl FnMut(&Path, &Path, f64) -> io::Result<()>,
) -> Result<ExitCode, Box<dyn Error>> {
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

    let interactive = io::stderr().is_terminal();

    let mut hits = 0;
    let mut done = 0;
    for batch in paths.chunks(64) {
        show_progress("查重", done, total, interactive);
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
                    matched(previous, path, (score * 100.0).round() / 100.0)?;
                    matches += 1;
                }
            }
            images.push((path, fingerprint));
        }
    }

    eprintln!("复用 {hits} 张图片的指纹");
    show_progress("查重", total, total, interactive);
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

fn score_files(paths: &[std::ffi::OsString]) -> Result<ExitCode, Box<dyn Error>> {
    if paths.len() < 2 {
        return Err("score 需要至少两个图片路径".into());
    }
    let first = Fingerprint::read(Path::new(&paths[0]))?;
    let mut out = io::BufWriter::new(io::stdout().lock());
    let mut failed = false;
    for path in &paths[1..] {
        let path_ref = Path::new(path);
        match Fingerprint::read(path_ref) {
            Ok(other) => {
                let item = json!({
                    "path": path_ref.display().to_string(),
                    "similarity": first.score(&other),
                });
                writeln!(out, "{item}")?;
            }
            Err(error) => {
                failed = true;
                eprintln!("跳过 {}：{error}", path_ref.display());
            }
        }
    }
    out.flush()?;
    Ok(if failed {
        ExitCode::from(2)
    } else {
        ExitCode::SUCCESS
    })
}

fn image_header(path: &Path) -> Result<(image::ImageFormat, u32, u32), Box<dyn Error>> {
    let reader = ImageReader::open(path)?.with_guessed_format()?;
    let format = reader.format().ok_or("无法识别图片格式")?;
    let mut decoder = reader.into_decoder()?;
    let orientation = decoder.orientation()?;
    let (width, height) = decoder.dimensions();
    use image::metadata::Orientation::*;
    let (width, height) = match orientation {
        Rotate90 | Rotate270 | Rotate90FlipH | Rotate270FlipH => (height, width),
        _ => (width, height),
    };
    Ok((format, width, height))
}

fn image_info(path: &Path) -> Result<serde_json::Value, Box<dyn Error>> {
    let bytes = fs::metadata(path)?.len();
    let (format, width, height) = image_header(path)?;
    Ok(json!({
        "path": path.display().to_string(),
        "width": width,
        "height": height,
        "bytes": bytes,
        "extensions": format.extensions_str(),
    }))
}

fn info_files(paths: &[std::ffi::OsString]) -> Result<ExitCode, Box<dyn Error>> {
    if paths.is_empty() {
        return Err("info 需要至少一个图片路径".into());
    }
    let mut out = io::BufWriter::new(io::stdout().lock());
    let mut failed = false;
    for path in paths {
        let path_ref = Path::new(path);
        match image_info(path_ref) {
            Ok(item) => writeln!(out, "{item}")?,
            Err(error) => {
                failed = true;
                eprintln!("跳过 {}：{error}", path_ref.display());
            }
        }
    }
    out.flush()?;
    Ok(if failed {
        ExitCode::from(2)
    } else {
        ExitCode::SUCCESS
    })
}

fn search_thumbnail(path: &Path) -> Result<Vec<u8>, Box<dyn Error>> {
    let mut decoder = ImageReader::open(path)?
        .with_guessed_format()?
        .into_decoder()?;
    let orientation = decoder.orientation()?;
    let mut image = DynamicImage::from_decoder(decoder)?.thumbnail(128, 128);
    image.apply_orientation(orientation);
    let mut encoded = io::Cursor::new(Vec::new());
    image.write_to(&mut encoded, image::ImageFormat::Png)?;
    Ok(encoded.into_inner())
}

fn main() -> Result<ExitCode, Box<dyn Error>> {
    let mut args = env::args_os().skip(1);
    let Some(directory) = args.next() else {
        Cli::parse();
        unreachable!()
    };
    if ["dedupe", "review", "similar", "update", "--help", "-h"]
        .iter()
        .any(|v| directory == *v)
    {
        return run(Cli::parse().command);
    }
    if directory == "score" {
        return score_files(&args.collect::<Vec<_>>());
    }
    if directory == "info" {
        return info_files(&args.collect::<Vec<_>>());
    }
    if directory == "search-thumbnail" {
        let path = args.next().ok_or("search-thumbnail 需要图片路径")?;
        io::stdout()
            .lock()
            .write_all(&search_thumbnail(Path::new(&path))?)?;
        return Ok(ExitCode::SUCCESS);
    }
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
    let mut out = io::BufWriter::new(io::stdout().lock());
    let result = scan(
        Path::new(&directory),
        threshold,
        fast,
        |left, right, similarity| {
            writeln!(
                out,
                "{}",
                json!({ "left": left,"right": right,"similarity":similarity })
            )
        },
    )?;
    out.flush()?;
    Ok(result)
}

#[derive(Parser)]
#[command(about = "图片查重与以图搜图")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

fn threshold(text: &str) -> Result<f64, String> {
    text.parse::<f64>()
        .ok()
        .filter(|n| (0.0..=100.0).contains(n))
        .ok_or_else(|| "阈值应为 0 到 100 的数字".into())
}
#[derive(Subcommand)]
enum Commands {
    /// 扫描本地目录并打开核验面板
    Dedupe {
        directory: PathBuf,
        #[arg(long, default_value="96",value_parser=threshold)]
        threshold: f64,
        #[arg(long)]
        safe: bool,
    },
    /// 在核验面板中打开已有的 JSONL 报告
    Review { directory: PathBuf, report: PathBuf },
    /// 在 Yande.re 匹配图片并在网页中选择高清原图
    Similar(similar::Options),
    /// 根据搜图报告更新高清原图
    #[command(hide = true)]
    Update {
        report: PathBuf,
        #[arg(long)]
        html: Option<PathBuf>,
        #[command(flatten)]
        options: similar::ReviewOptions,
    },
}
fn run(cmd: Commands) -> Result<ExitCode, Box<dyn Error>> {
    match cmd {
        Commands::Dedupe {
            directory,
            threshold,
            safe,
        } => {
            let root = fs::canonicalize(directory)?;
            let mut pairs = Vec::new();
            let code = scan(&root, threshold, !safe, |left, right, similarity| {
                pairs.push(Pair {
                    left: left.into(),
                    right: right.into(),
                    similarity,
                });
                Ok(())
            })?;
            review::serve(&root, pairs)?;
            Ok(code)
        }
        Commands::Review { directory, report } => {
            use std::io::BufRead;
            let mut pairs = Vec::new();
            for line in io::BufReader::new(fs::File::open(report)?).lines() {
                let line = line?;
                if !line.trim().is_empty() {
                    pairs.push(serde_json::from_str(&line)?);
                }
            }
            review::serve(&fs::canonicalize(directory)?, pairs)?;
            Ok(ExitCode::SUCCESS)
        }
        Commands::Similar(opts) => Ok(similar::search(opts)?),
        Commands::Update {
            report,
            html,
            options,
        } => Ok(similar::update(&report, html, options)?),
    }
}
