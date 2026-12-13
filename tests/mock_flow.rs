//! The sign-in, the stream and the documents against the loopback mock,
//! in-process, with tokens in memory: nothing here reads or writes the
//! keychain.

mod support;

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use athena::config::{Practice, ScopeSpelling};
use athena::documents;
use athena::env::Environment;
use athena::export;
use athena::fhir::{Client, Live};
use athena::login;
use athena::logout;
use athena::session::{self, key};
use athena::stream;
use pk_cli_auth::refresh_lock::RefreshLock;
use pk_cli_auth::vault::{KeyStore, MemoryKeys, Vault};
use pk_cli_config::profile::{ProfileName, StoredProfile};
use pk_cli_config::ConfigStore;
use pk_cli_core::{CliError, RangeArgs, Reason};
use pk_cli_http::BlockingTransport;
use pk_cli_secrets::Secret;
use pk_med_smart::{Held, MemoryStore, SessionStore, SmartSession};
use serde_json::Value;
use support::mock::{self, Mock};

fn practice(m: &Mock) -> Practice {
    Practice {
        name: Some("Mock practice".into()),
        environment: Environment::Custom,
        fhir_base: Some(m.fhir_base()),
        ..Practice::default()
    }
}

fn prepare(m: &Mock, http: &BlockingTransport) -> login::Pending {
    prepare_with(m, http, ScopeSpelling::V2)
}

fn prepare_with(
    m: &Mock,
    http: &BlockingTransport,
    scope_version: ScopeSpelling,
) -> login::Pending {
    login::prepare(
        http,
        &login::Request {
            profile: "adult1",
            org: "mock",
            practice: &practice(m),
            org_name: "Mock practice",
            client_id: mock::CLIENT_ID,
            ports: &[0],
            timeout: Duration::from_secs(30),
            scope_version,
        },
    )
    .expect("prepare the sign-in")
}

fn now() -> u64 {
    athena::unix_now() as u64
}

fn sign_in(m: &Mock, http: &BlockingTransport) -> SmartSession {
    let pending = prepare(m, http);
    let start = pending.start_url();
    let browser = thread::spawn(move || mock::click_through(&start));
    let outcome = pending.finish(http, now()).expect("finish the sign-in");
    let page = browser.join().unwrap();
    assert_eq!(page.status, 200);
    assert!(page.body.contains("signed in"), "{}", page.body);
    assert_eq!(outcome.relationship, Some("proxy"));
    outcome.session
}

fn no_sleep(_: Duration) {}

/// A refresh lock of this test's own.
fn lock() -> RefreshLock {
    static N: AtomicU32 = AtomicU32::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    RefreshLock::at(
        std::env::temp_dir().join(format!("athena-mock-flow-{}-{n}.lock", std::process::id())),
    )
}

/// The session stored in `store`, and a client over it.
fn client(http: &BlockingTransport, store: &Arc<MemoryStore>, signed_in: &SmartSession) -> Client {
    store.save(signed_in).unwrap();
    let live = Live::start_in(
        Some("adult1"),
        store.clone(),
        lock(),
        http.clone(),
        signed_in.clone(),
    )
    .expect("start the session");
    Client::new(http.clone(), live)
        .expect("a client")
        .sleeper(no_sleep)
}

fn stored(store: &MemoryStore) -> SmartSession {
    store
        .load(&key("mock", mock::PATIENT))
        .unwrap()
        .expect("a stored session")
}

fn header(signed_in: &SmartSession) -> stream::Header {
    stream::header(
        stream::Organization {
            id: "mock".into(),
            name: "Mock practice".into(),
            fhir_base: signed_in.fhir_base.clone(),
            vendor: Some(stream::VENDOR.into()),
            location: None,
            aliases: Vec::new(),
        },
        stream::PatientContext {
            id: signed_in.patient.clone().unwrap_or_default(),
            organization: "mock".into(),
            label: Some("kid".into()),
            relationship: Some("proxy".into()),
            kind: Some(stream::kind::PATIENT.into()),
            member_role: None,
            fhir_user: None,
            name: None,
            session: None,
        },
        None,
        "2026-01-01T00:00:00Z".into(),
    )
}

/// One export into memory, as `athena records export --ndjson` writes it:
/// the stream's text, and the error that cut it short (recorded in the
/// trailer as `complete: false`).
fn pull(c: &Client, signed_in: &SmartSession) -> (String, Result<(), CliError>) {
    pull_since(c, signed_in, None)
}

fn pull_since(
    c: &Client,
    signed_in: &SmartSession,
    since: Option<&str>,
) -> (String, Result<(), CliError>) {
    let mut buf = Vec::new();
    let mut header = header(signed_in);
    header.since = since.map(str::to_string);
    let (_, error) = export::write_stream(
        &mut buf,
        &header,
        || "2026-01-01T00:00:01Z".into(),
        |w| export::export(c, w, since),
    )
    .unwrap();
    (String::from_utf8(buf).unwrap(), error.map_or(Ok(()), Err))
}

/// A new, empty directory for one test.
fn scratch(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("athena-mock-flow-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn lines(text: &str) -> Vec<Value> {
    text.lines()
        .map(|l| serde_json::from_str(l).expect("every line is JSON"))
        .collect()
}

#[test]
fn a_caregiver_sign_in_gets_tokens_for_the_chosen_patient() {
    let m = Mock::start(0);
    let http = BlockingTransport::new().unwrap();
    let tokens = sign_in(&m, &http);
    assert_eq!(tokens.organization, "mock");
    assert_eq!(tokens.patient.as_deref(), Some(mock::PATIENT));
    assert_eq!(tokens.account(), key("mock", mock::PATIENT));
    assert_eq!(tokens.fhir_user.as_deref(), Some(mock::FHIR_USER));
    assert_eq!(tokens.client_id, mock::CLIENT_ID);
    assert!(tokens.tokens.refresh_token.is_some());
    assert!(tokens
        .tokens
        .scope
        .as_deref()
        .unwrap()
        .contains("patient/DocumentReference.rs"));
    // expires_in came as the string "3600".
    assert!(tokens.tokens.expires_at.unwrap() > now() + 3000);
    assert_eq!(
        session::revocation_endpoint(&tokens),
        Some(format!("{}/oauth2/v1/revoke", m.origin()).as_str())
    );
    assert!(session::usable(&tokens, now()));
}

#[test]
fn an_id_token_for_another_sign_in_is_refused() {
    let m = Mock::start(0);
    m.set_mode("nonce");
    let http = BlockingTransport::new().unwrap();
    let pending = prepare(&m, &http);
    let start = pending.start_url();
    let browser = thread::spawn(move || mock::click_through(&start));
    let err = pending.finish(&http, now()).err().expect("a refusal");
    browser.join().unwrap();
    assert_eq!(err.exit_code(), 3);
    assert_eq!(err.reason(), Some(Reason::CredentialRefused));
    assert!(err.message().contains("nonce"), "{err}");
    assert_eq!(
        err.remedy(),
        Some("start again with `athena --profile adult1 auth login --org mock`")
    );
}

#[test]
fn the_export_streams_every_resource_with_binaries_after_their_parents() {
    let m = Mock::start(0);
    let http = BlockingTransport::new().unwrap();
    let tokens = sign_in(&m, &http);
    let store = Arc::new(MemoryStore::default());
    let c = client(&http, &store, &tokens);
    let (text, result) = pull(&c, &tokens);
    result.expect("export");
    let out = lines(&text);

    assert_eq!(out[0]["schema"], "records-stream/v1");
    let trailer = out.last().unwrap();
    assert_eq!(trailer["schema"], "records-stream-end/v1");
    assert_eq!(trailer["complete"], true);
    let counts = &trailer["counts"];
    for (t, n) in [
        ("Patient", 1),
        ("Observation", 3),
        ("Encounter", 2),
        ("DocumentReference", 2),
        ("DiagnosticReport", 2),
        ("Immunization", 1),
        ("Binary", 4),
        ("Media", 1),
        ("Practitioner", 1),
        ("Organization", 1),
        ("Location", 1),
    ] {
        assert_eq!(counts[t], n, "{t}");
    }
    let resources = &out[1..out.len() - 1];
    let total: u64 = counts
        .as_object()
        .unwrap()
        .values()
        .map(|v| v.as_u64().unwrap())
        .sum();
    assert_eq!(resources.len() as u64, total, "counts match the lines");
    assert!(resources.iter().all(|r| r["resourceType"].is_string()));

    let at = |t: &str, id: &str| {
        resources
            .iter()
            .position(|r| r["resourceType"] == t && r["id"] == id)
            .unwrap_or_else(|| panic!("{t}/{id} is in the stream"))
    };
    assert_eq!(
        at("Binary", "bin-pdf-1"),
        at("DocumentReference", "doc-1") + 1
    );
    assert_eq!(
        at("Binary", "bin-png-1"),
        at("DiagnosticReport", "dr-1") + 1
    );
    assert_eq!(at("Binary", "bin-png-2"), at("Media", "media-1") + 1);

    let skips: Vec<(String, String)> = trailer["skipped"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| {
            (
                s["resource_type"].as_str().unwrap_or("").into(),
                s["code"].as_str().unwrap().into(),
            )
        })
        .collect();
    assert!(
        skips.contains(&("Goal".into(), "forbidden".into())),
        "{skips:?}"
    );
    assert!(
        skips.contains(&("ServiceRequest".into(), "unsupported".into())),
        "{skips:?}"
    );
    assert!(
        skips.contains(&("Binary".into(), "unsupported".into())),
        "the off-host attachment: {skips:?}"
    );
}

#[test]
fn numbers_reach_the_stream_as_the_server_wrote_them() {
    let m = Mock::start(0);
    let http = BlockingTransport::new().unwrap();
    let tokens = sign_in(&m, &http);
    let store = Arc::new(MemoryStore::default());
    let c = client(&http, &store, &tokens);
    let (text, result) = pull(&c, &tokens);
    result.unwrap();
    let weight = text
        .lines()
        .find(|l| l.contains("\"id\":\"ob-1\""))
        .unwrap();
    assert!(weight.contains("\"value\":3.50"), "{weight}");
    assert!(
        !weight.contains(": "),
        "whitespace between tokens is removed"
    );
}

#[test]
fn an_expired_token_is_renewed_once_with_the_granted_scope() {
    let m = Mock::start(0);
    let http = BlockingTransport::new().unwrap();
    let tokens = sign_in(&m, &http);
    let store = Arc::new(MemoryStore::default());
    let c = client(&http, &store, &tokens);
    m.expire_access_tokens();
    c.read("Patient", mock::PATIENT)
        .expect("read after renewal");
    assert_eq!(m.refresh_grants(), 1);
    let scope = &m.refresh_scopes()[0];
    assert!(scope.contains("launch/patient") && scope.contains("patient/Patient.rs"));
    let stored = stored(&store);
    assert_ne!(stored.tokens.access_token, tokens.tokens.access_token);
    assert_eq!(
        stored.tokens.refresh_token, tokens.tokens.refresh_token,
        "the refresh token is kept"
    );
    assert!(stored.tokens.obtained_at >= tokens.tokens.obtained_at);
    assert_eq!(
        c.session().tokens.access_token,
        stored.tokens.access_token,
        "the client holds what the keychain holds"
    );
}

#[test]
fn a_stored_sign_in_without_a_patient_is_refused_before_any_read() {
    let m = Mock::start(0);
    let http = BlockingTransport::new().unwrap();
    let mut tokens = sign_in(&m, &http);
    tokens.patient = None;
    let store = Arc::new(MemoryStore::default());
    store.save(&tokens).unwrap();
    let before = m.requests().len();
    let live = Live::start_in(Some("adult1"), store.clone(), lock(), http.clone(), tokens).unwrap();
    let err = Client::new(http.clone(), live).err().expect("refused");
    assert_eq!(err.exit_code(), 3);
    assert!(
        err.to_string()
            .contains("athena --profile adult1 auth login --org mock"),
        "{err}"
    );
    assert_eq!(m.requests().len(), before, "nothing was sent");
}

#[test]
fn a_lapsed_token_is_renewed_before_the_first_request() {
    let m = Mock::start(0);
    let http = BlockingTransport::new().unwrap();
    let mut tokens = sign_in(&m, &http);
    tokens.tokens.expires_at = Some(now() - 1);
    let store = Arc::new(MemoryStore::default());
    let before = m.requests().len();
    let c = client(&http, &store, &tokens);
    assert_eq!(m.refresh_grants(), 1, "renewed when the client started");
    c.read("Patient", mock::PATIENT).expect("read");
    let fhir: Vec<_> = m.requests()[before..]
        .iter()
        .filter(|(_, p)| p.starts_with("/fhir/"))
        .cloned()
        .collect();
    assert_eq!(fhir.len(), 1, "no refused request first: {fhir:?}");
    assert!(stored(&store).tokens.expires_at.unwrap() > now());
}

#[test]
fn a_revoked_sign_in_ends_the_stream_incomplete_with_exit_3() {
    let m = Mock::start(0);
    let http = BlockingTransport::new().unwrap();
    let tokens = sign_in(&m, &http);
    let store = Arc::new(MemoryStore::default());
    let c = client(&http, &store, &tokens);
    m.expire_access_tokens();
    m.set_mode("revoked");
    let (text, result) = pull(&c, &tokens);
    let err = result.unwrap_err();
    assert_eq!(err.exit_code(), 3);
    assert!(
        err.to_string()
            .contains("athena --profile adult1 auth login --org mock"),
        "{err}"
    );
    let out = lines(&text);
    let trailer = out.last().unwrap();
    assert_eq!(trailer["complete"], false);
    assert_eq!(trailer["error"]["code"], err.code());
    // The refusal is stamped on the stored sign-in, so status reports it
    // unusable; the refresh token is kept, in case the server takes it back.
    let stored = stored(&store);
    assert!(stored.refused_at.is_some());
    assert!(stored.tokens.refresh_token.is_some());
    assert!(!session::usable(&stored, now()));
    // The client holds the same stamp, which is what the caller writes into
    // the session index.
    assert!(c.session().refused_at.is_some());
    assert_eq!(
        session::signin_expires_at(&c.session()),
        c.session().refused_at.unwrap()
    );
}

#[test]
fn a_medication_request_search_names_every_intent() {
    let m = Mock::start(0);
    let http = BlockingTransport::new().unwrap();
    let tokens = sign_in(&m, &http);
    let store = Arc::new(MemoryStore::default());
    let c = client(&http, &store, &tokens);
    // athenahealth refuses a search by patient alone.
    let alone = c
        .search(
            "MedicationRequest",
            &[("patient", mock::PATIENT.to_string())],
        )
        .unwrap_err();
    assert_eq!(alone.exit_code(), 3, "{alone}");
    let (text, result) = pull(&c, &tokens);
    result.unwrap();
    // Every value of FHIR R4's MedicationRequest.intent, once each.
    let sent = m.medication_request_intents();
    assert_eq!(sent.len(), 1, "{sent:?}");
    let mut intents: Vec<&str> = sent[0].split(',').collect();
    intents.sort_unstable();
    assert_eq!(
        intents,
        [
            "filler-order",
            "instance-order",
            "option",
            "order",
            "original-order",
            "plan",
            "proposal",
            "reflex-order",
        ]
    );
    let out = lines(&text);
    assert_eq!(
        out.iter()
            .filter(|l| l["resourceType"] == "MedicationRequest")
            .count(),
        1
    );
    let trailer = out.last().unwrap();
    assert!(
        !trailer["skipped"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["resource_type"] == "MedicationRequest"),
        "{trailer}"
    );
}

#[test]
fn a_401_for_one_search_while_the_patient_reads_is_a_forbidden_skip() {
    let m = Mock::start(0);
    let http = BlockingTransport::new().unwrap();
    let tokens = sign_in(&m, &http);
    let store = Arc::new(MemoryStore::default());
    let c = client(&http, &store, &tokens);
    let (normal, result) = pull(&c, &tokens);
    result.unwrap();
    let records = |text: &str| {
        lines(text)
            .iter()
            .filter(|l| l.get("resourceType").is_some())
            .count()
    };
    m.set_mode("pdp-401");
    let grants = m.refresh_grants();
    let (text, result) = pull(&c, &tokens);
    result.expect("one refused search is no refused sign-in");
    assert_eq!(records(&text), records(&normal), "everything else kept");
    let out = lines(&text);
    let trailer = out.last().unwrap();
    assert_eq!(trailer["complete"], true);
    let refused: Vec<&Value> = trailer["skipped"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|s| s["resource_type"] == "RelatedPerson")
        .collect();
    assert_eq!(refused.len(), 1, "{trailer}");
    assert_eq!(refused[0]["code"], "forbidden");
    assert_eq!(refused[0]["search"], "RelatedPerson");
    let reason = refused[0]["reason"].as_str().unwrap();
    assert!(reason.contains("PDP service"), "{reason}");
    assert!(reason.contains("still reads the patient"), "{reason}");
    // The client renewed once before it gave up on the search.
    assert_eq!(m.refresh_grants(), grants + 1);
    assert!(stored(&store).refused_at.is_none());
}

#[test]
fn a_sign_in_withdrawn_mid_export_still_ends_it_with_exit_3() {
    let m = Mock::start(0);
    let http = BlockingTransport::new().unwrap();
    let tokens = sign_in(&m, &http);
    let store = Arc::new(MemoryStore::default());
    let c = client(&http, &store, &tokens);
    m.set_mode("withdrawn");
    let (text, result) = pull(&c, &tokens);
    let err = result.unwrap_err();
    assert_eq!(err.exit_code(), 3, "{err}");
    let out = lines(&text);
    let trailer = out.last().unwrap();
    assert_eq!(trailer["complete"], false);
    assert!(
        !trailer["skipped"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["resource_type"] == "RelatedPerson"),
        "a withdrawn sign-in is no skip: {trailer}"
    );
}

/// The token ends partway and the renewal gets a 503: the export stops there
/// after one try, with nothing skipped for it.
#[test]
fn a_renewal_that_fails_ends_the_export() {
    let m = Mock::start(0);
    let http = BlockingTransport::new().unwrap();
    let tokens = sign_in(&m, &http);
    let store = Arc::new(MemoryStore::default());
    let c = client(&http, &store, &tokens);
    m.set_mode("token-down");
    let asked = m.token_requests();
    let (text, result) = pull(&c, &tokens);
    let err = result.unwrap_err();
    assert_eq!(err.exit_code(), 5, "{err}");
    assert_eq!(m.token_requests(), asked + 1);
    let out = lines(&text);
    let trailer = out.last().unwrap();
    assert_eq!(trailer["complete"], false);
    let skipped = trailer["skipped"].as_array();
    assert!(
        !skipped
            .into_iter()
            .flatten()
            .any(|s| s["code"] == "upstream"),
        "{trailer}"
    );
    // The stored sign-in is as good as it was.
    assert!(stored(&store).refused_at.is_none());
}

/// A file is refused with a token just renewed too, so the export reads the patient
/// to see whether the sign-in itself has ended, and that read's renewal gets a 503.
/// That is the export's error, not the 401 of the file.
#[test]
fn a_renewal_that_fails_while_a_refusal_is_judged_ends_the_export() {
    let m = Mock::start(0);
    let http = BlockingTransport::new().unwrap();
    let tokens = sign_in(&m, &http);
    let store = Arc::new(MemoryStore::default());
    let c = client(&http, &store, &tokens);
    m.set_mode("second-renewal-down");
    let asked = m.token_requests();
    let (text, result) = pull(&c, &tokens);
    let err = result.unwrap_err();
    assert_eq!(err.exit_code(), 5, "{err}");
    assert_eq!(m.token_requests(), asked + 2);
    assert_eq!(lines(&text).last().unwrap()["complete"], false);
    assert!(stored(&store).refused_at.is_none());
}

/// Another person's sign-in is stored in the profile at the same account during a
/// run: the run neither goes on as it nor spends its token.
#[test]
fn a_run_never_goes_on_as_another_sign_in() {
    let m = Mock::start(0);
    let http = BlockingTransport::new().unwrap();
    let tokens = sign_in(&m, &http);
    let store = Arc::new(MemoryStore::default());
    let c = client(&http, &store, &tokens);
    c.read("Patient", mock::PATIENT).unwrap();
    let mut other = tokens.clone();
    other.fhir_base = "https://other.example.test/fhir/r4".into();
    other.tokens.access_token = "another-sign-in".into();
    store.save(&other).unwrap();
    m.expire_access_tokens();
    let (asked, sent) = (m.token_requests(), m.requests().len());
    for _ in 0..2 {
        let err = c.read("Patient", mock::PATIENT).unwrap_err();
        assert_eq!(
            (err.exit_code(), err.reason()),
            (3, Some(Reason::AccountMismatch)),
            "{err}"
        );
    }
    assert_eq!(m.token_requests(), asked);
    assert_eq!(
        m.requests().len(),
        sent + 1,
        "only the read that got the 401"
    );
    assert_eq!(
        stored(&store).tokens.access_token,
        other.tokens.access_token
    );
}

/// `auth logout` in another terminal: a run stops at its next request, though its
/// token is in date.
#[test]
fn a_sign_in_removed_meanwhile_ends_the_run() {
    let m = Mock::start(0);
    let http = BlockingTransport::new().unwrap();
    let tokens = sign_in(&m, &http);
    let store = Arc::new(MemoryStore::default());
    let c = client(&http, &store, &tokens);
    c.read("Patient", mock::PATIENT).unwrap();
    assert!(store.delete(&key("mock", mock::PATIENT)).unwrap());
    let sent = m.requests().len();
    let err = c.read("Patient", mock::PATIENT).unwrap_err();
    assert_eq!(
        (err.exit_code(), err.reason()),
        (3, Some(Reason::NoCredential))
    );
    assert!(err.remedy().unwrap().contains("auth login"), "{err}");
    assert_eq!(m.requests().len(), sent);
}

#[test]
fn a_server_that_is_down_fails_the_export_after_retries() {
    let m = Mock::start(0);
    let http = BlockingTransport::new().unwrap();
    let tokens = sign_in(&m, &http);
    let store = Arc::new(MemoryStore::default());
    let c = client(&http, &store, &tokens);
    m.set_mode("down");
    let before = m.requests().len();
    let (text, result) = pull(&c, &tokens);
    let err = result.expect_err("no patient, no export");
    assert_eq!(err.exit_code(), 5);
    let out = lines(&text);
    assert_eq!(out.len(), 2, "header and trailer only");
    assert_eq!(out[1]["complete"], false);
    assert_eq!(out[1]["error"]["exit_code"], 5);
    // Patient: one request and three retries, and nothing after it.
    let after = &m.requests()[before..];
    assert_eq!(after.len(), 4);
    assert!(after
        .iter()
        .all(|(_, p)| p.ends_with(&format!("Patient/{}", mock::PATIENT))));
}

#[test]
fn a_refused_patient_read_ends_the_export_as_a_sign_in_problem() {
    let m = Mock::start(0);
    let http = BlockingTransport::new().unwrap();
    let tokens = sign_in(&m, &http);
    let store = Arc::new(MemoryStore::default());
    let c = client(&http, &store, &tokens);
    m.set_mode("forbidden");
    let (text, result) = pull(&c, &tokens);
    let err = result.expect_err("refused");
    assert_eq!(err.exit_code(), 3);
    assert!(err.to_string().contains("turned off access"), "{err}");
    assert!(err.to_string().contains("--org mock"), "{err}");
    let out = lines(&text);
    assert_eq!(out.len(), 2);
    assert_eq!(out[1]["complete"], false);
}

#[test]
fn failing_searches_trip_the_breaker() {
    let m = Mock::start(0);
    let http = BlockingTransport::new().unwrap();
    let tokens = sign_in(&m, &http);
    let store = Arc::new(MemoryStore::default());
    let c = client(&http, &store, &tokens);
    m.set_mode("degraded");
    let before = m.requests().len();
    let (text, result) = pull(&c, &tokens);
    let err = result.expect_err("the breaker trips");
    assert_eq!(err.exit_code(), 5);
    assert!(err.to_string().contains("in a row"), "{err}");
    assert!(err.to_string().ends_with("— try again later"), "{err}");
    let out = lines(&text);
    let trailer = out.last().unwrap();
    assert_eq!(trailer["complete"], false);
    assert_eq!(trailer["counts"]["Patient"], 1);
    let upstream = trailer["skipped"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|s| s["code"] == "upstream")
        .count();
    assert_eq!(upstream as u32, athena::fhir::BREAKER - 1);
    // The patient read, then three searches of four attempts each.
    assert_eq!(m.requests().len() - before, 1 + 3 * 4);
}

#[test]
fn a_cancelled_sign_in_is_exit_3() {
    let m = Mock::start(0);
    m.set_mode("deny");
    let http = BlockingTransport::new().unwrap();
    let pending = prepare(&m, &http);
    let start = pending.start_url();
    let browser = thread::spawn(move || mock::click_through(&start));
    let err = pending.finish(&http, now()).err().expect("a refusal");
    assert_eq!(err.exit_code(), 3);
    assert!(err.message().contains("access_denied"), "{err}");
    assert!(
        err.to_string()
            .contains("athena --profile adult1 auth login --org mock"),
        "{err}"
    );
    let page = browser.join().unwrap();
    assert!(page.body.contains("did not complete"), "{}", page.body);
}

#[test]
fn documents_are_listed_newest_first_and_checked_on_download() {
    let m = Mock::start(0);
    let http = BlockingTransport::new().unwrap();
    let tokens = sign_in(&m, &http);
    let store = Arc::new(MemoryStore::default());
    let c = client(&http, &store, &tokens);
    let items = documents::list(&c, &RangeArgs::default()).unwrap().items;
    let ids: Vec<&str> = items.iter().map(|i| i.document.id.as_str()).collect();
    assert_eq!(
        ids,
        [
            "DiagnosticReport/dr-1",
            "DocumentReference/doc-1",
            "DocumentReference/doc-2#1",
            "DocumentReference/doc-2#2"
        ]
    );

    let pdf = documents::fetch(&c, &items[1]).ok().unwrap();
    assert!(pdf.bytes.starts_with(b"%PDF"));
    let png = documents::fetch(&c, &items[0]).ok().unwrap();
    assert!(png.bytes.starts_with(b"\x89PNG"));
    assert_eq!(documents::extension(png.content_type.as_deref()), "png");
    let html = documents::fetch(&c, &items[2]).err().unwrap();
    assert_eq!(html.code, "verify_failed");
    let elsewhere = documents::fetch(&c, &items[3]).err().unwrap();
    assert_eq!(elsewhere.code, "no_file");

    let found = documents::find(&c, "DocumentReference/doc-2#1").unwrap();
    assert_eq!(found.document.id, "DocumentReference/doc-2#1");
    assert_eq!(
        documents::find(&c, "DocumentReference/doc-2#3")
            .unwrap_err()
            .exit_code(),
        4
    );
    assert_eq!(
        documents::find(&c, "DocumentReference/none")
            .unwrap_err()
            .exit_code(),
        4
    );

    let since = RangeArgs {
        since: Some("2026-02-01".into()),
        ..RangeArgs::default()
    };
    assert_eq!(documents::list(&c, &since).unwrap().items.len(), 2);
}

#[test]
fn a_token_goes_nowhere_but_its_own_server() {
    let m = Mock::start(0);
    let http = BlockingTransport::new().unwrap();
    let tokens = sign_in(&m, &http);
    let store = Arc::new(MemoryStore::default());
    let c = client(&http, &store, &tokens);
    let before = m.requests().len();
    assert!(c
        .get_raw("https://elsewhere.example/fhir/r4/Patient/x")
        .is_err());
    assert!(c
        .binary("https://elsewhere.example/fhir/r4/Binary/x")
        .is_err());
    assert_eq!(m.requests().len(), before, "nothing was sent");
    assert!(c
        .get_raw(&format!("{}/Patient/{}", m.fhir_base(), mock::PATIENT))
        .is_ok());
}

#[test]
fn a_relative_search_with_a_url_in_its_query_is_sent_to_the_practice() {
    // A token search names its code system by URL (`code=<system>|<code>`).
    // The path is still relative: it goes to the practice's own server.
    let m = Mock::start(0);
    let http = BlockingTransport::new().unwrap();
    let tokens = sign_in(&m, &http);
    let store = Arc::new(MemoryStore::default());
    let c = client(&http, &store, &tokens);
    let before = m.requests().len();
    let search = format!(
        "Observation?patient={}&code=http://loinc.org|8302-2",
        mock::PATIENT
    );
    let answer = c.get_raw(&search);
    assert!(answer.is_ok(), "{:?}", answer.err().map(|e| e.to_string()));
    assert_eq!(m.requests().len(), before + 1, "one search was sent");
}

#[test]
fn the_stream_reads_back_with_the_consumers_reader() {
    use pk_med_records::stream::{Item, RecordsReader};
    let m = Mock::start(0);
    let http = BlockingTransport::new().unwrap();
    let tokens = sign_in(&m, &http);
    let store = Arc::new(MemoryStore::default());
    let c = client(&http, &store, &tokens);
    let (text, result) = pull(&c, &tokens);
    result.expect("export");
    let mut reader = RecordsReader::new(std::io::BufReader::new(text.as_bytes()));
    assert_eq!(reader.header().unwrap().source.cli, "athena");
    let mut resources = 0u64;
    let mut trailer = None;
    for item in reader {
        match item.expect("every line reads") {
            Item::Resource(_) => resources += 1,
            Item::Trailer(t) => trailer = Some(t),
        }
    }
    let trailer = trailer.expect("a trailer");
    assert!(trailer.complete);
    assert_eq!(trailer.total(), resources);
    // records-stream/v1: a skipped search names no patient id.
    let searches: Vec<&str> = trailer
        .skipped
        .iter()
        .filter_map(|s| s.search.as_deref())
        .collect();
    assert!(searches.contains(&"ServiceRequest"), "{searches:?}");
    for search in searches {
        assert!(!search.contains(mock::PATIENT), "{search}");
    }
}

#[test]
fn a_since_pull_names_the_bound_in_skipped_searches() {
    let m = Mock::start(0);
    let http = BlockingTransport::new().unwrap();
    let tokens = sign_in(&m, &http);
    let store = Arc::new(MemoryStore::default());
    let c = client(&http, &store, &tokens);
    let (text, result) = pull_since(&c, &tokens, Some("2026-01-01"));
    result.expect("export");
    let out = lines(&text);
    assert_eq!(out[0]["since"], "2026-01-01");
    let searches: Vec<&str> = out.last().unwrap()["skipped"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["search"].as_str())
        .collect();
    assert!(
        searches.contains(&"ServiceRequest?_lastUpdated=ge2026-01-01"),
        "{searches:?}"
    );
    assert!(searches.iter().all(|s| !s.contains(mock::PATIENT)));
}

#[test]
fn a_search_entry_that_does_not_read_is_a_skip_and_the_rest_is_kept() {
    let m = Mock::start(0);
    let http = BlockingTransport::new().unwrap();
    let tokens = sign_in(&m, &http);
    let store = Arc::new(MemoryStore::default());
    let c = client(&http, &store, &tokens);
    m.set_mode("malformed");
    let (text, result) = pull(&c, &tokens);
    result.expect("export");
    let out = lines(&text);
    let trailer = out.last().unwrap();
    assert_eq!(trailer["complete"], true);
    let bad: Vec<&Value> = trailer["skipped"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|s| s["code"] == "verify_failed")
        .collect();
    assert_eq!(bad.len(), 1, "{trailer}");
    assert!(bad[0]["reason"]
        .as_str()
        .unwrap()
        .contains("no resourceType"));
    assert!(out
        .iter()
        .any(|l| l["resourceType"] == "Condition" && l["id"] == "co-9"));
    assert_eq!(trailer["counts"]["Condition"], 1);
}

#[test]
fn a_search_page_that_fails_keeps_the_pages_before_it() {
    let m = Mock::start(0);
    let http = BlockingTransport::new().unwrap();
    let tokens = sign_in(&m, &http);
    let store = Arc::new(MemoryStore::default());
    let c = client(&http, &store, &tokens);
    m.set_mode("page2-down");
    let (text, result) = pull(&c, &tokens);
    result.expect("a failed search is a skip, not the end");
    let out = lines(&text);
    let trailer = out.last().unwrap();
    assert_eq!(trailer["complete"], true);
    assert_eq!(trailer["counts"]["Observation"], 2, "page 1 is kept");
    let observation: Vec<&Value> = trailer["skipped"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|s| s["resource_type"] == "Observation")
        .collect();
    assert_eq!(observation.len(), 1, "{trailer}");
    assert_eq!(observation[0]["code"], "upstream");
    assert_eq!(observation[0]["search"], "Observation");
}

#[test]
fn an_id_past_64_is_read_and_one_past_256_is_skipped() {
    let m = Mock::start(0);
    let http = BlockingTransport::new().unwrap();
    let tokens = sign_in(&m, &http);
    let store = Arc::new(MemoryStore::default());
    let c = client(&http, &store, &tokens);
    m.set_mode("long-ids");
    let (text, result) = pull(&c, &tokens);
    result.expect("an id the client refuses is a skip, not the end");
    let out = lines(&text);
    let practitioner = out
        .iter()
        .find(|l| l["resourceType"] == "Practitioner")
        .expect("the Practitioner was read");
    assert_eq!(practitioner["id"].as_str().unwrap().len(), 100);
    let trailer = out.last().unwrap();
    assert_eq!(trailer["complete"], true);
    let location: Vec<&Value> = trailer["skipped"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|s| s["resource_type"] == "Location")
        .collect();
    assert_eq!(location.len(), 1, "{trailer}");
    assert_eq!(location[0]["code"], "invalid_reference");
    assert_eq!(location[0]["id"].as_str().unwrap().len(), 300);
    assert!(
        location[0]["reason"]
            .as_str()
            .unwrap()
            .contains("not a FHIR id (1 to 256"),
        "{}",
        location[0]
    );
    let binary: Vec<&Value> = trailer["skipped"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|s| s["resource_type"] == "Binary")
        .collect();
    assert_eq!(binary.len(), 1, "{trailer}");
    assert_eq!(binary[0]["code"], "invalid_reference");
    assert_eq!(binary[0]["id"].as_str().unwrap().len(), 300);

    let items = documents::list(&c, &RangeArgs::default()).unwrap().items;
    let long = items
        .iter()
        .find(|i| i.document.id == "DocumentReference/doc-long-1")
        .expect("the document is listed");
    let refused = documents::fetch(&c, long).err().expect("not fetched");
    assert_eq!(refused.code, "invalid_reference");
    assert!(
        refused.error.to_string().contains("not a FHIR id")
            && refused
                .error
                .to_string()
                .contains("patient portal may still show it"),
        "{}",
        refused.error
    );
    for prefix in ["/fhir/r4/Location/", "/fhir/r4/Binary/bin-long."] {
        assert!(
            !m.requests()
                .iter()
                .any(|(_, path)| path.starts_with(prefix)),
            "nothing was sent for {prefix}"
        );
    }
}

#[test]
fn an_export_to_a_directory_commits_complete_streams_and_keeps_the_last_one() {
    use pk_med_records::stream::{Item, RecordsReader, StreamError};
    let m = Mock::start(0);
    let http = BlockingTransport::new().unwrap();
    let tokens = sign_in(&m, &http);
    let store = Arc::new(MemoryStore::default());
    let c = client(&http, &store, &tokens);
    let dir = scratch("out");
    let now = || "2026-01-01T00:00:01Z".to_string();

    let mut sizes = Vec::new();
    for _ in 0..2 {
        let (export, error) =
            export::write_dir(&dir, &header(&tokens), now, |w| export::export(&c, w, None))
                .unwrap();
        assert!(error.is_none());
        let v = serde_json::to_value(&export).unwrap();
        assert_eq!(v["schema"], "records-export/v1");
        assert_eq!(v["complete"], true);
        assert!(export.path.ends_with("/records.ndjson"), "{}", export.path);
        let meta = std::fs::metadata(&export.path).unwrap();
        assert_eq!(meta.len(), export.bytes);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(meta.permissions().mode() & 0o777, 0o600);
        }
        let file = std::fs::File::open(&export.path).unwrap();
        let mut reader = RecordsReader::new(std::io::BufReader::new(file));
        reader.header().unwrap();
        let mut read = 0u64;
        for item in reader {
            if let Item::Resource(_) = item.unwrap() {
                read += 1;
            }
        }
        assert_eq!(read, export.counts.values().sum::<u64>());
        sizes.push(export.bytes);
    }
    assert_eq!(sizes[0], sizes[1]);
    let names: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    assert_eq!(names, vec!["records.ndjson".to_string()]);

    // A pull cut short goes to records.incomplete.ndjson, and the last
    // complete export stays.
    m.set_mode("degraded");
    let (export, error) =
        export::write_dir(&dir, &header(&tokens), now, |w| export::export(&c, w, None)).unwrap();
    assert_eq!(error.expect("cut short").exit_code(), 5);
    assert!(!export.complete);
    assert!(
        export.path.ends_with("/records.incomplete.ndjson"),
        "{}",
        export.path
    );
    assert!(export.bytes < sizes[0]);
    let file = std::fs::File::open(&export.path).unwrap();
    let mut reader = RecordsReader::new(std::io::BufReader::new(file));
    reader.header().unwrap();
    let last = reader.last().expect("an item");
    assert!(
        matches!(last, Err(StreamError::Incomplete { .. })),
        "{last:?}"
    );
    assert_eq!(
        std::fs::metadata(dir.join("records.ndjson")).unwrap().len(),
        sizes[0]
    );

    // The next complete export replaces records.ndjson and clears the
    // incomplete one.
    m.set_mode("normal");
    let (export, error) =
        export::write_dir(&dir, &header(&tokens), now, |w| export::export(&c, w, None)).unwrap();
    assert!(error.is_none() && export.complete);
    let mut names: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    assert_eq!(names, vec!["records.ndjson".to_string()]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// v0.2.x keychain items in memory. `denied` fails every read, as a denied
/// Keychain prompt does.
#[derive(Default)]
struct OldItems {
    items: Mutex<HashMap<String, String>>,
    denied: bool,
}

impl OldItems {
    fn holding(value: String) -> OldItems {
        let old = OldItems::default();
        old.items
            .lock()
            .unwrap()
            .insert(logout::legacy_account("mock", mock::PATIENT), value);
        old
    }

    fn is_empty(&self) -> bool {
        self.items.lock().unwrap().is_empty()
    }
}

impl KeyStore for OldItems {
    fn get(&self, account: &str) -> Result<Option<Secret>, CliError> {
        if self.denied {
            return Err(CliError::Keychain("access was not allowed".into()));
        }
        Ok(self
            .items
            .lock()
            .unwrap()
            .get(account)
            .map(|v| Secret::new(v.clone())))
    }
    fn set(&self, _: &str, _: &Secret) -> Result<(), CliError> {
        unreachable!("nothing writes a v0.2.x item")
    }
    fn delete(&self, account: &str) -> Result<bool, CliError> {
        Ok(self.items.lock().unwrap().remove(account).is_some())
    }
}

/// A v0.2.x item as v0.2.x wrote it, revoked at `path` on the mock.
fn old_sign_in(m: &Mock, path: &str) -> String {
    serde_json::json!({
        "access_token": "synthetic-old-access",
        "refresh_token": "synthetic-old-refresh",
        "expires_at": 1,
        "scope": "openid",
        "patient": mock::PATIENT,
        "client_id": mock::CLIENT_ID,
        "fhir_base": m.fhir_base(),
        "token_endpoint": format!("{}/oauth2/v1/token", m.origin()),
        "revocation_endpoint": format!("{}{path}", m.origin()),
        "refreshed_at": 1
    })
    .to_string()
}

fn revocations(m: &Mock) -> usize {
    m.requests()
        .iter()
        .filter(|(method, path)| method == "POST" && path == "/oauth2/v1/revoke")
        .count()
}

/// Sign in, store the session, and sign out with `old` as the v0.2.x items.
fn sign_out_with(m: &Mock, old: &OldItems) -> (MemoryStore, logout::SignedOut) {
    let http = BlockingTransport::new().unwrap();
    let signed_in = sign_in(m, &http);
    let store = MemoryStore::default();
    store.save(&signed_in).unwrap();
    let result =
        logout::sign_out(&http, &lock(), &store, old, "mock", mock::PATIENT).expect("sign out");
    (store, result)
}

#[test]
fn logout_revokes_and_removes_the_sign_in() {
    let m = Mock::start(0);
    let old = OldItems::default();
    let (store, out) = sign_out_with(&m, &old);
    assert!(out.credential_removed && out.revoked, "{out:?}");
    assert!(out.left_behind.is_none());
    assert!(store.load(&key("mock", mock::PATIENT)).unwrap().is_none());
    assert_eq!(revocations(&m), 2, "the refresh and access tokens");
}

#[test]
fn logout_revokes_and_removes_a_v0_2_sign_in_too() {
    let m = Mock::start(0);
    let old = OldItems::holding(old_sign_in(&m, "/oauth2/v1/revoke"));
    let (_, out) = sign_out_with(&m, &old);
    assert!(out.credential_removed && out.revoked, "{out:?}");
    assert!(out.left_behind.is_none());
    assert!(old.is_empty());
    assert_eq!(revocations(&m), 4, "both items' refresh and access tokens");
}

#[test]
fn logout_removes_a_v0_2_item_that_does_not_read_without_revoking_it() {
    let m = Mock::start(0);
    let old = OldItems::holding("not a sign-in".into());
    let (_, out) = sign_out_with(&m, &old);
    assert!(out.credential_removed && out.revoked, "{out:?}");
    assert!(old.is_empty());
    assert_eq!(revocations(&m), 2, "only the new item's tokens");
}

#[test]
fn logout_is_not_revoked_when_a_v0_2_revocation_fails() {
    let m = Mock::start(0);
    let old = OldItems::holding(old_sign_in(&m, "/nowhere"));
    let (_, out) = sign_out_with(&m, &old);
    assert!(out.credential_removed, "{out:?}");
    assert!(!out.revoked, "the v0.2.x revocation answered 404");
    assert!(old.is_empty(), "the item is still deleted");
}

#[test]
fn logout_leaves_the_patient_when_the_v0_2_item_cannot_be_read() {
    let m = Mock::start(0);
    let old = OldItems {
        denied: true,
        ..OldItems::holding(old_sign_in(&m, "/oauth2/v1/revoke"))
    };
    let (store, out) = sign_out_with(&m, &old);
    let left = out.left_behind.as_ref().expect("the old item stays");
    assert_eq!(left.exit_code(), 1);
    assert!(
        left.to_string().contains("v0.2.x sign-in at mock"),
        "{left}"
    );
    assert!(!left.to_string().contains(mock::PATIENT), "{left}");
    assert!(!out.credential_removed);
    assert!(out.revoked, "the new item's tokens were revoked");
    assert!(store.load(&key("mock", mock::PATIENT)).unwrap().is_none());
    assert!(!old.is_empty());
}

/// A sign-in in `mode`, asking in `version`, through the browser.
fn sign_in_granting(
    m: &Mock,
    mode: &str,
    version: ScopeSpelling,
) -> Result<login::Outcome, CliError> {
    let http = BlockingTransport::new().unwrap();
    m.set_mode(mode);
    let pending = prepare_with(m, &http, version);
    let start = pending.start_url();
    let browser = thread::spawn(move || mock::click_through(&start));
    let outcome = pending.finish(&http, now());
    browser.join().unwrap();
    outcome
}

#[test]
fn a_grant_with_no_read_scope_is_refused_and_names_the_registration() {
    let m = Mock::start(0);
    let err = sign_in_granting(&m, "grant-v1", ScopeSpelling::V2)
        .err()
        .expect("nothing could be read");
    assert_eq!(err.exit_code(), 3);
    let text = err.to_string();
    assert!(text.contains("none of the 26 read scopes"), "{text}");
    assert!(text.contains("docs/registration.md, step 5"), "{text}");
    assert!(
        text.contains("athena config set scope-version v1"),
        "{text}"
    );
    assert_eq!(revocations(&m), 2, "the unstored tokens are revoked");
}

#[test]
fn an_answer_naming_no_patient_is_refused_and_its_tokens_revoked() {
    let m = Mock::start(0);
    let err = sign_in_granting(&m, "no-patient", ScopeSpelling::V2)
        .err()
        .expect("no patient was named");
    assert_eq!(err.exit_code(), 5);
    let text = err.to_string();
    assert!(text.contains("named no patient"), "{text}");
    assert!(
        text.contains("launch/patient granted: yes; fhirUser: RelatedPerson"),
        "{text}"
    );
    assert!(text.contains("Select a health record"), "{text}");
    assert_eq!(revocations(&m), 2, "the unstored tokens are revoked");
}

#[test]
fn a_v1_registration_signs_in_with_scope_version_v1() {
    let m = Mock::start(0);
    let outcome = sign_in_granting(&m, "grant-v1", ScopeSpelling::V1).expect("signed in");
    assert!(outcome.not_granted.is_empty(), "{:?}", outcome.not_granted);
    let scope = outcome.session.tokens.scope.clone().unwrap();
    assert!(scope.contains("patient/Patient.read") && !scope.contains(".rs"));
}

#[test]
fn a_partial_grant_names_the_types_left_out() {
    let m = Mock::start(0);
    let outcome = sign_in_granting(&m, "grant-partial", ScopeSpelling::V2).expect("signed in");
    assert_eq!(outcome.not_granted, ["Coverage"]);
}

#[test]
fn what_a_search_says_it_left_out_is_a_forbidden_skip_and_its_results_are_kept() {
    let m = Mock::start(0);
    let http = BlockingTransport::new().unwrap();
    let tokens = sign_in(&m, &http);
    let store = Arc::new(MemoryStore::default());
    let c = client(&http, &store, &tokens);
    let (normal, result) = pull(&c, &tokens);
    result.unwrap();
    let observations = |text: &str| {
        lines(text)
            .iter()
            .filter(|l| l["resourceType"] == "Observation")
            .count()
    };
    m.set_mode("withheld");
    let (text, result) = pull(&c, &tokens);
    result.expect("a warning beside the results is no failure");
    assert_eq!(
        observations(&text),
        observations(&normal),
        "both pages kept"
    );
    let out = lines(&text);
    assert!(
        !out.iter().any(|l| l["resourceType"] == "OperationOutcome"),
        "an outcome is not a record"
    );
    let trailer = out.last().unwrap();
    assert_eq!(trailer["complete"], true);
    let withheld: Vec<&Value> = trailer["skipped"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|s| {
            s["reason"]
                .as_str()
                .unwrap()
                .contains("Synthetic Sub-resource")
        })
        .collect();
    assert_eq!(withheld.len(), 2, "one per type, not per page: {trailer}");
    for (skip, t) in withheld.iter().zip(["Observation", "DocumentReference"]) {
        assert_eq!(skip["code"], "forbidden");
        assert_eq!(skip["resource_type"], t);
        assert!(
            skip.get("search").is_none() && skip.get("id").is_none(),
            "a type's skip, not a search's: {skip}"
        );
        assert_eq!(
            skip["reason"],
            format!("Client not authorized for {t} - Synthetic Sub-resource")
        );
    }

    let listing = documents::list(&c, &RangeArgs::default()).unwrap();
    assert!(!listing.items.is_empty());
    assert_eq!(
        listing.withheld,
        [documents::Withheld {
            resource_type: "DocumentReference",
            code: "forbidden",
            reason: "Client not authorized for DocumentReference - Synthetic Sub-resource".into(),
        }]
    );
    let dto = documents::with_withheld(
        serde_json::json!({"schema": "document-list/v1"}),
        &listing.withheld,
    );
    assert_eq!(dto["withheld"][0]["code"], "forbidden");
    let unchanged =
        documents::with_withheld(serde_json::json!({"schema": "document-list/v1"}), &[]);
    assert!(
        unchanged.get("withheld").is_none(),
        "unchanged when nothing is withheld"
    );
}

#[test]
fn a_second_sign_in_for_the_patient_replaces_the_first_and_revokes_it() {
    let m = Mock::start(0);
    let http = BlockingTransport::new().unwrap();
    let store = MemoryStore::default();
    let first = sign_in(&m, &http);
    let replace = |signed_in: &SmartSession| {
        let previous = login::store_replacing(&store, signed_in)?;
        Ok::<_, CliError>(previous.and_then(|old| logout::revoke_replaced(&http, signed_in, &old)))
    };
    assert_eq!(replace(&first).unwrap(), None);
    assert_eq!(revocations(&m), 0);
    // The same tokens again replace nothing.
    assert_eq!(replace(&first).unwrap(), None);
    let second = sign_in(&m, &http);
    assert_ne!(first.tokens.access_token, second.tokens.access_token);
    assert_eq!(replace(&second).unwrap(), Some(true));
    // The first sign-in's refresh and access tokens.
    assert_eq!(revocations(&m), 2);
    assert_eq!(
        stored(&store).tokens.access_token,
        second.tokens.access_token
    );
}

/// athena's own per-profile store over what v0.6.2 wrote, in `dir`, with
/// adult1's sign-in for kid1 pointed at the mock.
fn upgraded(m: &Mock, dir: &std::path::Path) -> (Arc<ConfigStore>, StoredProfile, session::Store) {
    use base64::engine::general_purpose::STANDARD;
    use base64::Engine;
    let old: Value = serde_json::from_str(include_str!("fixtures/written-by-v0.6.2.json")).unwrap();
    std::fs::create_dir_all(dir.join("vault")).unwrap();
    std::fs::write(dir.join("config.json"), old["config"].to_string()).unwrap();
    for (file, sealed) in old["vault"].as_object().unwrap() {
        let sealed = STANDARD.decode(sealed.as_str().unwrap()).unwrap();
        std::fs::write(dir.join("vault").join(file), sealed).unwrap();
    }
    let keys = MemoryKeys::new();
    let vault_key = Secret::new(old["vault_key"].as_str().unwrap());
    keys.set("vault-key", &vault_key).unwrap();
    let vault = Arc::new(Vault::new(keys, dir.join("vault")));
    let config = ConfigStore::new("athena").with_override(Some(dir.join("config.json")));
    let config = Arc::new(config.with_lock_dir(dir));
    let profiles = config.load::<athena::config::Config>().unwrap().profiles;
    let adult1 = profiles.stored(&adult1()).unwrap();
    let store = session::profile_store(vault, adult1.clone(), config.clone());

    let mut held = store.load(&key("wide", mock::PATIENT)).unwrap().unwrap();
    assert_eq!(held.tokens.access_token, "dummy-access-11");
    held.fhir_base = m.fhir_base();
    held.token_endpoint = format!("{}/oauth2/v1/token", m.origin());
    store.save(&held).unwrap();
    (config, adult1, store)
}

fn adult1() -> ProfileName {
    ProfileName::parse("adult1").unwrap()
}

/// The vault's entry files in `dir`.
fn entry_files(dir: &std::path::Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir.join("vault"))
        .unwrap()
        .map(|f| f.unwrap().file_name().into_string().unwrap())
        .filter(|f| !f.starts_with('.'))
        .collect();
    names.sort();
    names
}

/// The refresh token v0.6.2 stored renews, and the renewal lands in the
/// entry file v0.6.2 made, so going back finds it.
#[test]
fn a_sign_in_v0_6_2_stored_renews_in_place() {
    let m = Mock::start(0);
    let http = BlockingTransport::new().unwrap();
    // The mock's first sign-in gives `mock-refresh-2`, the fixture's.
    sign_in(&m, &http);
    let dir = tempfile::tempdir().unwrap();
    let (_, _, store) = upgraded(&m, dir.path());
    let files = entry_files(dir.path());
    let held = store.load(&key("wide", mock::PATIENT)).unwrap().unwrap();
    let live = Live::start_in(
        Some("adult1"),
        store.clone(),
        lock(),
        http.clone(),
        held.clone(),
    )
    .unwrap();
    let c = Client::new(http, live).unwrap().sleeper(no_sleep);
    c.read("Patient", mock::PATIENT).expect("read");
    assert_eq!(m.refresh_grants(), 1);
    let now = store.load(&key("wide", mock::PATIENT)).unwrap().unwrap();
    assert_ne!(now.tokens.access_token, held.tokens.access_token);
    assert_eq!(entry_files(dir.path()), files);
}

/// [`session::profile_store`], its profile removed right after the check a
/// renewal makes before it spends the refresh token.
struct RemovedMeanwhile {
    store: session::Store,
    config: Arc<ConfigStore>,
}

fn remove_adult1(config: &ConfigStore) {
    let change = |c: &mut athena::config::Config| {
        assert!(c.profiles.remove(&adult1()));
        // One of the same name, added since, is another profile.
        c.profiles.add(adult1());
        Ok(())
    };
    config.update(change).unwrap();
}

impl SessionStore for RemovedMeanwhile {
    fn held(&self, account: &str) -> Result<Held<SmartSession>, CliError> {
        self.store.held(account)
    }
    fn save(&self, session: &SmartSession) -> Result<(), CliError> {
        self.store.save(session)
    }
    fn may_be_stored(&self, account: &str) -> Result<bool, CliError> {
        self.store.may_be_stored(account)
    }
    fn delete(&self, account: &str) -> Result<bool, CliError> {
        self.store.delete(account)
    }
    fn may_save(&self) -> Result<(), CliError> {
        self.store.may_save()?;
        remove_adult1(&self.config);
        Ok(())
    }
}

/// A profile removed before a renewal spends no refresh token, and one
/// removed during it gets nothing stored, even if its name was added again.
#[test]
fn a_renewal_stores_nothing_for_a_removed_profile() {
    for during in [false, true] {
        let m = Mock::start(0);
        let http = BlockingTransport::new().unwrap();
        sign_in(&m, &http);
        let dir = tempfile::tempdir().unwrap();
        let (config, _, store) = upgraded(&m, dir.path());
        let account = key("wide", mock::PATIENT);
        let held = store.load(&account).unwrap().unwrap();
        let renewing: session::Store = if during {
            Arc::new(RemovedMeanwhile {
                store: store.clone(),
                config: config.clone(),
            })
        } else {
            remove_adult1(&config);
            store.clone()
        };
        let started = Live::start_in(Some("adult1"), renewing, lock(), http, held.clone());
        assert!(started.is_err(), "during: {during}");
        assert_eq!(m.refresh_grants(), u32::from(during));
        let left = store.load(&account).unwrap().unwrap();
        assert_eq!(left.tokens.access_token, held.tokens.access_token);
    }
}
