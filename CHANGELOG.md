# Changelog

Releases before v0.7.1 are described on the repository's releases page.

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
