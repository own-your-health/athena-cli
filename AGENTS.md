# AGENTS.md — athena-cli

`athena` reads a household member's own records from medical practices on
athenahealth's athenaOne, through athenahealth's patient-access SMART on FHIR
API (its Certified APIs). It conforms to piekstra-cli/1 and the
`health-records/v1` and `documents/v1` profiles, on the `pk-cli-*` crates
from [cli-common](https://github.com/piekstra/cli-common).

## Layout

| File | Owns |
|---|---|
| `src/cli.rs` | the clap tree, the `Ctx`, every command's handler, exit codes, `info` |
| `src/registration.rs` | `athena registration`: medical-common's `pk_med_smart::Registration` (`registration/v2`), one per environment, with the Developer Portal's choices, form values and scope selection, which follow `docs/registration.md` (change the two together); `missing_client`; and the `clients` member of `info` and `auth status` (one entry per environment, the id by its last four characters) |
| `src/config.rs` | `config.json`: client ids per environment, redirect ports, practice profiles and their FHIR base |
| `src/env.rs` | athenahealth's Preview and Production hosts, and custom servers |
| `src/directory.rs` | athenahealth's FHIR base URL Bundle: download, the cut-down local copy, search |
| `src/smart.rs` | athenahealth's `VendorQuirks` (none beyond the defaults), the scopes, granted types, `self` or `proxy` |
| `src/oauth.rs` | token revocation for `auth logout` |
| `src/logout.rs` | `auth logout` for one patient: revoke and delete its sign-in and a v0.2.x item (a `KeyStore`, so a test gives it one in memory) |
| `src/login.rs` | one sign-in through `pk_med_smart` (discover, begin, exchange), the "Log in with athenahealth" start page on a loopback port of its own, and storing a sign-in that replaces another (`store_replacing`, which revokes the tokens the old one held alone: nothing, when both copies are one renewed grant) |
| `src/session.rs` | each profile's `SmartSession`s in athena's vault (entry `<storage name>/<org>/<patient>`), the login fingerprint, the 90-day horizon, and the session index (`sessions.v2.json`, one entry per profile, org and patient, written under `.sessions.lock`; v0.3.x's `sessions.json` is imported, never written) |
| `src/fhir.rs` | the read client: `pk_med_fhir::FhirClient` with athenahealth's `RetryPolicy`, the `Live` bearer source renewing through `pk_med_smart::Renewer`, and the circuit breaker |
| `src/export.rs` | the export plan: searches, referenced reads, `Binary` after its parent, skips |
| `src/stream.rs` | `pk-med-records`' `records-stream/v1` writer and DTOs, re-exported, and athena's header |
| `src/practice.rs` | which practice a record is at: the export header's organization `name` and `location` for an athenahealth-wide sign-in, from a practice profile with the patient id's practice id, else the cached directory (`docs/api.md`, "Which practice a record is at") |
| `src/documents.rs` | `documents/v1` over DocumentReference and DiagnosticReport, `Binary` fetch and file-type check |
| `src/billing.rs` | `athena billing`: quick pay's page as the owner saved it, read through `pdftotext` or refused; `billing-page/v1`; the Account and Invoices of medical-common DESIGN §1.10. The statement's code in the page's address is a credential: no field, id, error or log has it |
| `src/billing_open.rs` | `athena billing open`: quick pay in the owner's default browser, by a local redirect file so the code is in no argument, then the wait for the PDF they save. Opening a local file in the browser and deleting it on Ctrl-C are candidates for cli-common; `ctrlc` takes one handler a process, so no command may combine this with a `pk-cli-browser` window |
| `src/payment_plan.rs` | a payment plan from quick pay's own data, and its `Contract`. A scheduled payment is never a payment made. No command reaches it yet: athena reads nothing from the browser |
| `src/plan_page.rs` | a payment plan's own page as the owner saved it, confirmed or being set up, read or refused; `billing-plan-page/v1`; the `Contract` `billing export --plan` writes (medical-common DESIGN §1.10). What the page does not say, such as the last payment's amount, is left out |
| `src/http.rs` | the request trait (revocation, the directory), origins |
| `tests/support/mock.rs` | a mock athenahealth practice on 127.0.0.1 (also `make mock`) |
| `docs/api.md` | athenahealth's behaviour and traps, quoted; read before changing sign-in or export |

medical-common is pinned at v0.6.22, on the same cli-common tag (v0.57.0).
From `pk-med-smart`: discovery, the scope set, the launch (`begin`, with the
OpenID nonce) and the code exchange, `SmartSession`, `ProfileSessions` (a
profile's sessions in the vault) and `migrate_sessions`, `SignInWindow`
(feature `browser`: the profile's own Chrome profile), and `Renewer`, which
renews under the refresh lock, holds each renewal to the run's own sign-in and
stamps a refused grant as `refused_at`. It also tells a lost session from one the
keychain did not give (`Held`), and ends a run whose sign-in was removed.
From cli-common: `pk_cli_config::profile` (`--profile`, `Profiles`,
`profile-list/v1`, and the `profiles` commands over `cli::Host`),
`pk_cli_auth::vault` and
`pk_cli_browser::forget_named_profile`. From `pk-med-fhir`: `FhirClient` (retries, the bearer
source, whose first error ends the run: ask `Client::skippable` before an error
becomes a skip, same-origin paging and `Binary`, statuses to errors), `RawResource`
and `outcome::status_error`. From `pk-med-records`: the stream writer, its
header, skip and trailer, the `Organization` and `PatientContext` DTOs,
`records-export/v1` and the export file (`ExportFile`, committed after the
trailer). Tests read athena's stream back with `pk-med-records`'
`RecordsReader`, as medrec does.

athena's own code is what is athenahealth's: the retry policy's values, the
circuit breaker (counted from `FhirClient`'s results in `fhir::Client`), the
start page with athenahealth's button (cli-common's redirect listener answers
only `/callback`), revocation (`pk_cli_auth::oauth` has none), and the
90-day refresh horizon.

## Medical data

Medical records are the most sensitive data a household has.

- The repository carries no personal data: invented fixtures only
  (`tests/fixtures/README.md`), checked by `tests/no_personal_data.rs`. A
  practice's name, place and ids are household information too: they live in
  the owner's local config, never here, in an issue or in a pull request.
- Develop and dogfood against the mock or athenahealth's Preview sandbox
  (synthetic patients). A check against real data reports counts, statuses
  and exit codes only, or is left to the owner in their own terminal. An
  agent never reads, prints or summarizes a real record, document or patient
  name.
- `records export -o <DIR>` writes `<DIR>/records.ndjson` and refuses any server but
  athenahealth's sandbox and 127.0.0.1 (`cli::synthetic`); real records go to
  medrec through `--ndjson`.
- No MCP surface: athena is not registered in cli-mcp and ships no `mcp`
  command, because a tool call would hand records to the model making it
  (the effort's plan, §8, until the owner decides otherwise).
- athena reads records through the API only. athenahealth's developer terms
  forbid screen scraping athenaOne, so there is no portal automation. Bills come
  from a quick pay page the owner opens and saves in their own browser. athena
  controls no browser there (the site refuses one it does), never presses
  Continue, which a reCAPTCHA check guards, and never pays.

## Credentials

- A login profile (`--profile`) is one person's
  athenahealth login. Every command that uses a sign-in resolves it with
  `pk_med_records::require_profile` before the Keychain or the network: no
  variable, no default, and a missing or unknown one is exit 2. `orgs`, `profiles`,
  `config`, `info`, `auth reset` and the rest refuse the flag (exit 2);
  `profiles remove|migrate` name theirs as `NAME`. A new command goes into the
  table in `tests/profile_required.rs`. Profile names are the household's own and
  stay in local config; athena keeps no settings in them (the sign-ins are in
  the index).
- Everything kept for a profile is keyed by its storage name
  (`StoredProfile::storage`), never its name: pass `&StoredProfile` on, and use
  `name()` in messages only. A rename is one config write.
- Every write of a sign-in holds the refresh lock and checks that the profile
  is still there (`ProfileSessions::save`). Every removal goes through
  `RefreshLock::forget`, `auth reset` too, so a renewal that is finishing
  cannot put a sign-in back.
- `profiles migrate` writes in the order that lets it stop anywhere and be run
  again (`cli::migrate_with`); `cli::half_moved` finds one that stopped.
- The config is written through `ConfigStore::update` only.
- One vault entry per (profile, practice profile, patient), named
  `<storage name>/<org>/<patient>`: a `pk_med_smart::SmartSession` (the tokens,
  the granted scope, the endpoints they belong to, `refused_at`, and
  athenahealth's revocation endpoint in `extra`), encrypted in
  `~/.config/athena/vault/` under one Keychain item, the vault's key
  (service `piekstra.athena`, account `vault-key`). A new build asks once.
  Never printed, logged, or put in argv.
- Up to v0.3.x a sign-in was its own Keychain item at `smart/<org>/<patient>`
  and its index entry has no `profile`. Nothing reads those but `profiles
  migrate`, which moves the named ones into a profile (one Keychain prompt
  per item, once, with the owner present).
- Each index entry records a fingerprint of the login that made it (`login`:
  12 hex digits of SHA-256 over the ID token's `iss` and `sub`). A sign-in
  whose login differs from its profile's others is stored with a warning.
- The client id is configuration (`config set client-id`), never code: each
  user registers their own app (`docs/registration.md`, `athena registration`).
  `info` and `auth status` show an id by its last four characters only.
- Renewals run under `pk_cli_auth::refresh_lock::RefreshLock`, so two
  processes never present one refresh token at once.
- Tests and `make verify` never read the real Keychain or vault: the
  in-process tests use `pk_med_smart::MemoryStore` or a vault keyed by
  `pk_cli_auth::vault::MemoryKeys`, and the surface tests and `smoke` set
  `ATHENA_KEYCHAIN_SERVICE` to an empty service, which also moves the vault
  beside the config in their temp home, and `HOME` to that home, which moves
  the browser profiles there too.
- If an `athena` call hangs, it waits on a Keychain approval. Stop calling it
  and tell the owner; a retry only raises another dialog.

## Conventions

- `--json` on every command, one schema-tagged document on stdout. `records
  export --ndjson` writes the stream instead: a failure before the header
  writes nothing to stdout, and one after it ends the stream with an
  incomplete trailer and the exit code.
- Arguments are checked before the Keychain or the network.
- Read-only: `api` takes GET and nothing else.
- A token goes only to the FHIR server's own origin: absolute paths, next
  links and attachment URLs on another origin are refused or skipped.
- Every binary-producing `make` target signs with the stable
  `pk-cli-codesign` identity.

## Tests

`make verify` (fmt, clippy, tests, smoke), offline:

- `tests/mock_flow.rs`: sign-in as a caregiver, export, renewal, revoked and
  cancelled sign-ins, outages, documents, against the mock in-process.
- `tests/profile_required.rs`: every command's login, from medical-common's
  shared command table.
- `tests/fixtures/written-by-v0.6.2.json`: a config, index, vault and keychain
  item v0.6.2's own code wrote. `src/cli.rs` and `tests/mock_flow.rs` check
  that they work with no new sign-in.
- `tests/cli_surface.rs`: the binary's help, exit codes, JSON errors, `info`,
  completions, config, profiles and `--profile`, and the checks before the
  Keychain.
- `tests/billing_commands.rs`: `billing open`, `show` and `export`, with
  stand-ins for `pdftotext` and the browser and a temp downloads folder; the
  statement's code is in no output and no argument. A test of `billing open`
  always sets `ATHENA_OPENER`, so nothing opens on screen.
- `tests/no_personal_data.rs`: every tracked file, and the fixtures' identities.

`make mock` runs the mock as a server for dogfooding; `examples/mock_server.rs`
prints how to point a practice profile at it and switch its error modes.

## Definition of done

`make verify` and CI green, the installed binary dogfooded against the mock
and athenahealth's sandbox (orgs, login, patients, export into a synthetic
medrec folder, documents, `api`, the error paths), `docs/api.md` matching what
athenahealth does, and no personal data anywhere in the diff.
