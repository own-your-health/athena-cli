use super::*;

fn fixture() -> Value {
    serde_json::from_str(include_str!("../tests/fixtures/billing/payment-plan.json")).unwrap()
}

fn with(field: &str, value: Value) -> Result<Plan, CliError> {
    let mut v = fixture();
    v[field] = value;
    Plan::from_json(&v)
}

#[test]
fn a_plan_reads_as_the_source_gives_it() {
    let plan = Plan::from_json(&fixture()).unwrap();
    assert!(plan.autopay);
    assert_eq!(plan.claims, ["EXAMPLE-CLAIM-1"]);
    let payments = plan.payments();
    let seen: Vec<_> = payments
        .iter()
        .map(|p| (p.date.as_deref(), p.amount, p.state))
        .collect();
    let usual = Some(Cents(825));
    assert_eq!(
        seen,
        [
            (Some("2026-02-04"), usual, State::Paid),
            // To be charged, not charged: due now only in quick pay's count.
            (None, usual, State::Scheduled),
            (None, usual, State::Scheduled),
            (None, usual, State::Scheduled),
            (Some("2026-04-01"), Some(Cents(700)), State::Scheduled),
        ]
    );
}

#[test]
fn the_card_and_the_payer_go_nowhere() {
    let plan = Plan::from_json(&fixture()).unwrap();
    for shown in [plan.json().to_string(), plan.text(), format!("{plan:?}")] {
        for private in ["0000", "EXAMPLECARD", "EXAMPLEEXPIRY", "Testpayer"] {
            assert!(!shown.contains(private), "{private}: {shown}");
        }
    }
}

#[test]
fn a_last_amount_not_given_is_left_out() {
    let plan = with("finalInstallmentAmount", Value::Null).unwrap();
    assert_eq!(plan.payments()[4].amount, None);
    assert!(plan.json()["payments"][4]["amount"].is_null());
    assert!(plan.text().contains("not given"));
    // With one payment, the usual amount is that payment's.
    let mut v = fixture();
    v["numberOfInstallments"] = 1.into();
    v["numberOfInstallmentsPaid"] = 0.into();
    v["finalInstallmentAmount"] = Value::Null;
    let one = Plan::from_json(&v).unwrap().payments();
    assert_eq!((one.len(), one[0].amount), (1, Some(Cents(825))));
}

#[test]
fn a_payment_is_due_when_the_plan_says_one_is() {
    let plan = with("billStatus", "PAYMENT_OVERDUE".into()).unwrap();
    let states: Vec<_> = plan.payments().iter().map(|p| p.state).collect();
    assert_eq!(states[..3], [State::Paid, State::Due, State::Scheduled]);
    let plan = with("card", Value::Null).unwrap();
    assert!(!plan.autopay);
    assert!(plan.text().contains("autopay off"));
}

#[test]
fn dates_are_days_the_source_names() {
    for raw in ["2026-02-04", "2026-02-04T00:00:00.000Z", "2/4/2026"] {
        let plan = with("firstInstallmentDate", raw.into()).unwrap();
        assert_eq!(plan.first_date.as_deref(), Some("2026-02-04"), "{raw}");
    }
    let plan = with("firstInstallmentDate", Value::Null).unwrap();
    assert_eq!(plan.payments()[0].date, None);
    for raw in [
        "2026-02-30",
        "soon",
        "2026-02-04T00:00:00-05:00",
        "2026-2-4",
    ] {
        assert!(with("firstInstallmentDate", raw.into()).is_err(), "{raw}");
    }
}

#[test]
fn what_is_not_recognized_is_an_error() {
    for (field, value) in [
        ("billStatus", json!("SOMETHING_NEW")),
        ("frequency", json!("Yearly")),
        ("installmentAmount", Value::Null),
        ("installmentAmount", json!("8.255")),
        ("installmentAmount", json!(-8.25)),
        ("numberOfInstallments", json!(0)),
        ("numberOfInstallments", json!(1_000_000)),
        ("numberOfInstallmentsPaid", json!(5)),
        ("numberOfInstallmentsPaid", Value::Null),
        ("payOffDate", json!("2026-01-01")),
        ("claims", Value::Null),
        ("id", Value::Null),
    ] {
        let e = with(field, value.clone()).expect_err(field);
        assert!(e.to_string().contains("payment plan"), "{field}: {e}");
        assert!(!e.to_string().contains("8.25"), "{field}: {e}");
    }
}

#[test]
fn json_amounts_are_exact() {
    for (raw, want) in [
        (json!(8.25), Some(825)),
        (json!(40), Some(4000)),
        (json!(0.5), Some(50)),
        (json!("1,200.00"), Some(120_000)),
        (json!("8.255"), None),
        (json!(""), None),
        (json!("1e2"), None),
        (json!("."), None),
        (json!(true), None),
    ] {
        assert_eq!(Cents::from_json(&raw).map(|c| c.0), want, "{raw}");
    }
}
