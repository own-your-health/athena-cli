# athenahealth's patient-access API, as athena uses it

What athena relies on, in athenahealth's own words where it has them, and the
traps found on the way. Quotations are from athenahealth's developer
documentation at <https://docs.athenahealth.com/api/>, read on 2026-11-12;
the page each comes from is named beside it. Everything marked **unverified**
waits on a sign-in against athenahealth's Preview sandbox.

## Route: Certified APIs, as a PHR app

athenahealth publishes two families of API: its proprietary athenaOne APIs
(contract required) and its **Certified APIs**, the ONC (g)(10) patient-access
API that the 21st Century Cures Act requires. athena uses only the second.

- "athenahealth offers access to our Certified APIs free of charge to the
  healthcare developer community." ([23.3 release note][r233])
- A patient-facing app that reads its user's own records is a **PHR app**:
  "If you are developing a PHR app that exclusively uses Certified APIs ...
  please follow the self-service onboarding process ... You must use
  3-legged OAuth. Upon app creation, your application will automatically be
  enabled to access all athenahealth tablespaces. Your app will not be able to
  retrieve a patient's data, however, until a patient consents to the app's
  access request." ([Certified APIs][certified])
- A practice can switch it off: "Individual athenaOne customers will also be
  able to disable your app from accessing their patients' data via the Manage
  PHR Access admin page." ([Certified APIs][certified])
- The app is listed under a name that follows athenahealth's
  [App Naming Guidelines][naming]: it must "Include your company name/brand"
  and cannot contain "athenahealth branded words such as "athena",
  "athenahealth"", environment words ("prod", "preview", "dev"), "Usernames,
  email addresses, website URLs, names of people/teams", "app",
  "application", "The words "CAPI" or "PHR"", or, for Certified-API-only
  apps, "Test", "Temp" and the like.

**Portal automation is not a route to records.** The [Developer Portal Terms and
Conditions][terms] forbid it outright: you may not "apply systems to extract
or modify information from the API or athenaOne using technology or methods
such as those commonly referred to as "web scraping," "data scraping," or
"screen scraping"". athena reads records through the API only. Bills are not in
that API; athena reads them from a page the owner opened and saved in their own
browser ([Quick pay's page](#quick-pays-page)). It reads nothing from the browser
and sends athenahealth nothing.

### The terms a registration agrees to

[Developer Portal Terms and Conditions][terms], the points that bind
whoever registers an app:

| Section | athenahealth's wording, shortened |
|---|---|
| License | "a limited, non-exclusive, revocable, non-transferable, and non-sublicensable right to access and use the Developer Portal, API and ... Materials" |
| Restrictions | no "reverse engineer, reverse compile, disassemble the API or Materials"; no scraping (above); no redistributing "access to the API"; no use "for purposes of monitoring the availability, performance, or functionality of our services or for any other benchmarking purposes"; and no "cause, assist, or permit any third party (including an end-user) to do any of the foregoing" |
| Keys | "You will be issued one or more unique passwords, security codes, or tokens (each a “Key”)". "Access to the Key shall be limited to you and your employees, if any, that require access to the API for the purposes of conducting the testing of the API". "You may not sell, transfer, sublicense, or otherwise disclose your account or Keys to any other party." "You are responsible for all activities that occur using your account and Keys, regardless of whether such activities are undertaken by you or a third party." The terms do not say whether a client id is a Key |
| Registration | "providing current, complete, and accurate information when prompted", updated "promptly" when it changes. athenahealth may "deny, revoke, suspend, remove, terminate, or otherwise prohibit your registration and the issuance of any associated credentials" for information it finds "incomplete, inaccurate, false, misleading" or "insufficient", except "to the extent prohibited by Applicable Law ..., including, without limitation, the 21st Century Cures Act" |
| Fees | only "In the event that you have an agreement with Athena"; Certified APIs are free (above) |
| Termination | "Athena may change, suspend, or discontinue the API and suspend or terminate your use ... at any time for any reason, with or without notice" |
| Indemnity | the developer indemnifies athenahealth for use "in violation of these Terms" |
| Liability | "Under no circumstances shall Athena be liable to you for any direct damages in excess of $100" |
| Law | "the laws of the Commonwealth of Massachusetts" |

So athena ships no client id. It treats the client id as a Key: each user
registers their own app (`docs/registration.md`, `athena registration`),
the id lives in local configuration, never in the repository, and `info`
and `auth status` show a configured id by its last four characters only.

## Environments

| | Preview (sandbox) | Production |
|---|---|---|
| API host | `https://api.preview.platform.athenahealth.com` | `https://api.platform.athenahealth.com` |
| OAuth | `<host>/oauth2/v1/{authorize,token,revoke,introspect,keys,logout}` | same |
| FHIR R4, athenahealth-wide | `<host>/fhir/r4` | same |
| FHIR R4, one practice | `<host>/{practiceid}/brand/{brandid}/csg/{chartsharinggroupid}/fhir/r4` | same |
| Okta issuer (SMART configuration) | `https://athena.okta.com/oauth2/aus2hfei6ookPyyCA297` | `https://athena.okta.com/oauth2/aus2hff5eqFb7Wqfh297` |

A client id is issued per environment: the Developer Console makes Preview and
Production credentials separately ([Onboarding Overview][onboarding]).

"These site-specific URLs require the appropriate practice ID(s), brand ID(s),
and chart sharing group ID(s) for that organization." ([FHIR Base URLs][base])

## Sign-in: SMART standalone patient launch

athena signs in through medical-common's `pk_med_smart` (v0.5.0):
`discover` reads `.well-known/smart-configuration` (and checks that an https
server names only https endpoints), `begin` binds the redirect listener and
builds the authorize URL with PKCE S256, state, `aud` and a nonce, and
`SmartSignIn::exchange` trades the code and checks the nonce. athena adds
athenahealth's start page and keeps its revocation endpoint
(`src/login.rs`). `src/smart.rs` records why `Athenahealth`'s
`VendorQuirks` are the defaults.

### Public client and PKCE

athena is a native app with no secret. "PKCE is required by the token API for
native or single-page browser apps that cannot securely store a client
secret." ([Token Endpoint][token]) The SMART configuration lists
`client-public`, `context-standalone-patient`, `permission-offline`,
`permission-v1`, `permission-v2`, `token_endpoint_auth_methods_supported`
including `none`, and `code_challenge_methods_supported: ["S256"]`.

### Redirect URI: exact match, so fixed loopback ports

"The redirect URI must exactly match a post-login redirect URI configured for
your app's OAuth client credentials during registration." ([Authorize
Endpoint][authorize]) Okta compares the whole URI, port included, so athena
does not use an ephemeral port: it listens on 127.0.0.1 at
`http://127.0.0.1:47816/callback`, or `:47817` when that is taken, and the
registration lists both. `athena config set redirect-ports` changes them,
and the registration must change with them. `pk_med_smart` can instead send
a registered https page that forwards to the loopback
(`SmartApp::redirect_uri`, v0.5.0); athena does not use it, because its
registration lists the loopback URLs themselves.

`auth login` keeps the loopback open for 30 minutes by default (`--timeout`,
1 to 60), from v0.3.10; it was 5. A code that arrives after the listener has
closed is lost: a later process cannot exchange it, since its PKCE verifier
lived only in the one that started the sign-in.

From v0.4.0 the start page opens in the login profile's own Chrome profile
(`pk_med_smart::SignInWindow::open_at`, `browser-profile-<storage name>` under
athena's data directory), not the default browser. athenahealth's login widget
keeps a login session, which "expires after 10 minutes of idle time"
([Additional OAuth Endpoints][oauth-extra]), so a browser where one login is
signed in can sign the next one in as the first. The window closes when the
code arrives, and Chrome writes the cookies it received, so the profile's next
sign-in finds its device remembered. With `--no-browser`, or when the window
cannot open (no Chrome), athena prints the address and asks for a private
window.

### `aud` chooses the practice, or none

"The value is the FHIR base URL, used to specify the organization for which
the end user will be authenticated. The FHIR base URL may specify practice
ID, department ID, brand ID, chart sharing group ID, or none of the above to
indicate a global login." ([Authorize Endpoint][authorize])

For the athenahealth-wide base: "If cross-context authentication is used with
SMART on FHIR, in which patients must select a single patient record to grant
access, patients will encounter an updated prompt that indicates the
athenahealth Patient Portal brand associated with each of their records."
([22.7 release note][r227])

A practice profile with practice, brand and chart sharing group ids signs in
against that practice's base; one without them (the built-in `sandbox`) signs
in athenahealth-wide.

### One patient record per sign-in

"patients must select a single patient record to grant access" (above). A
caregiver who sees several records in the portal signs in once per record:
each sign-in yields one token set for one `Patient`, kept as its own entry in
the profile's part of the vault. A second sign-in for the same patient in the
same profile replaces the first, and from v0.4.0 athena revokes the first
one's tokens once the second is stored; v0.3.x left them live until they
lapsed. Only the tokens the replaced copy holds alone are revoked. Two
copies of one grant (the same refresh token, a renewal having changed only
the access token) revoke nothing, since a server may end a whole grant when
either of its tokens is revoked; the old access token lapses within the
hour. The same rule covers `profiles migrate` below. The token answer names the patient (`"patient": "a-195900.E-60178"` in
athenahealth's shape: `a-<practiceid>.E-<chart id>`). athenahealth's API
gateway adds that member (seen for the sandbox's test patient): the Okta
server behind it answers without one, and carries the patient only as
access-token claims (`patient`, `selectedPatient`, `launch_context`),
which athena does not read.

An answer that names no patient is refused. athena revokes its tokens,
stores nothing, and exits 5 with two facts that tell the causes apart:
whether `launch/patient` was granted, and the resource type the id token's
`fhirUser` names (`Patient`, `RelatedPerson` or none). v0.3.8 and earlier
left those tokens live.

Whether the sign-in was the patient's own or a caregiver's is read from the id
token's `fhirUser`: the patient's own `Patient/<id>` is `self`, anything else
(a `RelatedPerson`) is `proxy`. The sandbox test patient's own sign-in reads
as `self`. athenahealth's `fhirUser` names the chosen `Patient` for a
caregiver's sign-in too, so `relationship` cannot tell one from the patient's
own, and the label given at sign-in is what says whose record it is.

The choice is made on athenahealth's side, after its login: a page on
`myidentity-support.platform.athenahealth.com` reads "Select a health record
... Your account is linked to the following health records", listing the
account's own record marked "(you)" and, for a caregiver, the records it may
open for others. It can add "Could not confirm access to additional health
records. Please check again later." (seen for the sandbox's test patient).
Choosing a record continues to the consent page.

### Scopes

- "athenahealth automatically approves all 3-legged OAuth apps for the
  following scopes ...: openid, fhirUser, offline_access" ([Authorization
  Overview][authz]), and, for "patient-facing apps using 3-legged OAuth ... for
  use with the standalone SMART App Launch sequence", `launch/patient` and
  `patient/<Type>.read` for each listed type.
- The Developer Portal's scope editor (2026-11) has products athenaOne,
  Event Notifications, FHIR DSTU2, FHIR R4 SMART V1 and FHIR R4 SMART V2.
  SMART V1 offers `patient/<Type>.read` for 21 types, without Coverage,
  Media, MedicationDispense, RelatedPerson and Specimen. SMART V2 offers `.r`
  and `.s` for all 26 of `PATIENT_TYPES`, and granting them adds `.rs` and
  category-limited Condition and Observation scopes. The OpenID scopes and
  `launch/patient` are not in the editor. The SMART configuration lists both
  `permission-v1` and `permission-v2`.
- athena asks for `patient/<Type>.rs` (SMART v2), the spelling the editor
  grants for every type it reads; `athena config set scope-version v1` asks
  `patient/<Type>.read` instead, for an app registered with SMART V1 scopes
  only. `granted_types` reads v1 and v2 spellings, category narrowings
  included. The sandbox granted a v2 request in full: 39 scopes, every type
  in `PATIENT_TYPES` (`types_not_granted` empty). The consent page ("<app
  name> is asking to access parts of your medical record") listed 37
  permissions, all ticked, the five SMART-v2-only types among them and "Have
  offline access" last, under one "Allow Access" button. What is granted is read from the token answer.
- After the code exchange, athena compares the token answer's `scope` with
  what it asked for. An answer that grants no read scope is refused (exit 3):
  the sign-in is not stored, its tokens are revoked, and the remedy names the
  registration step and `scope-version`. A partial grant is stored with a
  warning, and `auth login --json` lists the rest as `types_not_granted`;
  each export reports them as `forbidden` skips. A token answer without
  `scope` grants what was asked (RFC 6749 §5.1).
- athenahealth's authorize endpoint judges scopes only after the sign-in.
  An unauthenticated `GET /oauth2/v1/authorize` (2026-11) reached its
  Login page for every scope set tried: v1 for 26 types, v1 for 21, v2 for
  26, the base four alone, and a set with a scope that does not exist. A
  scope the app was not granted can therefore show only after the person
  signs in.
- "By default, athenahealth does not permit apps to request wildcard scopes
  ... nor does athenahealth permit write scopes" ([Authorization
  Overview][authz]). athena names every type: `src/smart.rs`, `PATIENT_TYPES`.
- "To obtain a refresh token in the token endpoint response, you must request
  the offline access scope." ([Authorize Endpoint][authorize])
- `nonce` is "Required if requesting the openid scope" ([Authorize
  Endpoint][authorize]). `pk_med_smart::begin` sends a fresh one whenever
  `openid` is asked for, and `exchange` refuses an ID token that carries
  another (exit 3, `CredentialRefused`). An answer with no ID token at all
  is not refused.

athena asks for the R4 types it reads. The auto-approved list also names
DSTU2-era and proprietary types (`Assessment`, `ClinicalImpression`,
`MedicalAdministration`, `MedicationOrder`, `MedicationStatement`,
`PracticeConfiguration`, `Provider`) that the R4 CapabilityStatement does not
serve, and `Appointment`, whose R4 search takes no `patient` parameter.

### The "Log in with athenahealth" button

athenahealth asks patient-facing apps to start sign-in from its "Log in with
athenahealth" button (CSS and logo from
`identity-static-assets.platform.athenahealth.com/login-with-athenahealth/latest/`).
Its sample script builds a production-only authorize URL with neither `aud`
nor PKCE, so athena does not use the script: it serves its own start page
with the button's markup and classes, linking to the full authorize URL. The
page is on a second 127.0.0.1 listener at a port the system picks, because
cli-common's redirect listener (on 47816 or 47817) answers only `/callback`.
It answers `GET /` with its own `Host` only, and stops when the sign-in ends.
That listener's last page is cli-common's ("signed in", or "the sign-in did
not complete"), and a cancelled sign-in is exit 3 with "the provider refused
the sign-in (access_denied…)". The listener sends that page when the code
arrives, before athena exchanges it, so "signed in" means athenahealth sent a
code back, not that a sign-in was stored. The terminal's exit code and
`auth status` say whether it was.

## Tokens

From the [Token Endpoint][token] page:

- "expires_in - represents the lifetime of the access token in seconds
  (default is 60 minutes ...)"
- "refresh_token – JWT used to obtain a new access token without requiring
  re-authentication by an end user (3-legged OAuth only; default expiration
  is 90 days from the most recent token request that used or generated that
  refresh token)"
- `scope` on a refresh: "Required if grant_type is ... refresh_token (3-legged
  OAuth only) ... If grant_type is refresh_token, the requested scopes must be
  a subset of those provided to the authorize endpoint when the refresh token
  was originally generated." athena sends the whole granted set.
- `redirect_uri` on the code exchange "must match the value for redirect_uri
  provided to the authorize endpoint".

A sign-in is one `pk_med_smart::SmartSession` in athena's vault
(`pk_cli_auth::vault`, entry `<storage name>/<org>/<patient>`, under one Keychain
item, `vault-key`). It keeps a refresh token until a token answer carries a
new one, and `tokens.obtained_at` is the last grant, so athena reports the
90-day horizon as `signin_expires_at` from it. `pk_med_smart::Renewer` runs
every renewal under the family's refresh lock (`pk_cli_auth::refresh_lock`),
so two processes never present one refresh token at once. A token that has
lapsed is renewed before the first request; one athenahealth refuses (401) is
renewed once and the request sent again. A renewal that fails, for whatever reason,
is the last of its command, and so is the next request of one whose sign-in was
removed meanwhile: an export ends incomplete there, and `documents download
--all` stops. A refused refresh grant stamps
`refused_at` on the stored session and keeps the refresh token, so `auth
status` reports the sign-in unusable (`refused_at`, and `signin_expires_at`
then), and the next command tries one grant before it asks for a new sign-in.
v0.2.x dropped the refresh token instead. The sandbox's tokens were renewed at
the gateway's token endpoint twice: once after the RelatedPerson 401, and once
on a token about to lapse. Each renewed access token read and searched like
the first, for an hour. **Unverified**: whether a refresh answer carries a new
refresh token.

Revocation is `POST /oauth2/v1/revoke` (RFC 7009); `auth logout` revokes the
refresh and access tokens, then deletes the vault entry. The logout
endpoint "Terminates an end user's ... login session in the athenahealth login
widget, which otherwise expires after 10 minutes of idle time ... terminating
a login session will not invalidate any active access or refresh tokens"
([Additional OAuth Endpoints][oauth-extra]); athena has no use for it.

v0.2.x stored a sign-in at `<org>/<patient>`, which nothing else reads
since v0.3.0, so `auth logout` revokes and deletes that item too (one that
does not read as a sign-in is deleted unrevoked). Each row of
`auth-logout/v1` has `credential_removed` and `revoked`, which is true only
when every revocation tried for the patient's items succeeded. A patient whose
v0.2.x item cannot be read or deleted (a denied Keychain prompt) is listed
under `incomplete` with an `error`, not under `signed_out`. It stays in the
index so a second `auth logout` retries it. The warning names the manual
`security delete-generic-password` step, and the command exits with the
error's code (1) after its one document.

### Which login made a sign-in

`fhirUser` does not tell two logins apart: it names the Patient chosen, not
the person who signed in (above).
The ID token's `sub` is the login. athena keeps no `sub`, only a fingerprint
of it: `login` in the index, the first 12 hex digits of the SHA-256 of
`iss`, a newline and `sub`. A sign-in whose fingerprint differs from the
other sign-ins in its profile, in the same environment, is stored with a
warning and `login_matches_profile: false`. **Unverified**: that `sub` stays
the same for one login across the records it picks. `profiles migrate`
reports `logins`, the number of distinct fingerprints in the profile, which
answers it for the sign-ins moved.

### Moving the sign-ins of v0.3.x into profiles

Up to v0.3.x each sign-in was a Keychain item of its own, account
`smart/<org>/<patient>`, and macOS asked once per item for each new build.
v0.4.0 reads none of them until `athena profiles migrate <NAME> --org <ORG>
--patient <ID|LABEL>...` moves the named ones into a profile
(`pk_med_smart::migrate_sessions`, one account per call, under the refresh
lock). Each item is copied into the vault, read back and compared, and only
then deleted; an item already in the profile is kept by the newer
`tokens.obtained_at`. A new build reading an
old item asks the Keychain once for it, so the move is run with the owner
present, once per person, with the build that is installed: the vault key it
creates is then its own and asks nothing. An index entry whose item is gone
is dropped (`absent`). When the profile already holds the sign-in (signed in
again after the upgrade), both copies are read first, and the one the move
does not keep is revoked (`replaced.revoked`); that is the only request a
move sends.

A move can stop anywhere and be run again with the same command. It adds the
profile, then for each sign-in stores the copy, deletes the item and, last,
gives the index row its profile. Until then the row is in no profile while
the vault may hold the only copy, so `profiles migrate` into another profile
and `profiles remove` of this one are refused (exit 2) and name the command
that finishes the move. One gap is left: a stop between the move and the
revocation of the copy it replaced leaves that copy's tokens live until they
lapse.

The index of sign-ins is `sessions.v2.json` (`"version": 2`), one entry per
profile (its storage name), practice profile and patient, written under its own lock
(`.sessions.lock`) by every command that changes it, so two sign-ins
finishing at once both stand. v0.4.0 reads v0.3.x's `sessions.json` until
the new file exists, its sign-ins in no profile, and never writes it: a
v0.3.x binary run again finds its own index unchanged, though none of the
sign-ins v0.4.0 holds. An index of a newer version is refused.

`profiles remove` signs out each of the profile's sign-ins the way `auth
logout` does, revoking first, including any entry in the vault the index
does not list, and says on stderr how many it signed out and revoked. Finding
those entries takes the vault's key, since their names are sealed with it. So
the key is read first, and when it is lost or refused nothing has changed.
`auth reset` is the way out of a lost key. The index could name most entries
without it, but not the ones it does not list, and while any entry is left
the vault makes no new key and no sign-in can be stored.

## FHIR R4

The CapabilityStatement (`/fhir/r4/metadata`) is FHIR 4.0.1, instantiating US
Core 3.1.1 and 6.1.0 and Bulk Data. Searches page with an opaque `cursor`
parameter in `Bundle.link[next]`.

athena exports, by `patient=<id>` search (all take `patient`, `_lastUpdated`
for `--since`): AllergyIntolerance, Condition, MedicationRequest,
MedicationDispense, Immunization, Encounter, Procedure, Observation,
DiagnosticReport, DocumentReference, ServiceRequest, Specimen, CarePlan,
CareTeam, Goal, Device, Coverage, RelatedPerson; then `Patient/<id>` by read,
and Practitioner, Organization, Location, Medication and Media by read when an
exported resource refers to them.

The sandbox served none of those referenced resources to its test patient's
token, although the grant named all four types. Each read answered 404
`not-found` ("A resource with that id does not exist"), for ids such as
`Practitioner/a-80000.Provider-7`, `Organization/a-1.Practice-80000` and
`Location/a-80000.Department-21`. The same ids by `_id` search answered empty
Bundles. Adding `ah-practice` changed neither. `_include` added no entries
either: `MedicationRequest:medication` and
`DiagnosticReport:performer:Practitioner` were tried. A target with several
types needs the third part: `DocumentReference:author` answers 400 "3rd
Parameter for _include is required when target has multiple types". athena
still reads each reference, and each 404 is a `not_found` skip. Production
answers those reads the same way.

The CapabilityStatement names each type's required search parameters in an
`ah-search-parameter-metadata` extension (`requiredSearchParams`, and
`requiredAnySearchParams` once per alternative). Of the searched types only
MedicationRequest needs more than `patient`: `patient, intent` or `_id`. A
search by `patient` alone answers 403 ("one of the required parameter
combinations [[patient,intent],[_id]] was not provided"), so athena sends
every intent value, `intent=proposal,plan,order,original-order,reflex-order,
filler-order,instance-order,option` (`export::MEDICATION_REQUEST_INTENTS`),
and the skip's `search` names it.

The sandbox answered the RelatedPerson search for its test patient with 401
and `processing`: "An error occurred while calling the PDP service (PDP status
code: 400 BAD_REQUEST)", while the same token read everything else. That token
came from the Okta server behind the gateway. With a token from the gateway
the same search answered 401 `processing` "Invalid auth request type". A 401
is otherwise a refused token, so athena renews once and retries. When the
retry is refused too, the export reads `Patient/<id>` once more: if that read
works, the refusal belongs to the one request and is a `forbidden` skip whose
reason quotes the server; if not, the export ends with exit 3 as for any
refused sign-in. Specimen and MedicationDispense answered empty for that
patient.

Ids. FHIR R4 allows 1 to 64 of `A-Z a-z 0-9 - .`. athena applies
`pk_med_fhir::is_id`, the rule `FhirClient`'s reads apply: the same
characters, not only dots, at up to `pk_med_fhir::MAX_ID_LEN` (256), to the
patient id a sign-in names, to `documents download`'s ids and to every id a
server's answer names before athena reads it. Epic issues ids past 64, and
athenahealth publishes no bound. **Unverified**: whether athenahealth issues
any past 64. A reference or attachment naming an id outside the rule is an
`invalid_reference` skip (`pk_med_records::stream::skip::INVALID_REFERENCE`),
in `records export` and in `documents download` alike, and nothing is sent
for it: the server's own data, which asking again does not change. References
are read with `pk_med_fhir::ReferenceTarget::read`: relative, or absolute on
the practice's FHIR base; a `_history` version reads as the resource. A
contained (`#…`), `urn:`, conditional (`Type?…`) or other server's reference
is not followed. A reference whose id the rule refuses comes back apart
(`Err(RefusedReference)`), so it becomes the skip rather than vanishing, when
`is_under` puts it on the practice's base.

`api GET <path>` goes through the same rule. A path that starts with a URL
scheme (`https://`) is absolute and is read only when it is on the
practice's FHIR base. Anything else is relative to that base, a search
included, even when its query names a URL: a token search's code system
(`Observation?patient=<id>&code=http://loinc.org|<code>`). Up to v0.4.1
(medical-common v0.6.2) a `://` anywhere in the path counted as absolute,
so such a search was refused with exit 5 ("a reference points at another
server").

Remedies. pk_med_smart's errors carry generic remedies (`pk_med_smart::remedy`,
"sign in again"). athena replaces them with its own commands: a refused code
exchange or ID token names `athena --profile <profile> auth login --org
<org>`, and a sign-in that does not read names `athena --profile <profile>
auth logout --org <org> --patient <id>`, then `auth login`.

### Which practice a record is at

An athenahealth-wide sign-in's record is at one practice, the one the
patient picked, but no resource the server serves names it. Resources carry
the practice only as ids:

- Every id starts with the practice id: `a-<practiceid>.E-<chart id>` for
  the patient, the same prefix on each Encounter.
- `Encounter.serviceProvider` is `Organization/a-<practiceid>.Department-<id>`
  and `Encounter.location` is `Location/a-<practiceid>.Department-<id>`. Both
  are bare references, with no `display`.
- Encounter's `ah-practice` extension is a bare `valueReference` to
  `Organization/a-1.Practice-<practiceid>`, beside `ah-chart-sharing-group`.
  Patient carries `ah-brand` (`Organization/a-<practiceid>.Brand-<id>`),
  `ah-chart-sharing-group` and `ah-provider-group` the same way, and no
  `managingOrganization`.
- A read of what those references name answers 404: the
  `Practice-`, `Department-`, `CSG-` and `CP-` Organizations,
  `Org-ATHENA`, and the `Department-` Location (each a `not_found` skip).

The directory of practices (below) has no department ids either, so the
department a visit was at cannot be named. From v0.6.2 the export header's
`organization` of an athenahealth-wide production sign-in names the
record's practice by the patient id's practice id. It keeps `id` and
`fhir_base`, the sign-in's practice profile and base, and takes `name` from:

1. a practice profile with that `practice_id`, when every such profile has
   one name: the household's own name for it;
2. else the cached directory, when it lists one name for that practice id;
3. else the sign-in's practice profile, as before v0.6.2, with a note on
   stderr naming the practice id and the `orgs search` and `config set
   practice` that name it.

`location` is the city and state that every directory entry for the
practice id shares, when they share one. A sign-in against a practice's
own base, and the sandbox, keep their profile's name.

The name is local state, so it can change between pulls of one sign-in:
after a practice profile is added, after `orgs refresh`, or when the cache
does not read (a note on stderr says so, and the profiles still name it). A
consumer keys a source on `organization.id`, which stays the sign-in's
practice profile and is what `--org` takes, and takes `name` and
`location` from the latest header. Every athenahealth-wide header has the
same `fhir_base`, so a consumer that tells organizations apart by base
alone puts every practice under the first name it saw.

### Documents and Binary

- `Binary` is read-only (`GET Binary/<id>`), answering FHIR JSON with base64
  `data` and `contentType`. From [Lab & Imaging Documentation
  Retrieval][labimg]: "A JSON array with the Binary will be provided if there
  is an image associated with the document" (`"presentedForm": [{"url":
  "Binary/{logicalID}", "contentType": "image/png"}]`), and "The response will
  display the base64 encoded "data"."
- DocumentReference attachments point at `Binary/<id>` the same way.
- What a patient token sees is what the portal shows: "When called using
  patient 3-legged OAuth ... the response includes only documents and results
  published to the Patient Portal (those without the NOPAT tag)." ([Patient
  Portal Access to Documents/Sensitive Result Filtering][nopat]) A practice
  setting ("Publish clinical notes to patient portal", "Autopublishing of lab
  and imaging results") widens that; the patient cannot.

athena fetches only `Binary` on the signed-in FHIR server's own origin; an
attachment elsewhere is a skip (`unsupported`), never a request with the token.

The sandbox's test patient had 169 DocumentReferences, and none pointed at a
`Binary`. 56 carried the file inline as `data`, `text/html` or `text/plain`.
The other 113 were clinical notes with no file: the attachment has
`contentType` `application/octet-stream` and `_data` with a
`data-absent-reason` of `unknown`. Two DiagnosticReports carried an inline
`presentedForm`. `documents download --all` saved the 58 inline files and
skipped the 113 as `no_file`.

A read of an attachment's `Binary/<id>` can answer 404 `not-found` ("A
resource with that id does not exist") with `Binary` granted, on the
athenahealth-wide base and on a practice's own base. Each is a `not_found`
skip. **Unverified**: why.

`documents download` names a file `<date>_<name>_<id>.<ext>`: at most 60
characters of the name, and the id whole up to 64 characters. A longer id
keeps its first 47 characters and the first 16 hex digits of its SHA-256, so
a name stays near 150 bytes (a file name allows 255) and two ids sharing a
prefix still name two files.

### Imaging

- The R4 CapabilityStatement has **no `ImagingStudy`**.
- `Media` is served by read only, with no search, so athena reaches it through
  a `DiagnosticReport.media` link.
- What a patient token can download is the imaging *document*: a
  `DiagnosticReport` with a `presentedForm` `Binary` (an image of the report,
  such as `image/png`, or a PDF). No DICOM and no DICOMweb are offered to a
  patient. Studies themselves come from the imaging facility.

## The directory of practices

"Click here to download a FHIR Resource Bundle containing the global FHIR R4
base URL as well as all site-specific FHIR R4 base URLs for all of
athenahealth's live customers." ([FHIR Base URLs][base])

- `https://service-base-urls.api.fhir.athena.io/athena-fhir-service-base-urls.json`:
  a `collection` Bundle of about 135 MB (2026-11-12: 127,576 `Organization`
  and 23,434 `Endpoint` entries). Each `Organization` carries its name,
  address and NPI, the extensions
  `https://fhir.athena.io/StructureDefinition/ah-practice`
  (`Organization/a-1.Practice-<practiceid>`) and `.../ah-brand`
  (`Organization/a-<practiceid>.Brand-<brandid>`), and references to two
  `Endpoint`s: the global base and its brand base (which carries the chart
  sharing group).
- The CSV files beside it "are updated daily".

`athena orgs refresh` downloads the Bundle once and keeps only name, city,
state, ZIP and the three ids; `orgs search` reads that copy.

An `Organization`'s `id` is a UUID, and its identifiers are NPI, CLIA and CCN
numbers: none names a department. One practice id can have many entries,
with many names (2026-11-24: 17,743 practice ids; the median has 1 entry,
the largest 4,163).

## Retries

From [Timeouts, Retries, and Backoff][retries]: "Do implement Retry for status
codes 502, 503 and 504", "Do use an exponential backoff strategy", "Do
consider use of jitter", and "Don't implement Retry for status code 429
without ensuring the failed request is related to excessive concurrent
requests and not the exceeding of a daily limit."

athena reads through medical-common's `pk_med_fhir::FhirClient` with this
`RetryPolicy` (`fhir::retry_policy`): four requests in all, waiting 1 s, 2 s
and 4 s, or the server's `Retry-After`, each wait lengthened by up to a
quarter (jitter), never more than 30 s. A 502, 503 or 504 is asked again;
another 5xx is not. A 429 is asked again only when its `Retry-After` is 30 s
or less; one without, or asking for longer, fails at once. A connection that
failed, and a 403 whose body is an HTML page (athenahealth's edge), are
asked again the same way. Each wait is a line on stderr unless `--quiet`.
v0.2.x capped a longer `Retry-After` on a 5xx at 30 s and did not retry the
edge's 403.

One request goes at a time. A search hands each page over as it is read
(`search_pages`), so a page that fails keeps the pages before it in the
stream, and the search is an `upstream` skip. When three requests in a row
fail that way (a 429, a 5xx, the edge's block or a failed connection, after
their retries; `fhir::Client` counts them from `FhirClient`'s results) the
export stops with `complete: false` and exit 5 (the circuit breaker). A
failed `Patient` read stops it at once: exit 5, or exit 3 when the read is
refused (403), with the remedy to sign in again, since the practice may have
turned off access for the app.

An answer that is not a 2xx maps to an exit code by medical-common's
`pk_med_fhir::outcome::status_error`. The `OperationOutcome`'s issue code is
used when the contract knows it: `login`, `unknown` or `expired` is exit 3
(sign in again), `forbidden`, `suppressed` or `security` exit 3 (refused),
`not-found` or `deleted` exit 4. Otherwise the HTTP status decides: 401 and
403 exit 3 (in an export, a 401 on one search, read or `Binary` fetch that
outlasts a renewal while the same sign-in still reads `Patient/<id>` is a
`forbidden` skip instead; see FHIR R4), 404 and 410 exit 4, any other 4xx exit 5 (an `unsupported`
skip), and 5xx exit 5. A 429, a 5xx, or a 403 whose body is an HTML page
(athenahealth's edge rather than the FHIR server) is exit 5 with no reason,
so it counts toward the circuit breaker instead of reading as a refusal.

A 2xx search can say it left results out: an `OperationOutcome` entry of
mode `outcome` with an issue coded `suppressed`, which Epic sends as a
warning naming a sub-resource the client may not read. athena reads each
search's outcomes with `pk_med_fhir::SearchPage::withheld` (medical-common,
since v0.4.9). The export keeps the results that were sent and writes one
`forbidden` skip per type and distinct line (medical-common DESIGN §1.4):
`resource_type` set, `id` and `search` unset, the server's line as
`reason`. A reader takes it as resources of that type the server did not
serve. `documents list --json` and `documents download --all --json` add a
`withheld` array of the same `{resource_type, code, reason}` when there is
any, since a `documents/v1` skip names a document and these name none; both
also print a warning to stderr per line. `withheld` is medical-common's
extension of `documents/v1` for provider CLIs (DESIGN §1.7), not a field of
cli-common's `documents/v1` profile (`pk-cli-documents`); a `documents/v1`
reader that does not know it ignores it. When `documents/v1` gains a shared
field for what a source left out, athena writes that field beside
`withheld` for the rest of `/v1`. **Unverified**: whether athenahealth
sends such an outcome; the mock's `withheld` mode serves Epic's shape.

## Quick pay's page

A practice's bills are not in the patient-access API. athenahealth shows them on
**quick pay**, `https://payment.patient.athenahealth.com/statement/`, which a
statement's code opens with no account. The owner opens the page and saves it;
athena reads the file. No `billing` command uses the network, the keychain or a
profile. `pdftotext` (poppler; `ATHENA_PDFTOTEXT` names another one) gives the
PDF's text.

- `billing open` takes the code from a prompt or stdin, opens the page with the
  code filled in in the default browser, and waits for the PDF (below).
- `billing show <FILE>` and `billing export <FILE>` read a PDF saved earlier. A
  payment plan has pages of its own ([below](#payment-plans)).

The PDF is Chrome's: Print, Save as PDF, with "Headers and footers" on. The
practice's name and the day come from the header Chrome prints, so another
browser's PDF is not recognized. The day is read as month/day/year, which Chrome
prints in US English only (`1/31/26, 9:05 AM`); a header in another form is
refused, since day and month could be swapped.

**The code is a credential.** It is in the page's address
(`?code=…&src=statement`), and so in the footer Chrome prints on every page of
the PDF. athena drops those lines, has no field for the code, makes no id from
it, and quotes no line of the page in an error. The PDF holds it all the same:
treat the file as you would a password.

**The address only fills in a form.** The bill loads once Continue is pressed,
behind a reCAPTCHA check that a person is there. athena does not press it. The
site also refused the code in a browser that athena controlled over a debugging
port, with the owner pressing Continue. So athena controls no browser here: the
page opens in the owner's own, and athena sees only the file they save.

### Opening it

`billing open` keeps the code out of every process's arguments, where other users
of the machine can read it. It writes a page that redirects to quick pay, in a
new directory in the temp folder (file `0600`, directory `0700`), and gives that
file to `open` (macOS) or `xdg-open`. `ATHENA_OPENER` names another program. The
file is deleted after 30 seconds, or when the command ends or is interrupted
first. A kill that cannot be handled (`SIGKILL`) leaves it, and the next `billing
open` deletes what is older than 5 minutes. The browser keeps the address, code included, in its history, as it would
had the owner typed the code there. A browser in a sandbox that cannot read the
temp folder (a snap on Linux) does not open the file: enter the code by hand.

It then looks at the downloads folder once a second, for `--timeout` seconds (600
by default). `--downloads` names another folder than `~/Downloads`. It considers
a PDF only when the file was created after the command started, was not there
before, and has not changed between two looks; a link is passed over. The first
one that reads as quick pay's page is shown as `billing show` shows it, with its
path. `--json` prints `billing-page/v1`, or `billing-plan-page/v1` for a payment
plan's page, each with an optional field `file` that `billing show` leaves out.
Another document is passed over, and no message has its name or its text, only
how many there were. No file is moved, changed or deleted, so the PDF stays, code
included: the command says so. A quick pay page that cannot be read is reported,
and the wait goes on, so it can be saved again under a new name. A payment plan's
own page ends the wait as a bill's does. A bill page that shows a plan, or nothing
due, ends the command with an error, since saving it again changes nothing. Note that saving over an older file may keep that file's creation date, and
then it is not seen.

### What is read

| On the page | In `billing-page/v1` |
|---|---|
| Chrome's header: the day, "Make a Payment \| `<practice>`" | `printed`, `organization` |
| "Amount Due: $…", "for N open bills" | `amount_due`; N must be the number of bills listed |
| "Original cost" | `billed` |
| "Insurance adjustment", printed negative | `insurance_adjustment` |
| "Insurance paid", "You previously paid" | `insurance_paid`, `previously_paid`, both positive |
| "Bill for `<patient>`'s visit with `<clinician>` on `<date>`" | a bill's `patient`, `provider`, `date` |
| "N services in this bill:" and the lines under it | `service_count`, `services`: one text for them all when a long one wrapped, since the lines no longer tell them apart |
| The line over a bill, "Due Now" | the bill's `status` |

The page is read or refused (exit 1), never guessed at. Every label above but the
status must be there. The summary must add up to the amount due, and so must the
bills. A page with nothing due is refused as well: how quick pay prints a paid
bill is not known yet, so athena never says "paid".

### Payment plans

Quick pay shows a plan on pages of its own, under the same "Make a Payment"
header. `billing show` reads two of them, as `billing-plan-page/v1`:

| On the page | In `billing-plan-page/v1` |
|---|---|
| "Your Payment Plan Details": the page that says the plan is confirmed | `state` `confirmed` |
| "Let's set up a payment plan for your balance.": the page before it | `state` `not_started`: it does not say the plan was started |
| "Original balance: $…" | `original_balance` |
| "$…/month for N months" | `payment_amount`, `payment_count` |
| "First Payment: `<date>`", or "Nth of each month, starting `<date>`" while it is set up | `first_date` |
| "Payoff Date: `<date>`" | `last_date` |
| "Charged on the Nth day of each month", "Nth of each month" | `charged`, in the page's words |
| "ending in NNNN", on the confirmed page | `card_last4`, null for a plan being set up |

They are read or refused (exit 1) like the bill's page. Another amount on them, a
frequency other than monthly, or payments that cannot come to the balance is a
refusal. Neither page gives the last payment's amount, which can differ from the
others, so athena says it is not given. Neither names the patient or the bills.
The address, the receipts' email address and the agreement's text are not kept.

How the bill's own page prints a plan is still not known, so a bill page that
shows one is refused. The page of a plan that is under way has not been seen
either.

**A scheduled payment has not happened.** It is never counted as paid, the amount
due is not lowered by it, and a bill on a plan is `open`.

`billing export <BILL PAGE> --plan <PLAN PAGE> --ndjson` writes the confirmed plan
beside the bills as one `Contract` (medical-common DESIGN §1.10). It is exit 2
when the plan is not confirmed, the two pages are from two practices, the bill
page has several patients (`--patient` does not help: the plan's page names
none), or the plan's original balance is not the amount due
on a bill page printed no later than the plan's.

- The plan is on the patient's `Account`, since its page names no bill.
- Its id is a digest of the patient, the account, the first date, the number of
  payments and the original balance. Saving the page again gives the same one.
- Its installments are the first and the last, the two the page dates. The last
  has no amount. Each is `scheduled` while its date is after the day the page was
  printed; after that the page does not say whether it was paid, and the state is
  left out.
- It is in no balance and is no `PaymentReconciliation`.
- The plan's page is left out, with a skip coded `holds_code`. `--include-page`
  is for the bill's page only.
- Without `--plan` the stream has a skip for `Contract` coded `not_shown`: the
  bill page does not say whether there is a plan, so a store must not take one it
  holds as gone.

medrec up to v0.12.0 imports a stream with a `Contract` and shows nothing of the
plan. A later release will show it.

Quick pay's own data also has a plan's terms, in `getBillSummary.paymentPlans`:

| Field | What it is |
|---|---|
| `billStatus` | `PAYMENT_SCHEDULED`, `PAYMENT_DUE`, `PARTIAL_PAYMENT_DUE`, `PAYMENT_OVERDUE`, `PAYMENT_VERY_OVERDUE`, `IN_COLLECTIONS`, `NO_PAYMENT_DUE`, `PAID` |
| `frequency` | `Weekly`, `Biweekly`, `TwiceAMonth`, `Monthly`, `MonthlyFirstBusinessDay`, `MonthlyLastBusinessDay`, `OneTimeOn`; with `chargeDayOfWeek` and `chargeDayOfMonth` |
| `installmentAmount`, `finalInstallmentAmount` | each payment, and the last one |
| `numberOfInstallments`, `numberOfInstallmentsPaid`, `numberOfInstallmentsDue` | counts |
| `firstInstallmentDate`, `payOffDate` | the first payment's date and the pay-off date |
| `originalBalance`, `remainingBalance`, `amountDue` | the balance, and what the plan asks for now |
| `card` | set when a card is charged for each payment: autopay. Only its last four digits are read |
| `claims` | the bills on the plan |

**Unverified**: the field names and statuses are those quick pay's app asks for,
and no answer with a plan has been seen. No command reads that data: athena takes
nothing from the browser, so `payment_plans` in `billing-page/v1` is empty for
every page that reads.

### The export

`billing export <FILE> --ndjson` writes one patient's bills as `records-stream/v1`
the way medical-common maps bills (DESIGN §1.10), `method` `portal`. A page with
bills for several patients needs `--patient <ID>`, from `billing show --json`: not
the id or label that `records export` takes. `--ndjson` is required on purpose, so
another output can be added without changing what a script gets.

- **Ids** are digests, since quick pay shows no number for a practice, a patient
  or a bill. A practice's is of its name; a patient's of that and theirs; a
  bill's of the patient, the visit's date, the clinician and the services. The
  amount is left out, so a payment does not change the id. Bills alike in all
  four are told apart by their order.
- **The summary's amounts** are on the Invoice only when the page has one bill.
  With more, the page does not say which bill each part belongs to, and an
  Invoice has its own amount due alone.
- **"You previously paid" is a total with no date.** It is the Invoice's
  `patient-payment` component, under the same rule, and never a
  `PaymentReconciliation`.
- **`lastUpdated`** is the day the page was printed, at 00:00:00Z.
- **The page itself is left out**, with a skip coded `holds_code`, because it
  holds the code. `--include-page` exports it as a `bill` DocumentReference and
  its Binary, code included.

## The sandbox

From the [Onboarding Overview][onboarding]: "We have also configured a dummy
patient record and patient login credentials for PHR testing in Preview:
Practice ID: #80000 Patient ID: #14545 Email / Password (for Login with
athenahealth)": `phrtest_preview@mailinator.com` and the password on that
page. Preview practice 195900 also holds synthetic test patients
(`a-195900.E-60178` to `a-195900.E-60184`, family name `Sandboxtest`;
[Testing in the Sandbox][sandbox]). A sign-in to the sandbox needs a Preview
client id.

athena v0.3.8 signed in as the test patient through the gateway. The sign-in
read as `self`, was granted every type, and carried a refresh token. `records
export` was complete, with one `forbidden` skip (RelatedPerson) and a
`not_found` skip for each referenced read. It was complete again on a renewed
token.

## Traps

| Trap | What athena does |
|---|---|
| The SMART configuration's `grant_types_supported` lists `authorization_code` and `client_credentials` only, though refresh works | Relies on the token documentation, not that list |
| `issuer` is an Okta URL, not the FHIR host | Compares an RFC 9207 `iss` on the callback with the discovered issuer only |
| `expires_in` is a number in one documented example and a string (`"300"`) in another | Reads both |
| A refresh without `scope` | Always sends the granted scope |
| The redirect URI is matched exactly, port included | Fixed registered ports, never an ephemeral one |
| The button's script builds a production authorize URL without `aud` or PKCE | Own start page with the button's markup |
| A patient token sees only what the portal publishes (`NOPAT`) | Documents it; nothing to work around |
| One sign-in grants one patient record | One token set per (practice profile, patient) |
| `Appointment` search takes no `patient` parameter | Not exported |
| `Media` has no search | Read through `DiagnosticReport.media` |
| A 429 can mean the daily limit, where a retry only adds load | Retried only with a short `Retry-After` |
| A search by `patient` alone for MedicationRequest answers 403 | Sends every `intent` value with `patient` |
| The sandbox and production answer 404 to every read of a referenced Practitioner, Organization, Location or Medication, with all four granted | Each is a `not_found` skip; the export stays complete |
| No resource of an athenahealth-wide record names its practice: Encounter's `serviceProvider`, `location` and `ah-practice` are bare references, and their reads answer 404 | The header names the practice by the patient id's practice id, from a practice profile or the directory (v0.6.2) |
| A clinical note can carry no file (`_data` with `data-absent-reason` `unknown`) | A `no_file` skip in `documents download` |
| An attachment's `Binary/<id>` can answer 404 on every base, with `Binary` granted | A `not_found` skip; the export stays complete |
| athenahealth's login widget signs in whoever is signed in in that browser already, so a second login in the same browser can get the first one's records | Each login profile signs in in its own Chrome profile (v0.4.0); `--no-browser` asks for a private window; a sign-in from another login than its profile's others is stored with a warning |
| The RelatedPerson search can answer 401 ("error calling the PDP service", or "Invalid auth request type") to a token that reads everything else | After one renewal, a `forbidden` skip if `Patient/<id>` still reads; otherwise exit 3 |
| A new app's client id can be unknown to athenahealth's API gateway after Okta accepts it. Sign-in and consent work, then the token endpoint answers 401 `{"error":"InvalidClient","detailedmessage":"The provided client is not valid in the preview environment"}` (seen 2026-11; it cleared by itself, 16 to 18 hours after the app was created). A token request with a made-up code tells the two apart: 401 `InvalidClient` while the gateway does not know the client, 400 `invalid_grant` once it does. The issuer's own Okta token endpoint accepts the client meanwhile, and the FHIR API reads with the token it issues, but its answer names no patient and a token renewed there is refused (401) | Exit 5 with that message; nothing is stored. athena uses only the token endpoint the SMART configuration names; sign in again once a made-up code gets 400 |
| Quick pay's address opens the bill with no sign-in, and Chrome prints it on each page of a saved PDF | The lines with it are dropped; the PDF is exported only with `--include-page` |
| Quick pay's "You previously paid" has no date, and a plan's payments have not happened | Neither is exported as a payment |

[r233]: https://docs.athenahealth.com/api/resources/233-release-developer-console-allows-self-service-onboarding-all-apps-using-only
[r227]: https://docs.athenahealth.com/api/resources/227-release-updated-enable-authentication-against-multiple-athenaone-practices
[certified]: https://docs.athenahealth.com/api/guides/certified-apis
[naming]: https://docs.athenahealth.com/api/guides/app-naming-guidelines
[terms]: https://docs.athenahealth.com/api/guides/termsofservice
[onboarding]: https://docs.athenahealth.com/api/guides/onboarding-overview
[base]: https://docs.athenahealth.com/api/guides/base-fhir-urls
[token]: https://docs.athenahealth.com/api/guides/token-endpoint
[authorize]: https://docs.athenahealth.com/api/guides/authorize-endpoint
[authz]: https://docs.athenahealth.com/api/guides/authorization-overview
[oauth-extra]: https://docs.athenahealth.com/api/guides/additional-oauth-endpoints
[labimg]: https://docs.athenahealth.com/api/workflows/fhir-r4-lab-and-imaging-documentation-retrieval
[nopat]: https://docs.athenahealth.com/api/workflows/fhir-r4-api-patient-portal-access-to-documents-sensitive-result-filtering
[retries]: https://docs.athenahealth.com/api/guides/timeouts-retries-and-backoff
[sandbox]: https://docs.athenahealth.com/api/guides/testing-sandbox
