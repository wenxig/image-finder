use crate::cache::review_stamp as stamp;
use anyhow::{Result, bail, ensure};
use serde::Deserialize;
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
};
use tiny_http::{Header, Method, Request, Response, Server};

#[derive(Deserialize)]
pub struct Pair {
    pub left: PathBuf,
    pub right: PathBuf,
    pub similarity: f64,
}

struct Review {
    pairs: Vec<Pair>,
    stamps: HashMap<PathBuf, Vec<u8>>,
    history: Vec<(usize, Option<PathBuf>)>,
    queued: BTreeSet<PathBuf>,
    deleted: HashSet<PathBuf>,
    version: u64,
}

impl Review {
    fn new(root: &Path, pairs: Vec<Pair>) -> Result<Self> {
        let mut stamps = HashMap::new();
        let mut valid = Vec::new();
        for mut pair in pairs {
            // Resolve the parent separately so a symlink at the leaf is never followed.
            for path in [&mut pair.left, &mut pair.right] {
                ensure!(
                    path.is_absolute()
                        && path.parent().and_then(|p| p.canonicalize().ok()).as_deref()
                            == Some(root),
                    "图片不在指定目录内"
                );
                *path = root.join(
                    path.file_name()
                        .ok_or_else(|| anyhow::anyhow!("无效文件名"))?,
                );
                if !stamps.contains_key(path)
                    && let Some(id) = stamp(path)
                {
                    stamps.insert(path.clone(), id);
                }
            }
            ensure!(
                pair.left != pair.right && (0.0..=100.0).contains(&pair.similarity),
                "候选无效"
            );
            if stamps.contains_key(&pair.left) && stamps.contains_key(&pair.right) {
                valid.push(pair);
            }
        }
        valid.sort_by(|a, b| b.similarity.total_cmp(&a.similarity));
        Ok(Self {
            pairs: valid,
            stamps,
            history: vec![],
            queued: BTreeSet::new(),
            deleted: HashSet::new(),
            version: 0,
        })
    }
    fn pending(&self) -> Vec<usize> {
        let reviewed: HashSet<_> = self.history.iter().map(|(id, _)| *id).collect();
        self.pairs
            .iter()
            .enumerate()
            .filter(|(id, p)| {
                !reviewed.contains(id)
                    && !self.queued.contains(&p.left)
                    && !self.queued.contains(&p.right)
            })
            .map(|(i, _)| i)
            .collect()
    }
    fn check(&self, path: &Path) -> Result<()> {
        ensure!(
            stamp(path).as_ref() == self.stamps.get(path) && self.stamps.contains_key(path),
            "文件已变更，请重新扫描：{}",
            path.display()
        );
        Ok(())
    }
    fn action(&mut self, action: &str) -> Result<bool> {
        let pending = self.pending();
        if action == "finish" {
            ensure!(pending.is_empty(), "还有待核验的候选");
            // Check both sides of the decisions before performing the first unlink.
            for (id, choice) in &self.history {
                if choice.is_some() {
                    for p in [&self.pairs[*id].left, &self.pairs[*id].right] {
                        if !self.deleted.contains(p) {
                            self.check(p)?;
                        }
                    }
                }
            }
            for path in self
                .queued
                .iter()
                .filter(|p| !self.deleted.contains(*p))
                .cloned()
                .collect::<Vec<_>>()
            {
                self.check(&path)?;
                fs::remove_file(&path)
                    .map_err(|e| anyhow::anyhow!("删除 {} 失败：{e}", path.display()))?;
                self.deleted.insert(path);
            }
            return Ok(true);
        }
        ensure!(self.deleted.is_empty(), "批量删除已开始");
        if action == "undo" {
            let (_, path) = self
                .history
                .pop()
                .ok_or_else(|| anyhow::anyhow!("没有可撤销的决定"))?;
            if let Some(path) = path {
                self.queued.remove(&path);
            }
        } else {
            let (id, side) = action
                .split_once('/')
                .ok_or_else(|| anyhow::anyhow!("无效决定"))?;
            let id = id.parse::<usize>()?;
            ensure!(pending.contains(&id), "这对图片已处理");
            let pair = &self.pairs[id];
            let path = match side {
                "left" => Some(pair.left.clone()),
                "right" => Some(pair.right.clone()),
                "keep" => None,
                _ => bail!("无效决定"),
            };
            if let Some(p) = &path {
                self.queued.insert(p.clone());
            }
            self.history.push((id, path));
        }
        self.version += 1;
        Ok(false)
    }
    fn page(&self, key: &str, page: usize) -> String {
        let pending = self.pending();
        let page = page.min(pending.len().saturating_sub(1));
        let button = |action: &str, label: &str| {
            format!(
                "<form method=post action='/{key}/{}/{action}'><button>{label}</button></form>",
                self.version
            )
        };
        let mut body = format!(
            "<h1>图片查重核验</h1><p>共 {} 对 · 待核验 {} 对</p>",
            self.pairs.len(),
            pending.len()
        );
        if let Some(&id) = pending.get(page) {
            let pair = &self.pairs[id];
            body += &format!(
                "<nav><a href='/?page={}'>上一对</a> {} / {} <a href='/?page={}'>下一对</a></nav><h2>相似度 {:.2}%</h2><main>",
                page.saturating_sub(1),
                page + 1,
                pending.len(),
                page + 1,
                pair.similarity
            );
            for (side, p) in [("left", &pair.left), ("right", &pair.right)] {
                let image = format!("/image/{id}/{side}");
                body += &format!(
                    "<section><a href='{image}' target='_blank' rel='noopener'><img src='{image}' alt='{}'></a><h3>{}</h3>{}</section>",
                    name(p),
                    name(p),
                    button(&format!("{id}/{side}"), "加入删除列表")
                );
            }
            body += "</main>";
            body += &button(&format!("{id}/keep"), "保留这对图片");
        }
        body += &format!("<h2>删除列表（{}）</h2><ul>", self.queued.len());
        for p in &self.queued {
            body += &format!(
                "<li>{}{}</li>",
                name(p),
                if self.deleted.contains(p) {
                    " · 已删除"
                } else {
                    ""
                }
            );
        }
        body += "</ul>";
        if !self.history.is_empty() && self.deleted.is_empty() {
            body += &button("undo", "撤销上一步");
        }
        if pending.is_empty() {
            body += "<p>全部候选已处理。</p>";
            body += &button(
                "finish",
                &if self.queued.is_empty() {
                    "完成核验".into()
                } else {
                    format!(
                        "确认永久删除 {} 张图片",
                        self.queued.len() - self.deleted.len()
                    )
                },
            );
        }
        format!("{}{body}", include_str!("review.html"))
    }
}

pub fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}
fn name(path: &Path) -> String {
    escape(&path.file_name().unwrap_or_default().to_string_lossy())
}
fn header(name: &str, value: &str) -> Header {
    Header::from_bytes(name, value).unwrap()
}
fn request_header<'a>(req: &'a Request, name: &'static str) -> Option<&'a str> {
    req.headers()
        .iter()
        .find(|h| h.field.equiv(name))
        .map(|h| h.value.as_str())
}

fn image(review: &Review, url: &str, req: Request) -> Result<()> {
    let Some((id, side)) = url.split_once('/') else {
        return Ok(req.respond(Response::empty(404))?);
    };
    let path = id
        .parse::<usize>()
        .ok()
        .and_then(|i| review.pairs.get(i))
        .and_then(|p| match side {
            "left" => Some(&p.left),
            "right" => Some(&p.right),
            _ => None,
        });
    let Some(path) = path else {
        return Ok(req.respond(Response::empty(404))?);
    };
    review.check(path)?;
    let reader = image::ImageReader::open(path)?.with_guessed_format()?;
    let format = reader.format().ok_or_else(|| anyhow::anyhow!("未知格式"))?;
    let sandbox = header("Content-Security-Policy", "sandbox; default-src 'none'");
    if matches!(
        format,
        image::ImageFormat::Jpeg
            | image::ImageFormat::Png
            | image::ImageFormat::WebP
            | image::ImageFormat::Gif
            | image::ImageFormat::Bmp
    ) {
        req.respond(
            Response::from_file(fs::File::open(path)?)
                .with_header(sandbox)
                .with_header(header("Content-Type", format.to_mime_type())),
        )?;
    } else {
        let mut bytes = std::io::Cursor::new(Vec::new());
        reader
            .decode()?
            .write_to(&mut bytes, image::ImageFormat::Png)?;
        req.respond(
            Response::from_data(bytes.into_inner())
                .with_header(sandbox)
                .with_header(header("Content-Type", "image/png")),
        )?;
    }
    Ok(())
}
pub fn serve(root: &Path, pairs: Vec<Pair>) -> Result<()> {
    let mut review = Review::new(root, pairs)?;
    let server = Server::http("127.0.0.1:0").map_err(|e| anyhow::anyhow!("{e}"))?;
    let host = server.server_addr().to_string();
    let origin = format!("http://{host}");
    let key = uuid::Uuid::new_v4().to_string();
    eprintln!("核验地址 {origin}/");
    if let Err(e) = open::that_detached(&origin) {
        eprintln!("请手动打开上面的网址：{e}");
    }
    for req in server.incoming_requests() {
        let url = req.url().to_owned();
        if request_header(&req, "Host") != Some(&host) {
            let _ = req.respond(Response::empty(403));
            continue;
        }
        if req.method() == &Method::Get
            && let Some(path) = url.strip_prefix("/image/")
        {
            if let Err(err) = image(&review, path, req) {
                eprintln!("{err}");
            }
            continue;
        }
        let mut done = false;
        let mut response = if req.method() == &Method::Get
            && (url == "/" || url.starts_with("/?page="))
        {
            let page = url
                .strip_prefix("/?page=")
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
            Response::from_string(review.page(&key, page))
        } else if req.method() == &Method::Post && request_header(&req, "Origin") == Some(&origin) {
            match url
                .strip_prefix(&format!("/{key}/{}/", review.version))
                .map(|s| review.action(s))
            {
                Some(Ok(true)) => {
                    done = true;
                    Response::from_string(format!(
                        "{}<h1>核验完成</h1><p>已删除 {} 张图片，可关闭此页。</p>",
                        include_str!("review.html"),
                        review.deleted.len()
                    ))
                }
                Some(Ok(false)) => Response::from_string("")
                    .with_status_code(303)
                    .with_header(header("Location", "/")),
                Some(Err(e)) => Response::from_string(format!(
                    "{}<p>{}</p><a href='/'>返回删除列表</a>",
                    include_str!("review.html"),
                    escape(&e.to_string())
                ))
                .with_status_code(409),
                None => Response::from_string("<a href='/'>页面已过期，返回核验</a>")
                    .with_status_code(409),
            }
        } else {
            Response::from_string("").with_status_code(403)
        };
        for (k, v) in [
            ("Content-Type", "text/html; charset=utf-8"),
            ("Cache-Control", "no-store"),
            ("Referrer-Policy", "same-origin"),
            (
                "Content-Security-Policy",
                "default-src 'none'; img-src 'self'; style-src 'unsafe-inline'; frame-ancestors 'none'; form-action 'self'",
            ),
        ] {
            response.add_header(header(k, v));
        }
        let _ = req.respond(response);
        if done {
            break;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture() -> (tempfile::TempDir, Review, Vec<PathBuf>) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let paths: Vec<_> = ["a", "b", "c", "d", "e"]
            .iter()
            .map(|s| root.join(s))
            .collect();
        for p in &paths {
            fs::write(p, b"original").unwrap();
        }
        let pairs = [(0, 1), (1, 2), (3, 4)].map(|(i, j)| Pair {
            left: paths[i].clone(),
            right: paths[j].clone(),
            similarity: 99.,
        });
        let review = Review::new(&root, pairs.into()).unwrap();
        (dir, review, paths)
    }
    #[test]
    fn queue_undo_keep_and_commit() {
        let (_dir, mut review, p) = fixture();
        assert!(review.page("token", 1).contains("/image/1/right"));
        review.action("0/right").unwrap();
        assert_eq!(review.pending(), [2]);
        assert!(review.action("finish").is_err());
        review.action("undo").unwrap();
        assert_eq!(review.pending(), [0, 1, 2]);
        review.action("0/keep").unwrap();
        review.action("1/left").unwrap();
        review.action("2/right").unwrap();
        assert!(p.iter().all(|p| p.is_file()));
        assert!(review.action("finish").unwrap());
        assert_eq!(
            p.iter().map(|p| p.exists()).collect::<Vec<_>>(),
            [true, false, true, true, false]
        );
    }
    #[test]
    fn changed_survivor_blocks_entire_batch() {
        let (_dir, mut review, p) = fixture();
        review.action("0/right").unwrap();
        review.action("2/left").unwrap();
        fs::write(&p[4], b"replacement").unwrap();
        assert!(review.action("finish").is_err());
        assert!(p.iter().all(|p| p.is_file()));
    }
}
