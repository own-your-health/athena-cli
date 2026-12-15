use super::*;
use pk_med_records::stream::RecordsReader;

const ONE: &str = include_str!("../tests/fixtures/billing/one-bill.txt");
const PLAN: &str = include_str!("../tests/fixtures/billing/payment-plan.json");
const CONFIRMED: &str = include_str!("../tests/fixtures/billing/plan-confirmed.txt");
const THREE: &str = include_str!("../tests/fixtures/billing/three-bills.txt");

fn stream(page: &Page, patient: &str, file: Option<&[u8]>) -> (Vec<Value>, Value, String) {
    stream_with(page, patient, file, None)
}

fn stream_with(
    page: &Page,
    patient: &str,
    file: Option<&[u8]>,
    plan: Option<&PlanPage>,
) -> (Vec<Value>, Value, String) {
    let header = page.header(patient, "2026-02-01T00:00:00Z".into());
    let mut out = Vec::new();
    let (_, error) = crate::export::write_stream(
        &mut out,
        &header,
        || "2026-02-01T00:00:01Z".into(),
        |w| page.export(w, patient, file, plan),
    )
    .unwrap();
    assert!(error.is_none());
    // As medrec reads it.
    let mut reader = RecordsReader::new(out.as_slice());
    reader.header().unwrap();
    let text = String::from_utf8(out.clone()).unwrap();
    let mut lines: Vec<Value> = text
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let trailer = lines.pop().unwrap();
    (lines, trailer, text)
}

fn of<'a>(lines: &'a [Value], kind: &str) -> Vec<&'a Value> {
    lines.iter().filter(|v| v["resourceType"] == kind).collect()
}

fn refused(text: &str) -> String {
    parse(text).unwrap_err().to_string()
}

#[test]
fn amounts_are_read_as_printed_or_not_at_all() {
    for (raw, want) in [
        ("$1,200.00", 120_000),
        ("-$12.34", -1234),
        ("$0.00", 0),
        ("$1,234,567.89", 123_456_789),
    ] {
        assert_eq!(Cents::parse(raw), Some(Cents(want)), "{raw}");
    }
    for raw in [
        "",
        "$",
        "12.00",
        "$12",
        "$1.2",
        "$1,20.00",
        "$1234,567.00",
        "$a.00",
        "$.50",
        "--$1.00",
    ] {
        assert_eq!(Cents::parse(raw), None, "{raw}");
    }
    assert_eq!(
        Cents::parse("$1,000,000,000.00"),
        Some(Cents(100_000_000_000))
    );
    assert_eq!(Cents::parse("$1,000,000,001.00"), None);
    assert_eq!(Cents(-1230).number().to_string(), "-12.30");
    assert_eq!(Cents(12_500).number().to_string(), "125.00");
}

#[test]
fn dates_are_real_days() {
    assert_eq!(visit_day("Jan 5, 2026").as_deref(), Some("2026-01-05"));
    assert_eq!(
        visit_day("September 30, 2025").as_deref(),
        Some("2025-09-30")
    );
    assert_eq!(printed_day("1/31/26").as_deref(), Some("2026-01-31"));
    for raw in ["Feb 30, 2026", "Ja 5, 2026", "5 Jan 2026", "Jan 5, 26"] {
        assert_eq!(visit_day(raw), None, "{raw}");
    }
    assert_eq!(printed_day("31/1/26"), None);
}

#[test]
fn a_page_reads_whole() {
    let page = parse(THREE).unwrap();
    assert_eq!(page.organization, "Example Family Practice");
    assert_eq!(page.printed, "2026-01-31");
    assert_eq!(page.billed, Cents(16_000));
    assert_eq!(page.insurance_adjustment, Cents(-4_000));
    assert_eq!(page.insurance_paid, Cents(0));
    assert_eq!(page.previously_paid, Cents(2_000));
    assert_eq!(page.due, Cents(10_000));
    assert_eq!(page.bills.len(), 3);
    let first = &page.bills[0];
    assert_eq!(first.patient, "Sample Testpatient");
    assert_eq!(first.provider, "Example Clinician, NP");
    assert_eq!(first.date, "2026-01-05");
    assert_eq!(first.status.as_deref(), Some("Due Now"));
    // A long service wrapped: the lines no longer tell the two apart.
    assert_eq!(page.bills[1].service_count, 2);
    assert_eq!(page.bills[1].services.len(), 1);
    assert!(page.bills[1].services[0].ends_with("long that it wraps"));
    assert_eq!(
        page.bills[2].services,
        ["Example service D", "Example service E"]
    );
}

#[test]
fn the_statements_code_goes_nowhere() {
    for text in [ONE, THREE] {
        let page = parse(text).unwrap();
        let (id, _) = page.patients().remove(0);
        let (_, trailer, out) = stream(&page, &id, None);
        for shown in [
            page.json().to_string(),
            page.text(),
            format!("{page:?}"),
            out,
        ] {
            assert!(!shown.contains("EXAMPLECODE"), "{shown}");
        }
        let page_left_out = ("DocumentReference", "holds_code");
        assert_eq!(skips(&trailer), [("Contract", "not_shown"), page_left_out]);
        // Nor is it in an id: another code gives the same ones.
        let other = parse(&text.replace("EXAMPLECODE", "ANOTHERCODE")).unwrap();
        assert_eq!(other.json(), page.json());
    }
}

#[test]
fn ids_outlast_a_payment_and_tell_bills_apart() {
    let before = parse(THREE).unwrap();
    let ids = |p: &Page| {
        p.numbered()
            .into_iter()
            .map(|(id, _)| id)
            .collect::<Vec<_>>()
    };
    let first = ids(&before);
    assert_eq!(first.len(), 3);
    assert!(first[0] != first[1] && first[1] != first[2] && first[0] != first[2]);
    // Two alike in everything an id is made of.
    let mut twins = before.clone();
    twins.bills[1] = twins.bills[0].clone();
    assert_eq!(ids(&twins)[1], format!("{}-2", first[0]));
    let paid_some = THREE
        .replace("Amount Due: $25.00", "Amount Due: $20.00")
        .replace("$100.00", "$95.00")
        .replace("-$20.00", "-$25.00");
    assert_eq!(ids(&parse(&paid_some).unwrap()), first);
}

#[test]
fn one_patients_bills_become_invoices() {
    let page = parse(THREE).unwrap();
    let err = page.select(None).unwrap_err();
    assert_eq!(err.exit_code(), 2);
    assert!(!err.to_string().contains("Testpatient"), "{err}");
    assert_eq!(page.select(Some("q0")).unwrap_err().exit_code(), 4);
    let id = page.patients()[0].0.clone();
    let (lines, trailer, _) = stream(&page, &id, None);
    assert_eq!(lines[0]["method"], "portal");
    assert_eq!(lines[0]["patient"]["id"], id.as_str());
    assert_eq!(trailer["complete"], true);
    assert_eq!(of(&lines, "Account").len(), 1);
    assert!(of(&lines, "PaymentReconciliation").is_empty());
    let invoices = of(&lines, "Invoice");
    assert_eq!(invoices.len(), 2, "the other patient's bill is not in it");
    let v = invoices[0];
    assert_eq!(v["status"], "issued");
    assert_eq!(v["totalNet"]["value"].to_string(), "25.00");
    assert_eq!(v["contained"][0]["occurrenceDateTime"], "2026-01-05");
    assert_eq!(
        v["lineItem"][0]["chargeItemReference"]["reference"],
        "#charge-1"
    );
    // The summary covers three bills, so no bill gets its figures.
    let parts = &v["totalPriceComponent"];
    assert_eq!(parts.as_array().unwrap().len(), 1);
    assert!(Component::PatientResponsibility.amount_in(parts).is_some());
}

#[test]
fn the_summary_is_the_bills_when_there_is_one() {
    let page = parse(ONE).unwrap();
    let (id, _) = page.select(None).unwrap();
    let (lines, trailer, _) = stream(&page, &id, Some(b"%PDF-1.4"));
    let parts = &of(&lines, "Invoice")[0]["totalPriceComponent"];
    for (component, amount) in [
        (Component::Billed, "1200.00"),
        (Component::InsuranceAdjustment, "300.00"),
        (Component::InsurancePayment, "850.00"),
        (Component::PatientPayment, "10.00"),
        (Component::PatientResponsibility, "40.00"),
    ] {
        let got = component.amount_in(parts).unwrap();
        assert_eq!(got.to_string(), amount, "{}", component.code());
    }
    let document = of(&lines, "DocumentReference")[0];
    assert_eq!(DocType::of(&document["type"]), Some(DocType::Bill));
    assert_eq!(document["context"]["related"].as_array().unwrap().len(), 2);
    assert_eq!(of(&lines, "Binary")[0]["id"], document["id"]);
    assert_eq!(skips(&trailer), [("Contract", "not_shown")]);
}

#[test]
fn every_label_is_needed() {
    for label in [
        "Bill Summary",
        "Original cost",
        "Insurance adjustment",
        "Insurance paid",
        "You previously paid",
        "Details",
        "Amount Due: $40.00",
        "for 1 open bill",
        "1 service in this bill:",
        "View details",
        "visit with",
        "Questions?",
    ] {
        let text = ONE.replace(label, "Something else");
        assert_ne!(text, ONE, "{label}");
        let e = parse(&text).expect_err(label);
        assert!(!e.to_string().contains("Testpatient"), "{label}: {e}");
        assert!(!e.to_string().contains("40.00"), "{label}: {e}");
    }
}

#[test]
fn amounts_that_do_not_add_up_are_refused() {
    let e = refused(&THREE.replace("Amount Due: $35.00", "Amount Due: $36.00"));
    assert!(e.contains("bills do not add up"), "{e}");
    let e = refused(&ONE.replace("$1,200.00", "$1,201.00"));
    assert!(e.contains("summary does not add up"), "{e}");
    let e = refused(&THREE.replace("for 3 open", "for 4 open"));
    assert!(e.contains("another number of bills"), "{e}");
    let e = refused(&ONE.replace(
        "Amount Due: $40.00\n              for",
        "Amount Due: $41.00\n              for",
    ));
    assert!(e.contains("two amounts due differ"), "{e}");
}

#[test]
fn nothing_due_is_never_read_as_paid() {
    let text = ONE.replace("-$10.00", "-$50.00").replace("$40.00", "$0.00");
    assert!(refused(&text).contains("nothing due"));
}

#[test]
fn another_page_is_a_usage_error() {
    for text in [
        "",
        "A statement from somewhere else",
        &ONE.replace("Make a Payment |", "Pay |"),
        &ONE.replace("payment.patient.athenahealth.com", "pay.example.com"),
    ] {
        let e = parse(text).unwrap_err();
        assert_eq!(e.exit_code(), 2, "{e}");
        assert!(!e.to_string().contains("EXAMPLECODE"));
    }
}

#[test]
fn a_plan_changes_nothing_that_is_owed() {
    let without = parse(ONE).unwrap();
    let mut page = without.clone();
    let plan = Plan::from_json(&serde_json::from_str(PLAN).unwrap()).unwrap();
    page.bills[0].plan = Some(plan.id.clone());
    page.plans = vec![plan];

    let v = page.json();
    assert_eq!(v["state"], OPEN);
    assert_eq!(v["amount_due"].to_string(), "40.00");
    assert_eq!(v["previously_paid"].to_string(), "10.00");
    assert_eq!(v["bills"][0]["state"], OPEN);
    assert_eq!(v["bills"][0]["payment_plan"], "EXAMPLE-PLAN");
    assert_eq!(v["payment_plans"][0]["payments"][4]["state"], "scheduled");
    assert!(page.text().contains("open with a payment plan"));

    // The stream has the plan, and is otherwise the same: no payment, and the
    // whole amount still owed.
    let (id, _) = page.select(None).unwrap();
    let (lines, trailer, _) = stream(&page, &id, None);
    let (expected, _, _) = stream(&without, &id, None);
    assert_eq!(without_plans(&lines), expected);
    assert!(of(&lines, "PaymentReconciliation").is_empty());
    assert_eq!(trailer["complete"], true);
    let contract = of(&lines, "Contract")[0];
    let plan = pk_med_records::bill::plan::Plan::read(contract).unwrap();
    assert_eq!(plan.site_status.as_deref(), Some("PAYMENT_SCHEDULED"));
    assert_eq!(plan.installments.len(), 2);
    assert_eq!(skips(&trailer), [("DocumentReference", "holds_code")]);
}

fn without_plans(lines: &[Value]) -> Vec<Value> {
    let mut lines = lines.to_vec();
    lines.retain(|v| v["resourceType"] != "Contract");
    lines
}

/// Each skip's type and code.
fn skips(trailer: &Value) -> Vec<(&str, &str)> {
    let skipped = trailer["skipped"].as_array().unwrap();
    skipped
        .iter()
        .map(|s| {
            (
                s["resource_type"].as_str().unwrap(),
                s["code"].as_str().unwrap(),
            )
        })
        .collect()
}

#[test]
fn a_plans_page_adds_the_plan_and_nothing_else() {
    let page = parse(ONE).unwrap();
    let plan = Document::parse(CONFIRMED).unwrap().plan().unwrap();
    let (id, _) = page.select(None).unwrap();
    let (lines, trailer, text) = stream_with(&page, &id, None, Some(&plan));
    let (expected, without, _) = stream(&page, &id, None);
    assert_eq!(without_plans(&lines), expected);
    let contract = of(&lines, "Contract")[0];
    assert_eq!(contract["meta"]["source"], META_SOURCE);
    assert_eq!(
        contract["subject"][0],
        of(&lines, "Account")[0]["subject"][0]
    );
    assert!(!text.contains("EXAMPLECODE"));
    assert_eq!(trailer["complete"], true);
    let page_left_out = ("DocumentReference", "holds_code");
    assert_eq!(skips(&trailer), [page_left_out, page_left_out]);
    // Without it, a store is told not to take a plan it holds as gone.
    assert_eq!(skips(&without), [("Contract", "not_shown"), page_left_out]);
}

#[test]
fn a_printed_plan_is_refused_and_an_offer_of_one_is_not() {
    let before = "              Questions?";
    for label in [
        "Your Payment Plan",
        "Payment Plan Details",
        "$8.25 for your payment plan",
        "Here is Sample's payment plan.",
        "Autopay Enabled",
    ] {
        let e = refused(&ONE.replace(before, &format!("              {label}\n{before}")));
        assert!(e.contains("payment plan"), "{label}: {e}");
    }
    let offered = ONE.replace(
        before,
        &format!("              Set Up Payment Plan\n{before}"),
    );
    assert_ne!(offered, ONE);
    assert_eq!(parse(&offered).unwrap(), parse(ONE).unwrap());
}

#[test]
fn a_date_that_may_be_day_first_is_refused() {
    for header in ["5/1/26, 09:05", "5/1/26, 9:05 am", "2026-01-05, 9:05 a.m."] {
        let text = ONE.replace("1/31/26, 9:05 AM", header);
        assert_ne!(text, ONE);
        assert_eq!(parse(&text).unwrap_err().exit_code(), 2, "{header}");
    }
    // Chrome puts a narrow space before AM.
    let text = ONE.replace("9:05 AM", "9:05\u{202f}AM");
    assert_eq!(parse(&text).unwrap(), parse(ONE).unwrap());
}

#[test]
fn a_saved_file_is_judged() {
    let kind = |text: &str| match judge(text) {
        Saved::Page(Document::Bill(_)) => "bill",
        Saved::Page(Document::Plan(_)) => "plan",
        Saved::Other => "other",
        Saved::NoText => "no text",
        Saved::Refused { again: true, .. } => "again",
        Saved::Refused { again: false, .. } => "final",
    };
    let bare: String = ONE
        .lines()
        .filter(|l| !l.contains(TITLE) && !l.contains(SITE_HOST))
        .map(|l| format!("{l}\n"))
        .collect();
    let paid = ONE.replace("-$10.00", "-$50.00").replace("$40.00", "$0.00");
    let plan = ONE.replace("Questions?", "Your Payment Plan\nQuestions?");
    for (text, want) in [
        (ONE, "bill"),
        ("A letter", "other"),
        (&bare, "again"),
        (&ONE.replace("$1,200.00", "$1,201.00"), "again"),
        (&paid, "final"),
        (&plan, "final"),
        (CONFIRMED, "plan"),
    ] {
        assert_eq!(kind(text), want, "{text}");
    }
}
