//! Ticket 13 CLI tests: `muster feed` run as a real process against sandboxed XDG dirs and a
//! local fixture HTTP server on 127.0.0.1 (std threads only; no internet, no async runtime here).

use std::collections::HashMap;
use std::fs;
use std::io::{BufRead as _, BufReader, Write as _};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::{Arc, Mutex};

use serde_json::Value;
use tempfile::TempDir;

fn fixture(name: &str) -> Vec<u8> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../muster-feeds/tests/fixtures");
    fs::read(root.join(name)).unwrap()
}

/// Minimal HTTP/1.1 fixture server: path (query ignored) → body, with an `ETag` per path and
/// `304` when the client replays it.
struct FixtureServer {
    addr: String,
    hits: Arc<Mutex<Vec<String>>>,
}

impl FixtureServer {
    fn start(routes: HashMap<&'static str, Vec<u8>>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = format!("http://{}", listener.local_addr().unwrap());
        let hits = Arc::new(Mutex::new(Vec::new()));
        let log = hits.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                serve(stream, &routes, &log);
            }
        });
        Self { addr, hits }
    }

    fn hits(&self) -> Vec<String> {
        self.hits.lock().unwrap().clone()
    }
}

fn serve(mut stream: TcpStream, routes: &HashMap<&'static str, Vec<u8>>, log: &Mutex<Vec<String>>) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut first = String::new();
    if reader.read_line(&mut first).is_err() {
        return;
    }
    let mut if_none_match = None;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
            break;
        }
        if let Some((k, v)) = line.split_once(':')
            && k.eq_ignore_ascii_case("if-none-match")
        {
            if_none_match = Some(v.trim().to_owned());
        }
    }
    let target = first.split_whitespace().nth(1).unwrap_or("/").to_owned();
    let path = target.split('?').next().unwrap_or("/").to_owned();
    let etag = format!("\"etag-{}\"", path.replace('/', "_"));
    let (status, body): (&str, &[u8]) = match routes.get(path.as_str()) {
        Some(_) if if_none_match.as_deref() == Some(etag.as_str()) => ("304 Not Modified", b""),
        Some(b) => ("200 OK", b),
        None => ("404 Not Found", b"not found"),
    };
    log.lock()
        .unwrap()
        .push(format!("{} {}", &status[..3], target));
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nETag: {etag}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body);
}

struct Sandbox {
    _tmp: TempDir,
    root: PathBuf,
}

impl Sandbox {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().to_path_buf();
        for d in ["home", "config/muster", "data", "state"] {
            fs::create_dir_all(root.join(d)).unwrap();
        }
        Self { _tmp: tmp, root }
    }

    fn feeds_toml(&self) -> PathBuf {
        self.root.join("config/muster/feeds.toml")
    }

    fn db(&self) -> PathBuf {
        self.root.join("data/muster/muster.db")
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_muster"))
            .args(args)
            .env_clear()
            .env("HOME", self.root.join("home"))
            .env("XDG_CONFIG_HOME", self.root.join("config"))
            .env("XDG_DATA_HOME", self.root.join("data"))
            .env("XDG_STATE_HOME", self.root.join("state"))
            .env("TZ", "UTC")
            .env("PATH", "/usr/bin:/bin")
            .output()
            .unwrap()
    }

    fn json(&self, args: &[&str]) -> (i32, Value) {
        let mut all = args.to_vec();
        all.push("--json");
        let out = self.run(&all);
        let v = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
            panic!(
                "invalid JSON from {all:?}: {e}\nstdout: {}\nstderr: {}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            )
        });
        (out.status.code().unwrap(), v)
    }

    fn sql_i64(&self, sql: &str) -> i64 {
        rusqlite::Connection::open(self.db())
            .unwrap()
            .query_row(sql, [], |r| r.get(0))
            .unwrap()
    }
}

/// When the shared fixtures were recorded. The CLI ranks with the wall clock, so
/// [`fresh_fixture`] shifts their timestamps by `now - FIXTURE_RECORDED_AT`, keeping every item's
/// age exactly as recorded whatever day the test runs.
const FIXTURE_RECORDED_AT: &str = "2026-12-17T12:00:00Z";

fn fresh_fixture(name: &str) -> Vec<u8> {
    let body = fixture(name);
    let Ok(text) = String::from_utf8(body.clone()) else {
        return body;
    };
    let recorded: jiff::Timestamp = FIXTURE_RECORDED_AT.parse().unwrap();
    let offset = jiff::Timestamp::now().duration_since(recorded);
    let shift = |ts: jiff::Timestamp| ts.checked_add(offset).unwrap();
    let mut out = String::with_capacity(text.len());
    let mut rest = text.as_str();
    loop {
        // Next timestamp-ish token: RFC 3339 (`2026-12-...`), RFC 2822 (`..., 16 Dec 2026 ...`)
        // or a unix `created_at_i`.
        let next = [
            rest.find("2026-12-"),
            rest.match_indices(", ")
                .map(|(i, _)| i)
                .find(|&i| i >= 3 && rest[i..].get(2..14).is_some_and(|t| t.ends_with(" 2026 "))),
            rest.find("\"created_at_i\": "),
        ]
        .into_iter()
        .flatten()
        .min();
        let Some(i) = next else { break };
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        if let Some(num) = tail.strip_prefix("\"created_at_i\": ") {
            let end = num.find(|c: char| !c.is_ascii_digit()).unwrap_or(num.len());
            let secs: i64 = num[..end].parse().unwrap();
            out.push_str(&format!("\"created_at_i\": {}", secs + offset.as_secs()));
            rest = &num[end..];
        } else if tail.starts_with("2026-12-") {
            let end = tail.find(['"', '<']).unwrap_or(tail.len());
            match tail[..end].parse::<jiff::Timestamp>() {
                Ok(ts) => out.push_str(&shift(ts).to_string()),
                Err(_) => out.push_str(&tail[..end]),
            }
            rest = &tail[end..];
        } else {
            // RFC 2822: the weekday starts 3 bytes before ", ".
            let start = out.len().saturating_sub(3);
            let end = tail.find('<').unwrap_or(tail.len());
            let raw = format!("{}{}", &out[start..], &tail[..end]);
            match jiff::fmt::rfc2822::parse(&raw) {
                Ok(zdt) => {
                    out.truncate(start);
                    let ts = shift(zdt.timestamp());
                    let mut buf = String::new();
                    jiff::fmt::rfc2822::DateTimePrinter::new()
                        .print_timestamp(&ts, &mut buf)
                        .unwrap();
                    out.push_str(&buf);
                }
                Err(_) => out.push_str(&tail[..end]),
            }
            rest = &tail[end..];
        }
    }
    out.push_str(rest);
    out.into_bytes()
}

fn fixture_server() -> FixtureServer {
    FixtureServer::start(HashMap::from([
        ("/api/v1/search", fresh_fixture("hn_front_page.json")),
        ("/hottest.json", fresh_fixture("lobsters_hottest.json")),
        ("/trending", fresh_fixture("github_trending.html")),
        ("/api/articles", fresh_fixture("devto_top.json")),
        ("/blog.xml", fresh_fixture("rss_blog.xml")),
    ]))
}

fn local_feeds_toml(base: &str) -> String {
    format!(
        r#"# Sandbox feeds — this comment must survive export-config
interests = ["ai", "tui"]
aggregators = ["hn:top", "lobsters:hottest", "devto:top"]

[github_trending]
enabled = true
since = "daily"

[endpoints]
hn_algolia = "{base}"
lobsters = "{base}"
devto = "{base}"
github_web = "{base}"
github_api = "{base}"

# Local blog fixture
[[oss_news]]
name = "Example Blog"
url = "{base}/blog.xml"
enabled = true
"#
    )
}

#[test]
fn feed_journey_refresh_dedupe_list_and_exit_codes() {
    let server = fixture_server();
    let sb = Sandbox::new();
    fs::write(sb.feeds_toml(), local_feeds_toml(&server.addr)).unwrap();

    // Empty cache: exit 0, empty array, no network.
    let (code, v) = sb.json(&["feed"]);
    assert_eq!(code, 0);
    assert_eq!(v, Value::Array(Vec::new()));
    assert!(
        server.hits().is_empty(),
        "listing never touches the network"
    );

    let (code, v) = sb.json(&["feed", "sync-config"]);
    assert_eq!(code, 0, "{v}");

    let (code, v) = sb.json(&["feed", "refresh"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["failed"], 0);
    assert_eq!(v["polled"], 5);

    // One canonical item for acme/widget with four sources.
    assert_eq!(
        sb.sql_i64(
            "SELECT COUNT(*) FROM feed_item_sources s JOIN feed_items i ON i.id = s.feed_item_id \
             WHERE i.canonical_url = 'https://github.com/acme/widget'"
        ),
        4
    );
    assert_eq!(
        sb.sql_i64(
            "SELECT COUNT(*) FROM feed_items WHERE canonical_url = 'https://github.com/acme/widget'"
        ),
        1
    );

    let (code, v) = sb.json(&["feed"]);
    assert_eq!(code, 0);
    let top = &v[0];
    assert_eq!(top["url"], "https://github.com/acme/widget");
    assert_eq!(top["sources"].as_array().unwrap().len(), 4);
    assert_eq!(
        top["badges"],
        "HN 412 · Lobsters 45 · dev.to 40 · GH Trending 321"
    );

    let (code, v) = sb.json(&["feed", "hn"]);
    assert_eq!(code, 0);
    assert_eq!(v.as_array().unwrap().len(), 4);
    let ai = v
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["title"].as_str().unwrap().starts_with("On-device AI"))
        .unwrap();
    assert_eq!(ai["interests"], serde_json::json!(["ai"]));

    let human = sb.run(&["feed", "--limit", "3"]);
    let text = String::from_utf8_lossy(&human.stdout);
    assert!(text.contains("Feed · ranked · 3 of"), "{text}");
    assert!(text.contains("HN 412 · Lobsters 45"), "{text}");

    // Unknown source: exit 2 with a JSON not_found error.
    let (code, v) = sb.json(&["feed", "hackernews"]);
    assert_eq!(code, 2);
    assert_eq!(v["error"]["kind"], "not_found");

    // Second refresh: RSS replays its ETag and gets 304; aggregators are inside the 5m floor.
    let (code, v) = sb.json(&["feed", "refresh"]);
    assert_eq!(code, 0, "{v}");
    let blog = v["sources"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["key"].as_str().unwrap().starts_with("rss:"))
        .unwrap();
    assert_eq!(blog["status"], "not_modified");
    let hn = v["sources"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["key"] == "hn:top")
        .unwrap();
    assert_eq!(hn["status"], "skipped");
    assert!(server.hits().iter().any(|h| h.starts_with("304 /blog.xml")));

    // Local task commands still work.
    let out = sb.run(&["add", "Read feeds #reading"]);
    assert_eq!(out.status.code(), Some(0));
    let (code, v) = sb.json(&["ls"]);
    assert_eq!(code, 0);
    assert_eq!(v.as_array().unwrap().len(), 1);
}

#[test]
fn mutes_config_export_opml_and_errors() {
    let server = fixture_server();
    let sb = Sandbox::new();
    let original = local_feeds_toml(&server.addr);
    fs::write(sb.feeds_toml(), &original).unwrap();
    assert_eq!(sb.json(&["feed", "refresh"]).0, 0);
    let all = sb
        .json(&["feed", "--limit", "100"])
        .1
        .as_array()
        .unwrap()
        .len();

    // Mute via config + sync hides; --all shows it flagged; unmute restores.
    let muted_cfg = format!("{original}\n[[mute]]\nkind = \"keyword\"\nvalue = \"crypto\"\n");
    fs::write(sb.feeds_toml(), &muted_cfg).unwrap();
    let (code, v) = sb.json(&["feed", "sync-config"]);
    assert_eq!((code, v["mutes_added"].as_i64()), (0, Some(1)));
    let visible = sb.json(&["feed", "--limit", "100"]).1;
    assert_eq!(visible.as_array().unwrap().len(), all - 1);
    let with_muted = sb.json(&["feed", "--all", "--limit", "100"]).1;
    assert!(
        with_muted
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["muted"] == true)
    );

    // CLI mute (SQLite) + export-config writes it back with comments intact and a .bak.
    assert_eq!(
        sb.json(&["feed", "mute", "domain", "https://www.example.org/x"])
            .0,
        0
    );
    let (code, v) = sb.json(&["feed", "export-config"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["written"], true);
    let text = fs::read_to_string(sb.feeds_toml()).unwrap();
    assert!(text.contains("# Sandbox feeds — this comment must survive export-config"));
    assert!(text.contains("# Local blog fixture"));
    assert!(text.contains("value = \"example.org\""), "{text}");
    let bak = sb.root.join("config/muster/feeds.toml.bak");
    assert_eq!(fs::read_to_string(bak).unwrap(), muted_cfg);
    let (code, v) = sb.json(&["feed", "unmute", "keyword", "crypto"]);
    assert_eq!(code, 0, "{v}");
    let (code, v) = sb.json(&["feed", "unmute", "keyword", "crypto"]);
    assert_eq!((code, v["error"]["kind"].as_str()), (2, Some("not_found")));

    // OPML: invalid → exit 1; valid import appends to feeds.toml and syncs; export round-trips.
    let bad = sb.root.join("bad.opml");
    fs::write(&bad, fixture("invalid_root.opml")).unwrap();
    let (code, v) = sb.json(&["feed", "import", bad.to_str().unwrap()]);
    assert_eq!((code, v["error"]["kind"].as_str()), (1, Some("user_error")));
    let (code, _) = sb.json(&["feed", "import", "/nonexistent/x.opml"]);
    assert_eq!(code, 1);
    let good = sb.root.join("subs.opml");
    fs::write(&good, fixture("subscriptions.opml")).unwrap();
    let (code, v) = sb.json(&["feed", "import", good.to_str().unwrap()]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["added"].as_array().unwrap().len(), 4);
    assert_eq!(v["sources_added"].as_array().unwrap().len(), 4);
    let exported = sb.root.join("out.opml");
    assert_eq!(
        sb.json(&["feed", "export", exported.to_str().unwrap()]).0,
        0
    );
    let opml = fs::read_to_string(&exported).unwrap();
    assert!(opml.contains("xmlUrl=\"https://amp.example.net/rss?format=xml&amp;lang=en\""));
    assert_eq!(opml.matches("<outline ").count(), 5);

    // Bad feeds.toml → exit 1.
    fs::write(sb.feeds_toml(), "aggregators = [\"reddit:top\"]\n").unwrap();
    let (code, v) = sb.json(&["feed", "sync-config"]);
    assert_eq!((code, v["error"]["kind"].as_str()), (1, Some("user_error")));
}

#[test]
fn refresh_where_every_source_fails_exits_3_and_keeps_cache() {
    let sb = Sandbox::new();
    // Every endpoint points at a closed local port: network failures only.
    fs::write(sb.feeds_toml(), local_feeds_toml("http://127.0.0.1:1")).unwrap();
    let (code, v) = sb.json(&["feed", "refresh"]);
    assert_eq!(code, 3, "{v}");
    assert_eq!(v["error"]["kind"], "sync_error");
    assert!(
        v["error"]["message"]
            .as_str()
            .unwrap()
            .contains("cached items were kept")
    );
    let (code, v) = sb.json(&["feed", "sources"]);
    assert_eq!(code, 0);
    assert!(v.as_array().unwrap().iter().all(|s| s["fail_count"] == 1));
}

/// Regression (review R1-1): re-importing our own OPML export with `releases` and arXiv enabled
/// must not duplicate their URLs into `[[custom]]`, and a duplicate URL must never surface as a raw
/// SQLite error or leave feeds.toml in a state that breaks later `sync-config` / `import`.
#[test]
fn opml_export_reimport_with_releases_and_arxiv_round_trips_cleanly() {
    let server = fixture_server();
    let sb = Sandbox::new();
    let base = &server.addr;
    let original = format!(
        r#"# Round-trip sandbox
aggregators = []
releases = ["acme/widget"]
arxiv_enabled = true
arxiv_categories = ["cs.AI"]

[github_trending]
enabled = false

[endpoints]
github_web = "{base}"
arxiv = "{base}"

[[oss_news]]
name = "Example Blog"
url = "{base}/blog.xml"
enabled = true
"#
    );
    fs::write(sb.feeds_toml(), &original).unwrap();
    let (code, v) = sb.json(&["feed", "sync-config"]);
    assert_eq!(code, 0, "{v}");

    let opml = sb.root.join("mine.opml");
    assert_eq!(sb.json(&["feed", "export", opml.to_str().unwrap()]).0, 0);
    let text = fs::read_to_string(&opml).unwrap();
    assert!(text.contains("/acme/widget/releases.atom"), "{text}");
    assert!(text.contains("/rss/cs.AI"), "{text}");

    let (code, v) = sb.json(&["feed", "import", opml.to_str().unwrap()]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["added"].as_array().unwrap().len(), 0, "{v}");
    assert_eq!(v["skipped"].as_array().unwrap().len(), 3, "{v}");
    assert_eq!(fs::read_to_string(sb.feeds_toml()).unwrap(), original);
    assert_eq!(sb.json(&["feed", "sync-config"]).0, 0);
    assert_eq!(
        sb.sql_i64("SELECT COUNT(*) FROM feed_sources WHERE url LIKE '%releases.atom'"),
        1
    );

    // A hand-written duplicate URL is a clear user error, not `UNIQUE constraint failed`.
    let dup = format!(
        "{original}\n[[custom]]\nname = \"dup\"\nurl = \"{base}/acme/widget/releases.atom\"\n"
    );
    fs::write(sb.feeds_toml(), &dup).unwrap();
    let out = sb.run(&["feed", "sync-config"]);
    assert_eq!(out.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("configured twice"), "{stderr}");
    assert!(!stderr.contains("UNIQUE"), "{stderr}");

    // An import into an already-invalid config fails without touching feeds.toml.
    let other = sb.root.join("new.opml");
    fs::write(&other, fixture("subscriptions.opml")).unwrap();
    let (code, v) = sb.json(&["feed", "import", other.to_str().unwrap()]);
    assert_eq!(
        (code, v["error"]["kind"].as_str()),
        (1, Some("user_error")),
        "{v}"
    );
    assert!(!v.to_string().contains("UNIQUE"), "{v}");
    assert_eq!(fs::read_to_string(sb.feeds_toml()).unwrap(), dup);

    // Fixing the file restores sync and import.
    fs::write(sb.feeds_toml(), &original).unwrap();
    assert_eq!(sb.json(&["feed", "sync-config"]).0, 0);
    let (code, v) = sb.json(&["feed", "import", other.to_str().unwrap()]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["added"].as_array().unwrap().len(), 4, "{v}");
    assert_eq!(sb.json(&["feed", "sync-config"]).0, 0);
}

/// Every `#` line of `seeded` must appear in `text` exactly as often as in `seeded` (once each for
/// the default template's example blocks).
fn assert_comments_once(seeded: &str, text: &str) {
    for line in seeded.lines().filter(|l| l.starts_with('#')) {
        let want = seeded.lines().filter(|l| *l == line).count();
        let got = text.lines().filter(|l| *l == line).count();
        assert_eq!(
            got, want,
            "comment {line:?} appears {got}x (want {want}x):\n{text}"
        );
    }
}

/// The comment block that sat above `key = []` must sit directly above the first `[[key]]` header.
fn assert_comment_above_first_header(text: &str, key: &str, block: &[&str]) {
    let lines: Vec<&str> = text.lines().collect();
    let header = format!("[[{key}]]");
    let idx = lines.iter().position(|l| *l == header).unwrap();
    assert!(idx >= block.len(), "{text}");
    assert_eq!(&lines[idx - block.len()..idx], block, "{text}");
}

/// R2-1: export-config and OPML import on the seeded default feeds.toml must not duplicate the
/// template's commented example blocks once per `[[mute]]` / `[[custom]]` entry.
#[test]
fn writes_to_the_seeded_default_feeds_toml_keep_each_template_comment_once() {
    let sb = Sandbox::new();
    // The first command seeds the default feeds.toml.
    let (code, v) = sb.json(&["feed", "mute", "keyword", "crypto"]);
    assert_eq!(code, 0, "{v}");
    let seeded = fs::read_to_string(sb.feeds_toml()).unwrap();
    assert_eq!(seeded, muster_cli::bootstrap::render_feeds_toml().unwrap());
    assert!(seeded.contains("mute = []") && seeded.contains("custom = []"));
    let (code, v) = sb.json(&["feed", "mute", "domain", "https://www.example.org/x"]);
    assert_eq!(code, 0, "{v}");

    // export-config with 2 mutes.
    let (code, v) = sb.json(&["feed", "export-config"]);
    assert_eq!((code, v["written"].as_bool()), (0, Some(true)), "{v}");
    let text = fs::read_to_string(sb.feeds_toml()).unwrap();
    assert_comments_once(&seeded, &text);
    assert_eq!(
        text.matches("[[mute]]").count(),
        3,
        "2 tables + 1 example:\n{text}"
    );
    assert_comment_above_first_header(
        &text,
        "mute",
        &[
            "# Mute rules (source | domain | keyword); saved items are never hidden, e.g.:",
            "# [[mute]]",
            "# kind = \"domain\"",
            "# value = \"example.com\"",
        ],
    );
    let cfg = muster_core::FeedsConfig::parse_toml(&text, "feeds.toml").unwrap();
    let mutes: Vec<(&str, &str)> = cfg
        .mute
        .iter()
        .map(|m| (m.kind.as_str(), m.value.as_str()))
        .collect();
    assert_eq!(mutes, [("keyword", "crypto"), ("domain", "example.org")]);
    let expected = muster_core::FeedsConfig {
        mute: cfg.mute.clone(),
        ..muster_core::FeedsConfig::default()
    };
    assert_eq!(cfg, expected);

    // A second export is a no-op.
    let (code, v) = sb.json(&["feed", "export-config"]);
    assert_eq!((code, v["written"].as_bool()), (0, Some(false)), "{v}");
    assert_eq!(fs::read_to_string(sb.feeds_toml()).unwrap(), text);

    // OPML import of 2 feeds into the same file.
    let opml = sb.root.join("two.opml");
    fs::write(
        &opml,
        r#"<?xml version="1.0"?><opml version="2.0"><head><title>t</title></head><body>
<outline text="Alpha" type="rss" xmlUrl="https://alpha.invalid/feed.xml"/>
<outline text="Beta" type="rss" xmlUrl="https://beta.invalid/feed.xml"/>
</body></opml>"#,
    )
    .unwrap();
    let (code, v) = sb.json(&["feed", "import", opml.to_str().unwrap()]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["added"].as_array().unwrap().len(), 2, "{v}");
    let text = fs::read_to_string(sb.feeds_toml()).unwrap();
    assert_comments_once(&seeded, &text);
    assert_eq!(
        text.matches("[[custom]]").count(),
        3,
        "2 tables + 1 example:\n{text}"
    );
    assert_comment_above_first_header(
        &text,
        "custom",
        &[
            "# Custom RSS / Atom / JSON Feed sources (or `muster feed import <file.opml>`), e.g.:",
            "# [[custom]]",
            "# name = \"Example Blog\"",
            "# url = \"https://blog.example.com/feed.xml\"",
        ],
    );
    let cfg = muster_core::FeedsConfig::parse_toml(&text, "feeds.toml").unwrap();
    let custom: Vec<(&str, &str, bool)> = cfg
        .custom
        .iter()
        .map(|c| (c.name.as_str(), c.url.as_str(), c.enabled))
        .collect();
    assert_eq!(
        custom,
        [
            ("Alpha", "https://alpha.invalid/feed.xml", true),
            ("Beta", "https://beta.invalid/feed.xml", true),
        ]
    );
    assert_eq!(cfg.mute.len(), 2);

    // Re-import and export-config after the import are both no-ops.
    let (code, v) = sb.json(&["feed", "import", opml.to_str().unwrap()]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["added"].as_array().unwrap().len(), 0, "{v}");
    assert_eq!(fs::read_to_string(sb.feeds_toml()).unwrap(), text);
    let (code, v) = sb.json(&["feed", "export-config"]);
    assert_eq!((code, v["written"].as_bool()), (0, Some(false)), "{v}");
    assert_eq!(fs::read_to_string(sb.feeds_toml()).unwrap(), text);
}

/// R3-1: on the seeded default feeds.toml, the template comment blocks survive the whole mute and
/// custom lifecycle (add 2, remove the first, remove all, re-add), once each at every step; the
/// file re-parses and a second export-config is always a no-op.
#[test]
fn seeded_default_feeds_toml_keeps_template_comments_through_add_remove_cycles() {
    let sb = Sandbox::new();
    let (code, v) = sb.json(&["feed", "sync-config"]);
    assert_eq!(code, 0, "{v}");
    let seeded = fs::read_to_string(sb.feeds_toml()).unwrap();
    assert_eq!(seeded, muster_cli::bootstrap::render_feeds_toml().unwrap());
    let mute_block = [
        "# Mute rules (source | domain | keyword); saved items are never hidden, e.g.:",
        "# [[mute]]",
        "# kind = \"domain\"",
        "# value = \"example.com\"",
    ];
    let custom_block = [
        "# Custom RSS / Atom / JSON Feed sources (or `muster feed import <file.opml>`), e.g.:",
        "# [[custom]]",
        "# name = \"Example Blog\"",
        "# url = \"https://blog.example.com/feed.xml\"",
    ];

    // Export twice; check comments once, the parsed mutes, and that the second run is a no-op.
    let export_step = |step: &str, want: &[(&str, &str)]| -> String {
        let (code, v) = sb.json(&["feed", "export-config"]);
        assert_eq!(code, 0, "{step}: {v}");
        let text = fs::read_to_string(sb.feeds_toml()).unwrap();
        assert_comments_once(&seeded, &text);
        let cfg = muster_core::FeedsConfig::parse_toml(&text, "feeds.toml")
            .unwrap_or_else(|e| panic!("{step}: {e}\n{text}"));
        let got: Vec<(&str, &str)> = cfg
            .mute
            .iter()
            .map(|m| (m.kind.as_str(), m.value.as_str()))
            .collect();
        assert_eq!(got, want, "{step}:\n{text}");
        if want.is_empty() {
            let lines: Vec<&str> = text.lines().collect();
            let idx = lines.iter().position(|l| *l == "mute = []").unwrap();
            assert_eq!(
                &lines[idx - mute_block.len()..idx],
                mute_block,
                "{step}:\n{text}"
            );
        } else {
            assert_comment_above_first_header(&text, "mute", &mute_block);
        }
        let (code, v) = sb.json(&["feed", "export-config"]);
        assert_eq!(
            (code, v["written"].as_bool()),
            (0, Some(false)),
            "{step}: {v}"
        );
        assert_eq!(fs::read_to_string(sb.feeds_toml()).unwrap(), text, "{step}");
        text
    };
    let mute = |args: &[&str]| {
        let (code, v) = sb.json(args);
        assert_eq!(code, 0, "{args:?}: {v}");
    };

    mute(&["feed", "mute", "keyword", "crypto"]);
    mute(&["feed", "mute", "keyword", "nft"]);
    export_step("add 2", &[("keyword", "crypto"), ("keyword", "nft")]);
    mute(&["feed", "unmute", "keyword", "crypto"]);
    export_step("unmute first", &[("keyword", "nft")]);
    mute(&["feed", "unmute", "keyword", "nft"]);
    export_step("unmute all", &[]);
    mute(&["feed", "mute", "domain", "example.org"]);
    export_step("re-add", &[("domain", "example.org")]);
    mute(&["feed", "unmute", "domain", "example.org"]);
    mute(&["feed", "mute", "keyword", "rust"]);
    mute(&["feed", "mute", "keyword", "go"]);
    export_step("swap", &[("keyword", "rust"), ("keyword", "go")]);

    // Custom: OPML import of 2, remove the first, remove all, re-import.
    let opml = sb.root.join("two.opml");
    fs::write(
        &opml,
        r#"<?xml version="1.0"?><opml version="2.0"><head><title>t</title></head><body>
<outline text="Alpha" type="rss" xmlUrl="https://alpha.invalid/feed.xml"/>
<outline text="Beta" type="rss" xmlUrl="https://beta.invalid/feed.xml"/>
</body></opml>"#,
    )
    .unwrap();
    let want_mutes = [("keyword", "rust"), ("keyword", "go")];
    let custom_step = |step: &str, want: &[&str]| {
        assert_eq!(sb.json(&["feed", "sync-config"]).0, 0, "{step}");
        let text = export_step(step, &want_mutes);
        let cfg = muster_core::FeedsConfig::parse_toml(&text, "feeds.toml").unwrap();
        let got: Vec<&str> = cfg.custom.iter().map(|c| c.url.as_str()).collect();
        assert_eq!(got, want, "{step}:\n{text}");
        if want.is_empty() {
            let lines: Vec<&str> = text.lines().collect();
            let idx = lines.iter().position(|l| *l == "custom = []").unwrap();
            assert_eq!(
                &lines[idx - custom_block.len()..idx],
                custom_block,
                "{step}:\n{text}"
            );
        } else {
            assert_comment_above_first_header(&text, "custom", &custom_block);
        }
    };
    let remove = |urls: &[&str]| {
        let text = fs::read_to_string(sb.feeds_toml()).unwrap();
        let (next, removed) = muster_feeds::remove_from_config(&text, urls).unwrap();
        assert_eq!(removed.len(), urls.len());
        fs::write(sb.feeds_toml(), next).unwrap();
    };
    let alpha = "https://alpha.invalid/feed.xml";
    let beta = "https://beta.invalid/feed.xml";
    let (code, v) = sb.json(&["feed", "import", opml.to_str().unwrap()]);
    assert_eq!(code, 0, "{v}");
    custom_step("import 2", &[alpha, beta]);
    remove(&[alpha]);
    custom_step("remove first", &[beta]);
    remove(&[beta]);
    custom_step("remove all", &[]);
    let (code, v) = sb.json(&["feed", "import", opml.to_str().unwrap()]);
    assert_eq!(
        (code, v["added"].as_array().map(Vec::len)),
        (0, Some(2)),
        "{v}"
    );
    custom_step("re-import", &[alpha, beta]);
}

/// The fixture clock shift moves every timestamp format by the same offset (RFC 3339, RFC 2822,
/// unix seconds), so item ages match the recording on any run date.
#[test]
fn fresh_fixtures_shift_every_timestamp_by_the_same_offset() {
    let recorded: jiff::Timestamp = FIXTURE_RECORDED_AT.parse().unwrap();
    let before = jiff::Timestamp::now().duration_since(recorded).as_secs();
    let hn = String::from_utf8(fresh_fixture("hn_front_page.json")).unwrap();
    let rss = String::from_utf8(fresh_fixture("rss_blog.xml")).unwrap();
    let devto = String::from_utf8(fresh_fixture("devto_top.json")).unwrap();
    let after = jiff::Timestamp::now().duration_since(recorded).as_secs();
    let within = |got: i64, original: i64| {
        assert!(
            (original + before..=original + after + 1).contains(&got),
            "{got} vs {original}"
        );
    };
    let v: Value = serde_json::from_str(&hn).unwrap();
    within(
        v["hits"][0]["created_at_i"].as_i64().unwrap(),
        1_797_494_400,
    );
    let ts: jiff::Timestamp = v["hits"][0]["created_at"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    within(
        ts.as_second(),
        "2026-12-17T08:00:00Z"
            .parse::<jiff::Timestamp>()
            .unwrap()
            .as_second(),
    );
    let v: Value = serde_json::from_str(&devto).unwrap();
    let ts: jiff::Timestamp = v[0]["published_at"].as_str().unwrap().parse().unwrap();
    within(
        ts.as_second(),
        "2026-12-16T15:00:00Z"
            .parse::<jiff::Timestamp>()
            .unwrap()
            .as_second(),
    );
    let date = rss
        .split("<pubDate>")
        .nth(1)
        .unwrap()
        .split('<')
        .next()
        .unwrap();
    let ts = jiff::fmt::rfc2822::parse(date).unwrap().timestamp();
    within(
        ts.as_second(),
        "2026-12-16T10:00:00Z"
            .parse::<jiff::Timestamp>()
            .unwrap()
            .as_second(),
    );
}
