# Fixtures

Every person, practice, record and identifier here is invented. None is a
capture of a real patient's data, and none may become one: real records never
enter this repository, its issues or its pull requests.

| Path | What it is | Read by |
|---|---|---|
| `directory/bundle.json` | The structure of athenahealth's FHIR base URL Bundle (`https://service-base-urls.api.fhir.athena.io/athena-fhir-service-base-urls.json`, 2026-11-12): a `collection` Bundle of `Organization`s carrying `ah-practice` and `ah-brand` extensions, `address` and an NPI `identifier`, each pointing at a global and a brand `Endpoint`. Three invented practices (900001 to 900003) in `Springfield, ZZ 00000`, NPIs `000000000<n>`. | `src/directory.rs` tests |
| `written-by-v0.6.2.json` | What athena v0.6.2 keeps, written by its own code over dummy values: a config with profiles `adult1` (two sign-ins that `profiles migrate` moved) and `adult2` (one), one sign-in in no profile, the session index, the vault's entries (base64), and the keychain's two items: the vault's key (`abab…`, a dummy) and the v0.3.x sign-in (base64). Patient ids `a-900001.E-1001` to `-1003`. | `src/cli.rs`, `tests/mock_flow.rs`, `tests/cli_surface.rs` |
| `billing/one-bill.txt`, `three-bills.txt` | `pdftotext -layout` of quick pay's "Make a Payment" page: its labels and layout, with an invented practice, patients (`Testpatient`), clinicians, services, dates and amounts. The address in the footer has the dummy code `EXAMPLECODE`. | `src/billing_tests.rs`, `tests/billing_commands.rs` |
| `billing/page.pdf` | Two lines that pass for a PDF. Its text is never read: the tests give it through `ATHENA_PDFTOTEXT`. | `tests/billing_commands.rs` |
| `billing/plan-confirmed.txt`, `plan-setup.txt` | `pdftotext -layout` of quick pay's two payment plan pages: their labels and layout, with an invented practice, balance, payments, dates, card and address. | `src/plan_page_tests.rs`, `src/billing_tests.rs`, `tests/billing_commands.rs` |
| `billing/payment-plan.json` | One entry of quick pay's `getBillSummary.paymentPlans`, by the field names its app asks for. Every value is invented, and no real answer has been seen. | `src/payment_plan_tests.rs`, `src/billing_tests.rs` |
| `mock/patient.json` | The mock practice's one patient, `a-900001.E-1001`, `Testpatient, Sample`, born 2025-01-01. | `tests/support/mock.rs` |
| `mock/search-*.json` | One searchset per exported type, in athenahealth's shapes: `Observation` pages through a `cursor` next link and carries a weight written `3.50` (the stream must keep the server's text); `DiagnosticReport` has a PNG `presentedForm` and a `media` link; `DocumentReference` has a PDF, an HTML body labelled as PDF, and an attachment on another host. `search-Condition-malformed.json` (mode `malformed`) has an entry with no `resourceType` before a good one. `search-Encounter-long-ids.json` (mode `long-ids`) refers to the Practitioner in `practitioner-long-id.json` by a 100-character id and to a Location by a 300-character one; `search-DocumentReference-long-ids.json` names a Binary by a 300-character id. All are letters, `-` and `.`. | `tests/support/mock.rs` |
| `mock/binary-*.json` | `Binary` resources with base64 `data`: two PDFs (one is HTML claiming to be a PDF) and two PNGs, each under 100 bytes of invented content. | `tests/support/mock.rs` |
| `mock/practitioner.json`, `organization.json`, `location.json`, `media.json` | The resources the exported ones refer to. | `tests/support/mock.rs` |
| `mock/outcome-*.json` | `OperationOutcome`s for a refused scope, an unsupported search, an expired token, athenahealth's 403 for a MedicationRequest search without `intent` (`outcome-required-params.json`) and its 401 for the RelatedPerson search in `pdp-401` mode (`outcome-pdp.json`), and the `suppressed` warning a search's answer carries beside its results in `withheld` mode (Epic's shape; `{{TYPE}}` is the searched type). | `tests/support/mock.rs` |

`{{BASE}}` in a fixture is replaced with the mock's FHIR base when served.

## Rules

- Patients' family names start with `Test`; the mock's only patient id is
  `a-900001.E-1001`; birth dates are `2025-01-01`; no telephone, email,
  address or photo on a person.
- Practice ids are 900001 to 900003, or athenahealth's own published sandbox
  ids (80000, 195900) where athenahealth publishes them. Hosts are
  athenahealth's public API hosts (in the directory's `Endpoint`s), the
  mock's `{{BASE}}` on 127.0.0.1, or the reserved `.example` domain.
- `tests/no_personal_data.rs` checks these rules positively over the mock
  fixtures and scans every tracked file for personal-data shapes and
  practice ids outside that list.
