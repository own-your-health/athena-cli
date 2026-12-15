# athena

Pull your own health records, and your children's through caregiver access,
from medical practices that run athenahealth's athenaOne, through
athenahealth's patient-access SMART on FHIR API.

Unofficial; not affiliated with or endorsed by athenahealth, Inc.
athenahealth and athenaOne are athenahealth's trademarks.

## Who it is for

Anyone with a patient portal login at a practice on athenaOne: a patient
reading their own record, or a parent or caregiver whose login opens a
child's or another person's record. You need a Mac or Linux computer, Chrome
for the sign-in, and a free app registered with athenahealth under your own
Developer Portal account (about 15 minutes, once). `athena` ships no client
id of its own: each user registers their own app.

`athena` only reads. Records go where you send them, normally into
[`medrec`](https://github.com/own-your-health/medrec-cli); nothing is sent
anywhere else.

## Install

```sh
curl -sSL https://github.com/own-your-health/athena-cli/releases/latest/download/athena-aarch64-apple-darwin.tar.gz | tar xz
mv athena ~/.local/bin/        # or anywhere on PATH
athena self-update             # later releases
```

Release assets: `athena-<target>.tar.gz` and `.sha256` for
`aarch64-apple-darwin`, `x86_64-apple-darwin` and
`x86_64-unknown-linux-gnu`. From source: `make install`.

## Quick start

1. **Register an app with athenahealth**, once. `athena registration` prints
   every value to enter in athenahealth's Developer Portal;
   [docs/registration.md](docs/registration.md) walks through it, sign-up
   included. Then store the client id the portal shows:

   ```sh
   athena registration                                   # production; --env preview for the sandbox
   athena config set client-id <CLIENT_ID> --env production
   athena info | jq '.clients[0]'                        # production: configured: true
   ```

   A new client id can take up to about 18 hours to work: until then a
   sign-in ends with exit 5, "InvalidClient".

2. **Name your practice.** athenahealth's directory of practices is about
   135 MB, downloaded once:

   ```sh
   athena orgs refresh
   athena orgs search "<practice name>" "<city>"
   athena config set practice clinic --env production --practice-id <P> --brand-id <B> --csg-id <C>
   ```

3. **Add a profile for each person who signs in**, named for the person,
   never with a name from a record:

   ```sh
   athena profiles add adult1
   ```

4. **Sign in**, once per record (a caregiver signs in again for each child):

   ```sh
   athena --profile adult1 auth login --org clinic --label kid1
   ```

5. **Export**, into medrec, or as a stream to a file:

   ```sh
   medrec --profile <FOLDER> import --from athena --from-profile adult1 --patient kid1   # runs the export
   athena --profile adult1 records export --patient kid1 --ndjson > records.ndjson       # records-stream/v1
   ```

Other reads:

```sh
athena --profile adult1 patients list
athena --profile adult1 documents list --patient kid1
athena --profile adult1 documents download DocumentReference/<id> -o note.pdf --patient kid1
athena --profile adult1 api GET Patient/<id> --patient kid1
```

Nothing stands in for `--profile`: from v0.7.0 `ATHENA_PROFILE` is not read.

### What needs you

| Step | What you do |
|---|---|
| Developer Portal sign-up (step 1) | Accept athenahealth's emailed invitation, set a password and a phone for sign-in codes, and agree to the terms |
| Sign-in (step 4) | In the Chrome window athena opens: your portal login and password, any code athenahealth sends, the record to open (a caregiver picks one), then **Allow Access** |
| The first command after installing or upgrading `athena` | One macOS Keychain dialog for athena's vault key: choose **Always Allow** |

Nothing else asks for you. A command that seems to hang is waiting on a
Keychain dialog.

### How long a sign-in lasts

An access token lasts an hour and renews itself. A sign-in lasts 90 days
from the last command that used it, so an export at least every 90 days
keeps it. `athena --profile <NAME> auth status` shows each sign-in's end
(`signin_expires_at`); after it, sign in again (step 4).

## Commands

| Command | What it does |
|---|---|
| `orgs refresh\|list\|search` | Practice profiles (`org-list/v1`), and athenahealth's directory of practices, downloaded on `refresh` (about 135 MB) and kept as names, places and ids. A search match's `id` is the directory's `<practice>-<brand>-<csg>` key; `--org` takes a profile's slug |
| `registration [--env preview\|production]` | What to enter in athenahealth's Developer Portal to register an app for athena (medical-common's `registration/v2`), with this configuration's redirect ports; `--env preview` for the sandbox's app |
| `config set\|unset practice <slug>` | A practice profile: environment, practice, brand and chart sharing group ids, or a FHIR base in full |
| `profiles list\|add\|rename\|remove` | Login profiles, one per person who signs in (`profile-list/v1`, `profile-change/v1`). A renamed profile stays signed in. `remove` removes the profile's browser profile, then revokes and deletes its sign-ins, then the profile; it asks first, or takes `--force`, and with the profile's Chrome open it refuses and removes nothing |
| `profiles leftovers [--remove <STORAGE_NAME>]` | Sign-ins and browser profiles that no profile in this config has (`profile-leftovers/v1`). `--remove` asks first, or takes `--force`, and revokes the sign-ins it can read before deleting them. Another `--config` of yours may still use a listed one, and would be signed out too |
| `profiles migrate <NAME> --org <ORG> --patient <ID\|LABEL>...` | Move sign-ins stored before v0.4.0 into a profile (`profile-migrate/v1`); `profiles list` shows them |
| `auth login --org <ORG> [--label <WHO>]` | Standalone patient launch in the profile's own Chrome window (PKCE, loopback); one sign-in per patient record. It refuses a grant with no read scope and names the types a partial grant leaves out (`types_not_granted`). A second sign-in for the same patient replaces the first and revokes the tokens the first held alone (nothing, when both are one renewed grant) |
| `auth status` / `auth logout` | Each sign-in's state (`auth-status/v1`), with whether each environment's client id is configured (`clients`, the id by its last four characters). Each sign-in shows its own client id the same way (`client_id_ends_with`), left out for an id under 12 characters; remove one or all |
| `auth key [--no-dialog] [--wait <SECONDS>]` | Ask the keychain for the vault's key and say what it did (`auth-key/v1`). Run it first after an install, at the screen |
| `auth reset` | Remove every sign-in in the vault, and its key (`auth-reset/v1`), for a key that is lost or damaged. Every `--config` shares the vault, so this covers the profiles of all of them. It revokes nothing. It asks first, saying how many entries no profile in this config has when the vault can be listed without a dialog, or takes `--force`. It counts what went as `entries_removed` (the family's `auth-reset/v1`), and as `sign_ins_removed` too, deprecated: it goes at the next minor version. Its `remedy` names the sign-in of each profile and practice of this config the index listed |
| `auth relabel --org <ORG> --from <LABEL> --to <LABEL>` | Rename a sign-in's label (`auth-relabel/v1`), in the local index only: no keychain, no network |
| `patients list [--org <ORG>]` | The patients signed in, each with `self` or `proxy` (`patient-list/v1`) |
| `records export --patient <ID> [--since D] --ndjson` | Every resource the practice serves to the patient, files included, as `records-stream/v1`. For an athenahealth-wide sign-in, the header names the record's practice: a practice profile with its practice id, else the directory when it lists one name ([docs/api.md](docs/api.md#which-practice-a-record-is-at)) |
| `documents list\|download` | Visit notes, reports and results' forms (`documents/v1`) |
| `billing open [--downloads <DIR>] [--timeout <SECONDS>]` | Opens athenahealth's quick pay page in your browser with your statement's code filled in, waits for you to save it as a PDF, and shows the bill. The code comes from a prompt or stdin; see [Bills](#bills) |
| `billing show <FILE>` | The bills on a quick pay page you saved as a PDF (`billing-page/v1`): the amount due, what was billed, adjusted and paid, and each open bill; or a payment plan's own page (`billing-plan-page/v1`). No sign-in and no network; see [Bills](#bills) |
| `billing export <FILE> --ndjson [--patient <ID>] [--include-page] [--plan <FILE>]` | Those bills as `records-stream/v1`, one patient's at a time, and with `--plan` the confirmed payment plan for them. The page itself is left out unless `--include-page` is given |
| `api GET <path>` | One FHIR read as the signed-in patient |
| `config path\|show\|set\|unset` | Client ids, redirect ports, the scope version (`v2`, or `v1` for an app registered with SMART V1 scopes only), practice profiles |
| `info`, `completions`, `self-update` | Family standard. `info` adds `clients`: whether each environment's client id is configured, the id by its last four characters (`client_id_ends_with`, left out for an id under 12 characters) |

Every command takes `--json`. Every command that uses a sign-in (`auth`,
`patients`, `records`, `documents`, `api`) takes `--profile <NAME>`; there is
no default, and a missing or unknown profile is exit 2, listing the ones
configured. The other commands, `auth reset` and `billing` among them, refuse it.

| Exit code | When |
| --- | --- |
| 0 | ok |
| 1 | other errors. From the keychain, for every command but `auth key`: the vault's key is lost (`athena auth reset`; `reason` is `vault_key_unusable`), or it was not given at a terminal: its dialog was denied there, or the keychain is locked; nothing is lost, so run the command again and allow it. While the dialog is open the command waits |
| 2 | usage |
| 3 | no sign-in is stored, athenahealth refused it, or it was signed in as another login while the command ran (`account_mismatch`). Also the vault's key not given with nobody to answer: a read without a terminal that waited 60 seconds for its dialog (`ATHENA_KEYCHAIN_WAIT` sets another wait in seconds, `0` for none; do not run it again at once, since each run raises another dialog: answer it, or run `athena auth key` at the screen), `profiles leftovers` with `--no-dialog` or `--wait`, and `auth key` whenever it did not get the key (a denied dialog, `--no-dialog` when one is needed, `--wait` ran out) |
| 4 | not found |
| 5 | the practice or the network failed, partway through an export too; the keychain is out of reach (`keychain_unreachable`: the process outlived its login session, or runs with another HOME); or another athena held the lock on the stored sign-ins for too long |
| 6 | confirmation needed |

A key that was not given has `error.reason` `key_not_read`, whatever the exit
code: exit 1 at a terminal, exit 3 without one past its wait, and exit 3 from
`auth key` always (cli-common's `auth key` contract, DESIGN.md §1.4). A script
that must tell "allow the keychain's dialog" from "sign in again" reads
`error.reason`.

`records export --ndjson` that fails before its stream begins, from a usage
error or a missing `--profile` to a failed sign-in, prints the error line, then
its `--json` error document (`{"error": {code, message, reason?, remedy?}}`) as
the last line of stderr, so medrec reads why; stdout stays empty. With `--json`
too: stdout is the stream's alone.

A command that a keychain read stopped has deleted no sign-in. With
`--json` an error prints `{"error": {"code", "message"}}`, and `reason`
and `remedy` when it has them (`no_client` for a missing client id).

`clients` is medical-common's member of cli-common's `cli-info/v1` and
`auth-status/v1`, added to them, so those schema ids stay. v0.5.0 carried
a single `client` object for production instead; from v0.6.0 read
`.clients[] | select(.registration == "production")`.

`records export -o <DIR>` writes `<DIR>/records.ndjson` instead and prints
`records-export/v1`, for athenahealth's sandbox and local test servers only.
The file is owner-only and written beside `records.ndjson` until the
trailer is out. A complete pull replaces `records.ndjson`. A pull cut short
goes to `records.incomplete.ndjson` (`complete: false`), keeps the last
complete export, and exits with its error's code. v0.1.0 wrote a new
`<profile>_<patient>_<time>.ndjson` on each run, and v0.2.0 replaced
`records.ndjson` even when a run failed.

## Bills

athenahealth's patient-access API has no bills. A practice's are on
athenahealth's quick pay page, which the code on your statement opens. You save
the page and `athena` reads the file. It needs Chrome as your default browser, and
poppler, whose `pdftotext` reads the PDF (`brew install poppler`).

```sh
athena billing open                  # asks for the statement's code
```

1. Quick pay opens in your browser with the code filled in. Press **Continue**.
2. When the bill has loaded, print the page, choose **Save as PDF**, and turn on
   **Headers and footers** under More settings: the practice's name and the day
   come from there.
3. Save it to Downloads under a new name. `athena` sees the file and shows the
   bill. It clicks nothing and reads nothing in the browser.

Chrome must be in US English: in other languages the date it prints can be read
two ways, and `athena` refuses it.

macOS may ask once whether your terminal may read the Downloads folder. With
another default browser, open quick pay in Chrome yourself and save the page. A
page you saved earlier reads the same way:

```sh
athena billing show page.pdf
athena billing show page.pdf --json
athena billing export page.pdf --ndjson > bills.ndjson
```

The PDF has your statement's code in its footer, and the code opens the bill with
no sign-in, so keep the file private. `athena` never prints the code, and leaves
the page out of the export unless you pass `--include-page`.

A page `athena` cannot read in full is an error (exit 1), never a guess: a
missing label, amounts that do not add up, nothing due, or a bill page that shows a
payment plan, whose printed form is not known yet.

A payment plan has its own page, the one that says it is confirmed. Save it the
same way:

```sh
athena billing show plan.pdf
athena billing export page.pdf --plan plan.pdf --ndjson > bills.ndjson
```

The plan is exported beside the bills, which stay open: a payment to come is not a
payment made. Details: [docs/api.md](docs/api.md#quick-pays-page).

## Profiles

A profile is one person's athenahealth login: `adult1`, `adult2`. Its
sign-ins, its labels and its browser window are its own, so one person's
commands never run as another's. Name them for the person, never with a
name from a record; they stay in the local config.

Each profile signs in in its own Chrome profile, so one login's cookies never
sign in another, and Chrome remembers each login's device separately. Chrome
must be installed. With `--no-browser`, or when the window cannot open,
`athena` prints the address instead: open it in a private window, since a
browser where another login is signed in to athenahealth signs in as that
login. A sign-in from another login than the profile's other sign-ins is
stored with a warning (`login_matches_profile: false`).

What athena keeps for a profile is kept under its storage name: the name of a
profile that v0.6.2 or earlier added, and the name with a random ending for
one added since (`storage_name` in the config). So `profiles rename` moves
nothing, and a profile removed and added again starts signed out.

## How sign-in works

1. `athena` reads athenahealth's sign-in endpoints and opens a page on
   `127.0.0.1` with a "Log in with athenahealth" button, in the profile's
   Chrome window.
2. You sign in with your patient portal account. A caregiver picks one
   record there; each record is one sign-in (`--label` names it).
3. athenahealth redirects to `http://127.0.0.1:47816/callback` (or `:47817`),
   where `athena` listens, and `athena` exchanges the code with PKCE.
4. Access tokens last an hour and renew themselves; a sign-in lasts 90 days
   from its last use. `auth status` shows when each one ends, and when
   athenahealth last refused one (`refused_at`).

Tokens are kept in athena's vault: each sign-in in its own encrypted,
owner-only file under `~/.config/athena/vault/`, named
`<storage name>/<practice profile>/<patient>` inside, under one macOS Keychain
item, the vault's key (`piekstra.athena`, account `vault-key`). A new or
upgraded `athena` therefore asks the Keychain once, however many sign-ins
there are. Nothing secret is written anywhere else.

If that key is lost, no sign-in can be read. `profiles remove` then changes
nothing, because it needs the key to find the profile's entries. Run `athena
auth reset`, then sign in again in each profile, those of your other
`--config` files too: they share the vault. The lost tokens cannot be
revoked; each lapses 90 days after its last use.

Up to v0.3.x each sign-in was its own Keychain item (account
`smart/<practice profile>/<patient>`) in no profile. v0.4.0 does not read
them until `athena profiles migrate <NAME> --org <ORG> --patient <ID|LABEL>`
moves them, one person's at a time. If the move is stopped, run the same
command again: it finishes, and until then the sign-in can go to no other
profile. Each item costs one Keychain prompt,
once, and is deleted once its copy in the vault reads back. Delete test
sign-ins rather than moving them. The index of sign-ins moved to
`sessions.v2.json`; v0.4.0 imports v0.3.x's `sessions.json` and never
writes it. Going back to v0.3.x is not supported: it finds none of the
sign-ins v0.4.0 holds. v0.3.0 renamed the account from
`<practice profile>/<patient>`, so a sign-in made with v0.2.x is not found;
`auth logout` removes such an item too, and when it cannot be read (its
Keychain prompt was denied) the patient stays listed so `auth logout` can be
run again, or `security delete-generic-password -s piekstra.athena -a
<practice profile>/<patient>` removes it by hand.

### Upgrading to v0.9.0

Upgrading needs nothing for sign-ins. Scripts change where they relied on one
of these:

- `auth-reset/v1` counts what went as `entries_removed`, with
  `ended_at_provider: false` and a `remedy` naming who signs in again.
  `sign_ins_removed`, the same count, is still there and deprecated: it goes at
  the next minor version.
- A command that nobody watches no longer waits for ever for the keychain:
  without a terminal it ends after 60 seconds with exit 3 (`key_not_read`).
  `ATHENA_KEYCHAIN_WAIT` sets another wait in seconds, `0` for none.
- A missing, unknown or malformed `--profile` has a reason in the JSON error:
  `profile_required`, `profile_unknown`, `profile_invalid`. Exit 2, as before.
- `records export --ndjson` that fails before its stream begins ends stderr with
  its error document, with `--json` too. A usage error or a missing `--profile`
  of `records export --ndjson --json` printed its document on stdout; stdout now
  stays empty.

Going back: the first `profiles add`, `rename` or `migrate` of this release keeps
the config as it was, in `config.json.before-storage-names`. To return to
v0.8.0, install it and put that file in the place of `config.json`. Profiles
added since are not in it.

### Upgrading to v0.8.0

Upgrading needs nothing, and going back to v0.7.1 works. Scripts change where they
relied on one of these:

- `auth status` was exit 0, with every sign-in unusable, when the keychain did not
  give the vault's key or the key is lost. It is now that error (exit 1 or 5).
- `records export` ends incomplete and `documents download --all` stops, both with
  exit 5, when a token cannot be renewed partway for another reason than a refusal
  (a server error, no connection). They skipped what was left and were exit 0.
- `error.reason` was `credential_unreadable` for anything the keychain did not
  give. It is now `key_not_read`, `keychain_unreachable` or `vault_key_unusable`,
  and `credential_unreadable` only for a sign-in that does not read. A read that
  the keychain refused is exit 1 (it was 3).
- `profiles remove` is exit 5, with nothing removed, when the keychain is out of
  reach.
- A command that still runs with a sign-in that was removed (`auth logout`, `profiles
  remove`, `auth reset`) stops at its next request, exit 3. It went on until its
  token lapsed.
- `athena --version` adds the commit and the build time after the number. `athena -V`
  prints the number alone.

### Upgrading to v0.7.0, and going back

Upgrading needs nothing: the profiles you have keep their names, sign-ins,
labels and browser profiles. Scripts change first:

- `ATHENA_PROFILE` is not read. Pass `--profile <NAME>`, which v0.6.2 takes too.
- `profiles add` and `profiles remove` print `profile-change/v1`, not
  `profile-add/v1` and `profile-remove/v1`. Adding a profile that exists is
  exit 2 (it was 0). Removing one that does not is exit 2 with `--force` or at
  a terminal (it was 4), and exit 6 from a script without `--force`. A setup
  step that may run twice checks `profiles list --json` first, and adds only
  a name that is not in it.

v0.6.2 reads everything v0.7.0 writes until a profile is added or renamed,
`profiles migrate` into a new one included. Then it refuses the config (exit
1, "written by a newer version") and changes nothing. To go back, first use
v0.7.0 to remove each profile added since and rename each renamed one back.

## What a patient token sees

What the practice has published to its patient portal: athenahealth filters
out unpublished notes and results for patient sign-ins. There is no imaging
study download; imaging reports come as documents. Details, with
athenahealth's wording: [docs/api.md](docs/api.md).

## Docs

- [docs/registration.md](docs/registration.md): registering your app with athenahealth, step by step
- [docs/api.md](docs/api.md): athenahealth's behaviour and traps, with its wording
- [AGENTS.md](AGENTS.md): working on the code

## License

Copyright (C) 2026 piekstra. Licensed under the GNU Affero General Public
License, version 3 only (AGPL-3.0-only); see [LICENSE](LICENSE). Releases up
to and including v0.6.1 were published under MIT OR Apache-2.0.
