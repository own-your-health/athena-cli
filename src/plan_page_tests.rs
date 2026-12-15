use super::*;
use crate::billing::Document;

const CONFIRMED_PAGE: &str = include_str!("../tests/fixtures/billing/plan-confirmed.txt");
const SETUP_PAGE: &str = include_str!("../tests/fixtures/billing/plan-setup.txt");
const BILL: &str = include_str!("../tests/fixtures/billing/one-bill.txt");
const THREE: &str = include_str!("../tests/fixtures/billing/three-bills.txt");

fn page(text: &str) -> PlanPage {
    Document::parse(text).unwrap().plan().unwrap()
}

fn changed(text: &str, from: &str, to: &str) -> String {
    let out = text.replace(from, to);
    assert_ne!(out, text, "{from}");
    out
}

#[test]
fn a_confirmed_plan_reads_as_printed() {
    let p = page(CONFIRMED_PAGE);
    assert_eq!(
        p,
        PlanPage {
            organization: "Example Family Practice".into(),
            printed: "2026-01-31".into(),
            confirmed: true,
            original_balance: Cents(4000),
            payment_amount: Cents(335),
            payment_count: 12,
            first_date: Day::new("2026-02-03").unwrap(),
            last_date: Day::new("2027-01-03").unwrap(),
            charged: "Charged on the 3rd day of each month".into(),
            card_last4: Some("0000".into()),
        }
    );
    assert_eq!(p.json()["state"], "confirmed");
    assert_eq!(p.json()["payment_amount"].to_string(), "3.35");
}

#[test]
fn the_page_that_sets_a_plan_up_is_not_a_plan_yet() {
    let p = page(SETUP_PAGE);
    assert!(!p.confirmed);
    assert_eq!(p.json()["state"], "not_started");
    assert_eq!((p.first_date.as_str(), p.payment_count), ("2026-02-03", 12));
    assert_eq!(p.charged, "3rd of each month");
    assert!(p.text().contains("not started"));
    let bill = crate::billing::parse(BILL).unwrap();
    let e = p.check_against(&bill).unwrap_err();
    assert_eq!(e.exit_code(), 2);
    assert!(e.to_string().contains("sets it up"), "{e}");
}

#[test]
fn the_address_the_receipts_and_the_agreement_go_nowhere() {
    for text in [CONFIRMED_PAGE, SETUP_PAGE] {
        let p = page(text);
        let contract = p.mapped("p1", "account-p1").contract().to_string();
        for shown in [p.json().to_string(), p.text(), format!("{p:?}"), contract] {
            for private in ["EXAMPLECODE", "example.com", "Examplecard", "I agree"] {
                assert!(!shown.contains(private), "{private}: {shown}");
            }
        }
    }
}

#[test]
fn what_is_not_recognized_is_an_error() {
    for (from, to) in [
        ("Original balance:", "Starting balance:"),
        ("$3.35/month for 12 months", "$3.35/week for 12 weeks"),
        ("for 12 months", "for 0 months"),
        ("for 12 months", "for 10 months"),
        ("for 12 months", "for 14 months"),
        ("First Payment: February 3, 2026", "First Payment: soon"),
        ("January 3, 2027", "January 3, 2026"),
        ("February 3, 2026", "February 3, 0000"),
        ("February 3, 2026", "February 30, 2026"),
        ("the 3rd day", "the last day"),
        ("       ending in 0000", "       ending in 000000"),
        ("Billing Details", "Your final installment will be $3.15."),
        ("Billing Details", "Payoff Date: March 3, 2027"),
        (
            "Billing Details",
            "Let's set up a payment plan for your balance.",
        ),
    ] {
        let e = Document::parse(&changed(CONFIRMED_PAGE, from, to)).expect_err(to);
        assert_eq!(e.exit_code(), 1, "{to}: {e}");
        assert!(e.to_string().contains("payment plan"), "{to}: {e}");
        for value in ["3.35", "40.00", "2026"] {
            assert!(!e.to_string().contains(value), "{to}: {e}");
        }
    }
    let e = Document::parse(&changed(
        SETUP_PAGE,
        "starting Feb 3, 2026",
        "starting soon",
    ));
    assert!(e.is_err());
}

#[test]
fn a_plan_is_exported_with_its_own_bill_page() {
    let plan = page(CONFIRMED_PAGE);
    let bill = |text: &str| crate::billing::parse(text).unwrap();
    plan.check_against(&bill(BILL)).unwrap();
    for (text, words) in [
        (
            changed(BILL, "Example Family Practice", "Another Example Practice"),
            "two practices",
        ),
        (THREE.to_string(), "several patients"),
    ] {
        let e = plan.check_against(&bill(&text)).unwrap_err();
        assert!(e.to_string().contains(words), "{e}");
        assert_eq!(e.exit_code(), 2);
    }
    // Another balance, before the plan and once it is running.
    let mut other = bill(BILL);
    other.due = Cents(3665);
    assert!(plan.check_against(&other).is_err());
    other.printed = "2026-02-10".into();
    plan.check_against(&other).unwrap();
}

#[test]
fn the_contract_says_what_the_page_says() {
    let p = page(CONFIRMED_PAGE);
    let plan = p.mapped("p1", "account-p1");
    assert_eq!(Plan::read(&plan.contract()), Some(plan.clone()));
    assert_eq!(plan.status, Some(PlanStatus::Executed));
    assert_eq!(plan.bills, ["Account/account-p1"]);
    assert_eq!(plan.count, Some(12));
    assert_eq!(plan.card, Some(Card::new(Last4::new("0000"))));
    // Not on the page, so not there.
    assert_eq!(
        (plan.remaining, plan.left, plan.site_status),
        (None, None, None)
    );
    let [first, last] = &plan.installments[..] else {
        panic!("the first and the last");
    };
    assert_eq!(first.amount, Some(Cents(335).number()));
    assert_eq!(last.amount, None, "it can differ, and the page gives none");
    for (i, date) in [(first, "2026-02-03"), (last, "2027-01-03")] {
        assert_eq!(i.date, Day::new(date));
        assert_eq!(i.state, Some(InstallmentState::Scheduled));
        assert_eq!(i.payment, None);
    }
    // Printed after the first date: whether that one was paid is not said.
    let later = changed(CONFIRMED_PAGE, "1/31/26", "2/10/26");
    let later = page(&later).mapped("p1", "account-p1");
    assert_eq!(later.installments[0].state, None);
    assert_eq!(later.id, plan.id);
}

#[test]
fn one_payment_is_the_first_and_the_last() {
    let mut p = page(CONFIRMED_PAGE);
    p.payment_count = 1;
    p.last_date = p.first_date.clone();
    let plan = p.mapped("p1", "account-p1");
    assert_eq!(plan.installments.len(), 1);
    assert_eq!(plan.installments[0].roles, [Role::First, Role::Last]);
}
