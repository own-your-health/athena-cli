# Changelog

Releases before v0.7.1 are described on the repository's releases page.

## v0.11.0

On medical-common v0.6.22 (from v0.6.21).

- New: **`athena billing show <FILE>`** also reads the page that confirms a quick
  pay payment plan and the page that sets one up (`billing-plan-page/v1`): the
  balance, the monthly payment and how many, the first and last dates, when it is
  charged, and the card's last four digits. `billing open` accepts them too.
- New: **`athena billing export <FILE> --plan <FILE>`** writes a confirmed plan
  beside its bills, as one `Contract`. It is no payment, and the bills stay open.
  medrec up to v0.12.0 imports the stream and does not show the plan.
- `billing export` without `--plan` has one more skip, for `Contract`, coded
  `not_shown`: the bill page does not say whether there is a plan.
- What a page leaves unsaid is left out, such as the last payment's amount. A bill
  page that shows a plan is still refused.

## v0.10.0

- New: **`athena billing open`** opens athenahealth's quick pay page in your
  browser with your statement's code filled in, waits for you to save the page as
  a PDF, and shows the bill. The code comes from a prompt or stdin, and is in no
  process's arguments. athena clicks nothing and reads nothing in the browser.
- New: **`athena billing show <FILE>`** prints the bills on athenahealth's quick
  pay page, saved from Chrome as a PDF (`billing-page/v1`): the amount due, what
  was billed, adjusted and paid, and each open bill. It needs `pdftotext`
  (poppler), and no sign-in or network.
- New: **`athena billing export <FILE> --ndjson`** writes one patient's bills as
  `records-stream/v1`: an Account and its Invoices. The page itself is left out
  unless `--include-page` is given, since it holds the statement's code.
- A page that cannot be read in full is an error, never a guess. That includes one
  with nothing due and one that shows a payment plan.
- `info` lists `billing` among its capabilities.

## v0.9.0

On cli-common v0.57.0 and medical-common v0.6.21 (from v0.56.0 and v0.6.19).

- **`auth-reset/v1` counts what went as `entries_removed`**, the field of the
  family's shared document (cli-common DESIGN §2.5), with `ended_at_provider:
  false`. `sign_ins_removed`, the same count, is still there and deprecated: it
  goes at the next minor version; read `entries_removed`. Its `remedy` names the
  sign-in of each profile and practice of this config that the index listed
  (`athena --profile <NAME> auth login --org <ORG>`), and the line on stdout says
  it.
- **A command that nobody watches no longer waits for ever for the keychain.**
  Without a terminal it ends after 60 seconds with exit 3 (`key_not_read`). Do not
  run it again at once, since each run raises another dialog: answer the dialog,
  or run `athena auth key` at the screen and choose Always Allow.
  `ATHENA_KEYCHAIN_WAIT` sets another wait in seconds, `0` for none.
- **A missing, unknown or malformed `--profile` has a reason in the JSON error**:
  `profile_required`, `profile_unknown`, `profile_invalid`. Exit 2, as before.
- **Going back**: the first `profiles add`, `rename` or `migrate` of this release
  keeps the config as it was, in `config.json.before-storage-names`. To return to
  v0.8.0, install it and put that file in the place of `config.json`. Profiles
  added since are not in it.
- New: `records export --ndjson` that fails before its stream begins ends stderr
  with its `--json` error document, so medrec reads its reason. stdout stays the
  stream, or empty, with `--json` too. **Changed**: a usage error or a missing
  `--profile` of `records export --ndjson --json` printed its document on stdout;
  it is on stderr's last line now, as every other failure of the stream was.
- `auth key` returns its exit code to `main`; what it prints and exits with are as
  before.

## v0.8.0

On cli-common v0.56.0 and medical-common v0.6.19.

**Breaking**

- `records export` and `documents download --all` stop with exit 5 when a token
  cannot be renewed partway for another reason than a refusal. They skipped what
  was left and were exit 0.
- `auth status` returns the keychain's error when the vault's key was not given
  (exit 1), is lost (exit 1) or is out of reach (exit 5). It was exit 0, with
  `usable: false` for each sign-in.
- `error.reason` was `credential_unreadable` for anything the keychain did not give.
  It is `key_not_read` for a key that was not given, `keychain_unreachable` for a
  keychain out of reach and `vault_key_unusable` for a lost key.
  `credential_unreadable` is now only a sign-in that does not read.
- A keychain read that was refused is exit 1 (was 3). While the dialog is open,
  athena waits.
- `profiles remove` is exit 5, with nothing removed, when the keychain is out of
  reach.
- A command that still runs with a sign-in that `auth logout`, `profiles remove` or
  `auth reset` removed stops at its next request (exit 3, `no_credential`). It went
  on until its token lapsed.
- `--version` adds the commit and the build time after the number, as `info` now has
  them too (`build`). `-V` prints the number alone.

**New**

- `auth key` (`auth-key/v1`, `--no-dialog`, `--wait <SECONDS>`) asks the keychain
  for the vault's key and says whether macOS had to ask. Run it first after an
  install.

**Fixed**

- An export whose token could not be renewed partway, with athenahealth's token
  endpoint answering a 5xx or nothing, asked that endpoint again for every request
  left and said `"complete": true`. It asks once, and the stream ends incomplete.
  medrec then keeps what it has and tries again.
- `auth status` called a profile signed out when the keychain did not give the
  key. One damaged sign-in, and one that a newer athena stored, are still named in
  their own row.
- A command keeps to the sign-in it started with: a renewal of another patient's
  or another login's is refused, exit 3, `account_mismatch`, with nothing sent.
- A sign-in that a newer athena stored, in whatever shape, is neither replaced nor
  called damaged.

Nothing to do for sign-ins. Going back to v0.7.1 works.

## v0.7.1

- **Fixed: a failed keychain read made `auth logout` delete a sign-in without
  revoking it.** When macOS's keychain dialog was denied or not answered,
  `auth logout` deleted the stored sign-in anyway and exited 0, and its tokens
  stayed live at athenahealth until they lapsed, 90 days after their last use.
  A new sign-in for the same patient dropped the one it replaced in the same
  way, and so did `profiles migrate` where a profile held the sign-in already.
  v0.7.0, v0.6.2 and earlier have this fault. Now such a read stops the
  command with nothing revoked, deleted or replaced, and the same command
  works once the keychain answers. Only a sign-in that can never be read, its
  key lost or the entry damaged, is still deleted unrevoked, with a warning.
- Fixed: a sign-in or a renewal that another athena stored while `auth logout`
  or `profiles remove` was revoking the one before was deleted without being
  revoked.
- `auth login` reads the vault's key before it opens the sign-in page, so a
  keychain that refuses stops it before you sign in. A sign-in that
  athenahealth granted and athena could not store is revoked.
- `auth login --help`: a new sign-in of the same patient has the label given
  with it, or none.
- README: what scripts change for v0.7.0, with every exit code.

A sign-in that an earlier release deleted unrevoked cannot be revoked by
athena any more: it no longer has the tokens. They lapse 90 days after their
last use.
