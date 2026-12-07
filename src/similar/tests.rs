use super::*;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use tiny_http::{Response, Server};

fn ppm(size: usize) -> Vec<u8> {
    let mut bytes = format!("P6\n{size} {size}\n255\n").into_bytes();
    bytes.extend([120, 40, 180].repeat(size * size));
    bytes
}
fn submit_choices(choices: Vec<Option<usize>>) -> impl FnOnce(&str) {
    move |origin| {
        let origin = origin.to_owned();
        std::thread::spawn(move || {
            let client = Client::builder().no_proxy().build().unwrap();
            let data: Value = client
                .get(format!("{origin}/data"))
                .send()
                .unwrap()
                .json()
                .unwrap();
            let url = format!("{origin}{}", data["submit"].as_str().unwrap());
            client
                .post(url)
                .header("Origin", origin)
                .json(&choices)
                .send()
                .unwrap()
                .error_for_status()
                .unwrap();
        });
    }
}
#[test]
fn parser_prefers_lossless_original_and_full_size_metadata() {
    let page = Url::parse("https://yande.re/post/show/123").unwrap();
    let metadata = r#"<script>Post.register_resp({"posts":[{"id":123,"file_url":"/full.png","width":2000,"height":3000,"file_size":4500000,"md5":"12345678901234567890123456789012"}]});</script>"#;
    for sidebar in [
        r#"<a id="highres-show" href="/jpeg/full.jpg"></a><a id="png" href="/full.png"></a>"#,
        r#"<a id="highres" href="/sample/display.jpg"></a>"#,
    ] {
        let (_, orig) = service::detail(
            &format!("{metadata}<div class='sidebar'>{sidebar}</div>"),
            &page,
        )
        .unwrap();
        assert_eq!(orig["url"], "https://yande.re/full.png");
        assert_eq!(orig["width"], 2000);
        assert_eq!(orig["bytes"], 4500000);
        assert!(orig["md5"].is_string());
    }
    let local = json!({"width":100,"height":100,"bytes":1000});
    for (w, h, size, expected) in [
        (105, 105, 1000, false),
        (110, 110, 1000, true),
        (100, 100, 1200, true),
        (94, 94, 5000, true),
    ] {
        assert_eq!(
            larger(&local, &json!({"width":w,"height":h,"bytes":size}), 15.),
            expected
        );
    }
}
#[test]
fn searches_retries_caches_renames_and_updates_with_verified_downloads() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let server = Arc::new(Server::http("127.0.0.1:0").unwrap());
    let base = format!("http://{}", server.server_addr());
    let uploads = Arc::new(AtomicUsize::new(0));
    let corrupt = Arc::new(AtomicBool::new(true));
    let server_copy = server.clone();
    let count = uploads.clone();
    let broken = corrupt.clone();
    let worker = std::thread::spawn(move || {
        while let Ok(req) = server_copy.recv() {
            let path = req.url().to_owned();
            let body = if req.method() == &tiny_http::Method::Post {
                count.fetch_add(1, Ordering::SeqCst);
                br#"{"response":{"search_id":"x","error":[{"message":"Timed out"}]}}"#.to_vec()
            } else if path.starts_with("/post/similar.json") && path.contains("search_id=x") {
                br#"{"response":{"search_id":"x"}}"#.to_vec()
            } else if path.starts_with("/post/similar?") {
                br#"<a href="/post/show/123"><img src="/preview.png"></a>"#.to_vec()
            } else if path == "/preview.png" {
                ppm(32)
            } else if path == "/post/show/123" {
                br#"<ul><li class="tag-type-artist"><a href="/post?tags=artist%3Aexample">example</a></li><li class="tag-type-circle"><a href="/post?tags=studio">studio</a></li><li class="tag-type-general"><a href="/post?tags=uncensored">uncensored</a></li></ul><div class="sidebar"><div id="stats"><li>Size: 64x64</li></div><a id="highres" href="/full.ppm"></a></div>"#.to_vec()
            } else if path == "/post/show/456" {
                br#"<li class="tag-type-general"><a href="/post?tags=uncensored">uncensored</a></li><div class="sidebar"><a id="highres" href="/other.ppm"></a></div>"#.to_vec()
            } else if path == "/other.ppm" {
                ppm(96)
            } else if path == "/full.ppm" && !broken.load(Ordering::SeqCst) {
                ppm(64)
            } else {
                b"invalid".to_vec()
            };
            let _ = req.respond(Response::from_data(body));
        }
    });
    let path = root.join("photo.ppm");
    fs::write(&path, ppm(32))?;
    let db = Connection::open_in_memory()?;
    db.execute_batch(
        "CREATE TABLE searches(key TEXT PRIMARY KEY, expires INTEGER, evidence TEXT)",
    )?;
    let mut search = Search {
        client: client()?,
        base: Url::parse(&base)?,
        db: Some(Mutex::new(db)),
        shared: Mutex::default(),
        refresh: false,
        threshold: 96.,
    };
    let mut item = search.item(&path, 15.);
    assert_eq!(item["status"], "matched", "{item}");
    assert_eq!(item["similarity"], 100.0);
    assert_eq!(item["updateAvailable"], true);
    let copy = root.join("copy.ppm");
    fs::copy(&path, &copy)?;
    search.shared.lock().unwrap().clear();
    assert_eq!(search.item(&copy, 15.)["status"], "matched");
    assert_eq!(uploads.load(Ordering::SeqCst), 1);
    search.shared.lock().unwrap().clear();
    search.refresh = true;
    assert_eq!(search.item(&copy, 15.)["status"], "matched");
    assert_eq!(uploads.load(Ordering::SeqCst), 2);
    search.shared.lock().unwrap().clear();
    search.refresh = false;
    search
        .db
        .as_ref()
        .unwrap()
        .lock()
        .unwrap()
        .execute("UPDATE searches SET expires=0", [])?;
    assert_eq!(search.item(&copy, 15.)["status"], "matched");
    assert_eq!(uploads.load(Ordering::SeqCst), 3);
    rename_match(&mut item)?;
    let renamed = PathBuf::from(item["path"].as_str().unwrap());
    assert!(!path.exists());
    assert!(
        renamed
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("[example,studio]()")
    );
    let json = root.join("report.json");
    let html = root.join("report.html");
    report::write(&json, &html, json!({"items":[item],"threshold":96}))?;
    assert!(fs::read_to_string(&html)?.contains("可更新高清图"));
    assert_eq!(
        report::update_with(
            &json,
            None,
            ReviewOptions {
                all: false,
                size_threshold: 15.
            },
            submit_choices(vec![Some(0)])
        )?,
        ExitCode::from(2)
    );
    assert_eq!(fs::read(&renamed)?, ppm(32));
    corrupt.store(false, Ordering::SeqCst);
    let mut multi: Value = serde_json::from_reader(fs::File::open(&json)?)?;
    let item = &mut multi["items"][0];
    item["matches"][0]["tags"]
        .as_object_mut()
        .unwrap()
        .remove("uncensored");
    let mut second = item["matches"][0].clone();
    second["postUrl"] = json!(format!("{base}/post/show/456"));
    let mut hidden = second.clone();
    hidden["tags"]["uncensored"] = json!(false);
    hidden["postUrl"] = json!(format!("{base}/hidden"));
    item["matches"].as_array_mut().unwrap().push(hidden);
    item["matches"].as_array_mut().unwrap().push(second);
    item["matches"][0]["remoteLarger"] = json!(false);
    let mut keep = item.clone();
    keep["path"] = json!(copy);
    multi["items"].as_array_mut().unwrap().push(keep);
    report::write(&json, &html, multi)?;
    assert_eq!(
        report::update_with(
            &json,
            None,
            ReviewOptions {
                all: false,
                size_threshold: 15.
            },
            submit_choices(vec![Some(1), None])
        )?,
        ExitCode::SUCCESS
    );
    assert_eq!(fs::read(&renamed)?, ppm(96));
    assert_eq!(fs::read(&copy)?, ppm(32));
    let result: Value = serde_json::from_reader(fs::File::open(&json)?)?;
    assert_eq!(
        result["items"][0]["postUrl"],
        format!("{base}/post/show/456")
    );
    assert_eq!(result["items"][1]["updateSkipped"], true);
    assert!(fs::read_to_string(&html)?.contains("已更新高清图"));
    // Exercise the CLI defaults end to end with the same service responses.
    for search_only in [true, false] {
        use clap::Parser;
        let path = root.join("one-command.ppm");
        fs::write(&path, ppm(32))?;
        let mut args = vec![
            "image-finder",
            "similar",
            path.to_str().unwrap(),
            "--json",
            json.to_str().unwrap(),
            "--html",
            html.to_str().unwrap(),
        ];
        if search_only {
            args.push("--search-only");
        }
        let crate::Commands::Similar(opts) = crate::Cli::try_parse_from(args)?.command else {
            unreachable!()
        };
        assert_eq!(
            search_at(opts, &base, None, |origin| {
                assert!(!search_only);
                submit_choices(vec![Some(0)])(origin);
            })?,
            ExitCode::SUCCESS
        );
        let report: Value = serde_json::from_reader(fs::File::open(&json)?)?;
        let item = &report["items"][0];
        assert_eq!(item["updatedAt"].is_null(), search_only);
        assert_eq!(
            fs::read(item["path"].as_str().unwrap())?,
            ppm(if search_only { 32 } else { 64 })
        );
    }
    server.unblock();
    worker.join().unwrap();
    Ok(())
}

#[test]
fn all_respects_report_size_threshold_even_with_stale_flags() -> Result<()> {
    use clap::Parser;
    let crate::Commands::Similar(opts) = crate::Cli::try_parse_from([
        "image-finder",
        "similar",
        "report.json",
        "--all",
        "--size-threshold",
        "15.5",
    ])?
    .command
    else {
        unreachable!()
    };
    let mut item = json!({
        "status":"matched", "path":"local.png", "local":{"bytes":845},
        "matches":[{"postUrl":"first","tags":{"uncensored":true},"original":{"url":"/a","bytes":900}},
                   {"postUrl":"second","tags":{"uncensored":true},"original":{"url":"/b","bytes":1000},"remoteLarger":true}],
        "updateAvailable":true
    });
    assess_matches(&mut item, opts.review.size_threshold);
    assert_eq!(item["updateAvailable"], false); // Exactly 15.5% smaller.
    assert!(
        review::choose(std::slice::from_ref(&item), opts.review.all, |_| panic!(
            "unexpected review"
        ))?
        .is_empty()
    );
    assess_matches(&mut item, 15.);
    assert_eq!(item["updateAvailable"], true);
    assert_eq!(item["matches"][0]["remoteLarger"], false);
    assert_eq!(item["matches"][1]["remoteLarger"], true);
    Ok(())
}
