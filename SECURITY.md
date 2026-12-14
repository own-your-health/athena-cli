# Security

Report a vulnerability privately through GitHub's "Report a vulnerability"
on this repository. Please do not open a public issue.

## What athena protects

- **Tokens** live only in athena's vault: each sign-in encrypted
  (XChaCha20-Poly1305) in its own owner-only file under
  `~/.config/athena/vault/`, with the key in the OS keychain (service
  `piekstra.athena`, account `vault-key`). They are never printed, logged,
  written to a file in the clear, or passed in argv. `athena auth logout`
  revokes them at athenahealth and deletes the entry, and a second sign-in
  for the same patient revokes the tokens the one it replaces held alone
  (nothing, when both are one renewed grant, so the new one stays live).
  `athena auth reset` deletes every entry and the key without revoking: it is
  for a lost key, when no token can be read. Those tokens lapse 90 days after
  their last use. Every `--config` shares the vault, so it deletes the
  sign-ins of them all.
- **Profiles** keep one person's login apart from another's: each has its own
  sign-ins and its own Chrome profile for signing in, and every command that
  uses a sign-in must name its profile with `--profile`; no variable, setting
  or default stands in for it. What is kept for a profile is named by its
  storage name, which no later profile gets, so a profile added again under a
  name never finds the earlier one's sign-ins.
- **Removal**: `profiles remove` deletes the browser profile, then revokes and
  deletes the sign-ins, then drops the profile. With the vault's key lost or
  refused, the keychain out of reach, or Chrome open on the profile, it changes
  nothing. `auth logout`
  revokes and deletes sign-ins and leaves the browser profile. A keychain
  that denies the read, does not answer or is out of reach stops it, and a
  new sign-in, with nothing revoked or deleted; only a sign-in that can never
  be read, its key lost or the entry damaged, is deleted unrevoked, with a
  warning. A sign-in stored while one of these runs is revoked too. `profiles
  leftovers` lists what no profile in the config has, and `--remove` revokes
  each sign-in it can read before deleting it. One that cannot be revoked is
  deleted all the same, with a warning, and its tokens lapse on their own.
  Another `--config` that uses the name is signed out too. With the key lost,
  `profiles remove` and `profiles leftovers` stop with an error; `auth reset`
  is the way out.
- **No client secret exists**: athena is a public client, and each sign-in is
  bound to its PKCE verifier (S256), so a stolen authorization code is
  useless.
- **The sign-in redirect** goes to `127.0.0.1` only, and its `state`, the
  issuer it names and the id token's `nonce` are checked.
- **Tokens go only to the practice's own FHIR server**: paths, next links and
  attachment URLs on another origin are refused or skipped, and redirects are
  not followed with a token.
- **Renewals** are serialized across processes by a refresh lock, so two
  processes never present one refresh token at once. A renewal or a sign-in
  that ends after its profile was removed, or during `auth reset`, stores
  nothing that stays.
- **Records** go to stdout (`--ndjson`) or, for athenahealth's sandbox and
  local test servers only, to a `0600` file in a `0700` directory. Saved
  documents are `0600`; config and the session index are `0600`. The first
  storage name written to the config leaves a copy of it as it was beside it,
  `config.json.before-storage-names` (`0600` too), for going back to a release
  before.

`athena` is read-only: it makes no request that changes a record.
