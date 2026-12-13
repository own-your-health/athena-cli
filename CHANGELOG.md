# Changelog

Releases before v0.7.1 are described on the repository's releases page.

## v0.7.2

On cli-common v0.56.0 and medical-common v0.6.18.

- **Fixed: an export or `documents download --all` whose token could not be
  renewed partway went on and was exit 0.** When athenahealth's token endpoint
  answered a 5xx or nothing, every request left was skipped, with another call to
  the endpoint for each, and the stream said `"complete": true`. Now the run stops
  after that one try with exit 5, and the stream ends incomplete. medrec then keeps
  what it has and tries again. A refused renewal ended the run before too (exit 3).
- **Fixed: `auth status` called a profile signed out when the keychain did not
  give the vault's key, or the key is lost.** It was exit 0 with `usable: false`
  for each sign-in. It is now the keychain's error: exit 1 for a denied dialog or
  a lost key, 5 for a keychain out of reach. One damaged sign-in, and one that a
  newer athena stored, are still named in their own row.
- `error.reason` tells them apart: `key_not_read` for a key that was not given,
  `keychain_unreachable` for a keychain out of reach, and `vault_key_unusable` for
  a lost one. All three were `credential_unreadable`, which is now only a sign-in
  that does not read.
- A keychain that is not answered no longer ends a command with exit 3: athena
  waits while the dialog is open. Denied, or locked with nobody to ask, is exit 1.
- `profiles remove` stops with nothing removed when the keychain is out of reach
  (exit 5).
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
