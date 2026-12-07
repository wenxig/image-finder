use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use regex::Regex;
use reqwest::Url;
use scraper::{Html, Selector};
use std::{collections::HashSet, sync::LazyLock};

fn selector(s: &str) -> Selector {
    Selector::parse(s).expect("static CSS selector")
}
fn link(base: &Url, path: Option<&str>) -> Option<String> {
    base.join(path?.trim())
        .ok()
        .filter(|u| {
            matches!(u.scheme(), "http" | "https") && path.is_some_and(|s| !s.trim().is_empty())
        })
        .map(Into::into)
}
fn positive(v: &Value) -> Option<u64> {
    v.as_u64()
        .or_else(|| v.as_str()?.parse().ok())
        .filter(|n| *n > 0)
}
fn registered(doc: &Html) -> HashMap<String, Value> {
    static CALL: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\bPost\.(register_resp|register)\(").unwrap());
    let mut posts = HashMap::new();
    for script in doc.select(&selector("script")) {
        let source = script.text().collect::<String>();
        for cap in CALL.captures_iter(&source) {
            let tail = &source[cap.get(0).unwrap().end()..];
            if let Some(Ok(data)) = serde_json::Deserializer::from_str(tail)
                .into_iter::<Value>()
                .next()
            {
                let entries = if &cap[1] == "register_resp" {
                    data["posts"].as_array().cloned().unwrap_or_default()
                } else {
                    vec![data]
                };
                for p in entries {
                    if let Some(id) = positive(&p["id"]) {
                        posts.insert(id.to_string(), p);
                    }
                }
            }
        }
    }
    posts
}
fn post_id(url: &Url) -> Option<&str> {
    static ID: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^/(?:post/(?:show/)?|posts/)([0-9]+)/?$").unwrap());
    Some(ID.captures(url.path())?.get(1)?.as_str())
}
fn candidate(id: String, url: String, image: String, post: &Value) -> Value {
    json!({"postId":id,"postUrl":url,"imageUrl":image,"width":positive(&post["width"]),"height":positive(&post["height"])})
}
fn html_candidates(html: &str, base: &Url) -> Result<Vec<Value>> {
    let doc = Html::parse_document(html);
    let posts = registered(&doc);
    let mut seen = HashSet::new();
    let mut rows = vec![];
    for a in doc.select(&selector("a[href]")) {
        let Some(url) = a.attr("href").and_then(|h| base.join(h).ok()) else {
            continue;
        };
        let Some(id) = post_id(&url) else { continue };
        if url.origin() != base.origin() || seen.contains(id) {
            continue;
        }
        let Some(img) = a.select(&selector("img")).next() else {
            continue;
        };
        let p = posts.get(id).unwrap_or(&Value::Null);
        let Some(src) = [
            p["sample_url"].as_str(),
            p["file_url"].as_str(),
            img.attr("data-src").or(img.attr("src")),
            p["preview_url"].as_str(),
        ]
        .into_iter()
        .find_map(|s| link(base, s)) else {
            continue;
        };
        let mut row = candidate(id.into(), url.to_string(), src, p);
        for dim in ["width", "height"] {
            if row[dim].is_null() {
                row[dim] = json!(img.attr(dim).and_then(|s| s.parse::<u64>().ok()));
            }
        }
        seen.insert(id.to_owned());
        rows.push(row);
    }
    ensure!(
        !rows.is_empty() || (html.contains("action-post-similar") && posts.is_empty()),
        "无法识别搜图结果页面"
    );
    Ok(rows)
}
pub(super) fn detail(html: &str, base: &Url) -> Result<(Tags, Value)> {
    let doc = Html::parse_document(html);
    let posts = registered(&doc);
    let post = posts
        .get(post_id(base).unwrap_or(""))
        .unwrap_or(&Value::Null);
    let mut tags = Tags::default();
    tags.uncensored = post["tags"]
        .as_str()
        .is_some_and(|tags| tags.split_whitespace().any(|tag| tag == "uncensored"));
    for class in ["artist", "circle", "copyright", "character", "general"] {
        for a in doc.select(&selector(&format!("li.tag-type-{class} a[href]"))) {
            if let Some(url) = a.attr("href").and_then(|p| base.join(p).ok())
                && let Some((_, v)) = url.query_pairs().find(|(k, _)| k == "tags")
            {
                if class == "general" {
                    tags.uncensored |= v.strip_prefix("general:").unwrap_or(&v) == "uncensored";
                    continue;
                }
                let group = match class {
                    "artist" | "circle" => &mut tags.authors,
                    "copyright" => &mut tags.origins,
                    _ => &mut tags.characters,
                };
                let name = v
                    .strip_prefix(&format!("{class}:"))
                    .unwrap_or(&v)
                    .replace('_', " ")
                    .trim()
                    .to_owned();
                if !name.is_empty() && !group.contains(&name) {
                    group.push(name);
                }
            }
        }
    }
    let original_url = |p: Option<&str>| {
        link(base, p).filter(|s| {
            Url::parse(s).is_ok_and(|u| {
                !u.path()
                    .to_lowercase()
                    .split('/')
                    .any(|x| matches!(x, "sample" | "preview"))
            })
        })
    };
    let registered = original_url(post["file_url"].as_str());
    let url = ["#png", "#highres-show", "#highres"]
        .iter()
        .find_map(|id| {
            doc.select(&selector(&format!(".sidebar a{id}")))
                .find_map(|a| original_url(a.attr("href")))
        })
        .or_else(|| registered.clone());
    ensure!(
        url.is_some()
            || !post.is_null()
            || doc.select(&selector("#tag-sidebar")).next().is_some()
            || tags != Tags::default(),
        "图片页面缺少标签和原图信息"
    );
    static SIZE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)Size:\s*(\d+)\s*[x×]\s*(\d+)").unwrap());
    let stats = doc
        .select(&selector("#stats li"))
        .flat_map(|e| e.text())
        .collect::<String>();
    let size = SIZE.captures(&stats);
    let mut original = json!({"url":url,"width":null,"height":null,"bytes":null});
    if url.is_some() {
        for (i, k) in ["width", "height"].iter().enumerate() {
            original[k] = json!(size.as_ref().and_then(|c| c[i + 1].parse::<u64>().ok()));
        }
        let prefix = if url == registered {
            Some("")
        } else if url == link(base, post["jpeg_url"].as_str()) {
            Some("jpeg_")
        } else {
            None
        };
        if let Some(prefix) = prefix {
            for (target, k) in [
                ("width", "width"),
                ("height", "height"),
                ("bytes", "file_size"),
            ] {
                if let Some(n) = positive(&post[format!("{prefix}{k}")]) {
                    original[target] = json!(n);
                }
            }
            if prefix.is_empty()
                && let Some(md5) = post["md5"]
                    .as_str()
                    .filter(|s| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            {
                original["md5"] = json!(md5);
            }
        }
    }
    Ok((tags, original))
}
fn parse_response(data: &Value) -> Result<(String, &Value)> {
    let record = data.get("response").unwrap_or(data);
    ensure!(
        data["success"] != false && record["success"] != false,
        "搜图失败：{}",
        record["reason"]
    );
    let id = data
        .get("search_id")
        .or_else(|| record.get("search_id"))
        .context("缺少 search_id")?;
    ensure!(id.is_string() || id.is_number(), "无效 search_id");
    Ok((
        id.as_str()
            .map(String::from)
            .unwrap_or_else(|| id.to_string()),
        record,
    ))
}
fn candidates(client: &Client, base: &Url, path: &Path) -> Result<Vec<Value>> {
    let png = crate::search_thumbnail(path).map_err(|e| anyhow!("{e}"))?;
    let mut url = base.join("/post/similar.json")?;
    let host = base.host_str().context("缺少主机名")?;
    url.query_pairs_mut().append_pair("services", host);
    let response = client
        .post(url.clone())
        .json(&json!({"url":format!("data:image/png;base64,{}",STANDARD.encode(png))}))
        .send()?
        .error_for_status()?
        .json()?;
    let (mut id, mut data) = parse_response(&response)?;
    let retry;
    if data["error"]
        .as_array()
        .is_some_and(|v| !v.is_empty() && v.iter().all(|e| e["message"] == "Timed out"))
    {
        url.query_pairs_mut().append_pair("search_id", &id);
        retry = client.get(url).send()?.error_for_status()?.json()?;
        (id, data) = parse_response(&retry)?;
    }
    ensure!(
        data["error"].is_null() || data["error"].as_array().is_some_and(Vec::is_empty),
        "搜图服务返回错误：{}",
        data["error"]
    );
    if let Some(posts) = data["posts"].as_array() {
        let mut rows = vec![];
        let mut seen = HashSet::new();
        for p in posts {
            let Some(id) = positive(&p["id"]) else { break };
            let Some(src) = ["sample_url", "file_url", "preview_url"]
                .iter()
                .find_map(|k| link(base, p[k].as_str()))
            else {
                break;
            };
            if p["service"].as_str().is_some_and(|s| !s.is_empty()) || !seen.insert(id) {
                break;
            }
            rows.push(candidate(
                id.to_string(),
                base.join(&format!("/post/show/{id}"))?.into(),
                src,
                p,
            ));
        }
        if rows.len() == posts.len() {
            return Ok(rows);
        }
    }
    let mut page = base.join("/post/similar")?;
    page.query_pairs_mut()
        .append_pair("services", host)
        .append_pair("search_id", &id);
    html_candidates(
        &client
            .get(page.clone())
            .send()?
            .error_for_status()?
            .text()?,
        &page,
    )
}
pub(super) fn search_one(
    client: &Client,
    base: &Url,
    path: &Path,
    threshold: f64,
) -> Result<Evidence> {
    let candidates = candidates(client, base, path)?;
    let mut evidence = Evidence::default();
    if candidates.is_empty() {
        return Ok(evidence);
    }
    let source = fingerprint(path)?;
    for mut candidate in candidates {
        let mut row = json!({"postId":candidate["postId"],"postUrl":candidate["postUrl"],"imageUrl":candidate["imageUrl"],"similarity":null});
        let result = (|| -> Result<()> {
            let mut file = tempfile::NamedTempFile::new()?;
            client
                .get(candidate["imageUrl"].as_str().context("缺少候选图片")?)
                .send()?
                .error_for_status()?
                .copy_to(&mut file)?;
            let score = source.score(&fingerprint(file.path())?);
            row["similarity"] = json!(score);
            if score > threshold {
                let url = Url::parse(candidate["postUrl"].as_str().context("缺少图片页面")?)?;
                let (tags, original) = fetch_detail(client, &url)?;
                candidate["similarity"] = json!(score);
                candidate["tags"] = json!(tags);
                candidate["original"] = original;
                evidence.matches.push(candidate);
            }
            Ok(())
        })();
        if let Err(e) = result {
            row["error"] = json!(e.to_string());
        }
        evidence.candidates.push(row);
    }
    evidence.matches.sort_by(|a, b| {
        b["similarity"]
            .as_f64()
            .partial_cmp(&a["similarity"].as_f64())
            .unwrap()
    });
    Ok(evidence)
}
pub(super) fn fetch_detail(client: &Client, url: &Url) -> Result<(Tags, Value)> {
    let html = client.get(url.clone()).send()?.error_for_status()?.text()?;
    detail(&html, url)
}
