mod report;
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
    /// 更新所有通过校验的匹配，跳过 5% 尺寸门槛
    #[arg(long)]
    all: bool,
    #[arg(long)]
    no_rename: bool,
    #[arg(long,default_value="8",value_parser=clap::value_parser!(u8).range(1..=32))]
    jobs: u8,
    #[arg(long)]
    refresh: bool,
}
#[derive(Default, Serialize, Deserialize, PartialEq)]
struct Tags {
    authors: Vec<String>,
    origins: Vec<String>,
    characters: Vec<String>,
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
fn larger(local: &Value, remote: &Value) -> bool {
    let ratio = |k: &str| Some(remote[k].as_f64()? / local[k].as_f64()?);
    let bytes = ratio("bytes").is_some_and(|x| x > 1.05);
    match (ratio("width"), ratio("height")) {
        (Some(w), Some(h)) => w > 1.05 || h > 1.05 || (w >= 0.95 && h >= 0.95 && bytes),
        _ => bytes,
    }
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
    fn evidence(&self, path: &Path, local: &Value, key: &str, before: &[u8]) -> Result<Evidence> {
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
        let evidence = service::search_one(&self.client, &self.base, path, local, self.threshold)?;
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
    fn item(&self, path: &Path) -> Value {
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
            let key = json!([self.base.as_str().trim_end_matches('/'), number, hash]).to_string();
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
                    self.evidence(path, &item["local"], &key, &before)
                        .map_err(|e| e.to_string())
                })
                .as_ref()
                .map_err(|s| anyhow!("{s}"))?;
            unchanged(path, &before)?;
            item["matches"] = json!(evidence.matches);
            item["candidates"] = json!(evidence.candidates);
            if let Some(best) = evidence.matches.first() {
                for k in ["similarity", "tags", "postUrl", "original", "remoteLarger"] {
                    item[k] = best[k].clone();
                }
                item["status"] = json!("matched");
                item["sha256"] = json!(hash);
                item["updateAvailable"] =
                    json!(best["remoteLarger"] == true && best["original"]["url"].is_string());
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
        return report::update(&opts.input, opts.html, opts.all);
    }
    let db = database()
        .map_err(|e| eprintln!("搜图缓存不可用：{e}"))
        .ok();
    search_at(opts, SERVICE, db)
}
fn search_at(opts: Options, base: &str, db: Option<Connection>) -> Result<ExitCode> {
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
    let mut items = pool.install(|| paths.par_iter().map(|p| search.item(p)).collect::<Vec<_>>());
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
    let update_failed = !opts.search_only
        && report::update_items(&mut items, &search.client, opts.all, opts.threshold);
    report::write(
        &opts.json,
        &html,
        json!({"version":1,"service":base,"threshold":opts.threshold,"generatedAt":Utc::now().to_rfc3339(),"items":items}),
    )?;
    Ok(if failed || update_failed {
        ExitCode::from(2)
    } else {
        ExitCode::SUCCESS
    })
}

#[cfg(test)]
mod tests;
