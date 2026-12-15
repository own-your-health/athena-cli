//! A practice's bills, from athenahealth quick pay's page as the owner saved
//! it: "Make a Payment", printed to PDF from Chrome (`docs/api.md`, "Quick
//! pay's page"). Nothing here touches the network, the keychain or a browser;
//! the text comes from the local `pdftotext` (poppler), bounded in time and
//! size.
//!
//! The page is read or refused, never guessed at: a label that is missing, a
//! count that differs or amounts that do not add up is an error. The page's
//! address holds the statement's code, which opens the bills with no sign-in,
//! so [`Page`] has no field for it and no error quotes a line of the page.

use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use base64::Engine as _;
use pk_cli_core::CliError;
use pk_med_fhir::RawResource;
use pk_med_records::bill::{set_totals, Component, DocType};
use pk_med_records::dto::{kind, Organization, PatientContext};
use serde_json::{json, Map, Number, Value};
use sha2::{Digest, Sha256};

use crate::payment_plan::Plan;
use crate::plan_page::PlanPage;
use crate::stream::{self, Header, Skip, Writer};

/// `billing show --json`.
pub const SCHEMA: &str = "billing-page/v1";
/// `meta.source` on every resource.
pub const META_SOURCE: &str = "athena:site";
const TAG_SYSTEM: &str = "https://github.com/own-your-health/athena-cli/fhir/tag";
const TAG_CODE: &str = "mapped-from-quick-pay";
const TAG_DISPLAY: &str = "Mapped by athena from athenahealth's quick pay page";
/// The site the page is from: the header's `fhir_base`, which for a source
/// that is not a FHIR server is the site's base.
const SITE: &str = "https://payment.patient.athenahealth.com";
const SITE_HOST: &str = "payment.patient.athenahealth.com/";
const TITLE: &str = "Make a Payment | ";

/// Largest file read: its base64 fits a stream's 64 MiB line.
const MAX_FILE_BYTES: u64 = 32 * 1024 * 1024;
const MAX_TEXT_BYTES: usize = 4 * 1024 * 1024;
const PDFTOTEXT_TIMEOUT: Duration = Duration::from_secs(60);

/// No bill is near it: a larger amount is a misread one.
const MAX_DOLLARS: i64 = 1_000_000_000;

/// An amount in whole cents.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub struct Cents(pub i64);

impl Cents {
    /// `$1,234.56` or `-$12.00`, as the page prints them.
    pub fn parse(raw: &str) -> Option<Cents> {
        let s = raw.trim();
        let (negative, s) = match s.strip_prefix('-') {
            Some(rest) => (true, rest),
            None => (false, s),
        };
        let (whole, frac) = s.strip_prefix('$')?.split_once('.')?;
        let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
        let mut groups = whole.split(',');
        let first = groups.next()?;
        let mut number = first.to_string();
        let grouped = whole.contains(',');
        if !digits(first) || (grouped && first.len() > 3) {
            return None;
        }
        for group in groups {
            if group.len() != 3 || !digits(group) {
                return None;
            }
            number.push_str(group);
        }
        if frac.len() != 2 || !digits(frac) {
            return None;
        }
        // Small enough that a whole page of them cannot overflow a sum.
        let dollars = number.parse::<i64>().ok().filter(|n| *n <= MAX_DOLLARS)?;
        let cents = dollars * 100 + frac.parse::<i64>().ok()?;
        Some(Cents(if negative { -cents } else { cents }))
    }

    /// A JSON amount in dollars, a number or a string, with at most two
    /// decimals. Its digits are read as written, never through a float.
    pub fn from_json(v: &Value) -> Option<Cents> {
        let raw = match v {
            Value::Number(n) => n.to_string(),
            Value::String(s) => s.clone(),
            _ => return None,
        };
        let (sign, digits) = match raw.strip_prefix('-') {
            Some(rest) => ("-", rest),
            None => ("", raw.as_str()),
        };
        let (whole, frac) = digits.split_once('.').unwrap_or((digits, "0"));
        if frac.is_empty() || frac.len() > 2 {
            return None;
        }
        Cents::parse(&format!("{sign}${whole}.{frac:0<2}"))
    }

    /// `-12.30`.
    pub fn decimal(self) -> String {
        let sign = if self.0 < 0 { "-" } else { "" };
        let abs = self.0.unsigned_abs();
        format!("{sign}{}.{:02}", abs / 100, abs % 100)
    }

    /// A JSON number in that spelling: serde_json's `arbitrary_precision`,
    /// which Cargo.toml turns on, keeps it.
    pub fn number(self) -> Number {
        self.decimal().parse().expect("a decimal is a JSON number")
    }
}

/// An amount for a person, `-$12.30`.
pub(crate) fn money(c: Cents) -> String {
    match c.decimal().strip_prefix('-') {
        Some(rest) => format!("-${rest}"),
        None => format!("${}", c.decimal()),
    }
}

/// One bill on the page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bill {
    pub patient: String,
    /// The clinician, as the page names them.
    pub provider: String,
    /// The visit's date, `YYYY-MM-DD`.
    pub date: String,
    /// How many services the page counts.
    pub service_count: usize,
    /// The services' texts: one each, or one text for them all when a long
    /// one wrapped and the page's lines no longer tell them apart.
    pub services: Vec<String>,
    pub due: Cents,
    /// The page's line over the bill (`Due Now`).
    pub status: Option<String>,
    /// The id of the payment plan it is on. It is open all the same.
    pub plan: Option<String>,
}

/// What the page says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page {
    /// The practice, from the page's title.
    pub organization: String,
    /// The day the page was printed.
    pub printed: String,
    /// The summary, over every bill.
    pub billed: Cents,
    pub insurance_adjustment: Cents,
    /// Positive: an amount taken off what was billed.
    pub insurance_paid: Cents,
    /// Positive, and a total only: the page dates no payment.
    pub previously_paid: Cents,
    /// What the page asks for, whatever a plan schedules.
    pub due: Cents,
    pub bills: Vec<Bill>,
    /// None from a saved page: a bill page that shows one is refused by
    /// [`parse`], and a plan has pages of its own ([`PlanPage`]).
    pub plans: Vec<Plan>,
}

/// The whole page's state. A page with nothing due is refused by [`parse`]:
/// its wording has not been seen.
pub const OPEN: &str = "open";

/// The two refusals that saving the page again does not change.
const SHOWS_A_PLAN: &str = "it shows a payment plan in a form athena does not know";
const NOTHING_DUE: &str =
    "it shows nothing due, and how quick pay words a paid bill is not known yet";

pub(crate) fn unreadable(what: &str) -> CliError {
    CliError::Other(format!(
        "this quick pay page is not one athena can read: {what}. Nothing was guessed"
    ))
}

fn missing(label: &str) -> CliError {
    unreadable(&format!("it has no readable \"{label}\""))
}

fn not_the_page() -> CliError {
    CliError::Usage(
        "this is not quick pay's \"Make a Payment\" page printed with its header and footer".into(),
    )
    .with_remedy(
        "open the page in Chrome, in US English, then Print, Save as PDF, with \"Headers and \
         footers\" on",
    )
}

/// The text of the page's lines, with Chrome's printed header and footer
/// taken out: the header gives the day and the practice, and the footer is
/// the page's address, whose code must go no further.
fn body(text: &str) -> Result<(String, String, Vec<&str>), CliError> {
    let mut header: Option<(String, String)> = None;
    let mut from_site = false;
    let mut lines = Vec::new();
    for line in text.lines() {
        let line = line.trim_matches(|c: char| c == '\u{c}' || c.is_whitespace());
        if line.contains(SITE_HOST) {
            from_site = true;
            continue;
        }
        if let Some((before, practice)) = line.split_once(TITLE) {
            // Chrome prints the date as its own language does. Only US
            // English ends the time so, and only there is the month first.
            let us = before.trim_end().ends_with("AM") || before.trim_end().ends_with("PM");
            let day = before
                .split(',')
                .next()
                .filter(|_| us)
                .and_then(printed_day);
            if let (Some(day), false) = (day, practice.trim().is_empty()) {
                let this = (day, squeeze(practice));
                if header.as_ref().is_some_and(|h| *h != this) {
                    return Err(unreadable("its pages are from more than one print"));
                }
                header = Some(this);
                continue;
            }
        }
        if !line.is_empty() {
            lines.push(line);
        }
    }
    let (Some((day, practice)), true) = (header, from_site) else {
        return Err(not_the_page());
    };
    Ok((day, practice, lines))
}

/// Chrome's printed date, `1/31/26`, as `YYYY-MM-DD`.
pub(crate) fn printed_day(raw: &str) -> Option<String> {
    let mut parts = raw.trim().split('/');
    let (m, d, y) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() || !matches!(y.len(), 2 | 4) {
        return None;
    }
    let year: u32 = y.parse().ok()?;
    iso(
        if y.len() == 2 { 2000 + year } else { year },
        m.parse().ok()?,
        d.parse().ok()?,
    )
}

/// The page's date, `Jan 31, 2026`.
pub(crate) fn visit_day(raw: &str) -> Option<String> {
    const MONTHS: [&str; 12] = [
        "january",
        "february",
        "march",
        "april",
        "may",
        "june",
        "july",
        "august",
        "september",
        "october",
        "november",
        "december",
    ];
    let (month_day, year) = raw.trim().split_once(',')?;
    let (month, day) = month_day.trim().split_once(' ')?;
    let month = month.trim_end_matches('.').to_ascii_lowercase();
    if month.len() < 3 {
        return None;
    }
    let m = MONTHS.iter().position(|full| full.starts_with(&month))? as u32 + 1;
    let year = year.trim();
    if year.len() != 4 {
        return None;
    }
    iso(year.parse().ok()?, m, day.trim().parse().ok()?)
}

pub(crate) fn iso(y: u32, m: u32, d: u32) -> Option<String> {
    let leap = y.is_multiple_of(4) && (!y.is_multiple_of(100) || y.is_multiple_of(400));
    let last = match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return None,
    };
    (1..=last)
        .contains(&d)
        .then(|| format!("{y:04}-{m:02}-{d:02}"))
}

pub(crate) fn squeeze(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The amount a line ends with, and what stands before it.
fn amount_at_end(line: &str) -> Option<(&str, Cents)> {
    let at = line.rfind(char::is_whitespace).map_or(0, |i| i + 1);
    let (before, last) = line.split_at(at);
    Some((before.trim(), Cents::parse(last)?))
}

/// The summary's amount for `label`, which must appear once.
fn summary_amount(lines: &[&str], label: &str) -> Result<Cents, CliError> {
    let mut found = lines
        .iter()
        .filter_map(|l| amount_at_end(l))
        .filter(|(before, _)| *before == label);
    match (found.next(), found.next()) {
        (Some((_, amount)), None) => Ok(amount),
        _ => Err(missing(label)),
    }
}

/// `N service in this bill:` or `N services in this bill:`.
fn service_count(line: &str) -> Option<usize> {
    let (n, rest) = line.split_once(' ')?;
    matches!(rest, "service in this bill:" | "services in this bill:")
        .then(|| n.parse().ok())
        .flatten()
}

/// Whether a line is one of those quick pay shows for a plan that exists.
/// The button that offers one, "Set Up Payment Plan", is not.
fn shows_a_plan(line: &str) -> bool {
    let line = squeeze(line).to_ascii_lowercase().replace('\u{2019}', "'");
    [
        "your payment plan",
        "payment plan details",
        "'s payment plan",
    ]
    .iter()
    .any(|label| line.contains(label))
        || line == "autopay enabled"
}

/// A page quick pay shows, as the owner saved it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Document {
    Bill(Box<Page>),
    Plan(Box<PlanPage>),
}

impl Document {
    /// Read a page's text (`pdftotext -layout`).
    pub fn parse(text: &str) -> Result<Document, CliError> {
        let (printed, organization, lines) = body(text)?;
        match crate::plan_page::parse(&printed, &organization, &lines) {
            Some(plan) => plan.map(|p| Document::Plan(Box::new(p))),
            None => parse(text).map(|p| Document::Bill(Box::new(p))),
        }
    }

    pub fn json(&self) -> Value {
        match self {
            Document::Bill(page) => page.json(),
            Document::Plan(page) => page.json(),
        }
    }

    pub fn text(&self) -> String {
        match self {
            Document::Bill(page) => page.text(),
            Document::Plan(page) => page.text(),
        }
    }

    pub fn bill(self) -> Result<Page, CliError> {
        match self {
            Document::Bill(page) => Ok(*page),
            Document::Plan(_) => Err(CliError::Usage(
                "this is a payment plan's page, which names no patient and no bill".into(),
            )
            .with_remedy(
                "`athena billing export <BILL PAGE> --plan <PLAN PAGE> --ndjson` exports both",
            )),
        }
    }

    pub fn plan(self) -> Result<PlanPage, CliError> {
        match self {
            Document::Plan(page) => Ok(*page),
            Document::Bill(_) => Err(CliError::Usage(
                "the file given with --plan is a bill's page, not a payment plan's".into(),
            )
            .with_remedy("save the page that says your payment plan is confirmed")),
        }
    }
}

/// Read the bill page's text (`pdftotext -layout`).
pub fn parse(text: &str) -> Result<Page, CliError> {
    let (printed, organization, lines) = body(text)?;
    if lines.iter().any(|l| shows_a_plan(l)) {
        return Err(unreadable(SHOWS_A_PLAN));
    }
    let at = |label: &str| {
        lines
            .iter()
            .position(|l| *l == label)
            .ok_or_else(|| missing(label))
    };
    let (summary, details, end) = (at("Bill Summary")?, at("Details")?, at("Questions?")?);
    if !(summary < details && details < end) {
        return Err(unreadable("its sections are in another order"));
    }

    // "Amount Due: $X", then "for N open bills", on one line or two.
    let top = squeeze(&lines[..summary].join(" "));
    let (due, open) = top
        .split_once("Amount Due: ")
        .and_then(|(_, rest)| rest.split_once(" for "))
        .and_then(|(amount, rest)| {
            let mut words = rest.split(' ');
            let n = words.next()?.parse::<usize>().ok()?;
            let counts_bills =
                words.next() == Some("open") && matches!(words.next(), Some("bill" | "bills"));
            counts_bills.then_some((Cents::parse(amount)?, n))
        })
        .ok_or_else(|| missing("Amount Due: … for … open bills"))?;

    let part = &lines[summary + 1..details];
    let billed = part
        .iter()
        .filter_map(|l| amount_at_end(l))
        .find(|(before, _)| before.starts_with("Original cost"))
        .map(|(_, amount)| amount)
        .ok_or_else(|| missing("Original cost"))?;
    let insurance_adjustment = summary_amount(part, "Insurance adjustment")?;
    // Both are taken off the cost, whichever sign the page prints.
    let off = |label| summary_amount(part, label).map(|c| Cents(c.0.abs()));
    let insurance_paid = off("Insurance paid")?;
    let previously_paid = off("You previously paid")?;
    if summary_amount(part, "Amount Due")? != due {
        return Err(unreadable("its two amounts due differ"));
    }
    if billed.0 + insurance_adjustment.0 - insurance_paid.0 - previously_paid.0 != due.0 {
        return Err(unreadable("its summary does not add up to the amount due"));
    }

    let bills = bills(&lines[details + 1..end])?;
    if due.0 <= 0 || bills.is_empty() {
        return Err(unreadable(NOTHING_DUE));
    }
    if bills.len() != open {
        return Err(unreadable(
            "it lists another number of bills than it counts as open",
        ));
    }
    if bills.iter().map(|b| b.due.0).sum::<i64>() != due.0 {
        return Err(unreadable("its bills do not add up to the amount due"));
    }
    Ok(Page {
        organization,
        printed,
        billed,
        insurance_adjustment,
        insurance_paid,
        previously_paid,
        due,
        bills,
        plans: Vec::new(),
    })
}

/// The bills under "Details".
fn bills(lines: &[&str]) -> Result<Vec<Bill>, CliError> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        if !lines[i].starts_with("Bill for ") {
            // Between bills stand the sort order and each bill's status. An
            // amount there belongs to something this does not know.
            if amount_at_end(lines[i]).is_some() || service_count(lines[i]).is_some() {
                return Err(unreadable("it has a bill in another form"));
            }
            i += 1;
            continue;
        }
        let status = i
            .checked_sub(1)
            .map(|p| lines[p])
            .filter(|l| l.starts_with("Due") || l.starts_with("Past"))
            .map(str::to_string);
        // The heading wraps, with the amount in the right-hand column of one
        // of its lines.
        let mut heading = String::new();
        let mut due = None;
        let count = loop {
            let line = lines
                .get(i)
                .ok_or_else(|| missing("services in this bill"))?;
            i += 1;
            if let Some(n) = service_count(line) {
                break n;
            }
            let words = match line.split_once("Amount Due: ") {
                Some((words, amount)) => {
                    let amount = Cents::parse(amount).ok_or_else(|| missing("Amount Due"))?;
                    if due.replace(amount).is_some() {
                        return Err(unreadable("a bill has two amounts due"));
                    }
                    words
                }
                None => line,
            };
            heading.push(' ');
            heading.push_str(words);
        };
        let due = due.ok_or_else(|| missing("Amount Due"))?;
        let mut services = Vec::new();
        loop {
            let line = lines.get(i).ok_or_else(|| missing("View details"))?;
            i += 1;
            if *line == "View details" {
                break;
            }
            if line.starts_with("Bill for ") {
                return Err(missing("View details"));
            }
            services.push(squeeze(line));
        }
        if count == 0 || services.len() < count {
            return Err(unreadable("a bill lists fewer services than it counts"));
        }
        if services.len() > count {
            services = vec![services.join(" ")];
        }
        let heading = squeeze(&heading);
        let (patient, provider, date) =
            read_heading(&heading).ok_or_else(|| missing("Bill for … visit with … on …"))?;
        out.push(Bill {
            patient,
            provider,
            date,
            service_count: count,
            services,
            due,
            status,
            plan: None,
        });
    }
    Ok(out)
}

/// `Bill for <patient>'s visit with <clinician> on <date>`.
fn read_heading(heading: &str) -> Option<(String, String, String)> {
    let (patient, rest) = heading
        .strip_prefix("Bill for ")?
        .split_once(" visit with ")?;
    let patient = patient
        .strip_suffix("'s")
        .or_else(|| patient.strip_suffix("\u{2019}s"))
        .or_else(|| patient.strip_suffix(['\'', '\u{2019}']))?;
    let (provider, date) = rest.rsplit_once(" on ")?;
    if patient.is_empty() || provider.is_empty() {
        return None;
    }
    Some((patient.into(), provider.into(), visit_day(date)?))
}

/// Hex digits of SHA-256 over `parts`, each with its length before it, so no
/// two sets run together into one.
fn digest(parts: &[&str]) -> String {
    let mut h = Sha256::new();
    for part in parts {
        h.update(format!("{}:", part.len()));
        h.update(part);
    }
    h.finalize()
        .iter()
        .take(12)
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The practice's id: quick pay shows no number for it, so its name's.
pub(crate) fn organization_id(name: &str) -> String {
    format!("quickpay-{}", digest(&[&name.to_lowercase()]))
}

impl Page {
    pub fn organization_id(&self) -> String {
        organization_id(&self.organization)
    }

    /// The patient's id at this practice, from the names the page shows: it
    /// has no number for the patient.
    pub fn patient_id(&self, name: &str) -> String {
        let practice = self.organization.to_lowercase();
        format!("q{}", digest(&[&practice, &name.to_lowercase()]))
    }

    /// Each patient with a bill on the page, as `(id, name)`.
    pub fn patients(&self) -> Vec<(String, &str)> {
        let mut out: Vec<(String, &str)> = Vec::new();
        for b in &self.bills {
            let id = self.patient_id(&b.patient);
            if !out.iter().any(|(known, _)| *known == id) {
                out.push((id, &b.patient));
            }
        }
        out
    }

    /// Each bill with its id: from the patient's, the visit's date, the
    /// clinician and the services, since quick pay shows no bill number. The
    /// amount is left out, as a payment changes it. Two bills alike in all
    /// four are told apart by their order.
    pub fn numbered(&self) -> Vec<(String, &Bill)> {
        let mut seen: Vec<String> = Vec::new();
        self.bills
            .iter()
            .map(|b| {
                let patient = self.patient_id(&b.patient);
                let key = digest(&[
                    &patient,
                    &b.date,
                    &b.provider.to_lowercase(),
                    &b.services.join(" "),
                ]);
                let nth = seen.iter().filter(|k| **k == key).count();
                seen.push(key.clone());
                let id = match nth {
                    0 => format!("bill-{key}"),
                    n => format!("bill-{key}-{}", n + 1),
                };
                (id, b)
            })
            .collect()
    }

    /// `billing-page/v1`.
    pub fn json(&self) -> Value {
        let bills: Vec<Value> = self
            .numbered()
            .into_iter()
            .map(|(id, b)| {
                let mut v = json!({
                    "id": id,
                    "patient": { "id": self.patient_id(&b.patient), "name": b.patient },
                    "provider": b.provider,
                    "date": b.date,
                    "service_count": b.service_count,
                    "services": b.services,
                    "amount_due": b.due.number(),
                    "state": OPEN,
                });
                if let Some(s) = &b.status {
                    v["status"] = s.clone().into();
                }
                if let Some(plan) = &b.plan {
                    v["payment_plan"] = plan.clone().into();
                }
                v
            })
            .collect();
        json!({
            "schema": SCHEMA,
            "state": OPEN,
            "organization": { "id": self.organization_id(), "name": self.organization },
            "printed": self.printed,
            "currency": pk_med_records::bill::CURRENCY,
            "billed": self.billed.number(),
            "insurance_adjustment": self.insurance_adjustment.number(),
            "insurance_paid": self.insurance_paid.number(),
            "previously_paid": self.previously_paid.number(),
            "amount_due": self.due.number(),
            "bills": bills,
            "payment_plans": self.plans.iter().map(Plan::json).collect::<Vec<_>>(),
        })
    }

    /// The page for a person.
    pub fn text(&self) -> String {
        let mut out = format!(
            "{}: {} due on {} open {} (page printed {})\n",
            self.organization,
            money(self.due),
            self.bills.len(),
            if self.bills.len() == 1 {
                "bill"
            } else {
                "bills"
            },
            self.printed
        );
        for (label, amount) in [
            ("Billed", self.billed),
            ("Insurance adjustment", self.insurance_adjustment),
            ("Insurance paid", self.insurance_paid),
            ("Previously paid", self.previously_paid),
            ("Amount due", self.due),
        ] {
            out.push_str(&format!("  {label:<22}{:>12}\n", money(amount)));
        }
        for b in &self.bills {
            out.push_str(&format!(
                "\n{}  {}  {}: {} due ({}{})\n",
                b.date,
                b.patient,
                b.provider,
                money(b.due),
                b.status.as_deref().unwrap_or(OPEN),
                if b.plan.is_some() {
                    ", open with a payment plan"
                } else {
                    ""
                }
            ));
            for s in &b.services {
                out.push_str(&format!("  {s}\n"));
            }
        }
        for plan in &self.plans {
            out.push_str(&plan.text());
        }
        out
    }

    /// The patient an export is of: the one asked for, or the only one.
    pub fn select(&self, patient: Option<&str>) -> Result<(String, &str), CliError> {
        let mut all = self.patients();
        match patient {
            Some(p) => all.into_iter().find(|(id, _)| id == p).ok_or_else(|| {
                CliError::NotFound("no patient on this page has that id".into())
                    .with_remedy("`athena billing show <FILE> --json` lists each bill's patient id")
            }),
            None if all.len() == 1 => Ok(all.remove(0)),
            None => Err(CliError::Usage(format!(
                "this page has bills for {} patients, and a stream is one patient's: pass --patient <ID>",
                all.len()
            ))
            .with_remedy("`athena billing show <FILE> --json` lists each bill's patient id")),
        }
    }

    /// The stream's header. `pulled_at` is when the file was read.
    pub fn header(&self, patient: &str, pulled_at: String) -> Header {
        let organization = self.organization_id();
        let mut h = stream::header(
            Organization {
                id: organization.clone(),
                name: self.organization.clone(),
                fhir_base: SITE.into(),
                vendor: Some(stream::VENDOR.into()),
                location: None,
                aliases: Vec::new(),
            },
            PatientContext {
                id: patient.into(),
                organization,
                label: None,
                relationship: None,
                kind: Some(kind::PATIENT.into()),
                member_role: None,
                fhir_user: None,
                name: None,
                session: None,
            },
            None,
            pulled_at,
        );
        h.method = Some(pk_med_records::dto::method::PORTAL.into());
        h
    }

    /// One patient's bills as FHIR (medical-common DESIGN.md §1.10). `file`
    /// is the saved page, when the owner asked for it, and `plan` the page of
    /// a plan made for these bills.
    pub fn export<W: Write>(
        &self,
        w: &mut Writer<W>,
        patient: &str,
        file: Option<&[u8]>,
        plan: Option<&PlanPage>,
    ) -> Result<(), CliError> {
        // Said before anything is written: the bill page does not show whether
        // there is a plan, so a store must not take one it holds as gone.
        let left_out = if plan.is_some() {
            Some((
                "DocumentReference",
                "the payment plan's saved page is left out: its address may open the statement \
                 with no sign-in",
                "holds_code",
            ))
        } else if self.plans.is_empty() {
            Some((
                "Contract",
                "the bill page does not say whether there is a payment plan; --plan exports one \
                 from its own page",
                "not_shown",
            ))
        } else {
            None
        };
        if let Some((resource_type, reason, code)) = left_out {
            w.skip(Skip {
                resource_type: Some(resource_type.into()),
                id: None,
                search: None,
                reason: reason.into(),
                code: code.into(),
            });
        }
        let mut write = |v: Value| w.resource(&RawResource::from_value(&v)?).map(|_| ());
        let at = format!("{}T00:00:00Z", self.printed);
        let meta = json!({
            "source": META_SOURCE,
            "lastUpdated": at,
            "tag": [{ "system": TAG_SYSTEM, "code": TAG_CODE, "display": TAG_DISPLAY }],
        });
        let organization = self.organization_id();
        let issuer = json!({
            "reference": format!("Organization/{organization}"),
            "display": self.organization,
        });
        let subject = json!({ "reference": format!("Patient/{patient}") });
        let account = format!("account-{patient}");
        let name = self.patients().into_iter().find(|(id, _)| id == patient);
        write(json!({
            "resourceType": "Organization",
            "id": organization,
            "meta": meta,
            "name": self.organization,
        }))?;
        write(json!({
            "resourceType": "Patient",
            "id": patient,
            "meta": meta,
            "name": [{ "text": name.map(|(_, n)| n) }],
            "managingOrganization": issuer,
        }))?;
        // Quick pay shows no account number, so the identifier is the
        // patient's derived one.
        write(json!({
            "resourceType": "Account",
            "id": account,
            "meta": meta,
            "identifier": [{ "system": "urn:athena:quickpay:account", "value": patient }],
            "status": "active",
            "subject": [subject],
            "owner": issuer,
        }))?;
        let mut related = vec![json!({ "reference": format!("Account/{account}") })];
        for (id, b) in self.numbered() {
            if self.patient_id(&b.patient) != patient {
                continue;
            }
            related.push(json!({ "reference": format!("Invoice/{id}") }));
            write(self.invoice(&id, b, &meta, &subject, &issuer, &account))?;
        }
        // In no balance and no payment total: what is owed is the Invoices'.
        let provider = format!("Organization/{organization}");
        let plans = self
            .plans
            .iter()
            .map(|p| p.mapped(patient, &account, &provider))
            .chain(plan.map(|p| p.mapped(patient, &account)));
        for p in plans {
            let mut contract = p.contract();
            contract["meta"] = meta.clone();
            write(contract)?;
        }
        let Some(file) = file else {
            w.skip(Skip {
                resource_type: Some("DocumentReference".into()),
                id: None,
                search: None,
                reason: "the saved page holds the statement's code, which opens the bills with no \
                         sign-in; --include-page exports it"
                    .into(),
                code: "holds_code".into(),
            });
            return Ok(());
        };
        let document = format!("page-{}", digest(&[patient, &self.printed]));
        let title = "Quick pay: Make a Payment";
        write(json!({
            "resourceType": "DocumentReference",
            "id": document,
            "meta": meta,
            "status": "current",
            "type": DocType::Bill.concept(),
            "category": [{ "text": "Billing statement" }],
            "subject": subject,
            "date": at,
            "author": [issuer],
            "description": title,
            "content": [{ "attachment": {
                "contentType": "application/pdf",
                "url": format!("Binary/{document}"),
                "size": file.len(),
                "title": title,
                "creation": self.printed,
            } }],
            "context": { "related": related },
        }))?;
        write(json!({
            "resourceType": "Binary",
            "id": document,
            "meta": meta,
            "contentType": "application/pdf",
            "data": base64::engine::general_purpose::STANDARD.encode(file),
        }))
    }

    fn invoice(
        &self,
        id: &str,
        b: &Bill,
        meta: &Value,
        subject: &Value,
        issuer: &Value,
        account: &str,
    ) -> Value {
        let contained: Vec<Value> = b
            .services
            .iter()
            .enumerate()
            .map(|(i, s)| {
                json!({
                    "resourceType": "ChargeItem",
                    "id": format!("charge-{}", i + 1),
                    "status": "billable",
                    "code": { "text": s },
                    "subject": subject,
                    "occurrenceDateTime": b.date,
                    "performer": [{ "actor": { "display": b.provider } }],
                })
            })
            .collect();
        let lines: Vec<Value> = (1..=contained.len())
            .map(|n| {
                json!({
                    "sequence": n,
                    "chargeItemReference": { "reference": format!("#charge-{n}") },
                })
            })
            .collect();
        // The summary is over every bill, so its parts are this bill's only
        // when it is the one bill: the page splits nothing else.
        let mut parts = Vec::new();
        if self.bills.len() == 1 {
            parts.push(Component::Billed.price_component(self.billed.number()));
            parts.push(Component::InsurancePayment.price_component(self.insurance_paid.number()));
            // The component is a positive amount taken off the charge.
            let adjustment = Cents(-self.insurance_adjustment.0);
            parts.push(Component::InsuranceAdjustment.price_component(adjustment.number()));
            parts.push(Component::PatientPayment.price_component(self.previously_paid.number()));
        }
        parts.push(Component::PatientResponsibility.price_component(b.due.number()));
        let mut v = Map::new();
        v.insert("resourceType".into(), "Invoice".into());
        v.insert("id".into(), id.into());
        v.insert("meta".into(), meta.clone());
        v.insert("contained".into(), contained.into());
        v.insert(
            "identifier".into(),
            json!([{ "system": "urn:athena:quickpay:bill", "value": id }]),
        );
        let status = if b.due.0 > 0 { "issued" } else { "balanced" };
        v.insert("status".into(), status.into());
        v.insert("subject".into(), subject.clone());
        v.insert(
            "participant".into(),
            json!([{ "role": { "text": "rendering provider" }, "actor": { "display": b.provider } }]),
        );
        v.insert("issuer".into(), issuer.clone());
        v.insert(
            "account".into(),
            json!({ "reference": format!("Account/{account}") }),
        );
        v.insert("lineItem".into(), lines.into());
        v.insert("totalPriceComponent".into(), parts.into());
        set_totals(&mut v, b.due.number());
        Value::Object(v)
    }
}

/// The saved page: its bytes, and what it says.
pub fn read(path: &Path) -> Result<(Vec<u8>, Document), CliError> {
    let shown = path.display();
    let file = std::fs::File::open(path).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => CliError::NotFound(format!("there is no file {shown}")),
        _ => CliError::Other(format!("{shown} cannot be read: {e}")),
    })?;
    let is_file = file.metadata().is_ok_and(|m| m.is_file());
    let mut bytes = Vec::new();
    if !is_file
        || file
            .take(MAX_FILE_BYTES + 1)
            .read_to_end(&mut bytes)
            .is_err()
        || bytes.len() as u64 > MAX_FILE_BYTES
        || pk_cli_documents::verify_pdf(&bytes).is_err()
    {
        return Err(CliError::Usage(format!(
            "{shown} is not a PDF of 32 MiB or less"
        )));
    }
    let page = Document::parse(&pdf_text(path, PDFTOTEXT_TIMEOUT)?)?;
    Ok((bytes, page))
}

/// What a file that may be the saved page turned out to be.
pub enum Saved {
    Page(Document),
    /// Another document.
    Other,
    /// `pdftotext` gave no text: not a whole PDF yet, or never one.
    NoText,
    /// Quick pay's page, which cannot be read. `again` when the owner can
    /// save it again and have it read.
    Refused {
        error: CliError,
        again: bool,
    },
}

pub fn recognize(path: &Path, limit: Duration) -> Saved {
    let small = std::fs::metadata(path).is_ok_and(|m| m.len() <= MAX_FILE_BYTES);
    if !small {
        return Saved::Other;
    }
    match pdf_text(path, limit.min(PDFTOTEXT_TIMEOUT)) {
        Ok(text) => judge(&text),
        Err(_) => Saved::NoText,
    }
}

fn judge(text: &str) -> Saved {
    if body(text).is_err() {
        // The page without Chrome's header and footer still has its labels.
        let labelled = ["Bill Summary", "You previously paid"]
            .iter()
            .all(|label| text.contains(label))
            && text.lines().any(|l| service_count(l.trim()).is_some());
        return if labelled {
            Saved::Refused {
                error: not_the_page(),
                again: true,
            }
        } else {
            Saved::Other
        };
    }
    match Document::parse(text) {
        Ok(page) => Saved::Page(page),
        Err(error) => {
            let said = error.to_string();
            let again = !(said.contains(SHOWS_A_PLAN) || said.contains(NOTHING_DUE));
            Saved::Refused { error, again }
        }
    }
}

fn pdftotext() -> Command {
    let named = std::env::var_os("ATHENA_PDFTOTEXT").filter(|v| !v.is_empty());
    let mut command = Command::new(named.unwrap_or_else(|| "pdftotext".into()));
    command.stdin(Stdio::null()).stderr(Stdio::null());
    command
}

fn no_pdftotext(e: std::io::Error) -> CliError {
    CliError::Other(format!("cannot run pdftotext, which reads the page: {e}")).with_remedy(
        "install poppler (`brew install poppler`), or point ATHENA_PDFTOTEXT at a pdftotext",
    )
}

/// Whether `pdftotext` is there, before the owner is asked for anything.
pub fn check_pdftotext() -> Result<(), CliError> {
    pdftotext()
        .arg("-v")
        .stdout(Stdio::null())
        .status()
        .map(|_| ())
        .map_err(no_pdftotext)
}

fn pdf_text(path: &Path, limit: Duration) -> Result<String, CliError> {
    // An absolute path, so a file named like an option is never read as one.
    let path = std::path::absolute(path)
        .map_err(|e| CliError::Other(format!("the file's path does not resolve: {e}")))?;
    let mut child = pdftotext()
        .args(["-layout", "-enc", "UTF-8", "-q"])
        .arg(path)
        .arg("-")
        .stdout(Stdio::piped())
        .spawn()
        .map_err(no_pdftotext)?;
    let mut stdout = child.stdout.take().expect("piped stdout");
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = (&mut stdout)
            .take(MAX_TEXT_BYTES as u64 + 1)
            .read_to_end(&mut buf);
        let _ = tx.send(buf);
    });
    let deadline = Instant::now() + limit;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    let buf = rx.recv_timeout(Duration::from_secs(2)).unwrap_or_default();
    if status.is_some_and(|s| s.success()) && buf.len() <= MAX_TEXT_BYTES {
        Ok(String::from_utf8_lossy(&buf).into_owned())
    } else {
        Err(CliError::Other(
            "pdftotext could not read this PDF's text".into(),
        ))
    }
}

#[cfg(test)]
#[path = "billing_tests.rs"]
mod tests;
