use super::*;
use crate::review::escape;
use std::io::Write;

fn output_path(p: &Path) -> Result<PathBuf> {
    let p = std::path::absolute(p)?;
    ensure!(!p.is_dir(), "报告路径不能是目录");
    let parent = p.parent().context("缺少父目录")?;
    fs::create_dir_all(parent)?;
    Ok(parent
        .canonicalize()?
        .join(p.file_name().context("缺少报告文件名")?))
}
pub(super) fn check_paths(json: &Path, html: &Path, images: &[PathBuf]) -> Result<()> {
    let json = output_path(json)?;
    let html = output_path(html)?;
    ensure!(
        json != html && !images.iter().any(|p| p == &json || p == &html),
        "报告与图片必须使用不同路径"
    );
    Ok(())
}
fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    let path = output_path(path)?;
    let mut f = NamedTempFile::new_in(path.parent().unwrap())?;
    f.write_all(bytes)?;
    f.persist(path)?;
    Ok(())
}
fn link(value: &Value, label: &str) -> String {
    value
        .as_str()
        .and_then(|s| Url::parse(s).ok())
        .filter(|u| matches!(u.scheme(), "http" | "https"))
        .map(|u| format!("<a href='{}'>{}</a>", escape(u.as_str()), label))
        .unwrap_or_default()
}
pub(super) fn size(v: &Value) -> String {
    let n = |k: &str| {
        v[k].as_u64()
            .map(|x| x.to_string())
            .unwrap_or_else(|| "?".into())
    };
    format!("{} × {} · {} B", n("width"), n("height"), n("bytes"))
}
pub(super) fn write(json: &Path, html: &Path, mut report: Value) -> Result<()> {
    let items = report["items"].as_array().context("报告缺少 items")?;
    let paths = items
        .iter()
        .filter_map(|v| v["path"].as_str())
        .map(output_image_path)
        .collect::<Result<Vec<_>>>()?;
    check_paths(json, html, &paths)?;
    let mut body = String::from(
        "<!doctype html><html lang='zh-CN'><meta charset=utf-8><title>搜图报告</title><style>body{font:15px system-ui;margin:2rem}table{border-collapse:collapse}td,th{border-bottom:1px solid #ccc;padding:.7rem;text-align:left}</style><h1>搜图报告</h1>",
    );
    body += &format!(
        "<p>阈值 {} · {}</p><table><tr>",
        report["threshold"],
        escape(report["generatedAt"].as_str().unwrap_or(""))
    );
    for heading in [
        "本地文件",
        "相似度",
        "作者与组织",
        "原作",
        "角色",
        "本地尺寸",
        "网站原图尺寸",
        "状态",
        "图片页面",
    ] {
        body += &format!("<th>{heading}</th>");
    }
    body += "</tr>";
    for i in items {
        let status = if i["updatedAt"].is_string() {
            "已更新高清图"
        } else if i["updateSkipped"] == true {
            "已选择不替换"
        } else if i["updateAvailable"] == true {
            "可更新高清图"
        } else if i["status"] == "matched" {
            "已匹配"
        } else if i["status"] == "error" {
            "搜图失败"
        } else {
            "没有超过阈值的结果"
        };
        let tags = |k: &str| {
            i["tags"][k]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(escape)
                .collect::<Vec<_>>()
                .join(", ")
        };
        let errors = std::iter::once(i)
            .chain(i["candidates"].as_array().into_iter().flatten())
            .filter_map(|r| r["error"].as_str())
            .map(escape)
            .collect::<Vec<_>>()
            .join(" · ");
        body += "<tr>";
        for cell in [
            escape(i["path"].as_str().unwrap_or("")),
            i["similarity"]
                .as_f64()
                .map(|n| format!("{n:.2}%"))
                .unwrap_or_else(|| "—".into()),
            tags("authors"),
            tags("origins"),
            tags("characters"),
            size(&i["local"]),
            format!(
                "{} {}",
                size(&i["original"]),
                link(&i["original"]["url"], "查看原图")
            ),
            format!("{status} {errors}"),
            link(&i["postUrl"], "图片页面"),
        ] {
            body += &format!("<td>{cell}</td>");
        }
        body += "</tr>";
    }
    body += "</table></html>";
    report["htmlPath"] = json!(output_path(html)?);
    atomic_write(json, &serde_json::to_vec_pretty(&report)?)?;
    atomic_write(html, body.as_bytes())
}
fn output_image_path(s: &str) -> Result<PathBuf> {
    let path = Path::new(s);
    Ok(path.canonicalize().unwrap_or(std::path::absolute(path)?))
}
fn update_item(
    item: &mut Value,
    client: &Client,
    options: ReviewOptions,
    threshold: f64,
) -> Result<()> {
    let path = PathBuf::from(
        item["path"]
            .as_str()
            .or(item["sourcePath"].as_str())
            .context("缺少路径")?,
    );
    let before = stamp(&path).context("本地路径不是普通文件")?;
    let local = info(&path)?;
    if let Some(hash) = item["sha256"].as_str() {
        ensure!(digest(&path)? == hash, "本地图片已变更");
    }
    let url = Url::parse(item["postUrl"].as_str().context("缺少图片页面")?)?;
    let (tags, original) = service::fetch_detail(client, &url)?;
    ensure!(tags.uncensored, "详情页缺少 uncensored 标签");
    let mut file = NamedTempFile::new_in(std::path::absolute(&path)?.parent().unwrap())?;
    client
        .get(original["url"].as_str().context("缺少原图地址")?)
        .send()?
        .error_for_status()?
        .copy_to(&mut file)?;
    let mut remote = info(file.path())?;
    if let Some(md5) = original["md5"].as_str() {
        let mut hash = md5::Md5::new();
        io::copy(&mut file.reopen()?, &mut hash)?;
        ensure!(
            format!("{:x}", hash.finalize()).eq_ignore_ascii_case(md5),
            "原图校验和不符"
        );
    } else {
        ensure!(
            fingerprint(&path)?.score(&fingerprint(file.path())?) > threshold,
            "下载图片与本地图不匹配"
        );
    }
    ensure!(
        options.all || larger(&local, &remote, options.size_threshold),
        "下载原图与本地图片的大小差距未超过 {}%",
        options.size_threshold
    );
    let hash = digest(file.path())?;
    let extensions = remote["extensions"].as_array().context("未知格式")?;
    let ext = extension(&path).to_lowercase();
    unchanged(&path, &before)?;
    let final_path = if extensions
        .iter()
        .any(|v| v.as_str() == ext.strip_prefix('.'))
    {
        file.persist(&path)?;
        path
    } else {
        let target = path.with_extension(
            extensions
                .first()
                .and_then(Value::as_str)
                .context("未知扩展名")?,
        );
        let temporary = file.into_temp_path();
        let new = move_unique(&temporary, &target)?;
        if let Err(e) = fs::remove_file(&path) {
            fs::remove_file(new)?;
            return Err(e.into());
        }
        new
    };
    remote["path"] = json!(final_path);
    item["path"] = json!(final_path);
    item["local"] = remote;
    item["original"] = original;
    item["sha256"] = json!(hash);
    item["remoteLarger"] = json!(false);
    item["updateAvailable"] = json!(false);
    item["updatedAt"] = json!(Utc::now().to_rfc3339());
    item.as_object_mut().unwrap().remove("error");
    Ok(())
}
// Reports produced before uncensored was recorded need the post tags once.
fn fill_missing_tags(items: &mut [Value], client: &Client) -> Result<usize> {
    let mut urls = std::collections::HashSet::new();
    for item in items
        .iter()
        .filter(|i| i["status"] == "matched" && i["updatedAt"].is_null())
    {
        for candidate in
            std::iter::once(item).chain(item["matches"].as_array().into_iter().flatten())
        {
            if candidate["tags"]["uncensored"].is_null()
                && let Some(url) = candidate["postUrl"].as_str()
            {
                urls.insert(url.to_owned());
            }
        }
    }
    if urls.is_empty() {
        return Ok(0);
    }
    let total = urls.len();
    let done = Mutex::new(0);
    let interactive = io::stderr().is_terminal();
    crate::show_progress("补全标签", 0, total, interactive);
    let pool = rayon::ThreadPoolBuilder::new().num_threads(4).build()?;
    let tags: HashMap<_, _> = pool.install(|| {
        urls.into_par_iter()
            .filter_map(|url| {
                let result = Url::parse(&url)
                    .map_err(anyhow::Error::from)
                    .and_then(|page| service::fetch_detail(client, &page));
                let mut done = done.lock().unwrap();
                *done += 1;
                crate::show_progress("补全标签", *done, total, interactive);
                match result {
                    Ok((tags, _)) => Some((url, json!(tags))),
                    Err(err) => {
                        eprintln!("读取标签失败 {url}：{err}");
                        None
                    }
                }
            })
            .collect()
    });
    let fill = |candidate: &mut Value| {
        if candidate["tags"]["uncensored"].is_null()
            && let Some(value) = candidate["postUrl"].as_str().and_then(|url| tags.get(url))
        {
            candidate["tags"] = value.clone();
        }
    };
    for item in items {
        fill(item);
        for candidate in item["matches"].as_array_mut().into_iter().flatten() {
            fill(candidate);
        }
    }
    Ok(total - tags.len())
}

pub fn update(path: &Path, html: Option<PathBuf>, options: ReviewOptions) -> Result<ExitCode> {
    update_with(path, html, options, review::open_browser)
}

pub(super) fn update_with(
    path: &Path,
    html: Option<PathBuf>,
    options: ReviewOptions,
    launch: impl FnOnce(&str),
) -> Result<ExitCode> {
    let mut report: Value = serde_json::from_reader(fs::File::open(path)?)?;
    if report.is_array() {
        report = json!({"version":1,"service":SERVICE,"threshold":96,"generatedAt":Utc::now().to_rfc3339(),"items":report});
    }
    let html = html
        .or_else(|| report["htmlPath"].as_str().map(PathBuf::from))
        .unwrap_or_else(|| {
            if path
                .extension()
                .is_some_and(|s| s.eq_ignore_ascii_case("json"))
            {
                path.with_extension("html")
            } else {
                let mut name = path.as_os_str().to_owned();
                name.push(".html");
                name.into()
            }
        });
    let threshold = report["threshold"].as_f64().unwrap_or(96.);
    let items = report["items"].as_array_mut().context("报告缺少 items")?;
    let images = items
        .iter()
        .filter_map(|i| i["path"].as_str().or(i["sourcePath"].as_str()))
        .map(output_image_path)
        .collect::<Result<Vec<_>>>()?;
    check_paths(path, &html, &images)?;
    let client = client()?;
    let missing_tags = fill_missing_tags(items, &client)?;
    let mut failed = 0;
    let mut updated = 0;
    for item in items.iter_mut() {
        assess_matches(item, options.size_threshold);
    }
    let decisions = review::choose(items, options.all, launch)?;
    let total = decisions.iter().filter(|d| d.candidate.is_some()).count();
    let interactive = io::stderr().is_terminal();
    if total > 0 {
        crate::show_progress("替换", 0, total, interactive);
    }
    for decision in decisions {
        let item = &mut items[decision.item];
        let Some(candidate) = decision.candidate else {
            item["updateSkipped"] = json!(true);
            item.as_object_mut().unwrap().remove("error");
            continue;
        };
        let mut selected = item.clone();
        for key in ["postUrl", "tags", "similarity", "original", "remoteLarger"] {
            selected[key] = candidate[key].clone();
        }
        selected.as_object_mut().unwrap().remove("updateSkipped");
        match update_item(&mut selected, &client, options, threshold) {
            Ok(()) => {
                *item = selected;
                updated += 1;
            }
            Err(e) => {
                failed += 1;
                item["error"] = json!(format!("{}：{e}", candidate["postUrl"]));
            }
        }
        crate::show_progress("替换", updated + failed, total, interactive);
    }
    eprintln!("高清图更新 {updated} 张，失败 {failed} 张");
    write(path, &html, report)?;
    Ok(if failed > 0 || missing_tags > 0 {
        ExitCode::from(2)
    } else {
        ExitCode::SUCCESS
    })
}
