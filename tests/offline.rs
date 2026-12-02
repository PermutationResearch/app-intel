use std::io::{Read, Write};
use std::process::{Command, Stdio};

fn bin() -> std::path::PathBuf {
    for key in ["CARGO_BIN_EXE_app_intel", "CARGO_BIN_EXE_app-intel"] {
        if let Ok(path) = std::env::var(key) {
            return std::path::PathBuf::from(path);
        }
    }
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/debug/app-intel")
}

fn tmp_db() -> std::path::PathBuf {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let mut path = std::env::temp_dir();
    path.push(format!(
        "app-intel-cli-{}-{}.db",
        std::process::id(),
        N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    path
}

#[test]
fn help_mentions_snapshot_and_mcp() {
    let out = Command::new(bin()).arg("--help").output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{text}");
    assert!(text.contains("snapshot"));
    assert!(text.contains("mcp"));
    assert!(text.contains("estimate"));
}

#[test]
fn mcp_initialize_over_stdio() {
    let db = tmp_db();
    let mut child = Command::new(bin())
        .arg("--db")
        .arg(&db)
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    writeln!(
        stdin,
        r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{"protocolVersion":"2024-11-05"}}}}"#
    )
    .unwrap();
    writeln!(
        stdin,
        r#"{{"jsonrpc":"2.0","method":"notifications/initialized"}}"#
    )
    .unwrap();
    writeln!(
        stdin,
        r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"list_tracked","arguments":{{}}}}}}"#
    )
    .unwrap();
    drop(stdin);
    let mut stdout = String::new();
    child
        .stdout
        .take()
        .unwrap()
        .read_to_string(&mut stdout)
        .unwrap();
    let status = child.wait().unwrap();
    assert!(status.success(), "{stdout}");
    let lines: Vec<&str> = stdout.lines().filter(|l| l.starts_with('{')).collect();
    assert_eq!(lines.len(), 2, "{stdout}");
    assert!(lines[0].contains("app-intel"));
    assert!(lines[1].contains("\"isError\":false") || lines[1].contains("\"isError\": false"));
}

#[test]
fn cli_tracks_and_estimates_from_fixtures() {
    let db = tmp_db();
    let mut fixtures = std::env::temp_dir();
    fixtures.push(format!("app-intel-fix-{}.json", std::process::id()));
    std::fs::write(
        &fixtures,
        r#"{
  "routes": [
    {"contains":"itunes.apple.com/lookup","status":200,"body":"{\"resultCount\":1,\"results\":[{\"trackId\":111,\"trackName\":\"Notes\",\"artistName\":\"Dev\",\"price\":0,\"currency\":\"USD\",\"userRatingCount\":20,\"averageUserRating\":4.2,\"version\":\"3\"}]}"},
    {"contains":"itunes.apple.com/us/rss/top","status":200,"body":"{\"feed\":{\"entry\":[{\"im:name\":{\"label\":\"Notes\"},\"id\":{\"attributes\":{\"im:id\":\"111\"}}}]}}"}
  ]
}"#,
    )
    .unwrap();
    let run = |args: &[&str]| {
        Command::new(bin())
            .arg("--db")
            .arg(&db)
            .arg("--json")
            .args(args)
            .env("APP_INTEL_HTTP_FIXTURES", &fixtures)
            .env("META_AD_LIBRARY_TOKEN", "")
            .output()
            .unwrap()
    };
    let add = run(&["track", "add", "111", "--store", "ios", "--country", "us"]);
    let add_out = String::from_utf8_lossy(&add.stdout);
    assert!(
        add.status.success(),
        "{} {add_out}",
        String::from_utf8_lossy(&add.stderr)
    );
    assert!(
        add_out.contains("\"created\": true") || add_out.contains("\"created\":true"),
        "{add_out}"
    );
    let snap = run(&["snapshot"]);
    let snap_out = String::from_utf8_lossy(&snap.stdout);
    assert!(
        snap.status.success(),
        "{} {snap_out}",
        String::from_utf8_lossy(&snap.stderr)
    );
    assert!(
        snap_out.contains("\"apps_ok\": 1") || snap_out.contains("\"apps_ok\":1"),
        "{snap_out}"
    );
    let est = run(&["estimate", "111", "--store", "ios", "--country", "us"]);
    let est_out = String::from_utf8_lossy(&est.stdout);
    assert!(
        est.status.success(),
        "{}",
        String::from_utf8_lossy(&est.stderr)
    );
    assert!(est_out.contains("\"observed\""));
    assert!(est_out.contains("\"modeled\""));
    assert!(est_out.contains("\"confidence\""));
    assert!(est_out.contains("top-free"));
    let _ = std::fs::remove_file(fixtures);
}

#[test]
fn snapshot_exits_nonzero_when_a_chart_fails_but_keeps_what_fetched() {
    let db = tmp_db();
    let mut fixtures = std::env::temp_dir();
    fixtures.push(format!("app-intel-fix-fail-{}.json", std::process::id()));
    std::fs::write(
        &fixtures,
        r#"{
  "routes": [
    {"contains":"itunes.apple.com/lookup","status":200,"body":"{\"resultCount\":1,\"results\":[{\"trackId\":111,\"trackName\":\"Notes\",\"price\":0,\"userRatingCount\":20}]}"},
    {"contains":"rss/topgrossingapplications","status":404,"body":"{\"status\":404}"},
    {"contains":"itunes.apple.com/us/rss/top","status":200,"body":"{\"feed\":{\"entry\":[{\"im:name\":{\"label\":\"Notes\"},\"id\":{\"attributes\":{\"im:id\":\"111\"}}}]}}"}
  ]
}"#,
    )
    .unwrap();
    let run = |args: &[&str]| {
        Command::new(bin())
            .arg("--db")
            .arg(&db)
            .arg("--json")
            .args(args)
            .env("APP_INTEL_HTTP_FIXTURES", &fixtures)
            .output()
            .unwrap()
    };
    let add = run(&["track", "add", "111", "--store", "ios", "--country", "us"]);
    assert!(
        add.status.success(),
        "{}",
        String::from_utf8_lossy(&add.stderr)
    );
    let snap = run(&["snapshot"]);
    let out = String::from_utf8_lossy(&snap.stdout);
    let err = String::from_utf8_lossy(&snap.stderr);
    assert!(
        !snap.status.success(),
        "a failed chart must fail the command: {out}"
    );
    assert!(err.contains("1 errors"), "{err}");
    assert!(
        out.contains("topgrossing") || out.contains("top-grossing"),
        "{out}"
    );
    assert!(
        out.contains("\"charts_fetched\": 2") || out.contains("\"charts_fetched\":2"),
        "the other two charts are still saved: {out}"
    );
    let _ = std::fs::remove_file(fixtures);
}
