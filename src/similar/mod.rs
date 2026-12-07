mod report;
mod review;
mod service;
use super::{Fingerprint, cache::stamp};
use anyhow::{Context, Result, anyhow, ensure};
use chrono::Utc;
use clap::Args;
use rayon::prelude::*;
pub use report::update;
use reqwest::{Url, blocking::Client};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::io::IsTerminal;
use std::{
    collections::HashMap,
    fs, io,
    path::{Path, PathBuf},
    process::ExitCode,
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};
use tempfile::NamedTempFile;
use unicode_normalization::UnicodeNormalization;

const SERVICE: &str = "https://yande.re";
#[derive(Args)]
pub struct Options {
    /// 本地图片、图片目录或已有的搜图 JSON 报告
    input: PathBuf,
    #[arg(long,default_value="96",value_parser=crate::threshold)]
    threshold: f64,
    #[arg(long, default_value = "similar-report.json")]
    json: PathBuf,
    #[arg(long)]
    html: Option<PathBuf>,
    /// 只搜图和生成报告，跳过高清更新
    #[arg(long, conflicts_with = "all")]
    search_only: bool,
    #[command(flatten)]
    review: ReviewOptions,
    #[arg(long)]
    no_rename: bool,
    #[arg(long,default_value="8",value_parser=clap::value_parser!(u8).range(1..=32))]
    jobs: u8,
    #[arg(long)]
    refresh: bool,
}
#[derive(Args, Clone, Copy)]
pub struct ReviewOptions {
    /// 入审后允许选择所有带 uncensored 标签的匹配原图
    #[arg(long)]
    all: bool,
    /// 本地文件字节数或总像素数比远端最大值小多少百分比才入审
    #[arg(long, default_value_t = 15.0, value_parser = crate::threshold)]
    size_threshold: f64,
}
#[derive(Default, Serialize, Deserialize, PartialEq)]
struct Tags {
    authors: Vec<String>,
    origins: Vec<String>,
    characters: Vec<String>,
    #[serde(default)]
    uncensored: bool,
}
#[derive(Default, Clone, Serialize, Deserialize)]
struct Evidence {
    matches: Vec<Value>,
    candidates: Vec<Value>,
}
fn info(path: &Path) -> Result<Value> {
    crate::image_info(path).map_err(|e| anyhow!("{e}"))
}
fn fingerprint(path: &Path) -> Result<Fingerprint> {
    Fingerprint::read(path).map_err(|e| anyhow!("{e}"))
}
fn client() -> Result<Client> {
    Ok(Client::builder()
        .user_agent("image-finder/0.1")
        .timeout(Duration::from_secs(60))
        .build()?)
}
fn larger(local: &Value, remote: &Value, threshold: f64) -> bool {
    let pixels = |v: &Value| v["width"].as_u64()?.checked_mul(v["height"].as_u64()?);
    let exceeds = |local: Option<u64>, remote: Option<u64>| match (local, remote) {
        (Some(l), Some(r)) if l > 0 && r > l => (r - l) as f64 * 100.0 / r as f64 > threshold,
        _ => false,
    };
    exceeds(local["bytes"].as_u64(), remote["bytes"].as_u64())
        || exceeds(pixels(local), pixels(remote))
}

// Recompute from measurements even when loading cached matches or an older report.
fn reviewable(candidate: &Value) -> bool {
    candidate["tags"]["uncensored"] == true
        && candidate["postUrl"].is_string()
        && candidate["original"]["url"].is_string()
}

fn assess_matches(item: &mut Value, threshold: f64) {
    if item["status"] != "matched" || item["updatedAt"].is_string() {
        return;
    }
    let local = item["local"].clone();
    let best_larger = larger(&local, &item["original"], threshold);
    item["remoteLarger"] = json!(best_larger);
    let available = match item["matches"].as_array_mut() {
        Some(matches) if !matches.is_empty() => {
            let mut available = false;
            for candidate in matches {
                let qualifies = larger(&local, &candidate["original"], threshold);
                candidate["remoteLarger"] = json!(qualifies);
                available |= qualifies && reviewable(candidate);
            }
            available
        }
        _ => best_larger && reviewable(item),
    };
    item["updateAvailable"] = json!(available);
}
fn digest(path: &Path) -> Result<String> {
    let mut hash = Sha256::new();
    io::copy(&mut fs::File::open(path)?, &mut hash)?;
    Ok(format!("{:x}", hash.finalize()))
}
fn unchanged(path: &Path, before: &[u8]) -> Result<()> {
    ensure!(
        stamp(path).as_deref() == Some(before),
        "本地图片已变更：{}",
        path.display()
    );
    Ok(())
}
fn move_unique(source: &Path, target: &Path) -> Result<PathBuf> {
    let mut candidate = target.to_owned();
    for index in 2.. {
        if source == candidate {
            return Ok(candidate);
        }
        match fs::hard_link(source, &candidate) {
            Ok(()) => {
                if let Err(e) = fs::remove_file(source) {
                    fs::remove_file(&candidate)?;
                    return Err(e.into());
                }
                return Ok(candidate);
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
        let suffix = extension(target);
        candidate = target.with_file_name(format!(
            "{}-{index}{suffix}",
            target.file_stem().unwrap_or_default().to_string_lossy()
        ));
    }
    unreachable!()
}
fn extension(path: &Path) -> String {
    path.extension()
        .map(|s| format!(".{}", s.to_string_lossy()))
        .unwrap_or_default()
}
fn filename(path: &Path, tags: Tags, hash: &str) -> String {
    let group = |v: Vec<String>| {
        v.into_iter()
            .map(|s| {
                s.nfc()
                    .map(|c| {
                        if c.is_control() || r#"\/:*?"<>|"#.contains(c) {
                            '_'
                        } else {
                            c
                        }
                    })
                    .collect::<String>()
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .collect::<Vec<_>>()
            .join(",")
    };
    let mut prefix = format!(
        "[{}]({}){}",
        group(tags.authors),
        group(tags.origins),
        group(tags.characters)
    );
    let suffix = format!("-{}{}", &hash[..8], extension(path));
    prefix.truncate(prefix.floor_char_boundary(230usize.saturating_sub(suffix.len())));
    prefix + &suffix
}
fn database() -> Result<Connection> {
    let root = std::env::var_os("IMAGE_FINDER_CACHE_DIR")
        .map(PathBuf::from)
        .or_else(|| dirs::cache_dir().map(|d| d.join("image-finder")))
        .context("缺少缓存目录")?;
    fs::create_dir_all(&root)?;
    let db = Connection::open(root.join("similar-v1.sqlite3"))?;
    db.execute_batch("PRAGMA busy_timeout=5000; PRAGMA journal_mode=WAL; CREATE TABLE IF NOT EXISTS searches(key TEXT PRIMARY KEY, expires INTEGER NOT NULL, evidence TEXT NOT NULL) WITHOUT ROWID; CREATE INDEX IF NOT EXISTS searches_expiry ON searches(expires);")?;
    db.execute(
        "DELETE FROM searches WHERE expires<=?",
        [Utc::now().timestamp_millis()],
    )?;
    Ok(db)
}

type SharedSearch = Arc<OnceLock<Result<Evidence, String>>>;
struct Search {
    client: Client,
    base: Url,
    threshold: f64,
    refresh: bool,
    db: Option<Mutex<Connection>>,
    shared: Mutex<HashMap<String, SharedSearch>>,
}
impl Search {
    fn evidence(&self, path: &Path, key: &str, before: &[u8]) -> Result<Evidence> {
        if !self.refresh
            && let Some(db) = &self.db
            && let Ok(s) = db.lock().unwrap().query_row(
                "SELECT evidence FROM searches WHERE key=? AND expires>?",
                params![key, Utc::now().timestamp_millis()],
                |r| r.get::<_, String>(0),
            )
            && let Ok(hit) = serde_json::from_str(&s)
        {
            return Ok(hit);
        }
        let evidence = service::search_one(&self.client, &self.base, path, self.threshold)?;
        unchanged(path, before)?;
        if !evidence.candidates.iter().any(|v| !v["error"].is_null())
            && let Some(db) = &self.db
        {
            let payload = serde_json::to_string(&evidence)?;
            if let Err(e) = db.lock().unwrap().execute(
                "INSERT OR REPLACE INTO searches VALUES(?,?,?)",
                params![key, Utc::now().timestamp_millis() + 86_400_000, payload],
            ) {
                eprintln!("写入搜图缓存失败：{e}");
            }
        }
        Ok(evidence)
    }
    fn item(&self, path: &Path, size_threshold: f64) -> Value {
        let mut item = json!({"sourcePath":path,"path":path,"local":{"path":path,"width":null,"height":null,"bytes":null},"tags":Tags::default(),"status":"error","similarity":null,"postUrl":null,"original":null,"remoteLarger":false,"updateAvailable":false,"renamed":false,"matches":[],"candidates":[]});
        let result = (|| -> Result<()> {
            let before = stamp(path).context("无法读取普通文件")?;
            let hash = digest(path)?;
            let threshold = serde_json::Number::from_f64(self.threshold).unwrap();
            let number = if self.threshold.fract() == 0.0 {
                json!(self.threshold as u64)
            } else {
                json!(threshold)
            };
            let key =
                json!([2, self.base.as_str().trim_end_matches('/'), number, hash]).to_string();
            item["local"] = info(path)?;
            let cell = self
                .shared
                .lock()
                .unwrap()
                .entry(key.clone())
                .or_default()
                .clone();
            let evidence = cell
                .get_or_init(|| {
                    self.evidence(path, &key, &before)
                        .map_err(|e| e.to_string())
                })
                .as_ref()
                .map_err(|s| anyhow!("{s}"))?;
            unchanged(path, &before)?;
            item["matches"] = json!(evidence.matches);
            item["candidates"] = json!(evidence.candidates);
            if let Some(best) = evidence.matches.first() {
                for k in ["similarity", "tags", "postUrl", "original"] {
                    item[k] = best[k].clone();
                }
                item["status"] = json!("matched");
                item["sha256"] = json!(hash);
                assess_matches(&mut item, size_threshold);
            } else if !evidence.candidates.iter().any(|r| r["error"].is_string()) {
                item["status"] = json!("no-match");
            }
            Ok(())
        })();
        if let Err(e) = result {
            item["error"] = json!(e.to_string());
        }
        item
    }
}
fn image_paths(input: &Path) -> Result<Vec<PathBuf>> {
    let kind = fs::symlink_metadata(input)?.file_type();
    let input = input.canonicalize()?;
    if kind.is_file() {
        return Ok(vec![input]);
    }
    ensure!(kind.is_dir(), "需要普通文件或目录");
    let mut paths = vec![];
    for entry in fs::read_dir(input)? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_file()
            && matches!(
                extension(&path).to_ascii_lowercase().as_str(),
                ".jpg"
                    | ".jpeg"
                    | ".png"
                    | ".webp"
                    | ".gif"
                    | ".bmp"
                    | ".tif"
                    | ".tiff"
                    | ".pnm"
                    | ".ppm"
                    | ".pgm"
                    | ".pbm"
            )
        {
            paths.push(path);
        }
    }
    paths.sort();
    Ok(paths)
}
fn rename_match(item: &mut Value) -> Result<()> {
    let path = Path::new(item["path"].as_str().context("缺少路径")?);
    let hash = digest(path)?;
    ensure!(hash == item["sha256"], "本地图片已变更");
    let target = path.with_file_name(filename(
        path,
        serde_json::from_value(item["tags"].clone())?,
        &hash,
    ));
    let final_path = move_unique(path, &target)?;
    item["renamed"] = json!(path != final_path);
    item["path"] = json!(final_path);
    item["local"]["path"] = json!(final_path);
    Ok(())
}
pub fn search(opts: Options) -> Result<ExitCode> {
    if opts.input.is_file()
        && opts
            .input
            .extension()
            .is_some_and(|s| s.eq_ignore_ascii_case("json"))
    {
        ensure!(
            !opts.search_only,
            "已有报告可直接更新，--search-only 仅适用于图片输入"
        );
        return report::update(&opts.input, opts.html, opts.review);
    }
    let db = database()
        .map_err(|e| eprintln!("搜图缓存不可用：{e}"))
        .ok();
    search_at(opts, SERVICE, db, review::open_browser)
}
fn search_at(
    opts: Options,
    base: &str,
    db: Option<Connection>,
    launch: impl FnOnce(&str),
) -> Result<ExitCode> {
    let html = opts
        .html
        .unwrap_or_else(|| PathBuf::from("similar-report.html"));
    let paths = image_paths(&opts.input)?;
    report::check_paths(&opts.json, &html, &paths)?;
    let search = Search {
        client: client()?,
        base: Url::parse(base)?,
        threshold: opts.threshold,
        refresh: opts.refresh,
        db: db.map(Mutex::new),
        shared: Mutex::default(),
    };
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(opts.jobs.into())
        .build()?;
    let total = paths.len();
    let interactive = io::stderr().is_terminal();
    let completed = Mutex::new(0);
    crate::show_progress("搜图", 0, total, interactive);
    let mut items = pool.install(|| {
        paths
            .par_iter()
            .map(|path| {
                let item = search.item(path, opts.review.size_threshold);
                let mut done = completed.lock().unwrap();
                *done += 1;
                crate::show_progress("搜图", *done, total, interactive);
                item
            })
            .collect::<Vec<_>>()
    });
    for item in &mut items {
        if !opts.no_rename
            && item["status"] == "matched"
            && let Err(e) = rename_match(item)
        {
            item["status"] = json!("error");
            item["error"] = json!(e.to_string());
        }
    }
    let failed = items.iter().any(|i| {
        i["status"] == "error"
            || i["candidates"]
                .as_array()
                .unwrap()
                .iter()
                .any(|c| c["error"].is_string())
    });
    report::write(
        &opts.json,
        &html,
        json!({"version":1,"service":base,"threshold":opts.threshold,"generatedAt":Utc::now().to_rfc3339(),"items":items}),
    )?;
    let update_failed = !opts.search_only
        && report::update_with(&opts.json, Some(html), opts.review, launch)? != ExitCode::SUCCESS;
    Ok(if failed || update_failed {
        ExitCode::from(2)
    } else {
        ExitCode::SUCCESS
    })
}

#[cfg(test)]
mod tests;
