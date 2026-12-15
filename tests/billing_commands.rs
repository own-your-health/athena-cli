//! `athena billing` as a command, over a saved page. The page's text comes
//! from a stand-in for `pdftotext` (`ATHENA_PDFTOTEXT`) that prints a fixture,
//! so no test needs poppler, a browser, the network or the keychain.
//! `billing open` gets a stand-in for the browser too (`ATHENA_OPENER`) and a
//! temp downloads folder, so nothing opens on screen.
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
    script(&tool, &format!("cat '{}'", words.display()));
    tool
}

fn script(path: &Path, body: &str) {
    std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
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
        // Of the pages in the fixtures: the code, where the receipts go, the
        // card's kind and the agreement's text.
        for private in [CODE, "example.com", "Examplecard", "I agree"] {
            assert!(!shown.contains(private), "{args:?} shows {private}");
        }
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
    let code = |i: usize| trailer["skipped"][i]["code"].as_str().unwrap();
    assert_eq!((code(0), code(1)), ("not_shown", "holds_code"));
}

#[test]
fn the_page_is_exported_only_when_asked_for() {
    let args = ["billing", "export", PDF, "--ndjson", "--include-page"];
    let r = run("one-bill.txt", &args);
    assert_eq!(r.exit, 0, "{}", r.err);
    let (lines, trailer) = r.stream();
    assert_eq!(count(&lines, "DocumentReference"), 1);
    assert_eq!(count(&lines, "Binary"), 1);
    assert_eq!(trailer["skipped"].as_array().unwrap().len(), 1);
    assert_eq!(trailer["skipped"][0]["code"], "not_shown");
}

/// A `pdftotext` that prints `plan_text` for `plan.pdf`, and
/// the bill for any other.
fn two_pages(home: &Path, plan_text: &str) -> PathBuf {
    let (bill, plan, tool) = (
        home.join("bill.txt"),
        home.join("plan.txt"),
        home.join("pdftotext"),
    );
    std::fs::write(&bill, fixture("one-bill.txt")).unwrap();
    std::fs::write(&plan, plan_text).unwrap();
    script(
        &tool,
        &format!(
            "case \"$*\" in */plan.pdf*) cat '{}';; *) cat '{}';; esac",
            plan.display(),
            bill.display()
        ),
    );
    tool
}

#[test]
fn a_plan_is_shown_and_exported_beside_its_bill() {
    let home = home();
    let tool = two_pages(&home, &fixture("plan-confirmed.txt"));
    let plan = home.join("plan.pdf");
    std::fs::copy(PDF, &plan).unwrap();
    let plan = plan.to_str().unwrap();

    let r = run_with(&home, &tool, &["billing", "show", plan]);
    assert_eq!(r.exit, 0, "{}", r.err);
    assert!(r.out.contains("payment plan, confirmed"), "{}", r.out);
    let r = run_with(&home, &tool, &["billing", "show", plan, "--json"]);
    assert_eq!(r.json()["schema"], "billing-plan-page/v1");

    let export = |args: &[&str]| {
        run_with(
            &home,
            &tool,
            &[&["billing", "export", "--ndjson"][..], args].concat(),
        )
    };
    let r = export(&[PDF, "--plan", plan]);
    assert_eq!(r.exit, 0, "{}", r.err);
    let (lines, trailer) = r.stream();
    assert_eq!(count(&lines, "Contract"), 1);
    assert_eq!(count(&lines, "Invoice"), 1);
    assert_eq!(count(&lines, "PaymentReconciliation"), 0);
    assert_eq!(trailer["complete"], true);

    // The two the wrong way round, and the plan alone.
    for args in [
        &[plan, "--plan", PDF][..],
        &[plan][..],
        &[PDF, "--plan", PDF][..],
    ] {
        let r = export(args);
        assert_eq!((r.exit, r.out.as_str()), (2, ""), "{args:?}: {}", r.err);
    }
}

#[test]
fn a_plan_that_is_not_these_bills_gives_nothing() {
    let confirmed = fixture("plan-confirmed.txt");
    for (text, words) in [
        (fixture("plan-setup.txt"), "was started"),
        (
            confirmed.replace("Example Family Practice", "Another Example Practice"),
            "two practices",
        ),
        (confirmed.replace("$40.00", "$39.90"), "amount due"),
    ] {
        let home = home();
        let tool = two_pages(&home, &text);
        let plan = home.join("plan.pdf");
        std::fs::copy(PDF, &plan).unwrap();
        let plan = plan.to_str().unwrap();
        let args = ["billing", "export", PDF, "--ndjson", "--plan", plan];
        let r = run_with(&home, &tool, &args);
        assert_eq!((r.exit, r.out.as_str()), (2, ""), "{}", r.err);
        assert!(r.err.contains(words), "{words}: {}", r.err);
    }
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

/// `billing open` in a home of its own, where the "browser" is a shell script
/// and a PDF's text is the file itself. The script finds the folder in `$D`
/// and these files in `$H`: `quickpay.pdf`, the page, and `other.pdf`.
struct Open {
    home: PathBuf,
    downloads: PathBuf,
}

impl Open {
    fn new() -> Open {
        let home = home();
        let downloads = home.join("Downloads");
        std::fs::create_dir(&downloads).unwrap();
        std::fs::write(home.join("quickpay.pdf"), pdf(&fixture("one-bill.txt"))).unwrap();
        std::fs::write(home.join("other.pdf"), pdf("SECRETWORDS")).unwrap();
        // `pdftotext -layout -enc UTF-8 -q <file> -`
        script(&home.join("pdftotext"), "cat \"$5\"");
        Open { home, downloads }
    }

    /// Run with `saves` as what the owner does once the page is open.
    fn run(&self, saves: &str, args: &[&str]) -> Run {
        let opener = self.home.join("opener");
        let body = format!(
            "H='{}'; D='{}'\nprintf '%s\\n' \"$@\" > \"$H/argv\"\nps -ww -o args= -p $PPID >> \"$H/argv\"\n\
             env >> \"$H/argv\"\ncp \"$1\" \"$H/redirect\"\n({saves}) >/dev/null 2>&1 &",
            self.home.display(),
            self.downloads.display()
        );
        script(&opener, &body);
        let out = Command::cargo_bin("athena")
            .unwrap()
            .env("HOME", &self.home)
            .env("XDG_CONFIG_HOME", &self.home)
            .env("TMPDIR", &self.home)
            .env("ATHENA_KEYCHAIN_SERVICE", "piekstra.athena.hermetic-tests")
            .env("ATHENA_PDFTOTEXT", self.home.join("pdftotext"))
            .env("ATHENA_OPENER", &opener)
            .env_remove("ATHENA_CONFIG")
            .args(["billing", "open"])
            .args(args)
            .write_stdin(format!("{CODE}\n"))
            .output()
            .unwrap();
        let run = Run {
            exit: out.status.code().unwrap_or(-1),
            out: String::from_utf8(out.stdout).unwrap(),
            err: String::from_utf8(out.stderr).unwrap(),
        };
        let argv = std::fs::read_to_string(self.home.join("argv")).unwrap_or_default();
        for shown in [&run.out, &run.err, &argv] {
            assert!(!shown.contains(CODE), "the statement's code is in {shown}");
            assert!(!shown.contains("SECRETWORDS"), "{shown}");
        }
        // The file that held the code is gone, its directory too.
        for entry in std::fs::read_dir(&self.home).unwrap().flatten() {
            let name = entry.file_name().into_string().unwrap();
            assert!(!name.starts_with("athena-quickpay-"), "{name} is left");
        }
        run
    }
}

fn pdf(text: &str) -> String {
    format!("%PDF-1.4\n{text}")
}

#[test]
fn open_shows_the_page_the_owner_saves() {
    let open = Open::new();
    let r = open.run("sleep 1; cp \"$H/quickpay.pdf\" \"$D/page.pdf\"", &[]);
    assert_eq!(r.exit, 0, "{}", r.err);
    let saved = open.downloads.join("page.pdf");
    assert!(r.out.starts_with("Example Family Practice: $40.00 due"));
    assert!(r.out.contains(&format!("Saved page: {}", saved.display())));
    assert!(r.err.contains("Press Continue"), "{}", r.err);
    assert!(r.err.contains("keep it private"), "{}", r.err);
    // The browser was sent to the page, code and all, by the file alone.
    let redirect = std::fs::read_to_string(open.home.join("redirect")).unwrap();
    assert!(redirect.contains("payment.patient.athenahealth.com/statement/?code=EXAMPLECODE"));
    let argv = std::fs::read_to_string(open.home.join("argv")).unwrap();
    assert!(argv.contains("billing open"), "ps saw the command: {argv}");
    // The owner's file is as they saved it.
    assert_eq!(
        std::fs::read_to_string(saved).unwrap(),
        pdf(&fixture("one-bill.txt"))
    );
}

#[test]
fn open_json_is_the_page_and_its_path() {
    let open = Open::new();
    let r = open.run("cp \"$H/quickpay.pdf\" \"$D/Page.PDF\"", &["--json"]);
    assert_eq!(r.exit, 0, "{}", r.err);
    let v = r.json();
    assert_eq!(v["schema"], "billing-page/v1");
    assert_eq!(
        v["file"],
        open.downloads.join("Page.PDF").display().to_string()
    );
}

#[test]
fn open_waits_for_the_whole_file() {
    let open = Open::new();
    let saves = "head -c 700 \"$H/quickpay.pdf\" > \"$D/page.pdf\"; sleep 3; \
                 tail -c +701 \"$H/quickpay.pdf\" >> \"$D/page.pdf\"";
    let r = open.run(saves, &["--timeout", "20"]);
    assert_eq!(r.exit, 0, "{}", r.err);
    assert!(r.out.contains("$40.00 due"), "{}", r.out);
}

#[test]
fn open_passes_over_other_pdfs_and_old_ones() {
    let open = Open::new();
    let old = open.downloads.join("old-page.pdf");
    std::fs::copy(open.home.join("quickpay.pdf"), &old).unwrap();
    // Made before the command, moved in while it waits.
    std::fs::copy(&old, open.home.join("moved.pdf")).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(1500));
    let saves =
        "cp \"$H/other.pdf\" \"$D/private-name.pdf\"; mv \"$H/moved.pdf\" \"$D/moved.pdf\"; \
                 cp \"$H/quickpay.pdf\" \"$D/page.txt\"; ln -s \"$H/quickpay.pdf\" \"$D/link.pdf\"";
    let r = open.run(saves, &["--timeout", "4"]);
    assert_eq!((r.exit, r.out.as_str()), (1, ""), "{}", r.err);
    assert!(
        r.err
            .contains("within 4 seconds (1 other new PDF was left alone)"),
        "{}",
        r.err
    );
    for name in ["private-name", "old-page", "moved", "link"] {
        assert!(!r.err.contains(name), "{}", r.err);
    }
    for name in ["private-name.pdf", "old-page.pdf", "moved.pdf"] {
        assert!(open.downloads.join(name).exists(), "{name}");
    }
}

#[test]
fn open_ends_at_a_page_saving_again_does_not_help() {
    let open = Open::new();
    let plan = fixture("one-bill.txt").replace("Questions?", "Your Payment Plan\nQuestions?");
    std::fs::write(open.home.join("plan.pdf"), pdf(&plan)).unwrap();
    let started = std::time::Instant::now();
    let r = open.run("cp \"$H/plan.pdf\" \"$D/page.pdf\"", &["--timeout", "60"]);
    assert_eq!((r.exit, r.out.as_str()), (1, ""), "{}", r.err);
    assert!(r.err.contains("payment plan"), "{}", r.err);
    assert!(started.elapsed().as_secs() < 40, "it waited out the time");
}

#[test]
fn open_says_why_a_saved_page_cannot_be_read_and_waits_for_another() {
    let sums = fixture("one-bill.txt").replace("$1,200.00", "$1,201.00");
    let bad = "cp \"$H/bad.pdf\" \"$D/page.pdf\"";
    let open = Open::new();
    std::fs::write(open.home.join("bad.pdf"), pdf(&sums)).unwrap();
    let r = open.run(bad, &["--timeout", "4"]);
    assert_eq!((r.exit, r.out.as_str()), (1, ""), "{}", r.err);
    assert!(r.err.contains("does not add up"), "{}", r.err);

    let open = Open::new();
    std::fs::write(open.home.join("bad.pdf"), pdf(&sums)).unwrap();
    let saves = format!("{bad}; sleep 4; cp \"$H/quickpay.pdf\" \"$D/again.pdf\"");
    let r = open.run(&saves, &["--timeout", "20"]);
    assert_eq!(r.exit, 0, "{}", r.err);
    assert!(r.err.contains("save it again"), "{}", r.err);
    assert!(r.out.contains("again.pdf"));
}

#[test]
fn open_checks_what_it_needs_before_the_browser() {
    let open = Open::new();
    let missing = open.home.join("nowhere").display().to_string();
    let r = open.run("true", &["--downloads", &missing]);
    assert_eq!(r.exit, 4, "{}", r.err);
    let r = open.run("true", &["--timeout", "0"]);
    assert_eq!(r.exit, 2, "{}", r.err);
    std::fs::remove_file(open.home.join("pdftotext")).unwrap();
    let r = open.run("true", &[]);
    assert_eq!(r.exit, 1, "{}", r.err);
    assert!(!open.home.join("argv").exists(), "the browser was opened");
}

#[test]
fn open_stopped_partway_leaves_no_code_behind() {
    for signal in ["INT", "TERM"] {
        let open = Open::new();
        // The opener's parent is athena. `run` checks that the file is gone.
        let r = open.run(&format!("sleep 1; kill -{signal} $PPID"), &[]);
        assert_eq!((r.exit, r.out.as_str()), (130, ""), "{signal}: {}", r.err);
    }
}
