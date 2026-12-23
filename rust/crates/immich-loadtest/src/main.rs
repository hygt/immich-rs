use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

struct Args {
    url: String,
    email: String,
    password: String,
    assets: usize,
    concurrency: usize,
    asset_file: String,
    mode: String,
    duration: u64,
    read_ops: usize,
    min_assets: i64,
}

fn usage() -> &'static str {
    "Usage: immich-loadtest [options]\n\
     \n\
     Options:\n\
       --url <url>             API base URL (default http://127.0.0.1:2285/api)\n\
       --email <email>         Admin email used for signup/login (default bench@immich.local)\n\
       --password <password>   Admin password (default password)\n\
       --assets <n>            Number of assets to upload (default 100)\n\
       --concurrency <n>       Concurrent workers (default 8)\n\
       --asset-file <path>     Source image copied with unique trailing bytes (default ../e2e/test-assets/albums/nature/silver_fir.jpg)\n\
       --mode <upload|mixed|verify>  Workload mode (default upload)\n\
       --duration <secs>       Mixed-mode soak duration after uploads (default 0)\n\
       --read-ops <n>          Extra read operations per worker in mixed mode (default 20)\n\
       --help"
}

fn parse_args() -> Result<Args, String> {
    let mut args = Args {
        url: "http://127.0.0.1:2285/api".to_string(),
        email: "bench@immich.local".to_string(),
        password: "password".to_string(),
        assets: 100,
        concurrency: 8,
        asset_file: "../e2e/test-assets/albums/nature/silver_fir.jpg".to_string(),
        mode: "upload".to_string(),
        duration: 0,
        read_ops: 20,
        min_assets: 0,
    };
    let mut iter = std::env::args().skip(1);
    while let Some(arg) = iter.next() {
        let mut value = || {
            iter.next()
                .ok_or_else(|| format!("{arg} requires a value"))
        };
        match arg.as_str() {
            "--url" => args.url = value()?,
            "--email" => args.email = value()?,
            "--password" => args.password = value()?,
            "--assets" => args.assets = value()?.parse().map_err(|_| "invalid --assets")?,
            "--concurrency" => args.concurrency = value()?.parse::<usize>().map_err(|_| "invalid --concurrency")?.max(1),
            "--asset-file" => args.asset_file = value()?,
            "--mode" => args.mode = value()?,
            "--duration" => args.duration = value()?.parse().map_err(|_| "invalid --duration")?,
            "--read-ops" => args.read_ops = value()?.parse().map_err(|_| "invalid --read-ops")?,
            "--min-assets" => args.min_assets = value()?.parse().map_err(|_| "invalid --min-assets")?,
            "--help" | "-h" => {
                println!("{}", usage());
                std::process::exit(0);
            }
            other => return Err(format!("Unknown argument: {other}\n\n{}", usage())),
        }
    }
    args.url = args.url.trim_end_matches('/').to_string();
    if !matches!(args.mode.as_str(), "upload" | "mixed" | "verify") {
        return Err("--mode must be upload, mixed, or verify".to_string());
    }
    Ok(args)
}

fn make_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(120)))
        .timeout_connect(Some(Duration::from_secs(10)))
        .build()
        .new_agent()
}

fn request(
    agent: &ureq::Agent,
    method: &str,
    url: &str,
    token: Option<&str>,
    content_type: Option<&str>,
    body: Vec<u8>,
) -> Result<(u16, String), String> {
    let mut builder = ureq::http::Request::builder().method(method).uri(url);
    if let Some(token) = token {
        builder = builder.header("Authorization", format!("Bearer {token}"));
    }
    if let Some(content_type) = content_type {
        builder = builder.header("Content-Type", content_type);
    }
    let mut response = if body.is_empty() && matches!(method, "GET" | "HEAD") {
        let request = builder.body(()).map_err(|error| error.to_string())?;
        agent.run(request).map_err(|error| error.to_string())?
    } else {
        let request = builder.body(body).map_err(|error| error.to_string())?;
        agent.run(request).map_err(|error| error.to_string())?
    };
    let status = response.status().as_u16();
    let text = response
        .body_mut()
        .read_to_string()
        .unwrap_or_default();
    Ok((status, text))
}

fn json_request(
    agent: &ureq::Agent,
    method: &str,
    url: &str,
    token: Option<&str>,
    body: Option<&Value>,
) -> Result<(u16, Value), String> {
    let bytes = body
        .map(|value| serde_json::to_vec(value).unwrap_or_default())
        .unwrap_or_default();
    let (status, text) = request(
        agent,
        method,
        url,
        token,
        if body.is_some() {
            Some("application/json")
        } else {
            None
        },
        bytes,
    )?;
    let value = serde_json::from_str(&text).unwrap_or(Value::Null);
    Ok((status, value))
}

fn login(agent: &ureq::Agent, args: &Args) -> Result<String, String> {
    let signup = json!({
        "email": args.email,
        "password": args.password,
        "name": "Bench Admin",
    });
    let _ = json_request(agent, "POST", &format!("{}/auth/admin-sign-up", args.url), None, Some(&signup));
    let login_body = json!({ "email": args.email, "password": args.password });
    let (status, body) = json_request(
        agent,
        "POST",
        &format!("{}/auth/login", args.url),
        None,
        Some(&login_body),
    )?;
    if status != 201 && status != 200 {
        return Err(format!("login failed with status {status}: {body}"));
    }
    body.get("accessToken")
        .and_then(Value::as_str)
        .map(ToString::to_string)
        .ok_or_else(|| format!("login response missing accessToken: {body}"))
}

fn build_multipart(
    filename: &str,
    bytes: &[u8],
    created: &str,
    modified: &str,
) -> (String, Vec<u8>) {
    let boundary = format!("----immich-loadtest-{}", filename);
    let mut body = Vec::with_capacity(bytes.len() + 512);
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"assetData\"; filename=\"{filename}\"\r\nContent-Type: image/jpeg\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(bytes);
    body.extend_from_slice(
        format!(
            "\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"fileCreatedAt\"\r\n\r\n{created}\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"fileModifiedAt\"\r\n\r\n{modified}\r\n--{boundary}--\r\n"
        )
        .as_bytes(),
    );
    (format!("multipart/form-data; boundary={boundary}"), body)
}

fn upload_one(
    agent: &ureq::Agent,
    args: &Args,
    token: &str,
    base: &[u8],
    seq: usize,
) -> Result<(String, String), String> {
    let filename = format!("bench_{seq:06}.jpg");
    let mut bytes = base.to_vec();
    bytes.extend_from_slice(format!("\nBENCH-{seq:06}-{}\n", std::process::id()).as_bytes());
    let month = (seq % 12) + 1;
    let day = (seq % 28) + 1;
    let created = format!("2024-{month:02}-{day:02}T12:00:00.000Z");
    let (content_type, body) = build_multipart(&filename, &bytes, &created, &created);
    let (status, text) = request(
        agent,
        "POST",
        &format!("{}/assets", args.url),
        Some(token),
        Some(&content_type),
        body,
    )?;
    if status != 201 && status != 200 {
        return Err(format!("upload status {status}: {text}"));
    }
    let value: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    let id = value
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| format!("upload missing id: {text}"))?
        .to_string();
    let upload_status = value
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_string();
    Ok((id, upload_status))
}

fn wait_for_queues(
    agent: &ureq::Agent,
    args: &Args,
    token: &str,
    timeout: Duration,
) -> Result<(bool, i64, i64), String> {
    let start = Instant::now();
    loop {
        let (status, body) = json_request(
            agent,
            "GET",
            &format!("{}/jobs", args.url),
            Some(token),
            None,
        )?;
        if status != 200 {
            return Err(format!("queues request failed {status}: {body}"));
        }
        let mut active = 0i64;
        let mut waiting = 0i64;
        let mut failed = 0i64;
        if let Some(map) = body.as_object() {
            for queue in map.values() {
                let counts = &queue["jobCounts"];
                active += counts["active"].as_i64().unwrap_or(0);
                waiting += counts["waiting"].as_i64().unwrap_or(0);
                failed += counts["failed"].as_i64().unwrap_or(0);
            }
        }
        if active == 0 && waiting == 0 {
            return Ok((true, failed, start.elapsed().as_millis() as i64));
        }
        if start.elapsed() > timeout {
            return Ok((false, failed, start.elapsed().as_millis() as i64));
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn mixed_ops(
    agent: &ureq::Agent,
    args: &Args,
    token: &str,
    ids: &[String],
    duration_secs: u64,
    read_ops: usize,
) -> (usize, usize, usize, usize) {
    let mut reads = 0usize;
    let mut writes = 0usize;
    let mut read_errors = 0usize;
    let mut write_errors = 0usize;
    if ids.is_empty() {
        return (0, 0, 0, 0);
    }
    let deadline = if duration_secs > 0 {
        Some(Instant::now() + Duration::from_secs(duration_secs))
    } else {
        None
    };
    let mut index = 0usize;
    loop {
        for _ in 0..read_ops {
            if let Some(deadline) = deadline {
                if Instant::now() >= deadline {
                    break;
                }
            }
            let id = &ids[index % ids.len()];
            index += 1;
            let checks = [
                (
                    "GET",
                    format!("{}/assets/{}", args.url, id),
                    None,
                ),
                ("GET", format!("{}/timeline/buckets", args.url), None),
                (
                    "POST",
                    format!("{}/search/metadata", args.url),
                    Some(json!({ "size": 5, "page": 1 })),
                ),
            ];
            for (method, url, body) in checks {
                match json_request(agent, method, &url, Some(token), body.as_ref()) {
                    Ok((status, _)) if (200..300).contains(&status) => reads += 1,
                    _ => read_errors += 1,
                }
            }
            let id = &ids[index % ids.len()];
            let update = json!({ "isFavorite": index % 2 == 0 });
            match json_request(
                agent,
                "PUT",
                &format!("{}/assets/{}", args.url, id),
                Some(token),
                Some(&update),
            ) {
                Ok((status, _)) if (200..300).contains(&status) => writes += 1,
                _ => write_errors += 1,
            }
            if deadline.is_none() {
                break;
            }
        }
        match deadline {
            Some(deadline) if Instant::now() < deadline => {}
            _ => break,
        }
    }
    (reads, writes, read_errors, write_errors)
}

fn main() {
    let args = match parse_args() {
        Ok(args) => args,
        Err(error) => {
            eprintln!("immich-loadtest: {error}");
            std::process::exit(2);
        }
    };
    let agent = make_agent();
    let token = match login(&agent, &args) {
        Ok(token) => token,
        Err(error) => {
            eprintln!("immich-loadtest: {error}");
            std::process::exit(2);
        }
    };
    let mut uploaded = 0usize;
    let mut duplicates = 0usize;
    let mut upload_errors = 0usize;
    let mut upload_seconds = 0.0f64;
    let mut asset_ids: Vec<String> = Vec::new();
    if args.mode != "verify" {
        let base = match std::fs::read(&args.asset_file) {
            Ok(bytes) => bytes,
            Err(error) => {
                eprintln!("immich-loadtest: failed to read asset file {}: {error}", args.asset_file);
                std::process::exit(2);
            }
        };
        let next = Arc::new(AtomicUsize::new(1));
        let ids = Arc::new(Mutex::new(Vec::<String>::new()));
        let base = Arc::new(base);
        let start = Instant::now();
        let mut handles = Vec::new();
        for _ in 0..args.concurrency {
            let agent = agent.clone();
            let token = token.clone();
            let base = Arc::clone(&base);
            let next = Arc::clone(&next);
            let ids = Arc::clone(&ids);
            let args_assets = args.assets;
            let url = args.url.clone();
            let asset_file = args.asset_file.clone();
            handles.push(std::thread::spawn(move || {
                let local_args = Args {
                    url,
                    email: String::new(),
                    password: String::new(),
                    assets: args_assets,
                    concurrency: 1,
                    asset_file,
                    mode: "upload".to_string(),
                    duration: 0,
                    read_ops: 0,
                    min_assets: 0,
                };
                let mut uploaded = 0usize;
                let mut duplicates = 0usize;
                let mut errors = 0usize;
                loop {
                    let seq = next.fetch_add(1, Ordering::SeqCst);
                    if seq > args_assets {
                        break;
                    }
                    match upload_one(&agent, &local_args, &token, &base, seq) {
                        Ok((id, status)) => {
                            if status == "duplicate" {
                                duplicates += 1;
                            } else {
                                uploaded += 1;
                            }
                            ids.lock().unwrap().push(id);
                        }
                        Err(_) => errors += 1,
                    }
                }
                (uploaded, duplicates, errors)
            }));
        }
        for handle in handles {
            let (u, d, e) = handle.join().unwrap_or((0, 0, 1));
            uploaded += u;
            duplicates += d;
            upload_errors += e;
        }
        upload_seconds = start.elapsed().as_secs_f64();
        asset_ids = ids.lock().unwrap().clone();
    }
    let mut queue_ok = true;
    let mut failed_jobs = 0i64;
    let mut queue_ms = 0i64;
    if args.mode != "verify" {
        match wait_for_queues(&agent, &args, &token, Duration::from_secs(300)) {
            Ok((ok, failed, ms)) => {
                queue_ok = ok;
                failed_jobs = failed;
                queue_ms = ms;
            }
            Err(error) => {
                eprintln!("immich-loadtest: {error}");
                std::process::exit(1);
            }
        }
    }
    let stats_request = json_request(
        &agent,
        "GET",
        &format!("{}/assets/statistics", args.url),
        Some(&token),
        None,
    );
    let total_assets = stats_request
        .as_ref()
        .ok()
        .and_then(|(_, body)| body.get("total").and_then(Value::as_i64));
    let timeline_start = Instant::now();
    let timeline = json_request(
        &agent,
        "GET",
        &format!("{}/timeline/buckets", args.url),
        Some(&token),
        None,
    );
    let timeline_ms = timeline_start.elapsed().as_millis() as i64;
    let timeline_buckets = timeline
        .as_ref()
        .ok()
        .and_then(|(_, body)| body.as_array().map(|items| items.len()));
    let search_start = Instant::now();
    let search = json_request(
        &agent,
        "POST",
        &format!("{}/search/metadata", args.url),
        Some(&token),
        Some(&json!({ "size": 1, "page": 1 })),
    );
    let search_ms = search_start.elapsed().as_millis() as i64;
    let search_total = search
        .as_ref()
        .ok()
        .and_then(|(_, body)| body.pointer("/assets/total").and_then(Value::as_i64));
    let (read_ops, write_ops, read_errors, write_errors) = if args.mode == "mixed" && !asset_ids.is_empty() {
        let ids = Arc::new(asset_ids.clone());
        let mut handles = Vec::new();
        for _ in 0..args.concurrency {
            let agent = agent.clone();
            let token = token.clone();
            let ids = Arc::clone(&ids);
            let url = args.url.clone();
            let duration = args.duration;
            let read_ops = args.read_ops;
            handles.push(std::thread::spawn(move || {
                let thread_args = Args {
                    url,
                    email: String::new(),
                    password: String::new(),
                    assets: 0,
                    concurrency: 1,
                    asset_file: String::new(),
                    mode: "mixed".to_string(),
                    duration,
                    read_ops,
                    min_assets: 0,
                };
                let ids_slice = ids.clone();
                mixed_ops(&agent, &thread_args, &token, &ids_slice, duration, read_ops)
            }));
        }
        let mut reads = 0usize;
        let mut writes = 0usize;
        let mut rerr = 0usize;
        let mut werr = 0usize;
        for handle in handles {
            if let Ok((r, w, re, we)) = handle.join() {
                reads += r;
                writes += w;
                rerr += re;
                werr += we;
            }
        }
        (reads, writes, rerr, werr)
    } else {
        (0, 0, 0, 0)
    };
    let summary = json!({
        "mode": args.mode,
        "url": args.url,
        "assetsRequested": args.assets,
        "concurrency": args.concurrency,
        "uploaded": uploaded,
        "duplicates": duplicates,
        "uploadErrors": upload_errors,
        "uploadSeconds": (upload_seconds * 1000.0).round() / 1000.0,
        "assetsPerSecond": if upload_seconds > 0.0 { ((uploaded as f64 / upload_seconds) * 100.0).round() / 100.0 } else { 0.0 },
        "queueOk": queue_ok,
        "queueSeconds": queue_ms as f64 / 1000.0,
        "failedJobs": failed_jobs,
        "totalAssets": total_assets,
        "timelineBuckets": timeline_buckets,
        "timelineMs": timeline_ms,
        "searchTotal": search_total,
        "searchMs": search_ms,
        "readOps": read_ops,
        "writeOps": write_ops,
        "readErrors": read_errors,
        "writeErrors": write_errors,
    });
    println!("{}", serde_json::to_string_pretty(&summary).unwrap_or_default());
    if upload_errors > 0
        || read_errors > 0
        || write_errors > 0
        || !queue_ok
        || total_assets.unwrap_or(0) < args.min_assets
    {
        std::process::exit(1);
    }
}
