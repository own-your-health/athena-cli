//! `athena billing` as a command, over a saved page. The page's text comes
//! from a stand-in for `pdftotext` (`ATHENA_PDFTOTEXT`) that prints a fixture,
//! so no test needs poppler, a browser, the network or the keychain.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use assert_cmd::Command;
use pk_med_records::stream::RecordsReader;
use serde_json::Value;

const PDF: &str = "tests/fixtures/billing/page.pdf";
const CODE: &str = "EXAMPLECODE";

struct Run {
    exit: i32,
    out: String,
    err: String,
}

impl Run {
    fn json(&self) -> Value {
        serde_json::from_str(&self.out).unwrap_or_else(|e| panic!("{e}: {}", self.err))
    }

    /// The stream's lines after the header, and its trailer.
    fn stream(&self) -> (Vec<Value>, Value) {
        RecordsReader::new(self.out.as_bytes()).header().unwrap();
        let mut lines: Vec<Value> = self
            .out
            .lines()
            .skip(1)
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let trailer = lines.pop().unwrap();
        (lines, trailer)
    }
}

fn home() -> PathBuf {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "athena-cli-billing-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A `pdftotext` that prints `text`.
fn tool(home: &Path, text: &str) -> PathBuf {
    let (words, tool) = (home.join("page.txt"), home.join("pdftotext"));
    std::fs::write(&words, text).unwrap();
    std::fs::write(&tool, format!("#!/bin/sh\ncat '{}'\n", words.display())).unwrap();
    std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
    tool
}

fn run_with(home: &Path, tool: &Path, args: &[&str]) -> Run {
    let out = Command::cargo_bin("athena")
        .unwrap()
        .env("XDG_CONFIG_HOME", home)
        .env("HOME", home)
        .env("ATHENA_KEYCHAIN_SERVICE", "piekstra.athena.hermetic-tests")
        .env("ATHENA_PDFTOTEXT", tool)
        .env_remove("ATHENA_CONFIG")
        .args(args)
        .output()
        .unwrap();
    let run = Run {
        exit: out.status.code().unwrap_or(-1),
        out: String::from_utf8(out.stdout).unwrap(),
        err: String::from_utf8(out.stderr).unwrap(),
    };
    for shown in [&run.out, &run.err] {
        assert!(!shown.contains(CODE), "{args:?} shows the statement's code");
    }
    run
}

fn fixture(name: &str) -> String {
    std::fs::read_to_string(format!("tests/fixtures/billing/{name}")).unwrap()
}

fn run(name: &str, args: &[&str]) -> Run {
    let home = home();
    run_with(&home, &tool(&home, &fixture(name)), args)
}

fn count(lines: &[Value], kind: &str) -> usize {
    lines.iter().filter(|v| v["resourceType"] == kind).count()
}

#[test]
fn show_prints_the_bill() {
    let r = run("one-bill.txt", &["billing", "show", PDF]);
    assert_eq!(r.exit, 0, "{}", r.err);
    assert!(r
        .out
        .starts_with("Example Family Practice: $40.00 due on 1 open bill"));
    for words in [
        "$1200.00",
        "-$300.00",
        "2026-01-05",
        "Example service A",
        "Due Now",
    ] {
        assert!(r.out.contains(words), "{words}: {}", r.out);
    }
}

#[test]
fn show_json_is_one_document() {
    let r = run("three-bills.txt", &["billing", "show", PDF, "--json"]);
    assert_eq!(r.exit, 0, "{}", r.err);
    let v = r.json();
    assert_eq!(v["schema"], "billing-page/v1");
    assert_eq!(v["state"], "open");
    assert_eq!(v["bills"].as_array().unwrap().len(), 3);
    assert_eq!(v["payment_plans"].as_array().unwrap().len(), 0);
    // The source's spelling, cents kept.
    assert!(r.out.contains("100.00"), "{}", r.out);
}

#[test]
fn export_is_a_records_stream() {
    let r = run("one-bill.txt", &["billing", "export", PDF, "--ndjson"]);
    assert_eq!(r.exit, 0, "{}", r.err);
    let (lines, trailer) = r.stream();
    for kind in ["Organization", "Patient", "Account", "Invoice"] {
        assert_eq!(count(&lines, kind), 1, "{kind}");
    }
    for kind in ["PaymentReconciliation", "DocumentReference", "Binary"] {
        assert_eq!(count(&lines, kind), 0, "{kind}");
    }
    assert_eq!(trailer["complete"], true);
    assert_eq!(trailer["skipped"][0]["code"], "holds_code");
}

#[test]
fn the_page_is_exported_only_when_asked_for() {
    let args = ["billing", "export", PDF, "--ndjson", "--include-page"];
    let r = run("one-bill.txt", &args);
    assert_eq!(r.exit, 0, "{}", r.err);
    let (lines, trailer) = r.stream();
    assert_eq!(count(&lines, "DocumentReference"), 1);
    assert_eq!(count(&lines, "Binary"), 1);
    assert_eq!(trailer["skipped"].as_array().unwrap().len(), 0);
}

#[test]
fn export_is_one_patients() {
    let r = run("three-bills.txt", &["billing", "export", PDF, "--ndjson"]);
    assert_eq!((r.exit, r.out.as_str()), (2, ""), "{}", r.err);
    assert!(r.err.contains("--patient"), "{}", r.err);
    assert!(!r.err.contains("Testpatient"), "{}", r.err);

    let shown = run("three-bills.txt", &["billing", "show", PDF, "--json"]).json();
    let id = shown["bills"][0]["patient"]["id"].as_str().unwrap();
    let args = ["billing", "export", PDF, "--ndjson", "--patient"];
    let r = run("three-bills.txt", &[&args[..], &[id]].concat());
    assert_eq!(r.exit, 0, "{}", r.err);
    assert_eq!(count(&r.stream().0, "Invoice"), 2);

    let r = run("three-bills.txt", &[&args[..], &["q0"]].concat());
    assert_eq!((r.exit, r.out.as_str()), (4, ""), "{}", r.err);
}

#[test]
fn export_needs_ndjson_and_nothing_else() {
    let r = run("one-bill.txt", &["billing", "export", PDF]);
    assert_eq!((r.exit, r.out.as_str()), (2, ""), "{}", r.err);
    let r = run(
        "one-bill.txt",
        &["billing", "export", PDF, "--ndjson", "--json"],
    );
    assert_eq!((r.exit, r.out.as_str()), (2, ""), "{}", r.err);
}

#[test]
fn a_page_that_cannot_be_read_gives_nothing() {
    let home = home();
    let plan = fixture("one-bill.txt").replace("Questions?", "Your Payment Plan\nQuestions?");
    let sums = fixture("one-bill.txt").replace("$1,200.00", "$1,201.00");
    for (text, exit, words) in [
        (plan.as_str(), 1, "payment plan"),
        (sums.as_str(), 1, "does not add up"),
        ("another document", 2, "Make a Payment"),
    ] {
        let tool = tool(&home, text);
        for args in [
            &["billing", "show", PDF][..],
            &["billing", "export", PDF, "--ndjson"][..],
        ] {
            let r = run_with(&home, &tool, args);
            assert_eq!((r.exit, r.out.as_str()), (exit, ""), "{}", r.err);
            assert!(r.err.contains(words), "{}", r.err);
            assert!(!r.err.contains("Testpatient"), "{}", r.err);
        }
    }
}

#[test]
fn files_and_pdftotext_are_checked() {
    let r = run("one-bill.txt", &["billing", "show", "no-such-page.pdf"]);
    assert_eq!(r.exit, 4, "{}", r.err);
    let r = run("one-bill.txt", &["billing", "show", "Cargo.toml"]);
    assert_eq!(r.exit, 2, "{}", r.err);
    let home = home();
    let r = run_with(
        &home,
        &home.join("no-pdftotext"),
        &["billing", "show", PDF, "--json"],
    );
    assert_eq!(r.exit, 1, "{}", r.err);
    assert!(
        format!("{}{}", r.out, r.err).contains("poppler"),
        "{}",
        r.err
    );
}
