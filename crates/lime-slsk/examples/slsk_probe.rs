//! Manual live test for lime-slsk.
//!
//! Credentials come ONLY from the environment (never args, files or logs):
//!   LIME_SLSK_USER, LIME_SLSK_PASS
//!
//! Usage:
//!   cargo run -p lime-slsk --release --example slsk_probe -- "artist album" \
//!       [--wait 15] [--lossless] [--top 20] [--download DIR [--pick N]] \
//!       [--server host:port] [--port 2234] [--upnp] [--timeout 900]

use std::path::PathBuf;
use std::time::{Duration, Instant};

use lime_slsk::search::{rank, Filter, Preferences};
use lime_slsk::{Client, ClientConfig, Event, Password};

struct Args {
    query: String,
    wait: u64,
    lossless: bool,
    top: usize,
    download: Option<PathBuf>,
    pick: usize,
    server: Option<String>,
    port: u16,
    upnp: bool,
    timeout: u64,
}

fn parse_args() -> Result<Args, String> {
    let mut a = Args {
        query: String::new(),
        wait: 15,
        lossless: false,
        top: 20,
        download: None,
        pick: 0,
        server: None,
        port: 2234,
        upnp: false,
        timeout: 900,
    };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        let mut val = |name: &str| it.next().ok_or(format!("{name} needs a value"));
        match arg.as_str() {
            "--wait" => a.wait = val("--wait")?.parse().map_err(|_| "bad --wait")?,
            "--lossless" => a.lossless = true,
            "--top" => a.top = val("--top")?.parse().map_err(|_| "bad --top")?,
            "--download" => a.download = Some(PathBuf::from(val("--download")?)),
            "--pick" => a.pick = val("--pick")?.parse().map_err(|_| "bad --pick")?,
            "--server" => a.server = Some(val("--server")?),
            "--port" => a.port = val("--port")?.parse().map_err(|_| "bad --port")?,
            "--upnp" => a.upnp = true,
            "--timeout" => a.timeout = val("--timeout")?.parse().map_err(|_| "bad --timeout")?,
            s if s.starts_with("--") => return Err(format!("unknown option {s}")),
            s => {
                if !a.query.is_empty() {
                    a.query.push(' ');
                }
                a.query.push_str(s);
            }
        }
    }
    if a.query.is_empty() {
        return Err("missing search query".into());
    }
    Ok(a)
}

fn mb(b: u64) -> f64 {
    b as f64 / 1_048_576.0
}

fn main() {
    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("error: {e}");
            eprintln!("usage: slsk_probe <query> [--wait S] [--lossless] [--top N] [--download DIR [--pick N]] [--server H:P] [--port P] [--upnp] [--timeout S]");
            std::process::exit(2);
        }
    };
    let (Ok(user), Ok(pass)) = (
        std::env::var("LIME_SLSK_USER"),
        std::env::var("LIME_SLSK_PASS"),
    ) else {
        eprintln!("set LIME_SLSK_USER and LIME_SLSK_PASS in the environment");
        std::process::exit(2);
    };
    let mut cfg = ClientConfig::new(user, Password::new(pass));
    if let Some(s) = args.server.clone() {
        cfg.server = s;
    }
    cfg.listen_port = args.port;
    cfg.upnp = args.upnp;
    if let Some(d) = &args.download {
        cfg.download_dir = d.clone();
        cfg.incomplete_dir = d.join(".incomplete");
    }
    // Debug output of the config masks the password.
    println!("connecting to {} as {:?} ...", cfg.server, cfg.username);

    let client = match Client::connect(cfg) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("login failed: {e}");
            std::process::exit(1);
        }
    };
    println!("listening on port {}", client.listen_port());

    let token = client.search(&args.query);
    println!("searching {:?} for {}s ...", args.query, args.wait);
    let end = Instant::now() + Duration::from_secs(args.wait);
    while Instant::now() < end {
        if let Some(e) = client.next_event(Duration::from_millis(200)) {
            match e {
                Event::LoggedIn {
                    greeting, own_ip, ..
                } => {
                    println!("logged in (ip {own_ip}); server says: {}", greeting.trim())
                }
                Event::PortMapping { detail, .. } => println!("{detail}"),
                Event::Disconnected { reason } => {
                    eprintln!("disconnected: {reason}");
                    std::process::exit(1);
                }
                _ => {}
            }
        }
    }
    let responses = client.search_responses(token);
    let files: usize = responses.iter().map(|r| r.files.len()).sum();
    println!("{} responses, {} files", responses.len(), files);

    let mut groups = client.grouped_results(token);
    if args.lossless {
        groups = Filter {
            lossless_only: true,
            ..Default::default()
        }
        .apply(groups);
    }
    let ranked = rank(groups, &Preferences::default());
    for (i, r) in ranked.iter().take(args.top).enumerate() {
        let c = &r.candidate;
        println!(
            "[{i:2}] {:6.1} {:<20} {:>3} tracks {:>5} {:8.1} MB slot:{} queue:{:<4} {:>6} KB/s  {}",
            r.score,
            c.user,
            c.track_count(),
            c.dominant_ext().unwrap_or_default(),
            mb(c.total_size()),
            if c.free_slot { "Y" } else { "n" },
            c.queue_length,
            c.avg_speed / 1024,
            c.dir
        );
    }

    let Some(dest) = args.download else {
        client.shutdown();
        return;
    };
    let Some(pick) = ranked.get(args.pick) else {
        eprintln!("no result #{} to download", args.pick);
        client.shutdown();
        std::process::exit(1);
    };
    let cand = pick.candidate.clone();
    println!("browsing {}:{} ...", cand.user, cand.dir);
    let bt = client.browse_folder(&cand.user, &cand.dir);
    let mut folder = None;
    let end = Instant::now() + Duration::from_secs(30);
    while Instant::now() < end && folder.is_none() {
        match client.next_event(Duration::from_millis(200)) {
            Some(Event::FolderContents { token, folders, .. }) if token == bt => {
                folder = folders.into_iter().next();
            }
            Some(Event::PeerUnreachable { user }) if user == cand.user => break,
            _ => {}
        }
    }
    let ids = match folder {
        Some(f) if !f.files.is_empty() => {
            println!("folder has {} files", f.files.len());
            client.download_folder(&cand.user, &f, Some(dest.clone()))
        }
        _ => {
            println!("browse failed; downloading the files from the search result");
            client.download_candidate(&cand, Some(dest.clone()))
        }
    };
    println!("queued {} downloads into {}", ids.len(), dest.display());

    let end = Instant::now() + Duration::from_secs(args.timeout);
    let mut last_print = Instant::now();
    while Instant::now() < end {
        if let Some(Event::Download(d)) = client.next_event(Duration::from_millis(250)) {
            if d.state.is_terminal() {
                println!("{:?}: {}", d.state, d.remote_path);
            }
        }
        if last_print.elapsed() > Duration::from_secs(2) {
            last_print = Instant::now();
            let ds = client.downloads();
            let done: u64 = ds.iter().map(|d| d.bytes_done).sum();
            let total: u64 = ds.iter().filter_map(|d| d.size).sum();
            let states: Vec<String> = ds.iter().map(|d| format!("{:?}", d.state)).collect();
            println!(
                "{:8.1}/{:8.1} MB  {}",
                mb(done),
                mb(total),
                states.join(", ")
            );
            if ds.iter().all(|d| d.state.is_terminal()) {
                break;
            }
        }
    }
    client.shutdown();
}
