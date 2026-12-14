//! Black-box tests of the binary's surface. None reaches the keychain or the
//! network: each renders help or info, or is refused by checks that run
//! before any credential read (SPEC §1.5). The config directory is a fresh
//! temp dir per test, and the keychain service is the empty test one.

use assert_cmd::Command;
use clap::CommandFactory;
use serde_json::Value;

fn tmp() -> std::path::PathBuf {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "athena-cli-test-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn athena(home: &std::path::Path) -> Command {
    let mut cmd = Command::cargo_bin("athena").unwrap();
    cmd.env("XDG_CONFIG_HOME", home)
        .env("HOME", home)
        .env("ATHENA_KEYCHAIN_SERVICE", "piekstra.athena.hermetic-tests")
        .env_remove("ATHENA_CONFIG")
        .env_remove("NO_COLOR");
    cmd
}

/// The binary as profile `adult1`.
fn athena_as(home: &std::path::Path) -> Command {
    let mut cmd = athena(home);
    cmd.args(["--profile", "adult1"]);
    cmd
}

/// A fresh home with profile `adult1` configured by an earlier athena, its
/// index rows and vault entries under its name.
fn profiled() -> std::path::PathBuf {
    let home = tmp();
    std::fs::create_dir_all(home.join("athena")).unwrap();
    let config = r#"{"profiles":{"adult1":{}}}"#;
    std::fs::write(home.join("athena/config.json"), config).unwrap();
    home
}

/// [`run`] as profile `adult1`.
fn run_as(home: &std::path::Path, args: &[&str]) -> (i32, Value, String) {
    let out = athena_as(home).args(args).output().unwrap();
    let value = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
    (
        out.status.code().unwrap_or(-1),
        value,
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn json_of(out: &std::process::Output) -> Value {
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "stdout is one JSON document ({e}): {}",
            String::from_utf8_lossy(&out.stdout)
        )
    })
}

/// Run and return (exit code, stdout JSON or Null, stderr).
fn run(home: &std::path::Path, args: &[&str]) -> (i32, Value, String) {
    let out = athena(home).args(args).output().unwrap();
    let value = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
    (
        out.status.code().unwrap_or(-1),
        value,
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn paths(cmd: &clap::Command, prefix: Vec<String>, out: &mut Vec<Vec<String>>) {
    out.push(prefix.clone());
    for sub in cmd.get_subcommands() {
        let mut next = prefix.clone();
        next.push(sub.get_name().to_string());
        paths(sub, next, out);
    }
}

#[test]
fn every_command_renders_help() {
    let home = tmp();
    let mut all = Vec::new();
    paths(&athena::cli::Cli::command(), Vec::new(), &mut all);
    assert!(all.len() > 25, "{} command paths", all.len());
    for path in all {
        if path.last().map(String::as_str) == Some("help") {
            continue;
        }
        let mut args = path.clone();
        args.push("--help".into());
        let out = athena(&home).args(&args).output().unwrap();
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(!out.stdout.is_empty(), "{args:?}");
    }
}

#[test]
fn info_describes_the_cli() {
    let home = tmp();
    let out = athena(&home).arg("info").output().unwrap();
    assert!(out.status.success());
    let v = json_of(&out);
    assert_eq!(v["schema"], "cli-info/v1");
    assert_eq!(v["name"], "athena");
    assert_eq!(v["spec"], "piekstra-cli/1");
    assert_eq!(v["auth"]["method"], "browser-session");
    assert_eq!(
        v["profiles"],
        serde_json::json!(["health-records/v1", "documents/v1"])
    );
    assert_eq!(
        v["capabilities"],
        serde_json::json!([
            "orgs",
            "profiles",
            "auth",
            "patients",
            "records",
            "documents",
            "api",
            "login-profiles",
            "registration"
        ])
    );
}

#[test]
fn completions_and_no_color_work() {
    let home = tmp();
    for shell in ["bash", "zsh", "fish"] {
        let out = athena(&home).args(["completions", shell]).output().unwrap();
        assert!(out.status.success() && !out.stdout.is_empty(), "{shell}");
    }
    athena(&home)
        .env("NO_COLOR", "1")
        .arg("info")
        .assert()
        .success();
    athena(&home).arg("--version").assert().success();
}

#[test]
fn usage_errors_are_exit_2_with_a_json_error() {
    let home = profiled();
    for args in [
        vec!["--json", "config", "set", "practice", "Bad Slug"],
        vec![
            "--json",
            "config",
            "set",
            "practice",
            "clinic",
            "--practice-id",
            "12a",
        ],
        vec![
            "--json",
            "config",
            "set",
            "practice",
            "clinic",
            "--practice-id",
            "195900",
        ],
        vec![
            "--json", "config", "set", "practice", "clinic", "--env", "custom",
        ],
        vec![
            "--json",
            "config",
            "set",
            "practice",
            "clinic",
            "--env",
            "custom",
            "--fhir-base",
            "http://example.com/fhir",
        ],
        vec![
            "--json",
            "config",
            "set",
            "client-id",
            "has space",
            "--env",
            "preview",
        ],
        vec!["--json", "config", "set", "redirect-ports", "80"],
        vec!["--json", "auth", "login", "--org", "Bad Slug"],
        vec![
            "--json",
            "auth",
            "login",
            "--org",
            "sandbox",
            "--label",
            "two words",
        ],
        vec!["--json", "auth", "login", "--org", "sandbox"],
        vec!["--json", "records", "export", "--patient", "x"],
        vec![
            "--json",
            "records",
            "export",
            "--ndjson",
            "--since",
            "01/02/2026",
        ],
        vec![
            "--json",
            "documents",
            "download",
            "Patient/x",
            "-o",
            "out.pdf",
        ],
        vec![
            "--json",
            "documents",
            "list",
            "--since",
            "2026-02-01",
            "--until",
            "2026-01-01",
        ],
        vec!["--json", "api", "POST", "Patient"],
    ] {
        let (code, v, _) = run_as(&home, &args);
        assert_eq!(code, 2, "{args:?}: {v}");
        assert_eq!(v["error"]["code"], "usage", "{args:?}");
        let message = v["error"]["message"].as_str().unwrap_or_default();
        assert!(
            !message.contains("--profile <NAME>") && !message.contains("no profile"),
            "{args:?}: {message}"
        );
    }
    // clap's own refusals are exit 2 too.
    for args in [
        vec!["auth", "login", "--org", "sandbox", "--timeout", "0"],
        vec!["records", "export", "--ndjson", "-o", "dir"],
        vec!["documents", "download", "-o", "dir"],
        vec!["config", "set", "scope-version", "v3"],
        vec!["no-such-command"],
    ] {
        let (code, _, _) = run_as(&home, &args);
        assert_eq!(code, 2, "{args:?}");
    }
}

#[test]
fn a_missing_client_id_names_the_registration_doc() {
    let home = profiled();
    let (code, v, _) = run_as(&home, &["--json", "auth", "login", "--org", "sandbox"]);
    assert_eq!(code, 2);
    let message = v["error"]["message"].as_str().unwrap();
    for want in [
        "no athenahealth client is configured for the preview registration",
        "https://github.com/own-your-health/athena-cli/blob/main/docs/registration.md",
        "`athena registration --env preview`",
        "`athena config set client-id <CLIENT_ID> --env preview`",
    ] {
        assert!(message.contains(want), "{want}: {message}");
    }
}

#[test]
fn registration_prints_the_portal_form() {
    let home = tmp();
    let (code, v, _) = run(&home, &["--json", "registration"]);
    assert_eq!(code, 0);
    assert_eq!(v["schema"], "registration/v2");
    assert_eq!(v["registration"], "production");
    assert_eq!(v["command"], "athena registration");
    assert_eq!(v["cli"], "athena");
    assert_eq!(v["vendor"], "athenahealth");
    assert_eq!(v["portal"], "https://developer.api.athena.io/ams-portal/");
    assert_eq!(
        v["doc"],
        "https://github.com/own-your-health/athena-cli/blob/main/docs/registration.md"
    );
    assert_eq!(v["launch"], "standalone-patient");
    assert_eq!(v["client_type"], "public");
    assert_eq!(v["pkce"], "S256");
    assert_eq!(
        v["redirect_uris"],
        serde_json::json!([
            "http://127.0.0.1:47816/callback",
            "http://127.0.0.1:47817/callback"
        ])
    );
    let scopes = v["scopes"].as_array().unwrap();
    assert_eq!(scopes.len(), 4 + 26);
    assert!(scopes.contains(&serde_json::json!("patient/Observation.rs")));
    assert_eq!(
        v["store"],
        "athena config set client-id <CLIENT_ID> --env production"
    );
    let labels: Vec<&str> = v["fields"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["label"].as_str().unwrap())
        .collect();
    assert_eq!(
        labels,
        [
            "Create a New App",
            "App category",
            "PHR app",
            "Environment",
            "App name",
            "Description",
            "Intended end users",
            "OAuth client type",
            "Token authentication",
            "Redirect URLs"
        ]
    );
    assert_eq!(v["urls"][0]["label"], "Website");
    assert_eq!(v["selections"][0]["label"], "Scopes tab: FHIR R4 SMART V2");
    assert_eq!(v["selections"][0]["items"].as_array().unwrap().len(), 26);
    assert!(v["notes"].as_array().unwrap().len() >= 3);

    // The form follows the configured ports and the environment asked for,
    // and names no configured client id.
    athena(&home)
        .args(["config", "set", "redirect-ports", "50123,50124"])
        .assert()
        .success();
    athena(&home)
        .args([
            "config",
            "set",
            "client-id",
            "0oaEXAMPLEpreview4321",
            "--env",
            "preview",
        ])
        .assert()
        .success();
    let (code, v, _) = run(&home, &["--json", "registration", "--env", "preview"]);
    assert_eq!(code, 0);
    assert_eq!(v["fields"][3]["value"], "Preview");
    assert_eq!(v["registration"], "preview");
    assert_eq!(v["command"], "athena registration --env preview");
    assert_eq!(
        v["store"],
        "athena config set client-id <CLIENT_ID> --env preview"
    );
    assert_eq!(v["redirect_uris"][0], "http://127.0.0.1:50123/callback");
    assert!(!v.to_string().contains("EXAMPLE"), "{v}");

    let out = athena(&home).arg("registration").output().unwrap();
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout);
    for want in [
        "Register athena with athenahealth (production): https://developer.api.athena.io/ams-portal/",
        "3-Legged OAuth for Patients",
        "http://127.0.0.1:50124/callback",
        "athena config set client-id <CLIENT_ID> --env production",
        "https://github.com/own-your-health/athena-cli/blob/main/docs/registration.md",
    ] {
        assert!(text.contains(want), "{want}: {text}");
    }

    let (code, _, err) = run(&home, &["registration", "--env", "custom"]);
    assert_eq!(code, 2);
    assert!(
        err.contains("invalid value 'custom' for '--env <ENV>'"),
        "{err}"
    );

    // A configuration that does not parse still gets the form, with the
    // default ports and a warning; `info` leaves `clients` out and warns.
    std::fs::write(home.join("athena/config.json"), "{ not json").unwrap();
    let (code, v, err) = run(&home, &["--json", "registration"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(v["redirect_uris"][0], "http://127.0.0.1:47816/callback");
    assert!(err.contains("could not be read"), "{err}");
    let out = athena(&home).arg("info").output().unwrap();
    assert!(out.status.success());
    assert!(json_of(&out).get("clients").is_none());
    assert!(String::from_utf8_lossy(&out.stderr).contains("`clients` is left out"));
}

#[test]
fn info_and_auth_status_say_whether_each_client_is_configured() {
    let home = profiled();
    let v = json_of(&athena(&home).arg("info").output().unwrap());
    assert_eq!(
        v["clients"],
        serde_json::json!([
            {"registration": "production", "configured": false},
            {"registration": "preview", "configured": false}
        ])
    );
    athena(&home)
        .args([
            "config",
            "set",
            "client-id",
            "0oaEXAMPLEclient9876",
            "--env",
            "production",
        ])
        .assert()
        .success();
    let v = json_of(&athena(&home).arg("info").output().unwrap());
    assert_eq!(
        v["clients"][0],
        serde_json::json!({
            "registration": "production",
            "configured": true,
            "client_type": "public",
            "stored_in": "config",
            "client_id_ends_with": "9876"
        })
    );
    assert!(v.get("client").is_none(), "{v}");
    assert!(!v.to_string().contains("0oaEXAMPLE"), "{v}");

    let (code, v, _) = run_as(&home, &["--json", "auth", "status"]);
    assert_eq!(code, 0);
    assert_eq!(v["clients"][0]["client_id_ends_with"], "9876");
    assert_eq!(v["clients"][1]["configured"], false);
    assert!(!v.to_string().contains("0oaEXAMPLE"), "{v}");
    let out = athena_as(&home).args(["auth", "status"]).output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains("Client (production): public, ending 9876, in config"),
        "{text}"
    );
    assert!(
        text.contains("Client (preview): none configured;")
            && text.contains("`athena registration --env preview`"),
        "{text}"
    );
}

#[test]
fn an_unknown_practice_profile_is_exit_4() {
    let home = profiled();
    let (code, v, _) = run_as(&home, &["--json", "auth", "login", "--org", "nowhere"]);
    assert_eq!(code, 4);
    assert_eq!(v["error"]["code"], "not_found");
}

#[test]
fn signed_out_reads_are_exit_3_and_touch_nothing() {
    let home = profiled();
    for args in [
        vec!["--json", "documents", "list"],
        vec![
            "--json",
            "documents",
            "download",
            "DocumentReference/d-1",
            "-o",
            "x.pdf",
        ],
        vec!["--json", "api", "GET", "Patient/x"],
        vec!["--json", "records", "export", "-o", "out"],
    ] {
        let (code, v, _) = run_as(&home, &args);
        assert_eq!(code, 3, "{args:?}: {v}");
        assert_eq!(v["error"]["code"], "auth", "{args:?}");
    }
    assert!(
        !home.join("out").exists(),
        "a failed export creates no directory"
    );
}

#[test]
fn a_stream_that_fails_before_its_header_writes_nothing_to_stdout() {
    let home = profiled();
    let out = athena_as(&home)
        .args(["--json", "records", "export", "--ndjson"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(3));
    assert!(
        out.stdout.is_empty(),
        "stdout: {}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(String::from_utf8_lossy(&out.stderr).contains("no patient is signed in"));
}

#[test]
fn auth_status_signed_out_reads_no_keychain() {
    let home = profiled();
    let (code, v, _) = run_as(&home, &["--json", "auth", "status"]);
    assert_eq!(code, 0);
    assert_eq!(v["schema"], "auth-status/v1");
    assert_eq!(v["profile"], "adult1");
    assert_eq!(v["authenticated"], false);
    assert_eq!(v["method"], "browser-session");
    assert_eq!(v["sessions"], serde_json::json!([]));
    let (code, v, _) = run_as(&home, &["--json", "auth", "logout"]);
    assert_eq!(code, 4, "{v}");
    let (code, v, _) = run_as(&home, &["--json", "patients", "list"]);
    assert_eq!(code, 0);
    assert_eq!(v["schema"], "patient-list/v1");
    assert_eq!(v["items"], serde_json::json!([]));
}

#[test]
fn config_round_trips_and_stays_owner_only() {
    let home = tmp();
    let ok = |args: &[&str]| {
        let (code, v, err) = run(&home, args);
        assert_eq!(code, 0, "{args:?}: {v} {err}");
        v
    };
    ok(&[
        "--json",
        "config",
        "set",
        "client-id",
        "0oaPREVIEWEXAMPLE",
        "--env",
        "preview",
    ]);
    ok(&["--json", "config", "set", "redirect-ports", "47816,47817"]);
    ok(&["--json", "config", "set", "scope-version", "v1"]);
    ok(&["--json", "config", "unset", "scope-version"]);
    ok(&["--json", "config", "set", "scope-version", "v2"]);
    ok(&[
        "--json",
        "config",
        "set",
        "practice",
        "clinic",
        "--name",
        "Example clinic",
        "--env",
        "preview",
        "--practice-id",
        "195900",
        "--brand-id",
        "1",
        "--csg-id",
        "1",
        "--portal-host",
        "example.portal.athenahealth.com",
    ]);
    let shown = ok(&["--json", "config", "show"]);
    assert_eq!(shown["schema"], "config/v1");
    assert_eq!(shown["client_ids"]["preview"], "0oaPREVIEWEXAMPLE");
    assert_eq!(shown["practices"]["clinic"]["practice_id"], "195900");

    let orgs = ok(&["--json", "orgs", "list"]);
    assert_eq!(orgs["schema"], "org-list/v1");
    let items = orgs["items"].as_array().unwrap();
    let clinic = items.iter().find(|o| o["id"] == "clinic").unwrap();
    assert_eq!(
        clinic["fhir_base"],
        "https://api.preview.platform.athenahealth.com/195900/brand/1/csg/1/fhir/r4"
    );
    assert_eq!(clinic["client_id_configured"], true);
    let sandbox = items.iter().find(|o| o["id"] == "sandbox").unwrap();
    assert_eq!(sandbox["builtin"], true);
    assert_eq!(
        sandbox["fhir_base"],
        "https://api.preview.platform.athenahealth.com/fhir/r4"
    );

    let path = ok(&["--json", "config", "path"])["path"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(path.ends_with("athena/config.json"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    ok(&["--json", "config", "unset", "practice", "clinic"]);
    let (code, _, _) = run(&home, &["--json", "config", "unset", "practice", "clinic"]);
    assert_eq!(code, 4);
    ok(&["--json", "config", "unset", "client-id", "--env", "preview"]);
    let shown = ok(&["--json", "config", "show"]);
    assert!(shown.get("client_ids").is_none());
}

#[test]
fn a_config_flag_moves_every_file() {
    let home = tmp();
    let alt = home.join("elsewhere/athena.json");
    let alt_s = alt.to_str().unwrap();
    let (code, _, _) = run(
        &home,
        &[
            "--config",
            alt_s,
            "config",
            "set",
            "client-id",
            "x1",
            "--env",
            "production",
        ],
    );
    assert_eq!(code, 0);
    assert!(alt.exists());
    let (code, v, _) = run(&home, &["--json", "--config", alt_s, "config", "show"]);
    assert_eq!(code, 0);
    assert_eq!(v["client_ids"]["production"], "x1");
    assert!(!home.join("athena/config.json").exists());
}

#[test]
fn orgs_search_needs_the_directory() {
    let home = tmp();
    let (code, v, _) = run(&home, &["--json", "orgs", "search", "pediatrics"]);
    assert_eq!(code, 4);
    assert!(v["error"]["message"]
        .as_str()
        .unwrap()
        .contains("athena orgs refresh"));
    let (code, _, _) = run(
        &home,
        &["orgs", "refresh", "--url", "http://example.com/x.json"],
    );
    assert_eq!(code, 2, "a plain-http directory URL is refused");
}

#[test]
fn self_update_check_is_documented_but_not_run() {
    let home = tmp();
    athena(&home)
        .args(["self-update", "--help"])
        .assert()
        .success();
}

#[test]
fn relabel_changes_only_the_index() {
    let home = profiled();
    let state = home.join("athena");
    std::fs::create_dir_all(&state).unwrap();
    let index = state.join("sessions.v2.json");
    std::fs::write(
        &index,
        serde_json::json!({"version": 2, "sessions": [{
            "profile": "adult1",
            "org": "clinic",
            "patient": "a-900001.E-1001",
            "label": "draft",
            "environment": "production",
            "fhir_base": "https://api.platform.athenahealth.com/fhir/r4",
            "stored_at": "2026-01-01T00:00:00Z"
        }]})
        .to_string(),
    )
    .unwrap();
    let relabel = |from: &str, to: &str| {
        run_as(
            &home,
            &[
                "--json", "auth", "relabel", "--org", "clinic", "--from", from, "--to", to,
            ],
        )
    };
    let (code, json, _) = relabel("draft", "final");
    assert_eq!(code, 0, "{json}");
    assert_eq!(json["schema"], "auth-relabel/v1");
    assert_eq!(json["patient"], "a-900001.E-1001");
    assert_eq!(json["to"], "final");
    let saved: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&index).unwrap()).unwrap();
    assert_eq!(saved["sessions"][0]["label"], "final");
    let (code, json, _) = relabel("draft", "other");
    assert_eq!(code, 4, "{json}");
    let (code, json, _) = relabel("final", "two words");
    assert_eq!(code, 2, "{json}");
    assert!(json["error"]["message"].as_str().unwrap().contains("--to"));
}

#[test]
fn plain_file_export_refuses_a_real_practice_before_the_keychain() {
    let home = profiled();
    let state = home.join("athena");
    std::fs::create_dir_all(&state).unwrap();
    std::fs::write(
        state.join("sessions.v2.json"),
        serde_json::json!({"version": 2, "sessions": [{
            "profile": "adult1",
            "org": "clinic",
            "patient": "a-900001.E-1001",
            "label": "kid",
            "environment": "production",
            "fhir_base": "https://api.platform.athenahealth.com/900001/brand/1/csg/1/fhir/r4",
            "stored_at": "2026-01-01T00:00:00Z"
        }]})
        .to_string(),
    )
    .unwrap();
    let out_dir = home.join("out");
    let (code, json, _) = run_as(
        &home,
        &[
            "--json",
            "records",
            "export",
            "--patient",
            "kid",
            "-o",
            out_dir.to_str().unwrap(),
        ],
    );
    assert_eq!(code, 2);
    assert_eq!(json["error"]["code"], "usage");
    let message = json["error"]["message"].as_str().unwrap();
    assert!(message.contains("plain file"), "{message}");
    assert!(
        message.contains("medrec import --from athena --from-profile adult1 --patient kid"),
        "{message}"
    );
    assert!(!out_dir.exists());
}

#[test]
fn a_download_path_whose_directory_is_missing_or_a_file_is_refused_first() {
    let home = profiled();
    let missing = home.join("missing").join("x.pdf");
    let (code, json, _) = run_as(
        &home,
        &[
            "--json",
            "documents",
            "download",
            "DocumentReference/d-1",
            "-o",
            missing.to_str().unwrap(),
        ],
    );
    assert_eq!(code, 2);
    let message = json["error"]["message"].as_str().unwrap();
    assert!(message.contains("does not exist"), "{message}");
    assert!(!home.join("missing").exists());

    let file = home.join("a-file");
    std::fs::write(&file, b"").unwrap();
    let under_file = file.join("x.pdf");
    let (code, json, _) = run_as(
        &home,
        &[
            "--json",
            "documents",
            "download",
            "DocumentReference/d-1",
            "-o",
            under_file.to_str().unwrap(),
        ],
    );
    assert_eq!(code, 2);
    let message = json["error"]["message"].as_str().unwrap();
    assert!(message.contains("is a file, not a directory"), "{message}");
}

#[test]
fn org_and_patient_items_read_as_the_profiles_dtos() {
    use pk_med_records::dto::{Organization, PatientContext};
    let home = profiled();
    let state = home.join("athena");
    std::fs::create_dir_all(&state).unwrap();
    let bundle = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/directory/bundle.json"
    ))
    .unwrap();
    athena::directory::parse(bundle.as_slice(), "test", "2026-01-01T00:00:00Z".into())
        .unwrap()
        .save(&state.join("directory.json"))
        .unwrap();
    std::fs::write(
        state.join("sessions.v2.json"),
        serde_json::json!({"version": 2, "sessions": [{
            "profile": "adult1",
            "org": "clinic",
            "patient": "a-900001.E-1001",
            "label": "kid",
            "relationship": "proxy",
            "environment": "production",
            "fhir_base": "https://api.platform.athenahealth.com/900001/brand/1/csg/1/fhir/r4",
            "stored_at": "2026-01-01T00:00:00Z"
        }]})
        .to_string(),
    )
    .unwrap();

    for args in [
        &["--json", "orgs", "search", "pediatrics"][..],
        &["--json", "orgs", "list"][..],
    ] {
        let (code, v, err) = run(&home, args);
        assert_eq!(code, 0, "{args:?}: {err}");
        assert_eq!(v["schema"], "org-list/v1");
        for item in v["items"].as_array().unwrap() {
            let org: Organization = serde_json::from_value(item.clone())
                .unwrap_or_else(|e| panic!("{args:?}: {e}: {item}"));
            assert_eq!(org.vendor.as_deref(), Some("athenahealth"));
        }
    }

    let (code, v, err) = run_as(&home, &["--json", "patients", "list"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(v["schema"], "patient-list/v1");
    let patient: PatientContext = serde_json::from_value(v["items"][0].clone()).unwrap();
    assert_eq!(patient.organization, "clinic");
    assert_eq!(patient.kind.as_deref(), Some("patient"));
    assert_eq!(
        patient.session.as_deref(),
        Some("smart/clinic/a-900001.E-1001")
    );
}

#[test]
fn profiles_are_added_listed_and_removed() {
    let home = tmp();
    let (code, v, _) = run(&home, &["--json", "profiles", "list"]);
    assert_eq!(code, 0);
    assert_eq!(
        v,
        serde_json::json!({"schema": "profile-list/v1", "profiles": []})
    );
    let (code, v, _) = run(&home, &["--json", "profiles", "add", "adult2"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["schema"], "profile-change/v1");
    assert_eq!(v["action"], "added");
    let (code, _, err) = run(&home, &["profiles", "add", "adult2"]);
    assert_eq!(code, 2, "{err}");
    run(&home, &["--json", "profiles", "add", "adult1"]);
    for bad in ["Adult1", "a b", "-x", ""] {
        let (code, _, _) = run(&home, &["--json", "profiles", "add", bad]);
        assert_eq!(code, 2, "{bad:?}");
    }
    let (_, v, _) = run(&home, &["--json", "profiles", "list"]);
    assert_eq!(
        v["profiles"],
        serde_json::json!([{"name": "adult1"}, {"name": "adult2"}])
    );
    let config_path = home.join("athena").join("config.json");
    let config = std::fs::read_to_string(&config_path).unwrap();
    assert!(config.contains("\"profiles\""), "{config}");
    // The config names the household's practices: owner-only, whatever the
    // umask.
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(&config_path)
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600, "config.json is {:o}", mode & 0o777);

    // Removing asks first; without a terminal it needs --force.
    let (code, v, _) = run(&home, &["--json", "profiles", "remove", "adult2"]);
    assert_eq!(code, 6, "{v}");
    // What a removal deletes is tested in src/cli.rs: HOME is a scratch folder
    // here, where macOS has no keychain.
    let (code, _, _) = run(
        &home,
        &["--json", "profiles", "remove", "adult9", "--force"],
    );
    assert_eq!(code, 2);
}

#[test]
fn sign_ins_from_before_profiles_are_listed_and_moved_by_name() {
    let home = profiled();
    let state = home.join("athena");
    std::fs::write(
        state.join("sessions.json"),
        serde_json::json!({"sessions": [
            {
                "org": "clinic",
                "patient": "a-900001.E-1001",
                "label": "kid",
                "environment": "production",
                "fhir_base": "https://api.platform.athenahealth.com/fhir/r4",
                "stored_at": "2026-01-01T00:00:00Z"
            },
            {
                "org": "clinic",
                "patient": "a-900001.E-1002",
                "label": "other",
                "environment": "production",
                "fhir_base": "https://api.platform.athenahealth.com/fhir/r4",
                "stored_at": "2026-01-01T00:00:00Z"
            }
        ]})
        .to_string(),
    )
    .unwrap();
    let (code, v, _) = run(&home, &["--json", "profiles", "list"]);
    assert_eq!(code, 0);
    assert_eq!(v["unassigned"].as_array().unwrap().len(), 2);
    assert_eq!(v["unassigned"][0]["label"], "kid");
    // A profile's commands do not see them, and say so.
    let (code, v, err) = run_as(&home, &["--json", "patients", "list"]);
    assert_eq!(code, 0);
    assert_eq!(v["items"], serde_json::json!([]));
    assert!(err.contains("2 sign-ins stored before v0.4.0"), "{err}");
    let (code, v, _) = run_as(&home, &["--json", "records", "export", "--ndjson"]);
    assert_eq!(code, 3, "{v}");

    // Refusals come before any keychain read: an unknown sign-in, a bad
    // name. (Moving one is the unit tests', with keys in memory.)
    let (code, _, _) = run(
        &home,
        &[
            "--json",
            "profiles",
            "migrate",
            "adult1",
            "--org",
            "clinic",
            "--patient",
            "nobody",
        ],
    );
    assert_eq!(code, 4);
    let (code, v, _) = run(
        &home,
        &[
            "--json",
            "profiles",
            "migrate",
            "Adult1",
            "--org",
            "clinic",
            "--patient",
            "kid",
        ],
    );
    assert_eq!(code, 2, "{v}");
    let (code, _, _) = run(
        &home,
        &["--json", "profiles", "migrate", "adult1", "--org", "clinic"],
    );
    assert_eq!(code, 2);
    // v0.3.x's index is read, never written.
    let (code, _, _) = run_as(&home, &["--json", "auth", "status"]);
    assert_eq!(code, 0);
    assert!(!state.join("sessions.v2.json").exists());
}

/// What v0.6.2 wrote lists under the same names, with no sign-in and no
/// keychain read: only the config and the index are read here.
#[test]
fn what_v0_6_2_wrote_lists_as_it_did() {
    let home = tmp();
    let old: Value = serde_json::from_str(include_str!("fixtures/written-by-v0.6.2.json")).unwrap();
    std::fs::create_dir_all(home.join("athena")).unwrap();
    let write = |file: &str, v: &Value| {
        std::fs::write(home.join("athena").join(file), v.to_string()).unwrap();
    };
    write("config.json", &old["config"]);
    write("sessions.v2.json", &old["index"]);
    let (_, v, _) = run(&home, &["--json", "profiles", "list"]);
    assert_eq!(
        v["profiles"],
        serde_json::json!([{"name": "adult1"}, {"name": "adult2"}])
    );
    assert_eq!(v["unassigned"][0]["label"], "kid3");
    let labels = |profile: &str| {
        let (code, v, _) = run(&home, &["--json", "--profile", profile, "patients", "list"]);
        assert_eq!(code, 0);
        let items = v["items"].as_array().unwrap().clone();
        items
            .iter()
            .map(|p| p["label"].as_str().unwrap().to_string())
            .collect::<Vec<_>>()
    };
    assert_eq!(labels("adult1"), ["kid1", "kid2"]);
    assert_eq!(labels("adult2"), ["kid1"]);
    let (code, _, err) = run(&home, &["profiles", "rename", "adult1", "home"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(labels("home"), ["kid1", "kid2"]);
}

/// Every command that changes the config goes through `ConfigStore`: the
/// file stays owner-only and keeps the key that keeps an older athena out,
/// and changes made at the same time all land.
#[test]
fn the_config_is_written_only_through_the_config_store() {
    use std::os::unix::fs::PermissionsExt;
    let home = tmp();
    let path = home.join("athena/config.json");
    let (code, _, err) = run(&home, &["profiles", "add", "adult1"]);
    assert_eq!(code, 0, "{err}");
    for args in [
        &[
            "config",
            "set",
            "client-id",
            "0oaEXAMPLE",
            "--env",
            "preview",
        ][..],
        &["config", "set", "redirect-ports", "47816"],
        &["config", "set", "scope-version", "v1"],
        &["config", "set", "practice", "clinic", "--name", "Clinic"],
        &["config", "unset", "client-id", "--env", "preview"],
        &["config", "unset", "redirect-ports"],
        &["config", "unset", "scope-version"],
        &["config", "unset", "practice", "clinic"],
        &["profiles", "add", "adult2"],
        &["profiles", "rename", "adult2", "home"],
    ] {
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let (code, _, err) = run(&home, args);
        assert_eq!(code, 0, "{args:?}: {err}");
        let config: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let newer = pk_cli_config::profile::NEWER_KEY;
        assert!(config["profiles"].get(newer).is_some(), "{args:?}");
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "{args:?}");
    }
    let practices: Vec<String> = (0..8).map(|n| format!("clinic{n}")).collect();
    std::thread::scope(|s| {
        for slug in &practices {
            let home = &home;
            s.spawn(move || assert_eq!(run(home, &["config", "set", "practice", slug]).0, 0));
        }
    });
    let (_, v, _) = run(&home, &["--json", "config", "show"]);
    for slug in &practices {
        assert!(v["practices"].get(slug).is_some(), "{slug} was lost");
    }
}

/// `auth reset` is for every `--config`: it asks first, or needs --force, and
/// takes no `--profile`.
#[test]
fn auth_reset_needs_force_without_a_terminal() {
    let home = profiled();
    let (code, v, _) = run(&home, &["--json", "auth", "reset"]);
    assert_eq!(code, 6);
    assert_eq!(v["error"]["code"], "confirmation_required");
    assert_eq!(run_as(&home, &["auth", "reset", "--force"]).0, 2);
}

/// `auth reset` counts what went as `entries_removed` (0.9.0), and as
/// `sign_ins_removed` too, deprecated, and names, as its remedy, the sign-in of each profile
/// and practice the index listed. The index rows go too.
#[test]
fn auth_reset_names_who_signs_in_again() {
    let home = profiled();
    let state = home.join("athena");
    let index = state.join("sessions.v2.json");
    std::fs::write(
        &index,
        serde_json::json!({"version": 2, "sessions": [{
            "profile": "adult1",
            "org": "clinic",
            "patient": "a-900001.E-1001",
            "environment": "production",
            "fhir_base": "https://api.platform.athenahealth.com/fhir/r4",
            "stored_at": "2026-01-01T00:00:00Z"
        }]})
        .to_string(),
    )
    .unwrap();
    let (code, v, err) = run(&home, &["--json", "auth", "reset", "--force"]);
    // HOME is a scratch folder: macOS has no keychain to reach there, and the
    // reset stops with nothing removed.
    if cfg!(target_os = "macos") {
        assert_eq!(
            (code, &v["error"]["reason"]),
            (5, &"keychain_unreachable".into()),
            "{v}"
        );
        let kept: Value = serde_json::from_str(&std::fs::read_to_string(&index).unwrap()).unwrap();
        assert_eq!(kept["sessions"].as_array().unwrap().len(), 1, "{kept}");
        return;
    }
    assert_eq!(code, 0, "{v} {err}");
    assert_eq!(v["schema"], "auth-reset/v1", "{v}");
    assert_eq!(v["entries_removed"], 0, "{v}");
    assert_eq!(v["sign_ins_removed"], v["entries_removed"], "{v}");
    assert_eq!(v["ended_at_provider"], false, "{v}");
    assert_eq!(
        v["remedy"], "sign in again: `athena --profile adult1 auth login --org clinic`",
        "{v}"
    );
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(&index).unwrap()).unwrap();
    assert_eq!(saved["sessions"], serde_json::json!([]), "{saved}");
}

/// An export that fails before its stream begins ends stderr with its `--json`
/// error document, for medrec to read its reason; stdout stays empty.
#[test]
fn an_export_that_fails_before_its_header_ends_stderr_with_its_error_document() {
    let home = profiled();
    let out = athena_as(&home)
        .args([
            "records",
            "export",
            "--org",
            "clinic",
            "--patient",
            "a-1",
            "--ndjson",
        ])
        .output()
        .unwrap();
    assert!(out.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&out.stderr);
    let v: Value =
        serde_json::from_str(stderr.lines().last().unwrap()).unwrap_or_else(|_| panic!("{stderr}"));
    assert_eq!(v["error"]["code"], "not_found", "{v}");
    assert_ne!(out.status.code(), Some(0));
}
