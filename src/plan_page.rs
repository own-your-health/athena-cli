//! Quick pay's payment plan pages as the owner saved them: the one that says a
//! plan is confirmed, and the one before it, where the plan is set up
//! (`docs/api.md`, "Payment plans").
//!
//! Like the bill's page they are read or refused, never guessed at. Neither
//! names the patient or the bills, so a plan is exported beside the bill page
//! it was made from. Nothing here is a payment: every one is to come.

use pk_cli_core::CliError;
use pk_med_records::bill::plan::{
    Card, Day, Frequency, Installment, InstallmentState, Last4, Plan, PlanId, PlanStatus, Role,
};
use serde_json::{json, Value};

use crate::billing::{self, money, squeeze, unreadable, visit_day, Cents, Page};

/// `billing show --json` of a plan page.
pub const SCHEMA: &str = "billing-plan-page/v1";
const CONFIRMED: &str = "Your Payment Plan Details";
const SETUP: &str = "Let's set up a payment plan for your balance";
/// More months than any plan has: a larger count is a misread one.
const MAX_MONTHS: u32 = 600;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanPage {
    pub organization: String,
    /// The day the page was printed.
    pub printed: String,
    /// Whether the plan is confirmed, or only being set up.
    pub confirmed: bool,
    pub original_balance: Cents,
    /// Each month's payment. The last may differ, and the page does not say.
    pub payment_amount: Cents,
    pub payment_count: u32,
    pub first_date: Day,
    pub last_date: Day,
    /// When it is charged, in the page's words.
    pub charged: String,
    /// The confirmed plan's card.
    pub card_last4: Option<String>,
}

fn missing(label: &str) -> CliError {
    unreadable(&format!("its payment plan has no readable \"{label}\""))
}

/// The one line `read` can read.
fn once<T>(lines: &[String], label: &str, read: impl Fn(&str) -> Option<T>) -> Result<T, CliError> {
    let mut found = lines.iter().filter_map(|l| read(l));
    match (found.next(), found.next()) {
        (Some(v), None) => Ok(v),
        _ => Err(missing(label)),
    }
}

/// `$8.25/month for 5 months`, with or without spaces at the slash.
fn terms(line: &str) -> Option<(Cents, u32)> {
    let (amount, rest) = line.split_once('/')?;
    let words: Vec<&str> = rest.split_whitespace().collect();
    let ["month", "for", n, "month" | "months"] = words[..] else {
        return None;
    };
    let n = n.parse().ok().filter(|n| (1..=MAX_MONTHS).contains(n))?;
    Some((Cents::parse(amount)?, n))
}

/// `15th`.
fn nth(word: &str) -> bool {
    ["st", "nd", "rd", "th"]
        .iter()
        .find_map(|end| word.strip_suffix(end))
        .and_then(|n| n.parse::<u32>().ok())
        .is_some_and(|n| (1..=31).contains(&n))
}

/// `Feb 3, 2026`.
fn day(raw: &str) -> Option<Day> {
    Day::new(&visit_day(raw)?)
}

/// The plan on a page's lines, or `None` when the page is not one of the two.
pub(crate) fn parse(
    printed: &str,
    organization: &str,
    lines: &[&str],
) -> Option<Result<PlanPage, CliError>> {
    let lines: Vec<String> = lines
        .iter()
        .map(|l| squeeze(l).replace('\u{2019}', "'"))
        .collect();
    let confirmed = lines.iter().any(|l| l == CONFIRMED);
    let setup = lines.iter().any(|l| l.trim_end_matches('.') == SETUP);
    (confirmed || setup).then(|| {
        if confirmed && setup {
            return Err(unreadable("it is two payment plan pages in one"));
        }
        read(printed, organization, &lines, confirmed)
    })
}

fn read(
    printed: &str,
    organization: &str,
    lines: &[String],
    confirmed: bool,
) -> Result<PlanPage, CliError> {
    let balance = if confirmed {
        "Original balance: "
    } else {
        "Original Balance: "
    };
    let original_balance = once(lines, balance.trim_end(), |l| {
        Cents::parse(l.strip_prefix(balance)?)
    })?;
    let (payment_amount, payment_count) = once(lines, "$…/month for … months", terms)?;
    // An amount athena has no name for, such as another last payment.
    if lines.iter().filter(|l| l.contains('$')).count() != 2 {
        return Err(unreadable(
            "its payment plan has an amount athena does not know",
        ));
    }
    let dated = |label: &'static str| {
        once(lines, label, |l| {
            day(l.strip_prefix(label)?.strip_prefix(": ")?)
        })
    };
    let last_date = dated("Payoff Date")?;
    let (first_date, charged, card_last4) = if confirmed {
        let charged = once(lines, "Charged on the … day of each month", |l| {
            let day = l
                .strip_prefix("Charged on the ")?
                .strip_suffix(" day of each month")?;
            nth(day).then(|| l.to_string())
        })?;
        let card = once(lines, "ending in …", |l| {
            Last4::new(l.strip_prefix("ending in ")?)
        })?;
        (
            dated("First Payment")?,
            charged,
            Some(card.as_str().to_string()),
        )
    } else {
        let (first, charged) = once(lines, "… of each month, starting …", |l| {
            let (charged, first) = l.split_once(", starting ")?;
            let nth_day = charged.strip_suffix(" of each month")?;
            Some((nth(nth_day).then(|| day(first))??, charged.to_string()))
        })?;
        (first, charged, None)
    };
    if original_balance.0 <= 0 || payment_amount.0 <= 0 {
        return Err(unreadable("its payment plan has nothing to pay"));
    }
    // The last payment can differ, so this is no more than a check that the
    // three were read from one plan.
    let (total, each) = (original_balance.0, payment_amount.0);
    let count = i64::from(payment_count);
    if total <= each * (count - 1) || total >= each * (count + 1) {
        return Err(unreadable(
            "its payment plan's payments do not come to its balance",
        ));
    }
    if first_date > last_date || (payment_count == 1 && first_date != last_date) {
        return Err(unreadable("its payment plan's dates do not agree"));
    }
    Ok(PlanPage {
        organization: organization.into(),
        printed: printed.into(),
        confirmed,
        original_balance,
        payment_amount,
        payment_count,
        first_date,
        last_date,
        charged,
        card_last4,
    })
}

/// The first and the last installment, the only ones quick pay dates. One that
/// is both is one.
pub(crate) fn ends(first: Installment, last: Installment, count: u64) -> Vec<Installment> {
    let (mut first, mut last) = (first, last);
    first.roles = vec![Role::First];
    if count == 1 {
        first.roles.push(Role::Last);
        return vec![first];
    }
    last.roles = vec![Role::Last];
    vec![first, last]
}

impl PlanPage {
    pub fn state(&self) -> &'static str {
        if self.confirmed {
            "confirmed"
        } else {
            "not_started"
        }
    }

    /// `billing-plan-page/v1`.
    pub fn json(&self) -> Value {
        json!({
            "schema": SCHEMA,
            "state": self.state(),
            "organization": {
                "id": billing::organization_id(&self.organization),
                "name": self.organization,
            },
            "printed": self.printed,
            "currency": pk_med_records::bill::CURRENCY,
            "original_balance": self.original_balance.number(),
            "payment_amount": self.payment_amount.number(),
            "payment_count": self.payment_count,
            "first_date": self.first_date.as_str(),
            "last_date": self.last_date.as_str(),
            "charged": self.charged,
            "card_last4": self.card_last4,
        })
    }

    pub fn text(&self) -> String {
        let mut out = format!(
            "{}: payment plan, {} (page printed {})\n",
            self.organization,
            if self.confirmed {
                "confirmed"
            } else {
                "not started: this is the page that sets it up"
            },
            self.printed
        );
        let payments = format!("{} x {}", self.payment_count, money(self.payment_amount));
        for (label, value) in [
            ("Original balance", money(self.original_balance)),
            ("Monthly payments", payments),
            ("First payment", self.first_date.as_str().to_string()),
            ("Last payment", self.last_date.as_str().to_string()),
            ("Charged", self.charged.clone()),
            (
                "Card ending in",
                self.card_last4
                    .clone()
                    .unwrap_or_else(|| "not given".into()),
            ),
        ] {
            out.push_str(&format!("  {label:<22}{value}\n"));
        }
        out.push_str(
            "  The page does not give the last payment's amount, which can differ.\n\
             \x20 A payment to come has not been made: the bill stays open.\n",
        );
        out
    }

    /// Why this plan is not the one `bill`'s page is for.
    pub fn check_against(&self, bill: &Page) -> Result<(), CliError> {
        let usage = |what: &str, remedy: &str| {
            Err(CliError::Usage(what.to_string()).with_remedy(remedy.to_string()))
        };
        if !self.confirmed {
            return usage(
                "the plan's page is the one that sets it up, and does not say it was started",
                "save the page that says the plan is confirmed, and pass that one with --plan",
            );
        }
        if !self.organization.eq_ignore_ascii_case(&bill.organization) {
            return usage(
                "the plan and the bill are from two practices",
                "pass the plan's page with the bill page it was made from",
            );
        }
        if bill.patients().len() > 1 {
            return usage(
                "the bill page has several patients, and the plan's page does not say whose it is",
                "export without --plan; --patient cannot narrow it, since the plan's page names no \
                 patient",
            );
        }
        // Once the plan is running, the amount due can be another one.
        if bill.printed <= self.printed && bill.due != self.original_balance {
            return usage(
                "the plan's original balance is not the amount due on the bill page",
                "pass the plan's page with the bill page it was made from",
            );
        }
        Ok(())
    }

    /// The plan in medical-common's terms (DESIGN §1.10). The page names no
    /// bill, so it is on the account.
    pub fn mapped(&self, patient: &str, account: &str) -> Plan {
        let total = self.original_balance.number();
        let count = self.payment_count;
        let id = PlanId::from_facts(
            patient,
            account,
            &self.first_date,
            Some(count),
            Some(&total),
        );
        // The page says each is to be paid, as of the day it was printed.
        let to_come = |date: &Day| {
            let mut i = Installment::default();
            i.date = Some(date.clone());
            i.state =
                (date.as_str() > self.printed.as_str()).then_some(InstallmentState::Scheduled);
            i
        };
        let mut first = to_come(&self.first_date);
        first.amount = Some(self.payment_amount.number());

        let mut plan = Plan::new(id, format!("Patient/{patient}"));
        plan.status = Some(if self.confirmed {
            PlanStatus::Executed
        } else {
            PlanStatus::Offered
        });
        plan.provider = Some(format!(
            "Organization/{}",
            billing::organization_id(&self.organization)
        ));
        plan.bills = vec![format!("Account/{account}")];
        plan.installments = ends(first, to_come(&self.last_date), count.into());
        plan.first_date = Some(self.first_date.clone());
        plan.last_date = Some(self.last_date.clone());
        plan.frequency = Some(Frequency::Monthly);
        plan.frequency_text = Some(self.charged.clone());
        plan.automatic = true;
        plan.card = self
            .card_last4
            .as_deref()
            .map(|digits| Card::new(Last4::new(digits)));
        plan.total = Some(total);
        plan.regular = Some(self.payment_amount.number());
        plan.count = Some(count);
        plan
    }
}

#[cfg(test)]
#[path = "plan_page_tests.rs"]
mod tests;
