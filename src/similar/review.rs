use super::*;
use crate::review::{header, request_header, serve_image};
use std::io::Read;
use tiny_http::{Method, Response, Server};

pub(super) struct Decision {
    pub item: usize,
    pub candidate: Option<Value>,
}

struct Entry<'a> {
    index: usize,
    path: &'a str,
    candidates: Vec<&'a Value>,
}

fn entries(items: &[Value], all: bool) -> Vec<Entry<'_>> {
    items
        .iter()
        .enumerate()
        .filter_map(|(index, item)| {
            if item["status"] != "matched"
                || item["updatedAt"].is_string()
                || item["updateAvailable"] != true
            {
                return None;
            }
            let path = item["path"].as_str().or(item["sourcePath"].as_str())?;
            let matches = item["matches"]
                .as_array()
                .filter(|m| !m.is_empty())
                .map(Vec::as_slice)
                .unwrap_or(std::slice::from_ref(item));
            let candidates: Vec<_> = matches
                .iter()
                .filter(|c| reviewable(c) && (all || c["remoteLarger"] == true))
                .collect();
            (!candidates.is_empty()).then_some(Entry {
                index,
                path,
                candidates,
            })
        })
        .collect()
}

pub(super) fn open_browser(url: &str) {
    eprintln!("图片更新审核地址 {url}");
    if let Err(err) = open::that_detached(url) {
        eprintln!("请手动打开上面的网址：{err}");
    }
}

pub(super) fn choose(
    items: &[Value],
    all: bool,
    launch: impl FnOnce(&str),
) -> Result<Vec<Decision>> {
    let entries = entries(items, all);
    if entries.is_empty() {
        return Ok(vec![]);
    }
    let server = Server::http("127.0.0.1:0").map_err(|e| anyhow!("{e}"))?;
    let host = server.server_addr().to_string();
    let origin = format!("http://{host}");
    let key = uuid::Uuid::new_v4().to_string();
    let submit = format!("/{key}/finish");
    let rows: Vec<_> = entries.iter().map(|entry| {
        let candidates: Vec<_> = entry.candidates.iter().map(|c| json!({
            "preview": c["imageUrl"].as_str().or(c["original"]["url"].as_str()),
            "post": c["postUrl"], "size": report::size(&c["original"]),
            "score": c["similarity"]
        })).collect();
        json!({"path": entry.path, "size": report::size(&items[entry.index]["local"]), "candidates": candidates})
    }).collect();
    let data = json!({"items": rows, "submit": submit}).to_string();
    launch(&origin);
    for mut req in server.incoming_requests() {
        let url = req.url().to_owned();
        let mut result = None;
        let response = if request_header(&req, "Host") != Some(&host) {
            Response::from_string("").with_status_code(403)
        } else if req.method() == &Method::Get {
            match url.as_str() {
                "/" => Response::from_string(
                    include_str!("../review.html").replace("图片查重核验", "图片更新审核")
                        + include_str!("review.html"),
                )
                .with_header(header("Content-Type", "text/html; charset=utf-8")),
                "/data" => Response::from_string(&data)
                    .with_header(header("Content-Type", "application/json")),
                "/review.js" => Response::from_string(include_str!("review.js"))
                    .with_header(header("Content-Type", "text/javascript")),
                _ => {
                    if let Some(entry) = url
                        .strip_prefix("/image/")
                        .and_then(|s| s.parse::<usize>().ok())
                        .and_then(|i| entries.get(i))
                    {
                        if stamp(Path::new(entry.path)).is_none() {
                            let _ = req.respond(Response::empty(404));
                            continue;
                        }
                        if let Err(e) = serve_image(Path::new(entry.path), req) {
                            eprintln!("预览失败：{e}");
                        }
                        continue;
                    }
                    Response::from_string("").with_status_code(404)
                }
            }
        } else if req.method() == &Method::Post
            && url == submit
            && request_header(&req, "Origin") == Some(&origin)
        {
            let limit = 32 + entries.len() as u64 * 24;
            let choices =
                serde_json::from_reader::<_, Vec<Option<usize>>>(req.as_reader().take(limit));
            match choices
                .ok()
                .and_then(|choices| decisions(&entries, choices))
            {
                Some(selected) => {
                    result = Some(selected);
                    Response::from_string("选择已提交。更新结果请查看终端或搜图报告。")
                }
                None => Response::from_string("选择无效，请重新核对。").with_status_code(400),
            }
        } else {
            Response::from_string("").with_status_code(403)
        };
        let _ = req.respond(response
            .with_header(header("Cache-Control","no-store"))
            .with_header(header("Referrer-Policy","no-referrer"))
            .with_header(header("X-Content-Type-Options","nosniff"))
            .with_header(header("Content-Security-Policy","default-src 'self'; img-src 'self' https: http:; style-src 'unsafe-inline'; frame-ancestors 'none'; base-uri 'none'")));
        if let Some(selected) = result {
            return Ok(selected);
        }
    }
    Err(anyhow!("审核服务已关闭"))
}

fn decisions(entries: &[Entry], choices: Vec<Option<usize>>) -> Option<Vec<Decision>> {
    if entries.len() != choices.len() {
        return None;
    }
    entries
        .iter()
        .zip(choices)
        .map(|(entry, choice)| {
            let candidate = match choice {
                Some(i) => Some((*entry.candidates.get(i)?).clone()),
                None => None,
            };
            Some(Decision {
                item: entry.index,
                candidate,
            })
        })
        .collect()
}
