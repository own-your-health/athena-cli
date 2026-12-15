//! A payment plan on a quick pay bill (`docs/api.md`, "Payment plans").
//!
//! A plan is a promise of payments. One that is scheduled has not happened:
//! it is never counted as paid, the amount due is never lowered by it, and
//! the export writes no payment for it, only the plan.
//!
//! Every amount and date is one quick pay gives. It names the first payment's
//! date, the pay-off date, the usual amount and the last amount, and lists no
//! payment of its own, so a payment between the first and the last has no
//! date here, and a last amount it does not give is left out rather than
//! worked out from the balance.

use pk_cli_core::CliError;
use pk_med_records::bill::plan::{
    self as shared, Card, Day, Frequency, Installment, InstallmentState, Last4, PlanId, PlanStatus,
};
use serde_json::{json, Value};

use crate::billing::{iso, money, printed_day, unreadable, Cents};
use crate::plan_page::ends;

/// `billStatus` while the next payment is still to come.
const SCHEDULED: &str = "PAYMENT_SCHEDULED";
/// The statuses quick pay has for a bill or a plan.
const STATUSES: [&str; 8] = [
    "IN_COLLECTIONS",
    "NO_PAYMENT_DUE",
    "PAID",
    "PARTIAL_PAYMENT_DUE",
    "PAYMENT_DUE",
    "PAYMENT_OVERDUE",
    SCHEDULED,
    "PAYMENT_VERY_OVERDUE",
];
const FREQUENCIES: [&str; 7] = [
    "Biweekly",
    "Monthly",
    "MonthlyFirstBusinessDay",
    "MonthlyLastBusinessDay",
    "OneTimeOn",
    "TwiceAMonth",
    "Weekly",
];
/// The system of quick pay's plan ids.
const PLAN_SYSTEM: &str = "urn:athena:quickpay:plan";
/// More payments than any plan has: a larger count is a misread one.
const MAX_PAYMENTS: u64 = 600;

/// What quick pay says of one payment of a plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// Counted in `numberOfInstallmentsPaid`.
    Paid,
    /// Counted in `numberOfInstallmentsDue`, on a plan that has one to pay now.
    Due,
    /// Not made yet.
    Scheduled,
}

impl State {
    pub fn as_str(self) -> &'static str {
        match self {
            State::Paid => "paid",
            State::Due => "due",
            State::Scheduled => "scheduled",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Payment {
    /// Its place in the plan, from 1.
    pub number: u64,
    /// `YYYY-MM-DD`, for the first and the last.
    pub date: Option<String>,
    pub amount: Option<Cents>,
    pub state: State,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    /// Quick pay's id for it.
    pub id: String,
    /// `billStatus`, in quick pay's word.
    pub status: String,
    pub frequency: String,
    /// Whether a card is charged for each payment.
    pub autopay: bool,
    /// That card's last four digits, where quick pay gives them.
    pub card_last4: Option<String>,
    /// Each payment but perhaps the last.
    pub payment_amount: Cents,
    /// The last payment, where quick pay gives it.
    pub final_amount: Option<Cents>,
    pub count: u64,
    pub paid: u64,
    /// Payments to make now.
    pub due: u64,
    pub first_date: Option<String>,
    pub last_date: Option<String>,
    /// What the plan asks for now.
    pub amount_due: Option<Cents>,
    pub original_balance: Option<Cents>,
    pub remaining_balance: Option<Cents>,
    /// The bills on it, by quick pay's claim ids.
    pub claims: Vec<String>,
}

fn bad(field: &str) -> CliError {
    unreadable(&format!("its payment plan has no readable \"{field}\""))
}

/// `null` and a field left out are the same: not given.
fn given<'a>(plan: &'a Value, field: &str) -> Option<&'a Value> {
    plan.get(field).filter(|v| !v.is_null())
}

fn amount(plan: &Value, field: &str) -> Result<Option<Cents>, CliError> {
    given(plan, field)
        .map(|v| {
            Cents::from_json(v)
                .filter(|c| c.0 >= 0)
                .ok_or_else(|| bad(field))
        })
        .transpose()
}

fn count(plan: &Value, field: &str) -> Result<u64, CliError> {
    given(plan, field)
        .and_then(Value::as_u64)
        .filter(|n| *n <= MAX_PAYMENTS)
        .ok_or_else(|| bad(field))
}

fn word(plan: &Value, field: &str, known: &[&str]) -> Result<String, CliError> {
    given(plan, field)
        .and_then(Value::as_str)
        .filter(|w| known.contains(w))
        .map(str::to_string)
        .ok_or_else(|| bad(field))
}

/// A day, alone or with a time in UTC. One with another offset is refused:
/// which day it is would be a guess.
fn day(plan: &Value, field: &str) -> Result<Option<String>, CliError> {
    let read = |v: &Value| -> Option<String> {
        let raw = v.as_str()?;
        if raw.contains('/') {
            return printed_day(raw);
        }
        let date = match raw.split_once('T') {
            Some((date, time)) => {
                let time = time.strip_suffix('Z').unwrap_or(time);
                time.bytes()
                    .all(|b| b.is_ascii_digit() || matches!(b, b':' | b'.'))
                    .then_some(date)?
            }
            None => raw,
        };
        let mut parts = date.split('-');
        let (y, m, d) = (parts.next()?, parts.next()?, parts.next()?);
        if parts.next().is_some() || (y.len(), m.len(), d.len()) != (4, 2, 2) {
            return None;
        }
        iso(y.parse().ok()?, m.parse().ok()?, d.parse().ok()?)
    };
    given(plan, field)
        .map(|v| read(v).ok_or_else(|| bad(field)))
        .transpose()
}

fn id(v: &Value) -> Option<String> {
    match v {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

impl Plan {
    /// One entry of `getBillSummary.paymentPlans`. Of the card only its last
    /// four digits are read; the payer, the signature and the addresses in it
    /// are not.
    pub fn from_json(plan: &Value) -> Result<Plan, CliError> {
        let claims = given(plan, "claims")
            .and_then(Value::as_array)
            .ok_or_else(|| bad("claims"))?
            .iter()
            .map(|c| c.get("claimId").and_then(id).ok_or_else(|| bad("claimId")))
            .collect::<Result<_, _>>()?;
        let out = Plan {
            id: plan.get("id").and_then(id).ok_or_else(|| bad("id"))?,
            status: word(plan, "billStatus", &STATUSES)?,
            frequency: word(plan, "frequency", &FREQUENCIES)?,
            autopay: given(plan, "card").is_some(),
            card_last4: given(plan, "card")
                .and_then(|card| given(card, "cardNumberLastFourDigits"))
                .map(|v| {
                    v.as_str()
                        .and_then(Last4::new)
                        .map(|digits| digits.as_str().to_string())
                        .ok_or_else(|| bad("cardNumberLastFourDigits"))
                })
                .transpose()?,
            payment_amount: amount(plan, "installmentAmount")?
                .ok_or_else(|| bad("installmentAmount"))?,
            final_amount: amount(plan, "finalInstallmentAmount")?,
            count: count(plan, "numberOfInstallments")?,
            paid: count(plan, "numberOfInstallmentsPaid")?,
            due: count(plan, "numberOfInstallmentsDue")?,
            first_date: day(plan, "firstInstallmentDate")?,
            last_date: day(plan, "payOffDate")?,
            amount_due: amount(plan, "amountDue")?,
            original_balance: amount(plan, "originalBalance")?,
            remaining_balance: amount(plan, "remainingBalance")?,
            claims,
        };
        if out.count == 0 || out.paid + out.due > out.count {
            return Err(unreadable("its payment plan's counts do not agree"));
        }
        if let (Some(first), Some(last)) = (&out.first_date, &out.last_date) {
            if first > last {
                return Err(unreadable("its payment plan ends before its first payment"));
            }
        }
        Ok(out)
    }

    /// Each payment, in order.
    pub fn payments(&self) -> Vec<Payment> {
        (1..=self.count)
            .map(|number| {
                let last = number == self.count;
                let date = match number {
                    1 => self.first_date.clone(),
                    _ if last => self.last_date.clone(),
                    _ => None,
                };
                let amount = match self.final_amount {
                    Some(amount) if last => Some(amount),
                    // It can differ from the others by rounding.
                    None if last && self.count > 1 => None,
                    _ => Some(self.payment_amount),
                };
                let state = if number <= self.paid {
                    State::Paid
                } else if number <= self.paid + self.due && self.status != SCHEDULED {
                    State::Due
                } else {
                    State::Scheduled
                };
                Payment {
                    number,
                    date,
                    amount,
                    state,
                }
            })
            .collect()
    }

    /// The plan in medical-common's terms (DESIGN §1.10). Its claim ids are no
    /// bill's id on the page, so it is on the account.
    pub fn mapped(&self, patient: &str, account: &str, provider: &str) -> shared::Plan {
        let day = |raw: &Option<String>| raw.as_deref().and_then(Day::new);
        let count = u32::try_from(self.count).ok();
        let total = self.original_balance.map(Cents::number);
        let start = day(&self.first_date);
        let id = match &start {
            Some(start) => PlanId::from_facts(patient, account, start, count, total.as_ref()),
            None => PlanId::from_number(PLAN_SYSTEM, &self.id),
        };
        let overdue = matches!(
            self.status.as_str(),
            "PAYMENT_OVERDUE" | "PAYMENT_VERY_OVERDUE"
        );
        let installment = |p: Payment| {
            let mut i = Installment::default();
            i.date = day(&p.date);
            i.amount = p.amount.map(Cents::number);
            i.state = match p.state {
                State::Paid => Some(InstallmentState::Paid),
                // Which of those due was missed is not said.
                State::Due if overdue => None,
                State::Due | State::Scheduled => Some(InstallmentState::Scheduled),
            };
            i
        };
        let mut payments = self.payments().into_iter();
        let first = payments.next().map(installment).unwrap_or_default();
        let last = payments.next_back().map(installment).unwrap_or_default();

        let mut plan = shared::Plan::new(id, format!("Patient/{patient}"));
        plan.number = Some((PLAN_SYSTEM.into(), self.id.clone()));
        plan.status = match self.status.as_str() {
            "PAID" => Some(PlanStatus::Terminated),
            // Whether the plan still holds is not said.
            "IN_COLLECTIONS" => None,
            _ => Some(PlanStatus::Executed),
        };
        plan.site_status = Some(self.status.clone());
        plan.provider = Some(provider.into());
        plan.bills = vec![format!("Account/{account}")];
        plan.first_date = start;
        plan.last_date = day(&self.last_date);
        plan.frequency = match self.frequency.as_str() {
            "Weekly" => Some(Frequency::Weekly),
            "Biweekly" => Some(Frequency::Biweekly),
            "TwiceAMonth" => Some(Frequency::Semimonthly),
            "OneTimeOn" => None,
            _ => Some(Frequency::Monthly),
        };
        plan.frequency_text = Some(self.frequency.clone());
        plan.automatic = self.autopay;
        plan.card = self
            .autopay
            .then(|| Card::new(self.card_last4.as_deref().and_then(Last4::new)));
        plan.total = total;
        plan.remaining = self.remaining_balance.map(Cents::number);
        plan.regular = Some(self.payment_amount.number());
        plan.count = count;
        plan.installments = ends(first, last, self.count);
        plan
    }

    pub fn json(&self) -> Value {
        let cents = |c: Option<Cents>| c.map(Cents::number);
        let payments: Vec<Value> = self
            .payments()
            .into_iter()
            .map(|p| {
                json!({
                    "number": p.number,
                    "date": p.date,
                    "amount": cents(p.amount),
                    "state": p.state.as_str(),
                })
            })
            .collect();
        json!({
            "id": self.id,
            "status": self.status,
            "frequency": self.frequency,
            "autopay": self.autopay,
            "card_last4": self.card_last4,
            "payment_amount": self.payment_amount.number(),
            "final_payment_amount": cents(self.final_amount),
            "payment_count": self.count,
            "payments_made": self.paid,
            "first_date": self.first_date,
            "last_date": self.last_date,
            "amount_due": cents(self.amount_due),
            "original_balance": cents(self.original_balance),
            "remaining_balance": cents(self.remaining_balance),
            "claims": self.claims,
            "payments": payments,
        })
    }

    pub fn text(&self) -> String {
        let or_not = |v: Option<String>| v.unwrap_or_else(|| "not given".into());
        let mut out = format!(
            "\nPayment plan ({}): {} {} of {}, autopay {}\n",
            self.status,
            self.count,
            if self.count == 1 {
                "payment"
            } else {
                "payments"
            },
            money(self.payment_amount),
            if self.autopay { "on" } else { "off" },
        );
        for (label, value) in [
            ("Frequency", self.frequency.clone()),
            ("First payment", or_not(self.first_date.clone())),
            ("Last payment", or_not(self.last_date.clone())),
            ("Payments made", format!("{} of {}", self.paid, self.count)),
            (
                "Remaining balance",
                or_not(self.remaining_balance.map(money)),
            ),
        ] {
            out.push_str(&format!("  {label:<22}{value:>12}\n"));
        }
        for p in self.payments() {
            out.push_str(&format!(
                "  {:>3}. {:<12}{:>12}  {}\n",
                p.number,
                p.date.as_deref().unwrap_or("no date"),
                p.amount.map_or_else(|| "not given".into(), money),
                p.state.as_str()
            ));
        }
        out
    }
}

#[cfg(test)]
#[path = "payment_plan_tests.rs"]
mod tests;
