//! The command line: the clap tree and one handler per command.

use std::cell::{Cell, OnceCell, RefCell};
use std::io::BufWriter;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use clap::{Args, CommandFactory, Parser, Subcommand};
use clap_complete::Shell;
use pk_cli_auth::profile::{
    browser_signin, remove_vault_leftover, remove_with_browser, store_signin, vault_leftovers,
};
use pk_cli_auth::refresh_lock::RefreshLock;
use pk_cli_auth::vault::{KeyStore, Migration, Vault, KEY_UNUSABLE};
use pk_cli_auth::{AuthLogin, AuthMethod, AuthStatus};
use pk_cli_config::profile::command::{
    check_new_name, run_without_adopt, update_in, Change, DropEntry, ProfileHost,
    ProfilesWithoutAdopt,
};
use pk_cli_config::profile::leftovers::{Leftover, Leftovers, LeftoversArgs};
use pk_cli_config::profile::{
    FlagHelp, ProfileFlag, ProfileName, Profiles, StorageName, StoredProfile,
};
use pk_cli_config::ConfigStore;
use pk_cli_core::info::{AuthInfo, CliInfo};
use pk_cli_core::{confirm, dates, output, CliError, CommonArgs, Paged, RangeArgs, Reason};
use pk_cli_documents::{DownloadBatch, SavedDocument, SkippedDocument};
use pk_cli_http::BlockingTransport;
use pk_cli_selfupdate::{SelfUpdateArgs, Updater};
use serde_json::{json, Map, Value};

use crate::config::{self, Config, Practice};
use crate::directory::{self, Directory};
use crate::documents;
use crate::env::Environment;
use crate::export;
use crate::fhir::{Client, Live};
use crate::login;
use crate::logout;
use crate::practice;
use crate::registration::{self, RegisterEnv};
use crate::session::{self, SessionEntry, SessionIndex, Store};
use crate::stream::{self, Header};
use crate::{billing, billing_open};
use crate::{unix_now, BIN, REPO, VERSION};
use pk_med_records::{refuse_profile, require_profile, EarlierSignIns};
use pk_med_smart::{
    decode_session, migrate_sessions, Held, SessionStore, SignInWindow, SmartSession,
};

/// Unofficial; not affiliated with or endorsed by athenahealth. A patient's or
/// caregiver's own records from athenahealth practices, through athenahealth's
/// patient-access SMART on FHIR API. Read-only: it changes nothing at any
/// practice.
#[derive(Parser, Debug)]
#[command(name = BIN, version, long_version = pk_cli_core::version!(), about, long_about = None)]
pub struct Cli {
    #[command(flatten)]
    pub common: CommonArgs,
    /// The config file (default: ~/.config/athena/config.json). Session and
    /// directory state live beside it.
    #[arg(long, global = true, env = "ATHENA_CONFIG", value_name = "PATH")]
    pub config: Option<PathBuf>,
    #[command(flatten)]
    pub profile: ProfileFlag<Help>,
    #[command(subcommand)]
    pub command: Command,
}

/// `--profile`'s help, and the sign-in command `profiles add` names.
pub struct Help;
impl FlagHelp for Help {
    const ABOUT: &'static str = "The login profile to run as, one per person who signs in. \
                                 Every command that uses a sign-in (auth, patients, records, \
                                 documents, api) requires it, except `auth reset`, which covers \
                                 every profile; `auth reset` and the other commands refuse it. \
                                 There is no default.";
    const SIGN_IN: &'static str = "--profile <NAME> auth login --org <ORG>";
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// Sign in, see who is signed in, sign out.
    #[command(subcommand)]
    Auth(AuthCmd),
    /// Login profiles, one per person who signs in (profile-list/v1).
    #[command(subcommand)]
    Profiles(ProfilesCmd),
    /// Non-secret settings: client ids, redirect ports, practice profiles.
    #[command(subcommand)]
    Config(ConfigCmd),
    /// Practice profiles, and athenahealth's directory of practices (org-list/v1).
    #[command(subcommand)]
    Orgs(OrgsCmd),
    /// The patients signed in (patient-list/v1).
    #[command(subcommand)]
    Patients(PatientsCmd),
    /// Everything a sign-in can read, as a records-stream/v1 stream.
    #[command(subcommand)]
    Records(RecordsCmd),
    /// Files: documents and report forms, fetched as Binary (documents/v1).
    #[command(subcommand)]
    Documents(DocumentsCmd),
    /// A practice's bills, from a quick pay page saved as a PDF. No sign-in
    /// and no network.
    #[command(subcommand)]
    Billing(BillingCmd),
    /// A raw read from the signed-in FHIR server: `athena api GET Patient/<id>`.
    Api(ApiCmd),
    /// Update to the latest release from GitHub.
    SelfUpdate(SelfUpdateArgs),
    /// Print a shell completion script.
    Completions { shell: Shell },
    /// What to enter in athenahealth's Developer Portal to register an app
    /// for athena (registration/v2).
    Registration(RegistrationArgs),
    /// Machine-readable capability discovery (cli-info/v1).
    Info,
}

#[derive(Subcommand, Debug)]
pub enum BillingCmd {
    /// Open quick pay in your browser with the statement's code filled in, then
    /// read the page once you have saved it as a PDF (billing-page/v1, or
    /// billing-plan-page/v1 for a payment plan's page).
    ///
    /// You press Continue and save the page; athena clicks and reads nothing
    /// there. The code comes from a prompt, or from stdin.
    Open(BillingOpenCmd),
    /// What the page says: the amount due, the summary and each open bill
    /// (billing-page/v1), or a payment plan's terms (billing-plan-page/v1).
    Show {
        /// Quick pay's "Make a Payment" page, or the page that confirms or
        /// sets up a payment plan, printed from Chrome to a PDF with headers
        /// and footers on.
        file: PathBuf,
    },
    /// The page's bills as FHIR, in a records-stream/v1 stream on stdout.
    Export(BillingExportCmd),
}

#[derive(Args, Debug)]
pub struct BillingOpenCmd {
    /// The folder your browser saves to. Default: ~/Downloads.
    #[arg(long, value_name = "DIR")]
    pub downloads: Option<PathBuf>,
    /// How many seconds to wait for the saved page.
    #[arg(long, value_name = "SECONDS", default_value_t = 600,
          value_parser = clap::value_parser!(u64).range(1..=3600))]
    pub timeout: u64,
}

#[derive(Args, Debug)]
pub struct BillingExportCmd {
    /// Quick pay's "Make a Payment" page, printed from Chrome to a PDF with
    /// headers and footers on.
    pub file: PathBuf,
    /// Write the stream to stdout. Required: it is the only output.
    #[arg(long, required = true)]
    pub ndjson: bool,
    /// Whose bills, when the page has more than one patient's: the id `billing
    /// show --json` gives. It is made from the page, so no label and no FHIR
    /// id works here.
    #[arg(long, value_name = "ID")]
    pub patient: Option<String>,
    /// Put the saved page itself in the stream. It holds the statement's
    /// code, which opens the bills with no sign-in.
    #[arg(long)]
    pub include_page: bool,
    /// The page that confirmed a payment plan for these bills, saved the same
    /// way. The plan is exported beside them: it is no payment, and the bills
    /// stay open. Refused when the page does not say the plan is confirmed, is
    /// from another practice or does not match the amount due, and when the
    /// bill page has several patients.
    #[arg(long, value_name = "FILE")]
    pub plan: Option<PathBuf>,
}

#[derive(Args, Debug)]
pub struct RegistrationArgs {
    /// The environment to register in: production for real practices,
    /// preview for athenahealth's sandbox.
    #[arg(long, value_enum, default_value_t = RegisterEnv::Production)]
    pub env: RegisterEnv,
}

/// Which signed-in patient a command reads.
#[derive(Args, Debug, Clone, Default)]
pub struct Select {
    /// The patient: its FHIR id or the label given at sign-in. Optional when
    /// the profile has only one sign-in.
    #[arg(long, value_name = "ID|LABEL")]
    pub patient: Option<String>,
    /// The practice profile, when the patient is signed in at more than one.
    #[arg(long, value_name = "ORG")]
    pub org: Option<String>,
}

#[derive(Subcommand, Debug)]
pub enum ProfilesCmd {
    #[command(flatten)]
    Shared(ProfilesWithoutAdopt),
    /// Move sign-ins stored before v0.4.0 into a profile (profile-migrate/v1).
    /// No sign-in, and no request unless it replaces a sign-in the profile
    /// already holds, whose own tokens are then revoked; a newly built athena
    /// asks the Keychain once for each sign-in it moves.
    Migrate(MigrateCmd),
}

#[derive(Args, Debug)]
pub struct MigrateCmd {
    /// The profile to move them into (not `--profile`); added when it is new.
    #[arg(value_name = "NAME")]
    pub name: String,
    /// The practice profile the sign-ins belong to.
    #[arg(long, value_name = "ORG")]
    pub org: String,
    /// A sign-in to move, by patient id or label (`athena profiles list`
    /// shows them); repeat for each.
    #[arg(long = "patient", value_name = "ID|LABEL", required = true)]
    pub patients: Vec<String>,
}

#[derive(Subcommand, Debug)]
pub enum AuthCmd {
    /// Sign in in the browser and pick one patient record (auth-login/v1).
    Login(LoginCmd),
    /// Who is signed in, and until when (auth-status/v1). Reads the keychain,
    /// never the network.
    Status(Select),
    /// Revoke and forget a sign-in.
    Logout(LogoutCmd),
    /// Rename a sign-in's label (auth-relabel/v1). The label lives only in
    /// athena's local index: no keychain, no network.
    Relabel(RelabelCmd),
    /// Read the vault's key from the Keychain past every cache and say whether
    /// macOS had to ask (auth-key/v1). The first command to run after an
    /// install, with someone at the screen.
    Key(pk_cli_auth::key::KeyArgs),
    /// Remove every sign-in in athena's vault, and its key from the Keychain
    /// (auth-reset/v1): the way out when that key is lost or damaged. Every
    /// --config shares the one vault, so the sign-ins of the others go too.
    /// No token is revoked; `auth logout` does that while the key is there.
    /// Asks first.
    Reset {
        /// Do not ask first.
        #[arg(long)]
        force: bool,
    },
}

#[derive(Args, Debug)]
pub struct RelabelCmd {
    /// The practice profile the sign-in belongs to.
    #[arg(long, value_name = "ORG")]
    pub org: String,
    /// The label the sign-in has now.
    #[arg(long, value_name = "LABEL")]
    pub from: String,
    /// The label to give it.
    #[arg(long, value_name = "LABEL")]
    pub to: String,
}

#[derive(Args, Debug)]
pub struct LoginCmd {
    /// The practice profile to sign in to (`athena orgs list`).
    #[arg(long, value_name = "ORG")]
    pub org: String,
    /// A short name for the patient this sign-in picks (`kid1`, `me`), so
    /// later commands can say `--patient <LABEL>`. A new sign-in of the same
    /// patient has the label given with it, or none; `auth relabel` changes
    /// one without signing in, and `profiles rename` changes none.
    #[arg(long, value_name = "LABEL")]
    pub label: Option<String>,
    /// Print the sign-in page's address instead of opening the profile's
    /// browser window.
    #[arg(long)]
    pub no_browser: bool,
    /// Minutes to wait for the sign-in.
    #[arg(long, value_name = "MINUTES", default_value_t = 30,
          value_parser = clap::value_parser!(u64).range(1..=60))]
    pub timeout: u64,
}

#[derive(Args, Debug)]
pub struct LogoutCmd {
    #[command(flatten)]
    pub select: Select,
    /// Every signed-in patient (within --org, if given).
    #[arg(long)]
    pub all: bool,
}

#[derive(Subcommand, Debug)]
pub enum ConfigCmd {
    /// Print the config file's path.
    Path,
    /// Show the configuration.
    Show,
    /// Set a value.
    #[command(subcommand)]
    Set(SetCmd),
    /// Remove a value.
    #[command(subcommand)]
    Unset(UnsetCmd),
}

#[derive(Subcommand, Debug)]
pub enum SetCmd {
    /// The app's client id from athenahealth's Developer Portal, per environment.
    ClientId {
        #[arg(value_name = "CLIENT_ID")]
        id: String,
        #[arg(long, value_enum)]
        env: Environment,
    },
    /// The loopback ports registered as redirect URIs, tried in order (default 47816,47817).
    RedirectPorts {
        #[arg(value_name = "PORTS")]
        ports: String,
    },
    /// The SMART scope spelling sign-ins ask in: v2 (default, patient/<Type>.rs), or v1
    /// (patient/<Type>.read) for an app registered with SMART V1 scopes only.
    ScopeVersion {
        #[arg(value_enum, value_name = "VERSION")]
        version: config::ScopeSpelling,
    },
    /// Add or change a practice profile.
    Practice(PracticeArgs),
}

#[derive(Args, Debug)]
pub struct PracticeArgs {
    /// The profile's name: 1 to 40 of a-z, 0-9 and -.
    #[arg(value_name = "SLUG")]
    pub slug: String,
    /// A display name.
    #[arg(long)]
    pub name: Option<String>,
    #[arg(long, value_enum)]
    pub env: Option<Environment>,
    /// athenaOne practice id (`orgs search` shows it).
    #[arg(long, value_name = "ID")]
    pub practice_id: Option<String>,
    /// Patient-portal brand id.
    #[arg(long, value_name = "ID")]
    pub brand_id: Option<String>,
    /// Chart sharing group id.
    #[arg(long, value_name = "ID")]
    pub csg_id: Option<String>,
    /// The practice's patient portal host, for reference.
    #[arg(long, value_name = "HOST")]
    pub portal_host: Option<String>,
    /// A FHIR base URL in full (required for --env custom).
    #[arg(long, value_name = "URL")]
    pub fhir_base: Option<String>,
    /// A client id for this profile alone.
    #[arg(long, value_name = "CLIENT_ID")]
    pub client_id: Option<String>,
}

#[derive(Subcommand, Debug)]
pub enum UnsetCmd {
    ClientId {
        #[arg(long, value_enum)]
        env: Environment,
    },
    RedirectPorts,
    ScopeVersion,
    Practice {
        #[arg(value_name = "SLUG")]
        slug: String,
    },
}

#[derive(Subcommand, Debug)]
pub enum OrgsCmd {
    /// The practice profiles `--org` can name.
    #[command(visible_alias = "ls")]
    List,
    /// Search the cached directory of athenahealth practices by name, city, state, ZIP or id.
    ///
    /// Each match's `id` is the directory's `<practice>-<brand>-<csg>` key,
    /// not a profile `--org` can name: save one with `config set practice
    /// <SLUG> --practice-id <P> --brand-id <B> --csg-id <C>`.
    Search {
        /// Words that must all appear in the name, city, state, ZIP or ids
        #[arg(value_name = "TEXT", required = true)]
        text: Vec<String>,
        /// The most matches to show
        #[arg(long, value_name = "N", default_value_t = 25)]
        limit: usize,
    },
    /// Download athenahealth's practice directory (about 135 MB) into the local cache.
    Refresh {
        #[arg(long, hide = true, default_value = directory::DIRECTORY_URL)]
        url: String,
    },
}

#[derive(Subcommand, Debug)]
pub enum PatientsCmd {
    /// The signed-in patients, from the local index (no keychain, no network).
    #[command(visible_alias = "ls")]
    List {
        /// Only the patients signed in at this practice profile
        #[arg(long, value_name = "ORG")]
        org: Option<String>,
    },
}

#[derive(Subcommand, Debug)]
pub enum RecordsCmd {
    /// Write every resource the sign-in can read as records-stream/v1.
    Export(ExportCmd),
}

#[derive(Args, Debug)]
pub struct ExportCmd {
    #[command(flatten)]
    pub select: Select,
    /// Only resources updated on or after this day.
    #[arg(long, value_name = "YYYY-MM-DD")]
    pub since: Option<String>,
    /// Write the stream to stdout, for `medrec import --from athena`.
    #[arg(long, conflicts_with = "out")]
    pub ndjson: bool,
    /// Write the stream to DIR/records.ndjson and print records-export/v1:
    /// the sandbox and test servers only. A run cut short writes
    /// DIR/records.incomplete.ndjson and keeps the last complete export.
    #[arg(short = 'o', long = "out", value_name = "DIR")]
    pub out: Option<PathBuf>,
}

#[derive(Subcommand, Debug)]
pub enum DocumentsCmd {
    /// The patient's documents, newest first (document-list/v1).
    #[command(visible_alias = "ls")]
    List {
        #[command(flatten)]
        select: Select,
        #[command(flatten)]
        range: RangeArgs,
    },
    /// Save one document (document-download/v1), or all of them with --all
    /// (document-download-batch/v1).
    Download {
        /// The id `documents list` shows.
        #[arg(
            value_name = "ID",
            required_unless_present = "all",
            conflicts_with = "all"
        )]
        id: Option<String>,
        /// Every document, into the directory -o names.
        #[arg(long)]
        all: bool,
        /// Where to write: a file (its directory must exist), or a directory to
        /// write into; end it with / to have athena create the directory.
        #[arg(short = 'o', long = "out", value_name = "PATH")]
        out: PathBuf,
        #[command(flatten)]
        select: Select,
        #[command(flatten)]
        range: RangeArgs,
    },
}

#[derive(Args, Debug)]
pub struct ApiCmd {
    /// GET only: athena is read-only.
    #[arg(value_name = "METHOD")]
    pub method: String,
    /// A path under the FHIR base (`Patient/<id>`), or a URL on its host.
    #[arg(value_name = "PATH")]
    pub path: String,
    #[command(flatten)]
    pub select: Select,
}

/// The lock beside the session index that every write of it holds.
const INDEX_LOCK: &str = ".sessions.lock";

/// Paths, output mode and the profile flag, shared by every handler.
struct Ctx {
    json: bool,
    quiet: bool,
    store: Arc<ConfigStore>,
    /// `--profile`, unchecked.
    profile: Option<String>,
    /// One vault per process, so its key is read from the keychain once.
    vault: OnceCell<Arc<Vault>>,
    outside: Outside,
}

/// What athena changes outside its config's directory and its vault. A test
/// has its own, so none reaches the owner's keychain, lock or browser.
struct Outside {
    /// The sign-ins from before the vault, an item each.
    keychain: Arc<dyn KeyStore>,
    /// The refresh lock's file, when it is not `~/.config/athena`'s.
    lock: Option<PathBuf>,
    forget_browser: fn(&StorageName) -> Result<bool, CliError>,
    /// The browser profiles kept here, whoever's they are.
    named_browsers: fn() -> Result<Vec<StorageName>, CliError>,
}

impl Outside {
    fn owners() -> Self {
        Outside {
            keychain: Arc::new(session::credential_store()),
            lock: None,
            forget_browser,
            named_browsers,
        }
    }
}

impl Ctx {
    /// The login profile this command runs as: `--profile`, which must be
    /// configured. Exit 2 otherwise, before any keychain read or request.
    fn profile(&self, config: &Config) -> Result<StoredProfile, CliError> {
        require_profile(
            self.profile.as_deref(),
            &config.profiles,
            BIN,
            EarlierSignIns::Migrate("--org <ORG> --patient <ID>"),
        )
    }

    fn vault(&self) -> Result<Arc<Vault>, CliError> {
        if let Some(vault) = self.vault.get() {
            return Ok(vault.clone());
        }
        let vault = session::vault(&self.state_dir()?)?;
        Ok(self.vault.get_or_init(|| vault).clone())
    }

    fn lock(&self) -> Result<RefreshLock, CliError> {
        match &self.outside.lock {
            Some(path) => Ok(RefreshLock::at(path)),
            None => RefreshLock::for_binary(BIN),
        }
    }

    /// `profile`'s sign-ins in the vault.
    fn sessions(&self, profile: &StoredProfile) -> Result<Store, CliError> {
        let config = self.store.clone();
        Ok(session::profile_store(
            self.vault()?,
            profile.clone(),
            config,
        ))
    }

    /// Change the session index as it is on disk now: read, change and
    /// write it under a lock of its own, so a sign-in, relabel or sign-out in
    /// another process meanwhile stands. Nothing is written when `change`
    /// fails.
    fn update_index<R>(
        &self,
        change: impl FnOnce(&mut SessionIndex) -> Result<R, CliError>,
    ) -> Result<R, CliError> {
        let dir = self.state_dir()?;
        RefreshLock::at(dir.join(INDEX_LOCK)).hold(|| {
            let mut index = SessionIndex::load_in(&dir)?;
            let result = change(&mut index)?;
            index.save(&dir.join(session::INDEX_FILE))?;
            Ok(result)
        })
    }

    fn config_path(&self) -> Result<PathBuf, CliError> {
        self.store.path()
    }

    fn state_dir(&self) -> Result<PathBuf, CliError> {
        let path = self.config_path()?;
        Ok(path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from(".")))
    }

    #[cfg(test)]
    fn sessions_path(&self) -> Result<PathBuf, CliError> {
        Ok(self.state_dir()?.join(session::INDEX_FILE))
    }

    fn directory_path(&self) -> Result<PathBuf, CliError> {
        Ok(self.state_dir()?.join("directory.json"))
    }

    fn load(&self) -> Result<Config, CliError> {
        self.store.load()
    }

    fn profiles(&self) -> Result<Profiles, CliError> {
        Ok(self.load()?.profiles)
    }

    /// Change the config as it is on disk now. `ConfigStore` writes it
    /// readable by the owner alone (it names the household's practices), and
    /// with the key that keeps an athena from before storage names out.
    fn update<R>(
        &self,
        change: impl FnOnce(&mut Config) -> Result<R, CliError>,
    ) -> Result<R, CliError> {
        self.store.update(change)
    }

    fn index(&self) -> Result<SessionIndex, CliError> {
        SessionIndex::load_in(&self.state_dir()?)
    }

    fn note(&self, message: impl AsRef<str>) {
        if !self.quiet {
            eprintln!("{}", message.as_ref());
        }
    }
}

/// Parse, run, and exit with the contract's code.
pub fn main() {
    let cli = Cli::parse();
    let json = cli.common.json;
    // An export that fails before its stream began: after the line people
    // read, its `--json` document as stderr's last line, for medrec to read
    // its reason (medical-common v0.6.20). One that failed after the header
    // ended its stream and exited already.
    let ndjson = matches!(&cli.command, Command::Records(RecordsCmd::Export(a)) if a.ndjson)
        || matches!(&cli.command, Command::Billing(BillingCmd::Export(_)));
    match run(cli) {
        Ok(0) => {}
        Ok(code) => std::process::exit(code),
        // With `--json` too: stdout is the stream's alone, as the handler
        // keeps it, so the document goes to stderr all the same.
        Err(e) if ndjson => std::process::exit(pk_med_records::fail_before_header(&e)),
        Err(e) => std::process::exit(output::fail(&e, json)),
    }
}

/// The command; `Ok` with the exit code a report gave (`auth key`, whose
/// report is printed already).
pub fn run(cli: Cli) -> Result<i32, CliError> {
    if let Some(path) = &cli.config {
        if path.as_os_str().is_empty() {
            return Err(CliError::Usage("--config needs a path".into()));
        }
    }
    let ctx = Ctx {
        json: cli.common.json,
        quiet: cli.common.quiet,
        store: Arc::new(ConfigStore::new(BIN).with_override(cli.config.clone())),
        profile: cli.profile.profile.clone(),
        vault: OnceCell::new(),
        outside: Outside::owners(),
    };
    let uses_no_sign_in = match &cli.command {
        Command::Auth(AuthCmd::Key(_)) => Some("auth key"),
        Command::Auth(AuthCmd::Reset { .. }) => Some("auth reset"),
        Command::Auth(_)
        | Command::Patients(_)
        | Command::Records(_)
        | Command::Documents(_)
        | Command::Api(_) => None,
        Command::Profiles(_) => Some("profiles"),
        Command::Config(_) => Some("config"),
        Command::Orgs(_) => Some("orgs"),
        Command::Billing(_) => Some("billing"),
        Command::SelfUpdate(_) => Some("self-update"),
        Command::Completions { .. } => Some("completions"),
        Command::Registration(_) => Some("registration"),
        Command::Info => Some("info"),
    };
    if let Some(command) = uses_no_sign_in {
        refuse_profile(ctx.profile.as_deref(), BIN, command)?;
    }
    let done = match cli.command {
        Command::Auth(AuthCmd::Login(args)) => auth_login(&ctx, args),
        Command::Auth(AuthCmd::Status(select)) => auth_status(&ctx, &select),
        Command::Auth(AuthCmd::Logout(args)) => auth_logout(&ctx, args),
        Command::Auth(AuthCmd::Relabel(args)) => auth_relabel(&ctx, args),
        Command::Auth(AuthCmd::Key(args)) => {
            let check = ctx.vault()?.check_key(&args)?;
            return Ok(check.map_failure(session::lost_key).emit(ctx.json));
        }
        Command::Auth(AuthCmd::Reset { force }) => {
            let what = "remove every --config's sign-ins and the vault's key";
            confirm::require_confirmable(force, cli.common.interactive(), what)?;
            if !force {
                confirm::confirm(force, &reset_question(&ctx))?;
            }
            auth_reset(&ctx)
        }
        Command::Profiles(cmd) => profiles_cmd(&ctx, &cli.common, cmd),
        Command::Config(cmd) => config_cmd(&ctx, cmd),
        Command::Orgs(cmd) => orgs(&ctx, cmd),
        Command::Patients(PatientsCmd::List { org }) => patients_list(&ctx, org.as_deref()),
        Command::Records(RecordsCmd::Export(args)) => records_export(&ctx, args),
        Command::Documents(cmd) => documents_cmd(&ctx, cmd),
        Command::Billing(cmd) => billing_cmd(&ctx, cmd),
        Command::Api(args) => api(&ctx, args),
        Command::SelfUpdate(args) => Updater {
            repo: REPO.into(),
            binary: BIN.into(),
            target: env!("BUILD_TARGET").into(),
            current: VERSION.into(),
        }
        .run(&args, ctx.json, ctx.quiet),
        Command::Completions { shell } => {
            clap_complete::generate(shell, &mut Cli::command(), BIN, &mut std::io::stdout());
            Ok(())
        }
        Command::Registration(args) => registration_cmd(&ctx, &args),
        Command::Info => info(&ctx),
    };
    done.map(|()| 0)
}

fn billing_open_cmd(ctx: &Ctx, args: BillingOpenCmd) -> Result<(), CliError> {
    use std::io::IsTerminal;
    let folder = match args.downloads {
        Some(dir) => dir,
        None => std::env::var_os("HOME")
            .filter(|h| !h.is_empty())
            .map(|h| PathBuf::from(h).join("Downloads"))
            .ok_or_else(|| CliError::Usage("$HOME is not set: pass --downloads <DIR>".into()))?,
    };
    let downloads = billing_open::Downloads::watch(&folder, std::time::Duration::from_secs(1))?;
    billing::check_pdftotext()?;
    let raw = if std::io::stdin().is_terminal() {
        pk_cli_secrets::Secret::prompt("Statement code (not shown)")?
    } else {
        pk_cli_secrets::read_stdin()?
    };
    let code = billing_open::Code::parse(&raw)?;
    drop(raw);
    let (file, page) = billing_open::run(
        code,
        &billing_open::default_browser,
        &downloads,
        std::time::Duration::from_secs(args.timeout),
        &mut |line| eprintln!("{line}"),
    )?;
    eprintln!(
        "The saved PDF has the statement's code in its footer, which opens the bill with no \
         sign-in: keep it private."
    );
    if ctx.json {
        let mut v = page.json();
        v["file"] = file.display().to_string().into();
        output::json(&v);
    } else {
        print!("{}", page.text());
        println!("\nSaved page: {}", file.display());
    }
    Ok(())
}

fn billing_cmd(ctx: &Ctx, cmd: BillingCmd) -> Result<(), CliError> {
    let args = match cmd {
        BillingCmd::Open(args) => return billing_open_cmd(ctx, args),
        BillingCmd::Show { file } => {
            let (_, page) = billing::read(&file)?;
            if ctx.json {
                output::json(&page.json());
            } else {
                print!("{}", page.text());
            }
            return Ok(());
        }
        BillingCmd::Export(args) => args,
    };
    if ctx.json {
        return Err(CliError::Usage(
            "--json and --ndjson are exclusive: the stream is the output".into(),
        ));
    }
    let (bytes, page) = billing::read(&args.file)?;
    let page = page.bill()?;
    let (patient, _) = page.select(args.patient.as_deref())?;
    let plan = match &args.plan {
        Some(path) => {
            let plan = billing::read(path)?.1.plan()?;
            plan.check_against(&page)?;
            Some(plan)
        }
        None => None,
    };
    let header = page.header(&patient, now_rfc3339());
    let file = args.include_page.then_some(bytes.as_slice());
    let out = BufWriter::new(std::io::stdout().lock());
    let written = export::write_stream(out, &header, now_rfc3339, |w| {
        page.export(w, &patient, file, plan.as_ref())
    });
    // The header is out, or stdout is gone: the stream has ended either way.
    if let Err(e) = written.and_then(|(_, error)| error.map_or(Ok(()), Err)) {
        eprintln!("error: {e}");
        std::process::exit(e.exit_code());
    }
    Ok(())
}

fn registration_cmd(ctx: &Ctx, args: &RegistrationArgs) -> Result<(), CliError> {
    // The command that explains setup works even when the configuration
    // does not: it falls back to the default redirect ports, and says so.
    let config = ctx.load().unwrap_or_else(|e| {
        eprintln!(
            "warning: the configuration could not be read ({}); showing the default redirect ports",
            e.message()
        );
        Config::default()
    });
    let form = registration::form(&config, args.env.into());
    if ctx.json {
        output::json(&serde_json::to_value(&form).unwrap_or(Value::Null));
    } else {
        print!("{}", form.text());
    }
    Ok(())
}

fn info(ctx: &Ctx) -> Result<(), CliError> {
    let info = CliInfo::new(
        BIN,
        VERSION,
        &format!("https://github.com/{REPO}"),
        AuthInfo {
            required: true,
            method: "browser-session".into(),
            login_hint: Some(
                "athena --profile <NAME> auth login --org <ORG> [--label <LABEL>]".into(),
            ),
        },
        &[
            "orgs",
            "profiles",
            "auth",
            "patients",
            "records",
            "documents",
            "billing",
            "api",
            pk_med_records::LOGIN_PROFILES,
            pk_med_records::REGISTRATION,
        ],
    )
    .with_profiles(&["health-records/v1", pk_cli_documents::PROFILE])
    .with_build(pk_cli_core::build_info!());
    // A configuration that does not parse leaves `clients` out, with a
    // warning, rather than failing discovery or guessing. `with_clients`
    // fails only when cli-common's DTO grows a `clients` of its own
    // (medical-common DESIGN §3.8), which a test then catches.
    let value = match ctx.load() {
        Ok(config) => registration::with_clients(&info, &config)?,
        Err(e) => {
            eprintln!(
                "warning: the configuration could not be read ({}); `clients` is left out",
                e.message()
            );
            serde_json::to_value(&info).unwrap_or(Value::Null)
        }
    };
    // Always JSON: `info` is for machines (SPEC v1 §1.6).
    output::json(&value);
    Ok(())
}

// ---------------------------------------------------------------- auth

fn validate_label(flag: &str, label: &str) -> Result<(), CliError> {
    let ok = !label.is_empty()
        && label.len() <= 40
        && label
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if ok {
        Ok(())
    } else {
        Err(CliError::Usage(format!(
            "{flag} takes 1 to 40 of letters, digits, - and _"
        )))
    }
}

fn auth_login(ctx: &Ctx, args: LoginCmd) -> Result<(), CliError> {
    config::validate_slug(&args.org)?;
    if let Some(label) = &args.label {
        validate_label("--label", label)?;
    }
    let config = ctx.load()?;
    let profile = ctx.profile(&config)?;
    let practice = config.practice(&args.org)?;
    let client_id = config.client_id_for(&practice)?;
    let ports = config.redirect_ports();

    let http = BlockingTransport::new()?;
    let lock = ctx.lock()?;
    let org_name = practice.display_name(&args.org);
    let request = login::Request {
        profile: profile.name().as_str(),
        org: &args.org,
        practice: &practice,
        org_name: &org_name,
        client_id: &client_id,
        ports: &ports,
        timeout: Duration::from_secs(args.timeout * 60),
        scope_version: config.scope_version(),
    };
    let store = ctx.sessions(&profile)?;
    // The vault's key, while failing costs nothing: without it the sign-in
    // could be neither stored nor compared with the one it replaces.
    session::sessions(&*ctx.vault()?, &profile, &ctx.store)
        .accounts()
        .map_err(session::lost_key)?;
    let issued = RefCell::new(None);
    let sign_in = || {
        let outcome = wait_for_sign_in(ctx, &args, &profile, &http, &request)?;
        *issued.borrow_mut() = Some(outcome.session.clone());
        Ok(outcome)
    };
    let keep = |outcome| keep_sign_in(ctx, &args, &practice, &profile, &*store, outcome);
    let kept = if args.no_browser {
        (|| {
            lock.before_signin()?;
            let outcome = sign_in()?;
            store_signin(&lock, || ctx.profiles(), &profile, |_| keep(outcome))
        })()
    } else {
        browser_signin(
            &lock,
            || ctx.profiles(),
            &profile,
            sign_in,
            |_, outcome| keep(outcome),
            ctx.outside.forget_browser,
        )
    };
    let kept = kept.map_err(|e| not_kept(&http, issued.take(), e))?;
    let (replaced_revoked, login_matches) = settle(&http, &kept)?;
    let Kept {
        signed_in,
        mut entry,
        not_granted,
        ..
    } = kept;
    let patient = entry.patient.clone();
    let profile = profile.name();
    if !not_granted.is_empty() {
        eprintln!(
            "warning: athenahealth did not grant reading {}; each export reports them as \
             forbidden skips. To fix it, {}",
            not_granted.join(", "),
            login::scope_remedy(profile.as_str(), &args.org, config.scope_version())
        );
    }
    if login_matches == Some(false) {
        eprintln!(
            "warning: this sign-in came from another athenahealth login than profile \
             {profile}'s other sign-ins. If it is another person's, sign it out with `athena \
             --profile {profile} auth logout --org {org} --patient {patient}` and sign in in \
             their profile's window (`athena --profile <NAME> auth login --org {org}`).",
            org = entry.org
        );
    }

    // Prove the session with one read; the record itself is discarded.
    let live = Live::start_in(
        Some(profile.as_str()),
        store,
        lock,
        http.clone(),
        signed_in.clone(),
    )?;
    let client = Client::new(http, live)?;
    let verified = match client.read("Patient", &patient) {
        Ok(_) => true,
        Err(e) => {
            eprintln!(
                "warning: the sign-in is stored, but reading the patient failed ({}): {}",
                e.code(),
                e.message()
            );
            false
        }
    };
    let after = client.session();
    if renewed(&signed_in, &after) {
        entry.signin_expires_at = Some(rfc3339(session::signin_expires_at(&after)));
        note_renewal(ctx, &entry, &signed_in, &after);
    }

    let mut value = AuthLogin::stored(verified).to_json();
    if let Value::Object(map) = &mut value {
        map.insert("profile".into(), json!(profile.as_str()));
        map.insert("org".into(), json!(entry.org));
        map.insert("patient".into(), json!(entry.patient));
        if let Some(label) = &entry.label {
            map.insert("label".into(), json!(label));
        }
        if let Some(rel) = &entry.relationship {
            map.insert("relationship".into(), json!(rel));
        }
        map.insert("signin_expires_at".into(), json!(entry.signin_expires_at));
        map.insert("types_not_granted".into(), json!(not_granted));
        if let Some(matches) = login_matches {
            map.insert("login_matches_profile".into(), json!(matches));
        }
        if let Some(revoked) = replaced_revoked {
            map.insert("replaced".into(), json!({ "revoked": revoked }));
        }
    }
    if ctx.json {
        output::json(&value);
    } else {
        println!(
            "Signed in to {org_name} as profile {profile}: patient {}{}{}.",
            entry.patient,
            entry
                .label
                .as_deref()
                .map(|l| format!(" ({l})"))
                .unwrap_or_default(),
            match entry.relationship.as_deref() {
                Some("proxy") => ", as caregiver",
                _ => "",
            }
        );
        println!("Verified: {}", if verified { "yes" } else { "no" });
        if let Some(revoked) = replaced_revoked {
            println!(
                "Replaced: an earlier sign-in for this patient{}",
                if revoked {
                    ", its tokens revoked"
                } else {
                    "; its tokens could not be revoked and lapse on their own"
                }
            );
        }
        if let Some(at) = &entry.signin_expires_at {
            println!("Sign in again by: {at}");
        }
    }
    Ok(())
}

/// The error of a sign-in that was not stored, after revoking what
/// athenahealth `issued` to it: nothing else holds those tokens.
fn not_kept(http: &dyn crate::http::Http, issued: Option<SmartSession>, e: CliError) -> CliError {
    match issued {
        Some(new) if !logout::revoke_all(http, &new) => e.with_note(
            "athenahealth had signed you in already; that sign-in could not be revoked and \
             lapses on its own",
        ),
        _ => e,
    }
}

/// The browser's part of `auth login`: nothing is stored yet.
fn wait_for_sign_in(
    ctx: &Ctx,
    args: &LoginCmd,
    stored: &StoredProfile,
    http: &BlockingTransport,
    request: &login::Request<'_>,
) -> Result<login::Outcome, CliError> {
    let (profile, org_name) = (stored.name(), request.org_name);
    let pending = login::prepare(http, request)?;
    let url = pending.start_url();
    let window = if args.no_browser {
        eprintln!("Open {url} in a browser to sign in to {org_name} as profile {profile}.");
        None
    } else {
        ctx.note(format!(
            "Opening profile {profile}'s browser window to sign in to {org_name}."
        ));
        match SignInWindow::open_at(BIN, stored.storage(), &url, &[]) {
            Ok(window) => Some(window),
            Err(e) => {
                eprintln!(
                    "{e}; open {url} in a browser to sign in. A browser where another \
                     profile's login is signed in to athenahealth signs in as that login: \
                     use a private window."
                );
                None
            }
        }
    };
    let finished = pending.finish(http, unix_secs());
    // Chrome quits gracefully, so the profile keeps the cookies it received.
    drop(window);
    finished
}

/// A sign-in as it was stored.
struct Kept {
    signed_in: SmartSession,
    entry: SessionEntry,
    /// The sign-in it replaced, whose tokens are still live.
    previous: Option<SmartSession>,
    not_granted: Vec<&'static str>,
    /// Whether its login is the profile's other sign-ins' one, or why its
    /// index entry was not written. The vault has the sign-in either way.
    indexed: Result<Option<bool>, CliError>,
}

/// What is left of a sign-in once the lock is released: the tokens it
/// replaced are revoked first, since nothing else holds them any more, and
/// only then does a failed index write end the command. Whether they were
/// revoked, and [`Kept::indexed`].
fn settle(
    http: &dyn crate::http::Http,
    kept: &Kept,
) -> Result<(Option<bool>, Option<bool>), CliError> {
    let revoked = kept
        .previous
        .as_ref()
        .and_then(|old| logout::revoke_replaced(http, &kept.signed_in, old));
    match &kept.indexed {
        Ok(matches) => Ok((revoked, *matches)),
        Err(e) => Err(e.clone().with_note(
            "the sign-in is in the vault, but athena's list of sign-ins was not updated; sign in \
             again once it can be",
        )),
    }
}

/// Store a sign-in and its index entry, with the refresh lock held.
fn keep_sign_in(
    ctx: &Ctx,
    args: &LoginCmd,
    practice: &Practice,
    profile: &StoredProfile,
    store: &dyn SessionStore,
    outcome: login::Outcome,
) -> Result<Kept, CliError> {
    let signed_in = outcome.session;
    let previous = login::store_replacing(store, &signed_in)?;
    let entry = SessionEntry {
        storage: Some(profile.storage().clone()),
        org: args.org.clone(),
        patient: signed_in.patient.clone().unwrap_or_default(),
        label: args.label.clone(),
        relationship: outcome.relationship.map(str::to_string),
        environment: practice.environment,
        fhir_base: signed_in.fhir_base.clone(),
        stored_at: dates::fmt_rfc3339(unix_now()),
        signin_expires_at: Some(rfc3339(session::signin_expires_at(&signed_in))),
        login: session::login_fingerprint(&signed_in),
    };
    let indexed = ctx.update_index(|index| {
        let matches = login_matches_profile(index, &entry);
        // A sign-in that keeps the label of another patient at this practice
        // in this profile takes it over.
        if let Some(label) = &entry.label {
            for other in index.sessions.iter_mut() {
                if other.storage == entry.storage
                    && other.org == entry.org
                    && other.patient != entry.patient
                    && other.label.as_deref() == Some(label)
                {
                    other.label = None;
                }
            }
        }
        index.upsert(entry.clone());
        Ok(matches)
    });
    Ok(Kept {
        signed_in,
        entry,
        previous,
        not_granted: outcome.not_granted,
        indexed,
    })
}

/// The kept browser profile, which a hermetic run leaves alone.
fn forget_browser(storage: &StorageName) -> Result<bool, CliError> {
    if session::hermetic() {
        return Ok(false);
    }
    Ok(pk_cli_browser::forget_named_profile(BIN, storage)?)
}

/// The kept browser profiles, which a hermetic run does not look at.
fn named_browsers() -> Result<Vec<StorageName>, CliError> {
    if session::hermetic() {
        return Ok(Vec::new());
    }
    Ok(pk_cli_browser::named_profiles(BIN)?)
}

/// Whether `entry`'s login is the one `index`'s other sign-ins in its
/// profile came from, in the same environment (an issuer of its own). `None`
/// when there is nothing to compare: no fingerprint, or no other sign-in
/// with one.
fn login_matches_profile(index: &SessionIndex, entry: &SessionEntry) -> Option<bool> {
    let login = entry.login.as_deref()?;
    let others: Vec<&str> = index
        .matching(entry.storage.as_ref(), None, None)
        .into_iter()
        .filter(|e| e.environment == entry.environment)
        .filter(|e| !(e.org == entry.org && e.patient == entry.patient))
        .filter_map(|e| e.login.as_deref())
        .collect();
    if others.is_empty() {
        None
    } else {
        Some(others.iter().all(|other| *other == login))
    }
}

fn auth_status(ctx: &Ctx, select: &Select) -> Result<(), CliError> {
    if let Some(org) = &select.org {
        config::validate_slug(org)?;
    }
    let config = ctx.load()?;
    let profile = ctx.profile(&config)?;
    let index = ctx.index()?;
    let entries = index.matching(
        Some(profile.storage()),
        select.patient.as_deref(),
        select.org.as_deref(),
    );
    let now = unix_secs();
    let store = ctx.sessions(&profile)?;
    let profile = profile.name();
    let (sessions, any_usable) = sign_in_rows(&*store, &entries, now)?;
    let mut status = AuthStatus::new(true, any_usable, AuthMethod::BrowserSession);
    status.credential_in_keychain =
        Some(sessions.iter().any(|s| s["credential_in_keychain"] == true));
    status.session_valid = Some(any_usable);
    let unassigned = index.unassigned();
    if unassigned > 0 {
        ctx.note(unassigned_note(unassigned));
    }
    if ctx.json {
        let mut value = registration::with_clients(&status.to_json(), &config)?;
        if let Value::Object(map) = &mut value {
            map.insert("profile".into(), json!(profile.as_str()));
            map.insert("sessions".into(), Value::Array(sessions));
            if unassigned > 0 {
                map.insert("sign_ins_in_no_profile".into(), json!(unassigned));
            }
        }
        output::json(&value);
    } else {
        status.render();
        println!("Profile:       {profile}");
        for line in registration::status_lines(&config) {
            // medical-common's line starts "client (production): "; a
            // wording it changes is printed as it comes.
            match line.strip_prefix("client ") {
                Some(rest) => println!("Client {rest}"),
                None => println!("{line}"),
            }
        }
        if sessions.is_empty() {
            println!(
                "Patients:      none signed in (athena --profile {profile} auth login --org <ORG>)"
            );
        } else {
            println!();
            output::table(&output::table_view(
                &sessions,
                &[
                    "org",
                    "patient",
                    "label",
                    "relationship",
                    "usable",
                    "signin_expires_at",
                ],
            ));
        }
    }
    Ok(())
}

/// `auth status`'s row for each sign-in, and whether any is usable. One that is
/// damaged, or that a newer athena stored, has its `error` in its own row. A
/// keychain that did not give the key, or a lost one, is the command's error: no
/// sign-in of any profile reads then, and none is signed out.
fn sign_in_rows(
    store: &dyn SessionStore,
    entries: &[&SessionEntry],
    now: u64,
) -> Result<(Vec<Value>, bool), CliError> {
    let mut sessions = Vec::new();
    let mut any_usable = false;
    for entry in entries {
        let mut row = Map::new();
        row.insert("org".into(), json!(entry.org));
        row.insert("patient".into(), json!(entry.patient));
        if let Some(label) = &entry.label {
            row.insert("label".into(), json!(label));
        }
        if let Some(rel) = &entry.relationship {
            row.insert("relationship".into(), json!(rel));
        }
        row.insert("environment".into(), json!(entry.environment));
        if let Some(login) = &entry.login {
            row.insert("login".into(), json!(login));
        }
        let unread = match store.held(&entry.key()) {
            Ok(Held::Is(stored)) => {
                any_usable |= stored_columns(&mut row, &stored, now);
                None
            }
            Ok(Held::Nothing) => {
                row.insert("credential_in_keychain".into(), json!(false));
                row.insert("usable".into(), json!(false));
                None
            }
            // No sign-in of any profile reads: never shown as signed out.
            Ok(Held::Lost(e)) if e.reason() == Some(KEY_UNUSABLE) => return Err(e),
            // This one only, as one a newer athena stored.
            Ok(Held::Lost(e)) => Some(e),
            Err(e) if e.remedy() == Some(pk_med_smart::remedy::UPDATE) => Some(e),
            // The keychain did not give the key.
            Err(e) => return Err(e),
        };
        match unread {
            None => {}
            Some(e) => {
                row.insert("usable".into(), json!(false));
                row.insert("error".into(), json!(e.code()));
                eprintln!(
                    "warning: reading the sign-in of {} at {} failed: {}",
                    entry.patient,
                    entry.org,
                    e.message()
                );
            }
        }
        sessions.push(Value::Object(row));
    }
    Ok((sessions, any_usable))
}

/// The columns `auth status` shows for a stored sign-in, and whether it is
/// usable. Its client id appears by its last four characters only.
fn stored_columns(row: &mut Map<String, Value>, stored: &SmartSession, now: u64) -> bool {
    let usable = session::usable(stored, now);
    row.insert("credential_in_keychain".into(), json!(true));
    row.insert("usable".into(), json!(usable));
    if let Some(tail) = registration::ends_with(&stored.client_id) {
        row.insert("client_id_ends_with".into(), json!(tail));
    }
    row.insert(
        "refresh_token".into(),
        json!(stored.tokens.refresh_token.is_some()),
    );
    row.insert(
        "access_expires_at".into(),
        json!(stored.tokens.expires_at.map(rfc3339)),
    );
    row.insert(
        "signin_expires_at".into(),
        json!(rfc3339(session::signin_expires_at(stored))),
    );
    if let Some(at) = stored.refused_at {
        row.insert("refused_at".into(), json!(rfc3339(at)));
    }
    usable
}

/// What `auth reset` asks. One vault serves every `--config`, so it names how
/// many entries no profile of this one has, when the vault can be listed
/// without a keychain dialog; its key is often the reason for the reset.
fn reset_question(ctx: &Ctx) -> String {
    let quietly = LeftoversArgs {
        no_dialog: true,
        ..Default::default()
    };
    let others = (|| {
        let mut found = Leftovers::new(BIN, &ctx.profiles()?)?;
        vault_leftovers(&*ctx.vault()?, &quietly, &[], &mut found)?;
        let left = found.list().leftovers;
        Ok::<usize, CliError>(left.iter().map(|l| l.entries).sum())
    })();
    let others = match others {
        Ok(0) | Err(_) => String::new(),
        Ok(1) => ", 1 of them of no profile in this config".into(),
        Ok(n) => format!(", {n} of them of no profile in this config"),
    };
    format!(
        "Remove every sign-in in athena's vault{others}, and the vault's key? Every --config \
         shares the vault. No token is revoked, and each person signs in again after"
    )
}

/// `auth reset`: every sign-in in the vault, its key and their index rows,
/// the way out of a lost key. Nothing is revoked: with the key lost no token
/// can be read. The vault goes first, so a reset that stopped partway is
/// finished by another.
fn auth_reset(ctx: &Ctx) -> Result<(), CliError> {
    let v = reset_done(ctx)?;
    if ctx.json {
        output::json(&v);
    } else {
        println!("{}", reset_text(&v));
    }
    Ok(())
}

/// What `auth reset` prints without `--json`: the count, then the remedy, or
/// the sign-in command when the document has none (nothing listed a sign-in).
fn reset_text(v: &Value) -> String {
    let next = match v["remedy"].as_str() {
        Some(r) => capitalised(r),
        None => format!("Sign in again with `{BIN} --profile <NAME> auth login --org <ORG>`."),
    };
    format!(
        "Removed {} sign-ins and the vault's key. Their tokens were not revoked: each lapses 90 \
         days after its last use.\n{next}",
        v["entries_removed"]
    )
}

/// `s` with its first letter upper case, whatever its width in bytes.
fn capitalised(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// The reset itself, and its `auth-reset/v1` document.
fn reset_done(ctx: &Ctx) -> Result<Value, CliError> {
    let vault = ctx.vault()?;
    // Who signs in again, and at which practice: the profiles of this config
    // whose sign-ins the index lists, read before it is reset.
    let again = sign_in_again(ctx);
    let removed = ctx.lock()?.forget(|| {
        let removed = vault.clear()?;
        ctx.update_index(|index| Ok(index.reset()))?;
        Ok(removed)
    })?;
    // The family's `auth-reset/v1` (cli-common DESIGN §2.5); `sign_ins_removed`
    // is v0.8's name for the count, deprecated, and goes at the next minor.
    let mut v = json!({
        "schema": "auth-reset/v1",
        "entries_removed": removed,
        "sign_ins_removed": removed,
        "ended_at_provider": false,
    });
    match again {
        Ok(again) if again.is_empty() => {}
        Ok(again) => v["remedy"] = format!("sign in again: {}", again.join(", ")).into(),
        // Who signed in is not known: the remedy says so, and why.
        Err(e) => {
            v["remedy"] = format!(
                "sign in again with `{BIN} --profile <NAME> auth login --org <ORG>` for each \
                 profile that had a sign-in; which ones is not known, since this config or its \
                 sign-in index did not read: {e}"
            )
            .into()
        }
    }
    Ok(v)
}

/// The sign-in command of each profile of this config and practice that the
/// index lists a sign-in for, once each; the error when the config or the
/// index does not read.
fn sign_in_again(ctx: &Ctx) -> Result<Vec<String>, CliError> {
    let profiles = ctx.profiles()?;
    let index = ctx.index()?;
    let mut again = std::collections::BTreeSet::new();
    for name in profiles.names() {
        let Ok(stored) = profiles.stored(name) else {
            continue;
        };
        for entry in index.matching(Some(stored.storage()), None, None) {
            again.insert(format!(
                "`{BIN} --profile {name} auth login --org {}`",
                entry.org
            ));
        }
    }
    Ok(again.into_iter().collect())
}

fn auth_relabel(ctx: &Ctx, args: RelabelCmd) -> Result<(), CliError> {
    config::validate_slug(&args.org)?;
    validate_label("--from", &args.from)?;
    validate_label("--to", &args.to)?;
    let profile = ctx.profile(&ctx.load()?)?;
    let entry =
        ctx.update_index(|index| index.relabel(&profile, &args.org, &args.from, &args.to))?;
    let value = json!({
        "schema": "auth-relabel/v1",
        "profile": profile.name().as_str(),
        "org": entry.org,
        "patient": entry.patient,
        "from": args.from,
        "to": args.to,
    });
    if ctx.json {
        output::json(&value);
    } else {
        println!(
            "Relabelled {} at {}: {} is now {}.",
            entry.patient, entry.org, args.from, args.to
        );
    }
    Ok(())
}

fn auth_logout(ctx: &Ctx, args: LogoutCmd) -> Result<(), CliError> {
    if let Some(org) = &args.select.org {
        config::validate_slug(org)?;
    }
    let stored = ctx.profile(&ctx.load()?)?;
    let profile = stored.name();
    let chosen: Vec<SessionEntry> = ctx
        .index()?
        .matching(
            Some(stored.storage()),
            args.select.patient.as_deref(),
            args.select.org.as_deref(),
        )
        .into_iter()
        .cloned()
        .collect();
    if chosen.is_empty() {
        return Err(CliError::NotFound(format!(
            "no signed-in patient in profile `{profile}` matches"
        ))
        .with_remedy(format!(
            "list them with `athena --profile {profile} patients list`"
        )));
    }
    if chosen.len() > 1 && !args.all {
        return Err(CliError::Usage(format!(
            "{} signed-in patients match: name one with --patient (and --org), or pass --all",
            chosen.len()
        )));
    }
    let http = BlockingTransport::new()?;
    let store = ctx.sessions(&stored)?;
    let lock = ctx.lock()?;
    let mut done = Vec::new();
    let mut incomplete = Vec::new();
    // The first v0.2.x item that could not be removed: the command ends with
    // its code once its one document is out.
    let mut left_behind: Option<CliError> = None;
    for entry in chosen {
        let result = logout::sign_out(
            &http,
            &lock,
            &*store,
            &*ctx.outside.keychain,
            &entry.org,
            &entry.patient,
        )?;
        let mut row = json!({
            "org": entry.org,
            "patient": entry.patient,
            "label": entry.label,
            "credential_removed": result.credential_removed,
            "revoked": result.revoked,
        });
        match result.left_behind {
            None => {
                drop_row(ctx, &lock, &*store, &stored, &entry)?;
                done.push(row);
            }
            Some(e) => {
                // The patient stays in the index, so a second `auth logout`
                // retries the item.
                eprintln!(
                    "warning: {}. Run `athena --profile {profile} auth logout` again and allow \
                     the Keychain prompt, or remove it with `security delete-generic-password \
                     -s {} -a <org>/<patient>`",
                    e.message(),
                    session::service()
                );
                row["error"] = json!({"code": e.code(), "message": e.message()});
                incomplete.push(row);
                left_behind.get_or_insert(e);
            }
        }
    }
    if ctx.json {
        output::json(&json!({
            "schema": "auth-logout/v1",
            "profile": profile.as_str(),
            "signed_out": done,
            "incomplete": incomplete,
        }));
    } else {
        for row in &done {
            println!(
                "Signed out {} at {}{}.",
                row["patient"].as_str().unwrap_or_default(),
                row["org"].as_str().unwrap_or_default(),
                if row["revoked"] == true {
                    " (tokens revoked)"
                } else {
                    ""
                }
            );
        }
        for row in &incomplete {
            println!(
                "Did not finish signing out {} at {}: its v0.2.x sign-in is still in the \
                 Keychain. Run `athena --profile {profile} auth logout` again.",
                row["patient"].as_str().unwrap_or_default(),
                row["org"].as_str().unwrap_or_default(),
            );
        }
    }
    if let Some(e) = left_behind {
        std::process::exit(e.exit_code());
    }
    Ok(())
}

/// Take the index row of a sign-in that `auth logout` deleted, under the
/// refresh lock. One that was stored for the patient since keeps the row: a
/// sign-in that no row names is one `auth logout` does not find.
fn drop_row(
    ctx: &Ctx,
    lock: &RefreshLock,
    store: &dyn SessionStore,
    profile: &StoredProfile,
    entry: &SessionEntry,
) -> Result<(), CliError> {
    lock.hold(|| {
        if !matches!(store.held(&entry.key())?, Held::Nothing) {
            return Ok(());
        }
        ctx.update_index(|index| {
            index.remove(Some(profile.storage()), &entry.org, &entry.patient);
            Ok(())
        })
    })
}

// ---------------------------------------------------------------- profiles

fn profiles_cmd(ctx: &Ctx, common: &CommonArgs, cmd: ProfilesCmd) -> Result<(), CliError> {
    match cmd {
        // With the sign-ins from before v0.4.0, which `migrate` moves.
        ProfilesCmd::Shared(ProfilesWithoutAdopt::List) => profiles_list(ctx),
        ProfilesCmd::Shared(cmd) => {
            run_without_adopt(&cmd, &Host(ctx, &BlockingTransport::new()?), common)
        }
        ProfilesCmd::Migrate(args) => profiles_migrate(ctx, args),
    }
}

/// What athena keeps for a profile: vault entries, index rows and a browser
/// profile, each under its storage name. A removal revokes through the HTTP
/// client.
struct Host<'a>(&'a Ctx, &'a dyn crate::http::Http);

impl ProfileHost for Host<'_> {
    type Help = Help;

    fn bin(&self) -> &str {
        BIN
    }

    fn load(&self) -> Result<Profiles, CliError> {
        self.0.profiles()
    }

    fn save(&self, profiles: &Profiles) -> Result<(), CliError> {
        self.0.update(|config| {
            config.profiles = profiles.clone();
            Ok(())
        })
    }

    fn update(&self, change: Change<'_>) -> Result<(), CliError> {
        let store = &self.0.store;
        update_in(store, |config: &mut Config| &mut config.profiles, change)
    }

    /// Each sign-in is revoked and deleted first, as `auth logout` does it.
    /// Whatever can refuse does so before that, with everything in place: the
    /// vault's key (the entries' names are sealed with it, so a lost one
    /// needs `auth reset`), a move that has to be finished, and a browser
    /// still open on the profile.
    fn remove_data(&self, gone: &StoredProfile, drop_entry: DropEntry<'_>) -> Result<(), CliError> {
        let ctx = self.0;
        let vault = ctx.vault()?;
        session::sessions(&vault, gone, &ctx.store)
            .accounts()
            .map_err(session::lost_key)?;
        for entry in ctx.index()?.matching(None, None, None) {
            if half_moved(ctx, gone, entry)? {
                return Err(finish_move_first(gone.name(), entry));
            }
        }
        let lock = ctx.lock()?;
        (ctx.outside.forget_browser)(gone.storage())?;
        sign_out_profile(ctx, gone, &lock, self.1)?;
        // A sign-in that finished since is deleted with the rest, and revoked
        // once the lock is released.
        let late = RefCell::new(Vec::new());
        let store = ctx.sessions(gone)?;
        let unreadable = Cell::new(0);
        let removed = remove_with_browser(
            &lock,
            gone,
            || vault.reachable(),
            ctx.outside.forget_browser,
            || {
                for account in session::sessions(&vault, gone, &ctx.store).accounts()? {
                    if let Held::Is(now) = store.held(&account)? {
                        late.borrow_mut().push(now);
                    }
                }
                unreadable.set(vault.remove_owned(gone)?.unreadable);
                ctx.update_index(|index| {
                    index.forget(gone.storage());
                    Ok(())
                })
            },
            drop_entry,
        );
        for session in late.take() {
            logout::revoke_all(self.1, &session);
        }
        removed?;
        if unreadable.get() > 0 {
            eprintln!(
                "warning: {} file(s) in {} do not decrypt and were left; they may be a sign-in of \
                 this profile. `athena auth reset` removes them, and every other sign-in too",
                unreadable.get(),
                vault.dir().display()
            );
        }
        Ok(())
    }

    fn leftovers(&self, args: &LeftoversArgs, found: &mut Leftovers) -> Result<(), CliError> {
        vault_leftovers(&*self.0.vault()?, args, &[], found).map_err(session::lost_key)?;
        for entry in self.0.index()?.sessions {
            if let Some(storage) = entry.storage {
                found.file(storage);
            }
        }
        for storage in (self.0.outside.named_browsers)()? {
            found.browser_profile(storage);
        }
        Ok(())
    }

    /// The sign-ins are revoked first, outside the lock, while their tokens
    /// can still be read; one that cannot be is removed all the same.
    fn remove_leftover(&self, left: &Leftover) -> Result<(), CliError> {
        let vault = self.0.vault()?;
        // A keychain that refuses stops this before anything goes.
        if left.entries > 0 {
            vault.names().map_err(session::lost_key)?;
        }
        (self.0.outside.forget_browser)(&left.storage_name)?;
        if left.entries > 0 {
            let unrevoked = revoke_under(&vault, &left.storage_name, self.1)?;
            if unrevoked > 0 {
                eprintln!(
                    "warning: {unrevoked} sign-in{} under `{}` could not be revoked; the tokens \
                     lapse 90 days after their last use",
                    if unrevoked == 1 { "" } else { "s" },
                    left.storage_name
                );
            }
        }
        self.0.lock()?.forget(|| {
            remove_vault_leftover(&vault, left).map_err(session::lost_key)?;
            self.0.update_index(|index| {
                index.forget(&left.storage_name);
                Ok(())
            })
        })
    }
}

/// A sign-in in no profile, as `profiles list` shows it.
fn unassigned_row(e: &SessionEntry) -> Value {
    let mut row = Map::new();
    row.insert("org".into(), json!(e.org));
    row.insert("patient".into(), json!(e.patient));
    if let Some(label) = &e.label {
        row.insert("label".into(), json!(label));
    }
    Value::Object(row)
}

fn profiles_list(ctx: &Ctx) -> Result<(), CliError> {
    let config = ctx.load()?;
    let index = ctx.index()?;
    let unassigned: Vec<Value> = index
        .matching(None, None, None)
        .into_iter()
        .map(unassigned_row)
        .collect();
    let list = config.profiles.list();
    let sign_ins = |name: &str| -> Result<usize, CliError> {
        let profile = config.profiles.stored(&ProfileName::parse(name)?)?;
        Ok(index.matching(Some(profile.storage()), None, None).len())
    };
    if ctx.json {
        let mut value = serde_json::to_value(&list)
            .map_err(|e| CliError::Other(format!("encoding the profile list: {e}")))?;
        if let (Value::Object(map), false) = (&mut value, unassigned.is_empty()) {
            map.insert("unassigned".into(), Value::Array(unassigned));
        }
        output::json(&value);
        return Ok(());
    }
    if list.profiles.is_empty() {
        println!("No profiles. Add one per person who signs in: `athena profiles add <NAME>`.");
    } else {
        let rows: Vec<Value> = list
            .profiles
            .iter()
            .map(|p| {
                Ok(json!({
                    "name": p.name,
                    "sign_ins": sign_ins(&p.name)?,
                }))
            })
            .collect::<Result<_, CliError>>()?;
        output::table(&output::table_view(&rows, &["name", "sign_ins"]));
    }
    if !unassigned.is_empty() {
        println!();
        println!(
            "Stored before v0.4.0, in no profile (move each with `athena profiles migrate <NAME> \
             --org <ORG> --patient <ID|LABEL>`):"
        );
        output::table(&output::table_view(
            &unassigned,
            &["org", "patient", "label"],
        ));
    }
    Ok(())
}

/// Revoke each sign-in kept under `storage`, which no profile has. How many
/// were not: unreadable, with no revocation endpoint, or refused.
fn revoke_under(
    vault: &Vault,
    storage: &StorageName,
    http: &dyn crate::http::Http,
) -> Result<usize, CliError> {
    let prefix = storage.entry("");
    let names = vault.names().map_err(session::lost_key)?;
    let live = names.iter().filter(|name| name.starts_with(&prefix));
    Ok(live
        .filter(|name| {
            let text = vault.get(name).ok().flatten();
            let session = text.and_then(|t| decode_session(t.expose()).ok());
            !session.is_some_and(|s| logout::revoke_all(http, &s))
        })
        .count())
}

/// Revoke and delete every sign-in of `gone`: `profiles remove`'s part that
/// may make requests, so nothing holds the lock meanwhile.
fn sign_out_profile(
    ctx: &Ctx,
    gone: &StoredProfile,
    lock: &RefreshLock,
    http: &dyn crate::http::Http,
) -> Result<(), CliError> {
    let name = gone.name();
    let entries: Vec<SessionEntry> = ctx
        .index()?
        .matching(Some(gone.storage()), None, None)
        .into_iter()
        .cloned()
        .collect();
    let store = ctx.sessions(gone)?;
    let legacy = &*ctx.outside.keychain;
    let (mut signed_out, mut revoked) = (0, 0);
    for entry in &entries {
        let result = logout::sign_out(http, lock, &*store, legacy, &entry.org, &entry.patient)?;
        if let Some(e) = result.left_behind {
            // The profile stays, so `profiles remove` can be run again.
            return Err(e.with_remedy(format!(
                "run `athena profiles remove {name}` again and allow the Keychain prompt"
            )));
        }
        signed_out += 1;
        revoked += usize::from(result.revoked);
        ctx.update_index(|index| {
            Ok(index.remove(Some(gone.storage()), &entry.org, &entry.patient))
        })?;
    }
    // Sign-ins in the vault that the index does not name are signed out the
    // same way, revoked first, rather than deleted with their tokens live.
    let vault = ctx.vault()?;
    for account in session::sessions(&vault, gone, &ctx.store).accounts()? {
        let result = logout::sign_out_account(http, lock, &*store, &account)?;
        signed_out += usize::from(result.credential_removed);
        revoked += usize::from(result.revoked);
    }
    if signed_out > 0 {
        ctx.note(format!(
            "signed out {signed_out} sign-in{} of profile `{name}`, {revoked} of them revoked",
            if signed_out == 1 { "" } else { "s" },
        ));
    }
    Ok(())
}

/// One `--patient` of `profiles migrate`: the sign-in to move, or none when
/// an earlier run moved it already.
fn migration_source(
    index: &SessionIndex,
    profile: Option<&StoredProfile>,
    org: &str,
    patient: &str,
) -> Result<Option<SessionEntry>, CliError> {
    let old = index.matching(None, Some(patient), Some(org));
    let moved = profile.map_or(0, |profile| {
        index
            .matching(Some(profile.storage()), Some(patient), Some(org))
            .len()
    });
    match (old.len(), moved) {
        (1, _) => Ok(Some(old[0].clone())),
        (0, 0) => Err(CliError::NotFound(format!(
            "no sign-in from before v0.4.0 at `{org}` has the id or label `{patient}`"
        ))
        .with_remedy("list them with `athena profiles list`")),
        (0, _) => Ok(None),
        (_, _) => Err(CliError::Usage(format!(
            "more than one sign-in at `{org}` matches `{patient}`: name it by its patient id"
        ))),
    }
}

/// Whether `profiles migrate` stopped between copying `entry`, a sign-in the
/// index has in no profile, into `profile` and giving it its row there. Then
/// the vault may hold the only copy. Reads no key.
fn half_moved(ctx: &Ctx, profile: &StoredProfile, entry: &SessionEntry) -> Result<bool, CliError> {
    let vault = ctx.vault()?;
    let name = session::sessions(&vault, profile, &ctx.store).entry_name(&entry.key())?;
    let storage = Some(profile.storage());
    let mut index = ctx.index()?;
    Ok(index
        .find_mut(storage, &entry.org, &entry.patient)
        .is_none()
        && vault.contains(&name)?)
}

/// The refusal while a move into `profile` is unfinished: run anywhere else,
/// `migrate` would leave one sign-in in two profiles or lose it.
fn finish_move_first(profile: &ProfileName, entry: &SessionEntry) -> CliError {
    let (org, patient) = (&entry.org, &entry.patient);
    CliError::Usage(format!(
        "moving the sign-in of {patient} at `{org}` into profile `{profile}` stopped partway, \
         and has to finish first"
    ))
    .with_remedy(format!(
        "finish it with `athena profiles migrate {profile} --org {org} --patient {patient}`"
    ))
}

fn profiles_migrate(ctx: &Ctx, args: MigrateCmd) -> Result<(), CliError> {
    migrate_with(ctx, args, &BlockingTransport::new()?)
}

/// `profiles migrate`, revoking through `http` a sign-in the move replaces.
///
/// The order is what lets it stop anywhere and be run again: the profile is
/// added, then for each sign-in its copy is stored, the old item deleted, and
/// the index row given its profile. Until that last write the row is in no
/// profile, so the same command finds it and finishes ([`half_moved`]).
fn migrate_with(ctx: &Ctx, args: MigrateCmd, http: &dyn crate::http::Http) -> Result<(), CliError> {
    let (from, lock) = (&*ctx.outside.keychain, &ctx.lock()?);
    let name = ProfileName::parse(&args.name)?;
    let profiles = ctx.profiles()?;
    let host = Host(ctx, http);
    check_new_name(&host, &profiles, &name)?;
    config::validate_slug(&args.org)?;
    for patient in &args.patients {
        if patient.is_empty() {
            return Err(CliError::Usage("--patient needs an id or a label".into()));
        }
    }
    let index = ctx.index()?;
    let existing = match profiles.contains(&name) {
        true => Some(profiles.stored(&name)?),
        false => None,
    };
    let mut chosen: Vec<SessionEntry> = Vec::new();
    let mut already = 0;
    for patient in &args.patients {
        match migration_source(&index, existing.as_ref(), &args.org, patient)? {
            Some(entry) if !chosen.contains(&entry) => chosen.push(entry),
            Some(_) => {}
            None => already += 1,
        }
    }
    for other in profiles.names().filter(|other| **other != name) {
        let other = profiles.stored(other)?;
        for entry in &chosen {
            if half_moved(ctx, &other, entry)? {
                return Err(finish_move_first(other.name(), entry));
            }
        }
    }
    // Labels stay distinct within the profile, so --patient <LABEL> names one.
    for entry in &chosen {
        if let (Some(label), Some(profile)) = (&entry.label, &existing) {
            if index.label_taken(
                Some(profile.storage()),
                &entry.org,
                label,
                Some(&entry.patient),
            ) {
                return Err(CliError::Usage(format!(
                    "the label `{label}` already names a sign-in at `{}` in profile `{name}`",
                    entry.org
                ))
                .with_remedy(format!(
                    "relabel that one first: `athena --profile {name} auth relabel --org {} \
                     --from {label} --to <LABEL>`",
                    entry.org
                )));
            }
        }
    }

    let mut added = false;
    host.update(&mut |profiles| {
        check_new_name(&host, profiles, &name)?;
        added = profiles.add(name.clone());
        Ok(())
    })?;
    let profile = ctx.profiles()?.stored(&name)?;
    let vault = ctx.vault()?;
    let sessions = session::sessions(&vault, &profile, &ctx.store);
    let mut totals = Migration::default();
    let mut rows = Vec::new();
    let mut replaced_revoked = 0;
    for entry in chosen {
        let account = entry.key();
        // When the profile holds this sign-in already, both copies are read
        // first, so the one the move does not keep can be revoked. (Only
        // then: reading the old item is a Keychain prompt.)
        let held = match sessions.held(&account)? {
            Held::Nothing => None,
            Held::Is(held) => Some(held),
            Held::Lost(e) => {
                session::warn_lost(&e);
                None
            }
        };
        let old = match held {
            Some(_) => from
                .get(&account)?
                .and_then(|text| pk_med_smart::session::decode_session(text.expose()).ok()),
            None => None,
        };
        // One account per call, so each sign-in's outcome is known.
        let done = migrate_sessions(from, &sessions, std::slice::from_ref(&account), lock)
            .map_err(session::lost_key)?;
        totals.moved += done.moved;
        totals.kept += done.kept;
        totals.absent += done.absent;
        let outcome = if done.moved > 0 {
            "moved"
        } else if done.kept > 0 {
            "kept"
        } else {
            "absent"
        };
        let login = if outcome == "absent" {
            None
        } else {
            sessions
                .load(&entry.key())
                .ok()
                .flatten()
                .as_ref()
                .and_then(session::login_fingerprint)
        };
        let indexed = ctx.update_index(|index| {
            let in_profile = index
                .find_mut(Some(profile.storage()), &entry.org, &entry.patient)
                .is_some();
            if outcome == "absent" || in_profile {
                // Nothing was stored for it, or the profile has its own entry.
                index.remove(None, &entry.org, &entry.patient);
            } else if let Some(e) = index.find_mut(None, &entry.org, &entry.patient) {
                e.storage = Some(profile.storage().clone());
                e.login = login.clone();
            }
            Ok(())
        });
        let mut row = unassigned_row(&entry);
        row["outcome"] = json!(outcome);
        if let (Some(held), Some(old)) = (held, old) {
            let (kept, dropped) = if done.moved > 0 {
                (old, held)
            } else {
                (held, old)
            };
            if let Some(revoked) = logout::revoke_replaced(http, &kept, &dropped) {
                replaced_revoked += usize::from(revoked);
                row["replaced"] = json!({ "revoked": revoked });
            }
        }
        // Only now: the tokens above are nowhere else any more.
        indexed?;
        rows.push(row);
    }
    let logins = distinct_logins(&ctx.index()?, &profile);
    if logins > 1 {
        eprintln!(
            "warning: profile {name}'s sign-ins came from {logins} different athenahealth \
             logins. A profile is one person's: sign out the others with `athena --profile \
             {name} auth logout --org <ORG> --patient <ID|LABEL>`, and move or sign them in to \
             their own profile."
        );
    }
    if ctx.json {
        output::json(&json!({
            "schema": "profile-migrate/v1",
            "profile": name.as_str(),
            "added": added,
            "moved": totals.moved,
            "kept": totals.kept,
            "absent": totals.absent,
            "already_in_profile": already,
            "replaced_revoked": replaced_revoked,
            "logins": logins,
            "sign_ins": rows,
        }));
    } else {
        println!(
            "Profile {name}{}: {} moved, {} already in it, {} with nothing stored (sign in again).",
            if added { " (added)" } else { "" },
            totals.moved,
            totals.kept + already,
            totals.absent
        );
        if !rows.is_empty() {
            output::table(&output::table_view(
                &rows,
                &["org", "patient", "label", "outcome"],
            ));
        }
    }
    Ok(())
}

/// How many logins a profile's sign-ins came from, by fingerprint, counted
/// per environment (each has an issuer of its own).
fn distinct_logins(index: &SessionIndex, profile: &StoredProfile) -> usize {
    use std::collections::{BTreeMap, BTreeSet};
    let mut per_environment: BTreeMap<String, BTreeSet<&str>> = BTreeMap::new();
    for entry in index.matching(Some(profile.storage()), None, None) {
        if let Some(login) = entry.login.as_deref() {
            per_environment
                .entry(entry.environment.to_string())
                .or_default()
                .insert(login);
        }
    }
    per_environment
        .values()
        .map(BTreeSet::len)
        .max()
        .unwrap_or(0)
}

// ---------------------------------------------------------------- config

fn config_cmd(ctx: &Ctx, cmd: ConfigCmd) -> Result<(), CliError> {
    match cmd {
        ConfigCmd::Path => {
            let path = ctx.config_path()?;
            if ctx.json {
                output::json(
                    &json!({"schema": "config-path/v1", "path": path.display().to_string()}),
                );
            } else {
                println!("{}", path.display());
            }
            Ok(())
        }
        ConfigCmd::Show => {
            let config = ctx.load()?;
            let value = serde_json::to_value(&config).unwrap_or(Value::Null);
            output::emit_one(ctx.json, "config", value);
            Ok(())
        }
        ConfigCmd::Set(set) => {
            let (config, what) = ctx.update(|config| {
                let what = match set {
                    SetCmd::ClientId { id, env } => {
                        config::validate_client_id(&id)?;
                        config.client_ids.set(env, Some(id));
                        format!("client id for {env}")
                    }
                    SetCmd::RedirectPorts { ports } => {
                        config.redirect_ports = Some(config::parse_ports(&ports)?);
                        "redirect ports".to_string()
                    }
                    SetCmd::ScopeVersion { version } => {
                        config.scope_version = Some(version);
                        "scope version".to_string()
                    }
                    SetCmd::Practice(args) => {
                        config::validate_slug(&args.slug)?;
                        let mut practice = config
                            .practices
                            .get(&args.slug)
                            .cloned()
                            .unwrap_or_else(|| {
                                if args.slug == config::SANDBOX_ORG {
                                    Practice::sandbox()
                                } else {
                                    Practice::default()
                                }
                            });
                        if let Some(v) = args.name {
                            practice.name = Some(v);
                        }
                        if let Some(v) = args.env {
                            practice.environment = v;
                        }
                        if let Some(v) = args.practice_id {
                            practice.practice_id = Some(v);
                        }
                        if let Some(v) = args.brand_id {
                            practice.brand_id = Some(v);
                        }
                        if let Some(v) = args.csg_id {
                            practice.csg_id = Some(v);
                        }
                        if let Some(v) = args.portal_host {
                            practice.portal_host = Some(v);
                        }
                        if let Some(v) = args.fhir_base {
                            practice.fhir_base = Some(v.trim_end_matches('/').to_string());
                        }
                        if let Some(v) = args.client_id {
                            config::validate_client_id(&v)?;
                            practice.client_id = Some(v);
                        }
                        practice.validate()?;
                        config.practices.insert(args.slug.clone(), practice);
                        format!("practice `{}`", args.slug)
                    }
                };
                Ok((config.clone(), what))
            })?;
            config_saved(ctx, &config, &what)
        }
        ConfigCmd::Unset(unset) => {
            let (config, what) = ctx.update(|config| {
                let what = match unset {
                    UnsetCmd::ClientId { env } => {
                        config.client_ids.set(env, None);
                        format!("client id for {env}")
                    }
                    UnsetCmd::RedirectPorts => {
                        config.redirect_ports = None;
                        "redirect ports".to_string()
                    }
                    UnsetCmd::ScopeVersion => {
                        config.scope_version = None;
                        "scope version".to_string()
                    }
                    UnsetCmd::Practice { slug } => {
                        config::validate_slug(&slug)?;
                        if config.practices.remove(&slug).is_none() {
                            return Err(CliError::NotFound(format!(
                                "no practice profile `{slug}` is configured"
                            )));
                        }
                        format!("practice `{slug}`")
                    }
                };
                Ok((config.clone(), what))
            })?;
            config_saved(ctx, &config, &what)
        }
    }
}

fn config_saved(ctx: &Ctx, config: &Config, what: &str) -> Result<(), CliError> {
    if ctx.json {
        let value = serde_json::to_value(config).unwrap_or(Value::Null);
        output::json(&output::tagged("config", value));
    } else {
        println!("Saved {what} to {}.", ctx.config_path()?.display());
    }
    Ok(())
}

// ---------------------------------------------------------------- orgs

fn orgs(ctx: &Ctx, cmd: OrgsCmd) -> Result<(), CliError> {
    match cmd {
        OrgsCmd::List => {
            let config = ctx.load()?;
            let items: Vec<Value> = config
                .orgs()
                .into_iter()
                .map(|org| {
                    let p = &org.practice;
                    let mut row = Map::new();
                    row.insert("id".into(), json!(org.slug));
                    row.insert("name".into(), json!(p.display_name(&org.slug)));
                    row.insert("vendor".into(), json!(stream::VENDOR));
                    row.insert("environment".into(), json!(p.environment));
                    for (k, v) in [
                        ("practice_id", &p.practice_id),
                        ("brand_id", &p.brand_id),
                        ("csg_id", &p.csg_id),
                        ("portal_host", &p.portal_host),
                    ] {
                        if let Some(v) = v {
                            row.insert(k.into(), json!(v));
                        }
                    }
                    if let Ok(base) = p.fhir_base() {
                        row.insert("fhir_base".into(), json!(base));
                    }
                    row.insert(
                        "client_id_configured".into(),
                        json!(config.client_id_for(p).is_ok()),
                    );
                    row.insert("builtin".into(), json!(org.builtin));
                    Value::Object(row)
                })
                .collect();
            output::emit_list(
                ctx.json,
                "org",
                items,
                &[
                    "id",
                    "name",
                    "environment",
                    "practice_id",
                    "client_id_configured",
                ],
            );
            Ok(())
        }
        OrgsCmd::Search { text, limit } => {
            let query = text.join(" ");
            if query.trim().is_empty() {
                return Err(CliError::Usage("search needs some text".into()));
            }
            let path = ctx.directory_path()?;
            let dir = Directory::load(&path)?.ok_or_else(|| {
                CliError::NotFound("athenahealth's practice directory is not downloaded yet".into())
                    .with_remedy("run `athena orgs refresh` (about 135 MB)")
            })?;
            let found = dir.search(&query);
            let total = found.len();
            let items = found
                .into_iter()
                .take(limit)
                .map(directory_item)
                .collect::<Result<Vec<Value>, CliError>>()?;
            if ctx.json {
                let mut page = Paged::new("org", items);
                page.total = Some(total as u64);
                output::json(&serde_json::to_value(&page).unwrap_or(Value::Null));
            } else {
                output::table(&output::table_view(
                    &items,
                    &["name", "city", "state", "practice_id", "brand_id", "csg_id"],
                ));
                if total > limit {
                    eprintln!("{total} matches; showing {limit} (--limit N for more)");
                }
                ctx.note("Add one with: athena config set practice <SLUG> --practice-id <ID> --brand-id <ID> --csg-id <ID>");
            }
            Ok(())
        }
        OrgsCmd::Refresh { url } => {
            pk_cli_core::transport::require_secure_url(&url)?;
            ctx.note("Downloading athenahealth's practice directory (about 135 MB)...");
            let dir = directory::download(&url)?;
            let path = ctx.directory_path()?;
            dir.save(&path)?;
            let value = json!({
                "entries": dir.entries.len(),
                "published_at": dir.published_at,
                "fetched_at": dir.fetched_at,
                "path": path.display().to_string(),
            });
            output::emit(ctx.json, "org-directory", value, |v| {
                println!(
                    "{} practices cached in {}.",
                    v["entries"],
                    v["path"].as_str().unwrap_or_default()
                );
            });
            Ok(())
        }
    }
}

/// A directory entry as an `org-list/v1` item: health-records/v1's
/// `Organization` fields (`id`, `name`, `fhir_base`, `vendor`, `location`),
/// then the ids `config set practice` takes. Its `id` is the directory's key,
/// `<practice>-<brand>-<csg>`, not a practice profile: `--org` takes the slug
/// a profile is saved under.
fn directory_item(e: &directory::Entry) -> Result<Value, CliError> {
    let mut row = Map::new();
    let ids: Vec<&str> = [&e.practice_id, &e.brand_id, &e.csg_id]
        .into_iter()
        .filter_map(|v| v.as_deref())
        .collect();
    let id = if ids.is_empty() {
        pk_cli_documents::fs_safe(&e.name.to_lowercase())
    } else {
        ids.join("-")
    };
    row.insert("id".into(), json!(id));
    // Without a brand endpoint the practice is reached through athenahealth's
    // global base, as a profile with no ids is.
    let base = e
        .fhir_base
        .clone()
        .unwrap_or_else(|| format!("{}/fhir/r4", crate::env::PRODUCTION_API));
    row.insert("fhir_base".into(), json!(base));
    row.insert("vendor".into(), json!(stream::VENDOR));
    let location = match (&e.city, &e.state) {
        (Some(city), Some(state)) => Some(format!("{city}, {state}")),
        (Some(one), None) | (None, Some(one)) => Some(one.clone()),
        (None, None) => None,
    };
    if let Some(location) = location {
        row.insert("location".into(), json!(location));
    }
    let fields = serde_json::to_value(e)
        .map_err(|err| CliError::Other(format!("encoding a directory entry: {err}")))?;
    if let Value::Object(fields) = fields {
        for (k, v) in fields {
            row.entry(k).or_insert(v);
        }
    }
    Ok(Value::Object(row))
}

fn patients_list(ctx: &Ctx, org: Option<&str>) -> Result<(), CliError> {
    if let Some(org) = org {
        config::validate_slug(org)?;
    }
    let profile = ctx.profile(&ctx.load()?)?;
    let index = ctx.index()?;
    let unassigned = index.unassigned();
    if unassigned > 0 {
        ctx.note(unassigned_note(unassigned));
    }
    let items: Vec<Value> = index
        .matching(Some(profile.storage()), None, org)
        .into_iter()
        .map(|e| {
            let mut row = Map::new();
            row.insert("id".into(), json!(e.patient));
            row.insert("organization".into(), json!(e.org));
            if let Some(label) = &e.label {
                row.insert("label".into(), json!(label));
            }
            if let Some(rel) = &e.relationship {
                row.insert("relationship".into(), json!(rel));
            }
            row.insert("kind".into(), json!(stream::kind::PATIENT));
            row.insert("session".into(), json!(e.key()));
            row.insert("environment".into(), json!(e.environment));
            row.insert("stored_at".into(), json!(e.stored_at));
            if let Some(at) = &e.signin_expires_at {
                row.insert("signin_expires_at".into(), json!(at));
            }
            Value::Object(row)
        })
        .collect();
    output::emit_list(
        ctx.json,
        "patient",
        items,
        &[
            "id",
            "organization",
            "label",
            "relationship",
            "signin_expires_at",
        ],
    );
    Ok(())
}

// ---------------------------------------------------------------- reads

/// A selected sign-in: its profile's store, its index entry and its session.
struct Opened {
    profile: StoredProfile,
    store: Store,
    entry: SessionEntry,
    stored: SmartSession,
}

/// The indexed sign-in `select` names in the command's profile, without
/// touching the keychain or the network.
fn resolve_entry(ctx: &Ctx, select: &Select) -> Result<(StoredProfile, SessionEntry), CliError> {
    if let Some(org) = &select.org {
        config::validate_slug(org)?;
    }
    let profile = ctx.profile(&ctx.load()?)?;
    let entry = ctx
        .index()?
        .resolve(&profile, select.patient.as_deref(), select.org.as_deref())?;
    Ok((profile, entry))
}

/// The selected sign-in read from the vault, before any network.
fn open_session(ctx: &Ctx, select: &Select) -> Result<Opened, CliError> {
    let (profile, entry) = resolve_entry(ctx, select)?;
    let store = ctx.sessions(&profile)?;
    let stored = session::load(&*store, profile.name(), &entry)?;
    Ok(Opened {
        profile,
        store,
        entry,
        stored,
    })
}

/// The note for sign-ins stored before v0.4.0, which are in no profile.
fn unassigned_note(count: usize) -> String {
    format!(
        "note: {count} sign-in{} stored before v0.4.0 {} in no profile; `athena profiles list` \
         shows them, and `athena profiles migrate <NAME> --org <ORG> --patient <ID|LABEL>` moves \
         each into its person's profile",
        if count == 1 { "" } else { "s" },
        if count == 1 { "is" } else { "are" }
    )
}

/// Whether a grant answered, or was refused, between `before` and `after`.
fn renewed(before: &SmartSession, after: &SmartSession) -> bool {
    before.tokens.obtained_at != after.tokens.obtained_at || before.refused_at != after.refused_at
}

/// A read client over a stored sign-in, its token renewed first when it has
/// lapsed or was refused. A refused renewal is recorded in the index.
fn start_client(ctx: &Ctx, opened: &Opened) -> Result<Client, CliError> {
    let Opened {
        profile,
        store,
        entry,
        stored,
    } = opened;
    let started = BlockingTransport::new().and_then(|http| {
        let live = Live::start_in(
            Some(profile.name().as_str()),
            store.clone(),
            ctx.lock()?,
            http.clone(),
            stored.clone(),
        )?;
        Client::new(http, live)
    });
    match started {
        Ok(client) if ctx.quiet => Ok(client),
        Ok(client) => Ok(client.on_retry(|line| eprintln!("{line}"))),
        Err(e) => {
            if e.reason() == Some(Reason::CredentialRefused) {
                let mut refused = stored.clone();
                refused.refused_at = Some(unix_secs());
                note_renewal(ctx, entry, stored, &refused);
            }
            Err(e)
        }
    }
}

/// Keep the index's expiry in step after a command renewed the token, or
/// athenahealth refused the renewal.
fn note_renewal(ctx: &Ctx, entry: &SessionEntry, before: &SmartSession, after: &SmartSession) {
    if !renewed(before, after) {
        return;
    }
    // Only the expiry changes, on the entry as it is now: a relabel or a
    // sign-out since this command started stands. Best effort: the vault
    // already holds the renewal.
    let _ = ctx.update_index(|index| {
        if let Some(current) = index.find_mut(entry.storage.as_ref(), &entry.org, &entry.patient) {
            current.signin_expires_at = Some(rfc3339(session::signin_expires_at(after)));
        }
        Ok(())
    });
}

fn records_export(ctx: &Ctx, args: ExportCmd) -> Result<(), CliError> {
    if let Some(since) = &args.since {
        dates::parse_iso(since)?;
    }
    if !args.ndjson && args.out.is_none() {
        return Err(CliError::Usage(
            "records export writes a stream: pass --ndjson for stdout, or -o <DIR>".into(),
        ));
    }
    if args.ndjson {
        // stdout is the stream: an error goes to stderr alone, whatever
        // --json says, so stdout holds nothing that is not the stream.
        // One that fails before its header ends stderr with its `--json`
        // document too, for medrec to read its reason (medical-common
        // v0.6.20); one that failed after it ended its stream, saying why.
        let prepared = match prepare_export(ctx, &args) {
            Ok(p) => p,
            // stdout is the stream's alone, whatever `--json` says.
            Err(e) => std::process::exit(pk_med_records::fail_before_header(&e)),
        };
        if let Err(e) = export_to_stdout(ctx, &args, prepared) {
            eprintln!("error: {e}");
            std::process::exit(e.exit_code());
        }
        return Ok(());
    }
    export_to_dir(ctx, &args)
}

fn stream_header(ctx: &Ctx, entry: &SessionEntry, since: Option<&str>) -> Result<Header, CliError> {
    let config = ctx.load()?;
    // Only an athenahealth-wide sign-in reads the cache, and a cache that
    // does not read costs the name, never the export.
    let named = practice::header_name(&config, &entry.org, &entry.patient, || {
        Directory::load(&ctx.directory_path()?)
    });
    if let Some(e) = &named.directory_error {
        ctx.note(format!(
            "The practice directory cache does not read ({e}), so the export names the record's practice from practice profiles only. athena orgs refresh downloads it again."
        ));
    }
    if let practice::Source::Unnamed(id) = &named.source {
        ctx.note(format!(
            "This record is at athenahealth practice {id}, which no practice profile names, so the export calls it \"{}\". To name it: athena orgs search {id}, then athena config set practice <SLUG> --name <NAME> --practice-id {id} --brand-id <ID> --csg-id <ID>.",
            named.name
        ));
    }
    Ok(stream::header(
        stream::Organization {
            id: entry.org.clone(),
            name: named.name,
            fhir_base: entry.fhir_base.clone(),
            vendor: Some(stream::VENDOR.into()),
            location: named.location,
            aliases: Vec::new(),
        },
        stream::PatientContext {
            id: entry.patient.clone(),
            organization: entry.org.clone(),
            label: entry.label.clone(),
            relationship: entry.relationship.clone(),
            kind: Some(stream::kind::PATIENT.into()),
            member_role: None,
            fhir_user: None,
            name: None,
            session: None,
        },
        since.map(str::to_string),
        dates::fmt_rfc3339(unix_now()),
    ))
}

/// What an export needs before its first byte, the token renewed when due:
/// a failure here writes nothing anywhere.
struct Prepared {
    entry: SessionEntry,
    stored: SmartSession,
    header: Header,
    client: Client,
}

fn prepare_export(ctx: &Ctx, args: &ExportCmd) -> Result<Prepared, CliError> {
    let opened = open_session(ctx, &args.select)?;
    let header = stream_header(ctx, &opened.entry, args.since.as_deref())?;
    let client = start_client(ctx, &opened)?;
    Ok(Prepared {
        entry: opened.entry,
        stored: opened.stored,
        header,
        client,
    })
}

fn now_rfc3339() -> String {
    dates::fmt_rfc3339(unix_now())
}

fn unix_secs() -> u64 {
    unix_now().max(0) as u64
}

/// Unix seconds as RFC 3339.
fn rfc3339(at: u64) -> String {
    dates::fmt_rfc3339(at as i64)
}

fn export_to_stdout(ctx: &Ctx, args: &ExportCmd, prepared: Prepared) -> Result<(), CliError> {
    let Prepared {
        entry,
        stored,
        header,
        client,
    } = prepared;
    let since = args.since.as_deref();
    let stdout = std::io::stdout();
    let written = export::write_stream(BufWriter::new(stdout.lock()), &header, now_rfc3339, |w| {
        export::export(&client, w, since)
    });
    note_renewal(ctx, &entry, &stored, &client.session());
    let (_, error) = written?;
    error.map_or(Ok(()), Err)
}

fn export_to_dir(ctx: &Ctx, args: &ExportCmd) -> Result<(), CliError> {
    let dir = args.out.clone().unwrap_or_default();
    // Resolve the session first, so a bad --patient creates no file.
    let (profile, entry) = resolve_entry(ctx, &args.select)?;
    let profile = profile.name();
    if !synthetic(&entry.fhir_base) {
        let who = entry.label.clone().unwrap_or_else(|| entry.patient.clone());
        return Err(CliError::Usage(format!(
            "-o writes records to a plain file, so it is for athenahealth's sandbox and test \
             servers only; patient {who} is at {}",
            entry.org
        ))
        .with_remedy(format!(
            "pipe them into medrec instead: `medrec import --from {BIN} --from-profile {profile} \
             --patient {who}`, which runs `{BIN} --profile {profile} records export --patient \
             {who} --ndjson`"
        )));
    }
    let Prepared {
        entry,
        stored,
        header,
        client,
    } = prepare_export(ctx, args)?;
    let since = args.since.as_deref();
    let written = export::write_dir(&dir, &header, now_rfc3339, |w| {
        export::export(&client, w, since)
    });
    note_renewal(ctx, &entry, &stored, &client.session());
    let (export, error) = written?;
    // One records-export/v1 document, complete or not (medical-common
    // DESIGN 1.5); a pull cut short then exits with its error's code.
    if ctx.json {
        let value = serde_json::to_value(&export)
            .map_err(|e| CliError::Other(format!("encoding records-export/v1: {e}")))?;
        output::json(&value);
    } else {
        let total: u64 = export.counts.values().sum();
        println!(
            "Wrote {total} resources ({} skipped, {} bytes) to {}{}.",
            export.skipped.len(),
            export.bytes,
            export.path,
            if export.complete {
                ""
            } else {
                ", ending with complete: false"
            }
        );
    }
    if let Some(e) = error {
        eprintln!("error: {e}");
        std::process::exit(e.exit_code());
    }
    Ok(())
}

/// Whether a FHIR base holds synthetic patients only: a server on this
/// machine, or athenahealth's Preview sandbox (its global base, or the
/// sandbox practices 80000 and 195900). Only these may be written to a
/// plain file with `-o`.
pub fn synthetic(fhir_base: &str) -> bool {
    let Some(origin) = crate::http::origin(fhir_base) else {
        return false;
    };
    if origin.starts_with("http://127.0.0.1:") || origin.starts_with("http://localhost:") {
        return true;
    }
    let preview = Environment::Preview
        .api_base()
        .and_then(crate::http::origin);
    if preview.as_deref() != Some(origin.as_str()) {
        return false;
    }
    let path = fhir_base[origin.len()..].trim_end_matches('/');
    path == "/fhir/r4" || path.starts_with("/80000/") || path.starts_with("/195900/")
}

fn create_private_dir(dir: &Path) -> Result<(), CliError> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .create(dir)
        .map_err(|e| CliError::Other(format!("creating {}: {e}", dir.display())))
}

/// Write bytes to a new file, or replace a file athena wrote before, owner-only.
fn save_file(path: &Path, bytes: &[u8]) -> Result<(), CliError> {
    session::write_private(path, bytes)
}

fn documents_cmd(ctx: &Ctx, cmd: DocumentsCmd) -> Result<(), CliError> {
    match cmd {
        DocumentsCmd::List { select, range } => {
            range.validate()?;
            let opened = open_session(ctx, &select)?;
            let client = start_client(ctx, &opened)?;
            let (entry, stored) = (opened.entry, opened.stored);
            let listing = documents::list(&client, &range);
            note_renewal(ctx, &entry, &stored, &client.session());
            let listing = listing?;
            warn_withheld(&listing);
            let docs: Vec<_> = listing.items.into_iter().map(|i| i.document).collect();
            let page = Paged::new("document", docs);
            if ctx.json {
                let value = serde_json::to_value(&page).unwrap_or(Value::Null);
                output::json(&documents::with_withheld(value, &listing.withheld));
            } else {
                page.emit(false);
            }
            Ok(())
        }
        DocumentsCmd::Download {
            id,
            all,
            out,
            select,
            range,
        } => {
            range.validate()?;
            if let Some(id) = &id {
                documents::parse_id(id)?;
            }
            // A file's directory must exist; a directory `-o` names is made.
            if !all && !documents::is_dir_target(&out) {
                let parent = out.parent().filter(|p| !p.as_os_str().is_empty());
                if let Some(parent) = parent.filter(|p| !p.is_dir()) {
                    return Err(if parent.exists() {
                        CliError::Usage(format!("{} is a file, not a directory", parent.display()))
                            .with_remedy("choose another path for -o")
                    } else {
                        CliError::Usage(format!("{} does not exist", parent.display())).with_remedy(
                            "create it first, or end -o with / to have athena create it as a \
                             directory",
                        )
                    });
                }
            }
            let opened = open_session(ctx, &select)?;
            if (all || documents::is_dir_target(&out)) && !out.is_dir() {
                create_private_dir(&out)?;
            }
            let client = start_client(ctx, &opened)?;
            let result = if all {
                download_all(ctx, &client, &out, &range)
            } else {
                download_one(ctx, &client, id.as_deref().unwrap_or_default(), &out)
            };
            note_renewal(ctx, &opened.entry, &opened.stored, &client.session());
            result
        }
    }
}

fn download_one(ctx: &Ctx, client: &Client, id: &str, out: &Path) -> Result<(), CliError> {
    let item = documents::find(client, id)?;
    let fetched = documents::fetch(client, &item).map_err(|f| f.error)?;
    let path = documents::target(out, &item, fetched.content_type.as_deref());
    save_file(&path, &fetched.bytes)?;
    let saved = SavedDocument::from_document(
        &item.document,
        path.display().to_string(),
        fetched.bytes.len() as u64,
    );
    if ctx.json {
        output::json(&serde_json::to_value(&saved).unwrap_or(Value::Null));
    } else {
        println!(
            "Saved {} ({} bytes) to {}.",
            saved.id, saved.bytes, saved.path
        );
    }
    Ok(())
}

fn warn_withheld(listing: &documents::Listing) {
    for w in &listing.withheld {
        eprintln!(
            "{}",
            documents::withheld_warning(w.resource_type, &w.reason)
        );
    }
}

fn download_all(ctx: &Ctx, client: &Client, dir: &Path, range: &RangeArgs) -> Result<(), CliError> {
    let listing = documents::list(client, range)?;
    warn_withheld(&listing);
    let withheld = listing.withheld;
    let items = listing.items;
    let mut saved = Vec::new();
    let mut skipped = Vec::new();
    for item in items {
        match documents::fetch(client, &item) {
            Ok(fetched) => {
                let path = dir.join(documents::file_name(&item, fetched.content_type.as_deref()));
                save_file(&path, &fetched.bytes)?;
                saved.push(SavedDocument::from_document(
                    &item.document,
                    path.display().to_string(),
                    fetched.bytes.len() as u64,
                ));
            }
            Err(f) => {
                // A renewal that failed ends the batch, whatever the reason.
                let error = client.skippable(f.error)?;
                // So does a refused sign-in: every other file would fail too.
                if error.is_auth() && error.reason() != Some(Reason::Forbidden) {
                    return Err(error);
                }
                skipped.push(
                    SkippedDocument::new(item.document.id.clone(), error.message().to_string())
                        .with_code(f.code),
                )
            }
        }
    }
    let batch = DownloadBatch::new(dir.display().to_string(), saved).with_skipped(skipped);
    if ctx.json {
        let value = serde_json::to_value(&batch).unwrap_or(Value::Null);
        output::json(&documents::with_withheld(value, &withheld));
    } else {
        println!(
            "Saved {} documents ({} bytes) to {}{}.",
            batch.count,
            batch.bytes_total,
            batch.dir,
            if batch.skipped.is_empty() {
                String::new()
            } else {
                format!("; skipped {}", batch.skipped.len())
            }
        );
        for s in &batch.skipped {
            eprintln!(
                "skipped {} ({}): {}",
                s.id,
                s.code.as_deref().unwrap_or(""),
                s.reason
            );
        }
    }
    Ok(())
}

fn api(ctx: &Ctx, args: ApiCmd) -> Result<(), CliError> {
    if !args.method.eq_ignore_ascii_case("GET") {
        return Err(CliError::Usage(format!(
            "athena is read-only: `api` takes GET, not {}",
            args.method
        )));
    }
    if args.path.trim().is_empty() {
        return Err(CliError::Usage("api needs a path".into()));
    }
    let path = args.path.trim();
    let opened = open_session(ctx, &args.select)?;
    // A URL elsewhere is the caller's mistake, refused before the token
    // could travel: exit 2.
    if path.contains("://") && !crate::http::same_origin(path, &opened.entry.fhir_base) {
        return Err(CliError::Usage(
            "that URL is not on the signed-in FHIR server; athena sends its token nowhere else"
                .into(),
        ));
    }
    let client = start_client(ctx, &opened)?;
    let result = client.get_raw(path.trim_start_matches('/'));
    note_renewal(ctx, &opened.entry, &opened.stored, &client.session());
    let body = result?;
    match serde_json::from_str::<Value>(&body) {
        Ok(value) => output::json(&value),
        Err(_) => println!("{body}"),
    }
    Ok(())
}

/// The mock practice of `tests/`.
#[cfg(test)]
#[path = "../tests/support/mock.rs"]
mod mock;

#[cfg(test)]
mod tests {

    #[test]
    fn a_stored_sign_in_shows_its_client_id_by_its_last_four_characters() {
        let now = 1_800_000_000;
        let mut stored = session::test_session("clinic", "p1", None, now);
        stored.client_id = "0oaEXAMPLEclient9876".into();
        let mut row = Map::new();
        assert!(stored_columns(&mut row, &stored, now));
        assert_eq!(row["client_id_ends_with"], "9876");
        assert!(!Value::Object(row).to_string().contains("0oaEXAMPLE"));
    }

    use super::*;
    use pk_cli_auth::vault::{MemoryKeys, Refusal};
    use pk_cli_secrets::Secret;

    /// The config in `dir`, its lock there too.
    fn test_config(dir: &Path) -> Arc<ConfigStore> {
        let store = ConfigStore::new(BIN).with_override(Some(dir.join("config.json")));
        Arc::new(store.with_lock_dir(dir))
    }

    /// `name` as an earlier athena configured it: stored under its name.
    fn old_profile(ctx: &Ctx, name: &str) -> StoredProfile {
        let mut json = serde_json::to_value(ctx.load().unwrap()).unwrap();
        json["profiles"][name] = json!({});
        std::fs::write(ctx.config_path().unwrap(), json.to_string()).unwrap();
        stored(ctx, name)
    }

    fn stored(ctx: &Ctx, name: &str) -> StoredProfile {
        let name = ProfileName::parse(name).unwrap();
        ctx.profiles().unwrap().stored(&name).unwrap()
    }

    #[test]
    fn a_refused_refresh_moves_the_index_horizon_with_the_keychain() {
        use crate::env::Environment;
        let dir = std::env::temp_dir().join(format!("athena-note-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let ctx = Ctx {
            json: true,
            quiet: true,
            store: test_config(&dir),
            profile: Some("adult1".into()),
            vault: OnceCell::new(),
            outside: test_outside(&dir, MemoryKeys::new()),
        };
        let now = unix_secs();
        let mut before = session::test_session("mock", "a-900001.E-1001", None, now);
        before.tokens.refresh_token = Some("refresh-1".into());
        let entry = SessionEntry {
            storage: Some(StorageName::parse("adult1").unwrap()),
            org: "mock".into(),
            patient: "a-900001.E-1001".into(),
            label: None,
            relationship: None,
            environment: Environment::Custom,
            fhir_base: before.fhir_base.clone(),
            stored_at: rfc3339(now),
            signin_expires_at: Some(rfc3339(session::signin_expires_at(&before))),
            login: None,
        };
        let mut index = SessionIndex::default();
        index.upsert(entry.clone());
        index.save(&ctx.sessions_path().unwrap()).unwrap();
        // What the renewer stores after an invalid_grant: the same tokens,
        // stamped refused.
        let mut refused = before.clone();
        refused.refused_at = Some(now + 7);
        note_renewal(&ctx, &entry, &before, &refused);
        let saved = SessionIndex::load(&ctx.sessions_path().unwrap()).unwrap();
        assert_eq!(
            saved.sessions[0].signin_expires_at.as_deref(),
            Some(rfc3339(now + 7).as_str())
        );
        assert!(!session::usable(&refused, now));
        // Nothing answered: the index is left alone.
        let unchanged = before.clone();
        assert!(!renewed(&before, &unchanged));

        // A relabel while the command ran stands, and a sign-out is not undone.
        let mut index = SessionIndex::load(&ctx.sessions_path().unwrap()).unwrap();
        index.sessions[0].label = Some("renamed".into());
        index.save(&ctx.sessions_path().unwrap()).unwrap();
        note_renewal(&ctx, &entry, &before, &refused);
        let saved = SessionIndex::load(&ctx.sessions_path().unwrap()).unwrap();
        assert_eq!(saved.sessions[0].label.as_deref(), Some("renamed"));
        SessionIndex::default()
            .save(&ctx.sessions_path().unwrap())
            .unwrap();
        note_renewal(&ctx, &entry, &before, &refused);
        let saved = SessionIndex::load(&ctx.sessions_path().unwrap()).unwrap();
        assert!(saved.sessions.is_empty());
    }

    #[test]
    fn only_synthetic_servers_may_be_written_to_a_plain_file() {
        for base in [
            "http://127.0.0.1:4100/fhir/r4",
            "http://localhost:4100/x/fhir/r4",
            "https://api.preview.platform.athenahealth.com/fhir/r4",
            "https://api.preview.platform.athenahealth.com/fhir/r4/",
            "https://api.preview.platform.athenahealth.com/80000/brand/1/csg/1/fhir/r4",
            "https://api.preview.platform.athenahealth.com/195900/brand/1/csg/1/fhir/r4",
        ] {
            assert!(synthetic(base), "{base}");
        }
        for base in [
            "https://api.platform.athenahealth.com/fhir/r4",
            "https://api.platform.athenahealth.com/80000/brand/1/csg/1/fhir/r4",
            "https://api.preview.platform.athenahealth.com/900001/brand/1/csg/1/fhir/r4",
            "https://api.preview.platform.athenahealth.com/800001/fhir/r4",
            "https://api.preview.platform.athenahealth.com.example/fhir/r4",
            "https://127.0.0.1.example/fhir/r4",
            "http://127.0.0.1.example:80/fhir/r4",
            "not a url",
        ] {
            assert!(!synthetic(base), "{base}");
        }
    }

    /// A keychain in memory, a lock in `dir`, and no browser.
    fn test_outside(dir: &Path, keychain: impl KeyStore + 'static) -> Outside {
        Outside {
            keychain: Arc::new(keychain),
            lock: Some(dir.join("refresh.lock")),
            forget_browser: |_| Ok(false),
            named_browsers: || Ok(Vec::new()),
        }
    }

    /// The host, for a removal that has no token to revoke.
    fn removing(ctx: &Ctx) -> Host<'_> {
        struct Nowhere;
        impl crate::http::Http for Nowhere {
            fn call(
                &self,
                request: pk_cli_core::transport::HttpRequest,
            ) -> Result<pk_cli_core::transport::HttpResponse, CliError> {
                panic!("a request to {}", request.url)
            }
        }
        Host(ctx, &Nowhere)
    }

    /// A context over a temp directory, its vault keyed in memory.
    fn test_ctx(dir: &Path) -> Ctx {
        let ctx = Ctx {
            json: true,
            quiet: true,
            store: test_config(dir),
            profile: None,
            vault: OnceCell::new(),
            outside: test_outside(dir, MemoryKeys::new()),
        };
        let vault = Vault::new(MemoryKeys::new(), dir.join("vault"));
        let _ = ctx.vault.set(Arc::new(vault));
        ctx
    }

    fn old_entry(patient: &str, label: &str) -> SessionEntry {
        SessionEntry {
            storage: None,
            org: "wide".into(),
            patient: patient.into(),
            label: Some(label.into()),
            relationship: Some("self".into()),
            environment: Environment::Production,
            fhir_base: "https://api.platform.athenahealth.com/fhir/r4".into(),
            stored_at: "2026-01-01T00:00:00Z".into(),
            signin_expires_at: None,
            login: None,
        }
    }

    /// A session whose ID token names login `sub`, as a v0.3 keychain item.
    fn old_item(keys: &dyn KeyStore, patient: &str, sub: &str) {
        use base64::Engine;
        let b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD;
        let mut s = session::test_session("wide", patient, None, 1_000);
        s.tokens.id_token = Some(format!(
            "{}.{}.sig",
            b64.encode(br#"{"alg":"RS256"}"#),
            b64.encode(json!({"iss": "https://idp.example.test", "sub": sub}).to_string())
        ));
        let text = serde_json::to_string(&s).unwrap();
        keys.set(
            &session::key("wide", patient),
            &pk_cli_secrets::Secret::new(text),
        )
        .unwrap();
    }

    /// Revocations, answered 200 and counted.
    #[derive(Default)]
    struct Revocations(std::sync::Mutex<Vec<String>>);

    impl crate::http::Http for Revocations {
        fn call(
            &self,
            request: pk_cli_core::transport::HttpRequest,
        ) -> Result<pk_cli_core::transport::HttpResponse, CliError> {
            self.0.lock().unwrap().push(request.url.clone());
            Ok(pk_cli_core::transport::HttpResponse::new(200, ""))
        }
    }

    fn migrate(ctx: &Ctx, name: &str, patients: &[&str]) -> Result<(), CliError> {
        migrate_revoking(ctx, name, patients, &Revocations::default())
    }

    fn migrate_revoking(
        ctx: &Ctx,
        name: &str,
        patients: &[&str],
        http: &dyn crate::http::Http,
    ) -> Result<(), CliError> {
        let args = MigrateCmd {
            name: name.into(),
            org: "wide".into(),
            patients: patients.iter().map(|p| p.to_string()).collect(),
        };
        migrate_with(ctx, args, http)
    }

    /// `auth reset` counts what went as `entries_removed` (v0.9.0), and as
    /// `sign_ins_removed` too, deprecated, and names, as its remedy, the
    /// sign-in of each profile and practice the index listed. The index rows
    /// and the vault's entries go.
    #[test]
    fn a_reset_names_who_signs_in_again() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = test_ctx(dir.path());
        let profile = old_profile(&ctx, "adult1");
        let mut entry = old_entry("a-1.E-1", "first");
        entry.storage = Some(profile.storage().clone());
        let mut index = SessionIndex::default();
        index.upsert(entry);
        index.save(&ctx.sessions_path().unwrap()).unwrap();
        ctx.vault()
            .unwrap()
            .put("adult1/clinic/x", &pk_cli_secrets::Secret::new("{}"))
            .unwrap();
        let v = reset_done(&ctx).unwrap();
        assert_eq!(v["schema"], "auth-reset/v1", "{v}");
        assert_eq!(v["entries_removed"], 1, "{v}");
        assert_eq!(v["sign_ins_removed"], v["entries_removed"], "{v}");
        assert_eq!(v["ended_at_provider"], false, "{v}");
        let org = &ctx.index().unwrap().sessions;
        assert!(org.is_empty(), "{org:?}");
        assert!(
            v["remedy"]
                .as_str()
                .unwrap()
                .starts_with("sign in again: `athena --profile adult1 auth login --org "),
            "{v}"
        );
        let text = reset_text(&v);
        assert!(
            text.starts_with("Removed 1 sign-ins and the vault's key."),
            "{text}"
        );
        assert!(
            text.contains("\nSign in again: `athena --profile adult1 auth login --org "),
            "{text}"
        );
    }

    /// With no sign-in listed, the text names the sign-in command itself.
    #[test]
    fn a_reset_with_no_remedy_prints_the_sign_in_command() {
        let v = json!({"schema": "auth-reset/v1", "entries_removed": 0});
        let text = reset_text(&v);
        assert!(
            text.ends_with(
                "\nSign in again with `athena --profile <NAME> auth login --org <ORG>`."
            ),
            "{text}"
        );
    }

    /// A config that does not read: the remedy says who signs in again is not
    /// known, and why, in place of none.
    #[test]
    fn a_reset_whose_config_does_not_read_says_so_in_its_remedy() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = test_ctx(dir.path());
        old_profile(&ctx, "adult1");
        std::fs::write(ctx.config_path().unwrap(), "{broken").unwrap();
        let v = reset_done(&ctx).unwrap();
        let remedy = v["remedy"].as_str().unwrap();
        assert!(remedy.contains("which ones is not known"), "{remedy}");
        assert!(remedy.contains("auth login --org <ORG>"), "{remedy}");
    }

    #[test]
    fn capitalised_takes_the_first_letter_whatever_its_width() {
        assert_eq!(capitalised("sign in"), "Sign in");
        assert_eq!(capitalised("été"), "Été");
        assert_eq!(capitalised(""), "");
    }

    #[test]
    fn migrate_revokes_the_copy_it_does_not_keep() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = test_ctx(dir.path());
        let keys = ctx.outside.keychain.clone();
        let mut index = SessionIndex::default();
        index.upsert(old_entry("a-1.E-1", "first"));
        index.save(&ctx.sessions_path().unwrap()).unwrap();
        // The profile signed in again after the upgrade: an older copy in the
        // vault, and the v0.3 item, newer, with other tokens.
        let profile = old_profile(&ctx, "adult1");
        let revoke = Some("https://idp.example.test/revoke");
        let mut held = session::test_session("wide", "a-1.E-1", revoke, 500);
        held.tokens.access_token = "access-held".into();
        ctx.sessions(&profile).unwrap().save(&held).unwrap();
        let mut newer = session::test_session("wide", "a-1.E-1", revoke, 900);
        newer.tokens.access_token = "access-newer".into();
        keys.set(
            &session::key("wide", "a-1.E-1"),
            &pk_cli_secrets::Secret::new(serde_json::to_string(&newer).unwrap()),
        )
        .unwrap();

        let http = Revocations::default();
        migrate_revoking(&ctx, "adult1", &["first"], &http).unwrap();
        // The newer copy is kept and the dropped one's access token revoked
        // (it has no refresh token).
        let store = ctx.sessions(&profile).unwrap();
        let kept = store
            .load(&session::key("wide", "a-1.E-1"))
            .unwrap()
            .unwrap();
        assert_eq!(kept.tokens.access_token, "access-newer");
        assert_eq!(http.0.lock().unwrap().len(), 1);
        assert!(keys
            .get(&session::key("wide", "a-1.E-1"))
            .unwrap()
            .is_none());

        // Two copies of one grant (a renewal changed only the access token):
        // nothing is revoked, so the copy kept stays live.
        let mut index = ctx.index().unwrap();
        index.upsert(old_entry("a-1.E-2", "second"));
        index.save(&ctx.sessions_path().unwrap()).unwrap();
        let mut renewed = session::test_session("wide", "a-1.E-2", revoke, 900);
        renewed.tokens.refresh_token = Some("refresh-shared".into());
        renewed.tokens.access_token = "access-renewed".into();
        store.save(&renewed).unwrap();
        let mut stale = renewed.clone();
        stale.tokens.access_token = "access-stale".into();
        stale.tokens.obtained_at = 500;
        keys.set(
            &session::key("wide", "a-1.E-2"),
            &pk_cli_secrets::Secret::new(serde_json::to_string(&stale).unwrap()),
        )
        .unwrap();
        let http = Revocations::default();
        migrate_revoking(&ctx, "adult1", &["second"], &http).unwrap();
        assert!(http.0.lock().unwrap().is_empty());
        let kept = store
            .load(&session::key("wide", "a-1.E-2"))
            .unwrap()
            .unwrap();
        assert_eq!(kept.tokens.access_token, "access-renewed");
    }
    #[test]
    fn migrate_moves_the_named_sign_ins_into_the_profile_and_only_them() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = test_ctx(dir.path());
        let keys = ctx.outside.keychain.clone();
        let mut index = SessionIndex::default();
        for (patient, label, sub) in [
            ("a-1.E-1", "first", "login-a"),
            ("a-1.E-2", "second", "login-a"),
            ("a-1.E-3", "third", "login-b"),
        ] {
            index.upsert(old_entry(patient, label));
            old_item(&*keys, patient, sub);
        }
        index.upsert(old_entry("a-1.E-9", "gone"));
        index.save(&ctx.sessions_path().unwrap()).unwrap();

        migrate(&ctx, "adult1", &["first", "a-1.E-2", "gone"]).unwrap();
        let config = ctx.load().unwrap();
        assert!(config
            .profiles
            .contains(&ProfileName::parse("adult1").unwrap()));
        let index = ctx.index().unwrap();
        let adult1 = stored(&ctx, "adult1");
        let moved = index.matching(Some(adult1.storage()), None, None);
        assert_eq!(moved.len(), 2);
        assert!(moved[0].login.is_some() && moved[0].login == moved[1].login);
        // Nothing was stored for `gone`: it leaves the index.
        assert!(index.matching(None, Some("gone"), None).is_empty());
        assert_eq!(index.matching(None, None, None).len(), 1);
        assert!(keys
            .get(&session::key("wide", "a-1.E-1"))
            .unwrap()
            .is_none());
        assert!(keys
            .get(&session::key("wide", "a-1.E-3"))
            .unwrap()
            .is_some());
        let vault = ctx.vault().unwrap();
        assert_eq!(
            vault.names().unwrap(),
            vec![
                adult1.storage().entry("wide/a-1.E-1"),
                adult1.storage().entry("wide/a-1.E-2"),
            ]
        );
        let store = ctx.sessions(&adult1).unwrap();
        assert!(session::load(&*store, adult1.name(), moved[0]).is_ok());

        // A second run finds them moved and changes nothing.
        migrate(&ctx, "adult1", &["first", "second"]).unwrap();
        assert_eq!(ctx.index().unwrap(), index);

        // Another login's sign-in into the same profile: moved, and counted.
        migrate(&ctx, "adult1", &["third"]).unwrap();
        let index = ctx.index().unwrap();
        assert_eq!(distinct_logins(&index, &adult1), 2);
        let entry = index.matching(Some(adult1.storage()), Some("third"), None)[0].clone();
        assert_eq!(login_matches_profile(&index, &entry), Some(false));
    }

    #[test]
    fn migrate_refuses_a_label_the_profile_has_and_an_unknown_sign_in() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = test_ctx(dir.path());
        let keys = ctx.outside.keychain.clone();
        let mut index = SessionIndex::default();
        index.upsert(old_entry("a-1.E-1", "first"));
        let mut taken = old_entry("a-1.E-5", "first");
        let adult2 = old_profile(&ctx, "adult2");
        taken.storage = Some(adult2.storage().clone());
        index.upsert(taken);
        index.save(&ctx.sessions_path().unwrap()).unwrap();
        old_item(&*keys, "a-1.E-1", "login-b");

        let err = migrate(&ctx, "adult2", &["first"]).unwrap_err();
        assert_eq!(err.exit_code(), 2);
        assert!(err.remedy().unwrap().contains("auth relabel"), "{err}");
        let err = migrate(&ctx, "adult2", &["nobody"]).unwrap_err();
        assert_eq!(err.exit_code(), 4);
        let err = migrate(&ctx, "Adult2", &["first"]).unwrap_err();
        assert_eq!(err.exit_code(), 2);
        // A name `profiles add` refuses, before the sign-ins are looked at.
        let err = migrate(&ctx, "drive", &["nobody"]).unwrap_err();
        assert_eq!(err.exit_code(), 2);
        assert!(err.message().contains("`drive` cannot be"), "{err}");
        // Nothing moved and no profile was added, for a new name too.
        let err = migrate(&ctx, "adult3", &["nobody"]).unwrap_err();
        assert_eq!(err.exit_code(), 4);
        assert!(keys
            .get(&session::key("wide", "a-1.E-1"))
            .unwrap()
            .is_some());
        assert_eq!(ctx.profiles().unwrap().names().count(), 1);
    }

    /// A rename leaves every sign-in where it is. A removal takes the vault
    /// entries, the index rows and the profile, and a command still running
    /// as it stores nothing after. What an interrupted removal left is
    /// listed, and no later profile of that name sees it.
    #[test]
    fn a_profile_keeps_its_sign_ins_through_a_rename_and_takes_them_along_when_removed() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = test_ctx(dir.path());
        let name = |name: &str| ProfileName::parse(name).unwrap();
        let change = |f: &dyn Fn(&mut Profiles)| {
            ctx.update(|config| {
                f(&mut config.profiles);
                Ok(())
            })
            .unwrap();
        };
        let keep = |profile: &StoredProfile| {
            let session = session::test_session("clinic", "a-1.E-1", None, 1_000);
            let store = ctx.sessions(profile)?;
            store.save(&session)?;
            let mut entry = old_entry("a-1.E-1", "first");
            entry.storage = Some(profile.storage().clone());
            ctx.update_index(|index| {
                index.upsert(entry);
                Ok(())
            })
        };
        change(&|p| assert!(p.add(name("adult1"))));
        let first = stored(&ctx, "adult1");
        keep(&first).unwrap();
        change(&|p| p.rename(&name("adult1"), &name("adult3")).unwrap());
        let renamed = stored(&ctx, "adult3");
        assert_eq!(
            ctx.index()
                .unwrap()
                .resolve(&renamed, None, None)
                .unwrap()
                .patient,
            "a-1.E-1"
        );
        let account = session::key("clinic", "a-1.E-1");
        assert!(ctx
            .sessions(&renamed)
            .unwrap()
            .load(&account)
            .unwrap()
            .is_some());

        // Dropped from the config with its data left, as after a crash.
        change(&|p| assert!(p.remove(&name("adult3")) && p.add(name("adult3"))));
        let next = stored(&ctx, "adult3");
        assert!(ctx
            .sessions(&next)
            .unwrap()
            .load(&account)
            .unwrap()
            .is_none());
        let mut found = Leftovers::new(BIN, &ctx.profiles().unwrap()).unwrap();
        let args = LeftoversArgs::default();
        let vault = ctx.vault().unwrap();
        vault_leftovers(&vault, &args, &[], &mut found).unwrap();
        let left = found.list();
        assert_eq!(left.leftovers.len(), 1);
        assert_eq!(&left.leftovers[0].storage_name, first.storage());
        let late = keep(&first).unwrap_err();
        assert!(late.to_string().contains("was removed"), "{late}");
    }

    /// A move that replaces the profile's own copy, whose index write fails:
    /// the copy's tokens are revoked all the same, since nothing holds them
    /// any more, and then the command fails. The same command finishes it.
    #[test]
    fn a_failed_index_write_still_revokes_the_copy_a_migration_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = test_ctx(dir.path());
        let mut index = SessionIndex::default();
        index.upsert(old_entry("a-1.E-1", "first"));
        index.save(&ctx.sessions_path().unwrap()).unwrap();
        let adult1 = old_profile(&ctx, "adult1");
        sign_in(&ctx, &adult1, "a-1.E-1", "held", false);
        let mut newer = session::test_session("wide", "a-1.E-1", Some(REVOKE), 2_000);
        newer.tokens.access_token = "newer".into();
        let item = Secret::new(serde_json::to_string(&newer).unwrap());
        let account = session::key("wide", "a-1.E-1");
        ctx.outside.keychain.set(&account, &item).unwrap();
        // The index still reads, and cannot be locked to write it.
        let lock = dir.path().join(INDEX_LOCK);
        let _ = std::fs::remove_file(&lock);
        std::fs::create_dir(&lock).unwrap();

        let http = Endpoint::new(dir.path(), "");
        let failed = migrate_revoking(&ctx, "adult1", &["first"], &http).unwrap_err();
        assert!(failed.message().contains(INDEX_LOCK), "{failed}");
        assert_eq!(http.seen(), [("held".to_string(), 1)]);
        assert_eq!(ctx.index().unwrap().unassigned(), 1);

        std::fs::remove_dir(&lock).unwrap();
        migrate_revoking(&ctx, "adult1", &["first"], &http).unwrap();
        assert_eq!(http.seen().len(), 1, "the kept sign-in stays live");
        let index = ctx.index().unwrap();
        assert_eq!((index.sessions.len(), index.unassigned()), (1, 0));
        let entry = index.resolve(&adult1, Some("first"), None).unwrap();
        let kept = ctx.sessions(&adult1).unwrap().load(&entry.key());
        assert_eq!(kept.unwrap().unwrap().tokens.access_token, "newer");
    }

    /// The files v0.6.2 wrote, in `dir`, and the keychain it left: the
    /// vault's key and the one sign-in that is in no profile.
    fn upgraded(dir: &Path) -> (Ctx, Arc<MemoryKeys>) {
        use base64::Engine;
        let decode = |v: &Value| {
            let b64 = base64::engine::general_purpose::STANDARD;
            b64.decode(v.as_str().unwrap()).unwrap()
        };
        let old: Value =
            serde_json::from_str(include_str!("../tests/fixtures/written-by-v0.6.2.json")).unwrap();
        std::fs::create_dir_all(dir.join("vault")).unwrap();
        std::fs::write(dir.join("config.json"), old["config"].to_string()).unwrap();
        std::fs::write(dir.join(session::INDEX_FILE), old["index"].to_string()).unwrap();
        for (file, sealed) in old["vault"].as_object().unwrap() {
            std::fs::write(dir.join("vault").join(file), decode(sealed)).unwrap();
        }
        let keys = Arc::new(MemoryKeys::new());
        let key = Secret::new(old["vault_key"].as_str().unwrap());
        keys.set("vault-key", &key).unwrap();
        let mut ctx = test_ctx(dir);
        ctx.vault = OnceCell::new();
        let _ = ctx
            .vault
            .set(Arc::new(Vault::new(keys.clone(), dir.join("vault"))));
        for (account, item) in old["keychain"].as_object().unwrap() {
            let item = Secret::new(String::from_utf8(decode(item)).unwrap());
            ctx.outside.keychain.set(account, &item).unwrap();
        }
        (ctx, keys)
    }

    /// What tells one sign-in of the fixture from another.
    fn token(ctx: &Ctx, profile: &str, patient: &str) -> Option<String> {
        let store = ctx.sessions(&stored(ctx, profile)).unwrap();
        let found = store.load(&session::key("wide", patient)).unwrap();
        found.map(|s| s.tokens.access_token.clone())
    }

    const KID1: &str = "a-900001.E-1001";
    const KID2: &str = "a-900001.E-1002";
    const KID3: &str = "a-900001.E-1003";

    /// The vault's entry files.
    fn entries(dir: &Path) -> Vec<String> {
        let names = std::fs::read_dir(dir.join("vault")).unwrap();
        let mut names: Vec<String> = names
            .map(|f| f.unwrap().file_name().into_string().unwrap())
            .filter(|f| !f.starts_with('.'))
            .collect();
        names.sort();
        names
    }

    /// Everything athena keeps in `dir`, but its empty lock files.
    fn snapshot(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
        let mut out = Vec::new();
        for at in [dir.to_path_buf(), dir.join("vault")] {
            for f in std::fs::read_dir(at).unwrap() {
                let path = f.unwrap().path();
                if path.is_file() && path.extension() != Some("lock".as_ref()) {
                    out.push((path.clone(), std::fs::read(&path).unwrap()));
                }
            }
        }
        out.sort();
        out
    }

    /// v0.6.2's two profiles keep their sign-ins under the names they have,
    /// with no sign-in and no new key, and the one in no profile still
    /// moves. The config keeps the shape v0.6.2 reads until a rename, which
    /// moves nothing.
    #[test]
    fn what_v0_6_2_stored_works_without_a_new_sign_in() {
        let dir = tempfile::tempdir().unwrap();
        let (ctx, keys) = upgraded(dir.path());
        let newer = pk_cli_config::profile::NEWER_KEY;
        let files = entries(dir.path());
        assert_eq!(files.len(), 3);
        let of = |n: u32| Some(format!("dummy-access-{n}"));
        assert_eq!(token(&ctx, "adult1", KID1), of(11));
        assert_eq!(token(&ctx, "adult1", KID2), of(12));
        assert_eq!(token(&ctx, "adult2", KID1), of(21));
        let index = ctx.index().unwrap();
        assert_eq!(index.unassigned(), 1);
        let adult1 = stored(&ctx, "adult1");
        let kid2 = index.resolve(&adult1, Some("kid2"), None).unwrap();
        assert_eq!(kid2.patient, KID2);

        migrate(&ctx, "adult2", &["kid3"]).unwrap();
        assert_eq!(token(&ctx, "adult2", KID3), of(13));
        assert_eq!(ctx.index().unwrap().unassigned(), 0);
        let config = std::fs::read_to_string(ctx.config_path().unwrap()).unwrap();
        assert!(!config.contains(newer) && !config.contains("storage_name"));

        let files = entries(dir.path());
        ctx.update(|c| {
            c.profiles
                .rename(adult1.name(), &ProfileName::parse("home")?)
        })
        .unwrap();
        assert_eq!(token(&ctx, "home", KID1), of(11));
        assert_eq!(token(&ctx, "home", KID2), of(12));
        assert_eq!(entries(dir.path()), files);
        assert_eq!(keys.writes(), 1, "the key stays the one v0.6.2 made");
        let config = std::fs::read_to_string(ctx.config_path().unwrap()).unwrap();
        assert!(config.contains(newer));
    }

    /// With the vault's key lost, or refused, `profiles remove` changes
    /// nothing, its browser profile included. `auth reset` is the way out of
    /// a lost one: the removal then finishes, and sign-ins can be stored.
    #[test]
    fn a_removal_without_the_vaults_key_changes_nothing() {
        for lost in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let (mut ctx, keys) = upgraded(dir.path());
            match lost {
                true => keys.forget(),
                false => keys.cut_off(),
            }
            ctx.outside.forget_browser = |_| panic!("the browser profile was touched");
            let gone = stored(&ctx, "adult1");
            let before = snapshot(dir.path());
            let drop_entry = || panic!("the profile was dropped");
            let refused = removing(&ctx).remove_data(&gone, &drop_entry).unwrap_err();
            assert_eq!(snapshot(dir.path()), before);
            assert_eq!(refused.exit_code(), if lost { 1 } else { 5 }, "{refused}");
            let reset = refused
                .remedy()
                .is_some_and(|r| r.contains("athena auth reset"));
            assert_eq!(reset, lost, "{refused}");
            if !lost {
                continue;
            }
            // A read names the same way out.
            let entry = ctx.index().unwrap().resolve(&gone, Some("kid1"), None);
            let store = ctx.sessions(&gone).unwrap();
            let unread = session::load(&*store, gone.name(), &entry.unwrap()).unwrap_err();
            assert_eq!(unread.reason(), Some(KEY_UNUSABLE));
            assert!(unread.remedy().unwrap().contains("athena auth reset"));

            ctx.outside.forget_browser = |_| Ok(true);
            auth_reset(&ctx).unwrap();
            assert!(entries(dir.path()).is_empty());
            let index = ctx.index().unwrap();
            assert_eq!((index.sessions.len(), index.unassigned()), (1, 1));
            let drop_entry = || {
                ctx.update(|c| {
                    c.profiles.remove(gone.name());
                    Ok(())
                })
            };
            removing(&ctx).remove_data(&gone, &drop_entry).unwrap();
            assert_eq!(ctx.profiles().unwrap().names().count(), 1);
            migrate(&ctx, "adult2", &["kid3"]).unwrap();
            assert!(token(&ctx, "adult2", KID3).is_some());
        }
    }

    /// A keychain that has the key and does not give it: an error, or a dialog
    /// that nobody answers.
    struct Refuses(Arc<MemoryKeys>, Option<fn() -> CliError>);
    /// How long these tests wait for the keychain.
    const WAIT: Duration = Duration::from_millis(400);
    impl KeyStore for Refuses {
        fn get(&self, account: &str) -> Result<Option<Secret>, CliError> {
            if let Some(refusal) = self.1 {
                return Err(refusal());
            }
            // A dialog that nobody answers.
            std::thread::sleep(WAIT * 3);
            self.0.get(account)
        }
        fn set(&self, account: &str, value: &Secret) -> Result<(), CliError> {
            self.0.set(account, value)
        }
        fn delete(&self, account: &str) -> Result<bool, CliError> {
            self.0.delete(account)
        }
    }

    /// A key that is denied, refused, not answered or out of reach is not a
    /// lost one: a sign-out, a new sign-in and either removal stop with the
    /// vault, the index and the config as they were, and nothing revoked.
    #[test]
    fn a_keychain_that_refuses_stops_everything_with_nothing_changed() {
        // As `CredentialStore::get` says a denial, and as the library says a
        // refusal it can tell from other failures.
        let denied = || CliError::Keychain("reading credential: not allowed".into());
        let refused =
            || CliError::Auth("the keychain refused the read".into()).because(Reason::KeyNotRead);
        let dir = tempfile::tempdir().unwrap();
        let mut ctx = test_ctx(dir.path());
        ctx.outside.forget_browser = |_| panic!("the browser profile was touched");
        let (adult1, adult2) = (add_profile(&ctx, "adult1"), add_profile(&ctx, "adult2"));
        let keys = Arc::new(MemoryKeys::new());
        let use_keys = |ctx: &mut Ctx, keys: Arc<dyn KeyStore>| {
            let vault = Vault::new(keys, dir.path().join("vault")).bound_key_reads(WAIT);
            ctx.vault = OnceCell::new();
            let _ = ctx.vault.set(Arc::new(vault));
        };
        use_keys(&mut ctx, keys.clone());
        sign_in(&ctx, &adult1, "a-1.E-1", "held", true);
        sign_in(&ctx, &adult2, "a-1.E-1", "left", true);
        let left = Leftover {
            storage_name: adult2.storage().clone(),
            entries: 1,
            browser_profile: false,
            files: 1,
        };
        let before = snapshot(dir.path());
        let refusals: [(i32, Arc<dyn KeyStore>); 4] = [
            (1, Arc::new(Refuses(keys.clone(), Some(denied)))),
            (3, Arc::new(Refuses(keys.clone(), Some(refused)))),
            (3, Arc::new(Refuses(keys.clone(), None))),
            (5, keys.clone()),
        ];
        let http = Endpoint::new(dir.path(), "");
        for (code, refusing) in refusals {
            if code == 5 {
                keys.cut_off();
            }
            type Step<'a> = (&'a str, &'a dyn Fn(&Ctx) -> Result<(), CliError>);
            let steps: [Step; 4] = [
                ("auth logout", &|ctx| {
                    let store = ctx.sessions(&adult1)?;
                    let legacy = &*ctx.outside.keychain;
                    logout::sign_out(&http, &ctx.lock()?, &*store, legacy, "wide", "a-1.E-1")
                        .map(drop)
                }),
                ("auth login", &|ctx| {
                    let mut new = session::test_session("wide", "a-1.E-1", Some(REVOKE), 2_000);
                    new.tokens.access_token = "new".into();
                    login::store_replacing(&*ctx.sessions(&adult1)?, &new).map(drop)
                }),
                ("profiles remove", &|ctx| {
                    let drop_entry = || panic!("the profile was dropped");
                    Host(ctx, &http).remove_data(&adult1, &drop_entry)
                }),
                ("profiles leftovers --remove", &|ctx| {
                    Host(ctx, &http).remove_leftover(&left)
                }),
            ];
            for (what, step) in steps {
                // Each is a run of its own: none has read the key before.
                use_keys(&mut ctx, refusing.clone());
                let e = step(&ctx).unwrap_err();
                assert_eq!(e.exit_code(), code, "{what}: {e}");
                assert_eq!(snapshot(dir.path()), before, "{code} {what}");
            }
        }
        assert!(http.seen().is_empty());

        // The same commands once the keychain answers.
        keys.reconnect();
        use_keys(&mut ctx, keys.clone());
        ctx.outside.forget_browser = |_| Ok(true);
        Host(&ctx, &http).remove_leftover(&left).unwrap();
        let drop_entry = || Ok(());
        Host(&ctx, &http).remove_data(&adult1, &drop_entry).unwrap();
        let seen = http.seen();
        let revoked: Vec<&str> = seen.iter().map(|(token, _)| token.as_str()).collect();
        assert_eq!(revoked, ["held", "left"]);
        assert!(entries(dir.path()).is_empty());
    }

    /// A sign-in that is stored while a sign-out, or a removal, revokes the
    /// one before: it is deleted and revoked too, so no token stays live that
    /// the vault does not hold.
    #[test]
    fn a_sign_in_stored_during_a_revocation_is_revoked_too() {
        /// Stores another sign-in, once, as the first revocation is answered.
        struct Meanwhile<'a> {
            ctx: &'a Ctx,
            profile: &'a StoredProfile,
            patient: std::cell::Cell<Option<&'static str>>,
            seen: RefCell<Vec<String>>,
        }
        impl crate::http::Http for Meanwhile<'_> {
            fn call(
                &self,
                request: pk_cli_core::transport::HttpRequest,
            ) -> Result<pk_cli_core::transport::HttpResponse, CliError> {
                let body = request.body.clone().unwrap_or_default();
                let token = body.split('&').find_map(|p| p.strip_prefix("token="));
                self.seen.borrow_mut().push(token.unwrap().to_string());
                if let Some(patient) = self.patient.take() {
                    sign_in(self.ctx, self.profile, patient, "second", true);
                }
                Ok(pk_cli_core::transport::HttpResponse::new(200, ""))
            }
        }
        // The last is stored once the removal has listed what the vault has:
        // the first is in no index row, so it is revoked after that.
        for (removal, patient, listed) in [
            (false, "a-1.E-1", true),
            (true, "a-1.E-1", true),
            (true, "a-1.E-2", true),
            (true, "a-1.E-2", false),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let ctx = test_ctx(dir.path());
            let adult1 = add_profile(&ctx, "adult1");
            sign_in(&ctx, &adult1, "a-1.E-1", "first", listed);
            let http = Meanwhile {
                ctx: &ctx,
                profile: &adult1,
                patient: std::cell::Cell::new(Some(patient)),
                seen: Default::default(),
            };
            if removal {
                let drop_entry = || Ok(());
                Host(&ctx, &http).remove_data(&adult1, &drop_entry).unwrap();
            } else {
                let (lock, store) = (ctx.lock().unwrap(), ctx.sessions(&adult1).unwrap());
                let legacy = &*ctx.outside.keychain;
                let done =
                    logout::sign_out(&http, &lock, &*store, legacy, "wide", patient).unwrap();
                assert!(done.credential_removed && done.revoked);
            }
            let seen = http.seen.borrow().clone();
            assert_eq!(
                seen,
                ["first", "second"],
                "removal: {removal}, {patient}, {listed}"
            );
            assert!(entries(dir.path()).is_empty());
        }
    }

    /// A sign-in that can never be read is deleted, unrevoked, and said to be
    /// so once: an entry that does not decrypt, one that is no session, and one
    /// whose key is lost.
    #[test]
    fn a_sign_out_deletes_a_sign_in_that_can_never_be_read() {
        for fault in ["damaged", "no session", "lost key"] {
            let dir = tempfile::tempdir().unwrap();
            let mut ctx = test_ctx(dir.path());
            let keys = Arc::new(MemoryKeys::new());
            let open = || Arc::new(Vault::new(keys.clone(), dir.path().join("vault")));
            ctx.vault = OnceCell::new();
            let _ = ctx.vault.set(open());
            let adult1 = add_profile(&ctx, "adult1");
            sign_in(&ctx, &adult1, "a-1.E-1", "held", true);
            let files = entries(dir.path());
            match fault {
                "damaged" => {
                    std::fs::write(dir.path().join("vault").join(&files[0]), "PKV1 no").unwrap()
                }
                "no session" => {
                    let name = adult1.storage().entry("wide/a-1.E-1");
                    open().put(&name, &Secret::new("{}")).unwrap();
                }
                _ => keys.forget(),
            }
            ctx.vault = OnceCell::new();
            let _ = ctx.vault.set(open());
            let http = Endpoint::new(dir.path(), "");
            let store = ctx.sessions(&adult1).unwrap();
            let legacy = &*ctx.outside.keychain;
            let lock = ctx.lock().unwrap();
            let done = logout::sign_out(&http, &lock, &*store, legacy, "wide", "a-1.E-1").unwrap();
            assert!(
                done.credential_removed && done.lost && !done.revoked,
                "{fault}"
            );
            assert!(http.seen().is_empty(), "{fault}");
            assert!(entries(dir.path()).is_empty(), "{fault}");
            // Nothing is left to say it again about.
            let again = logout::sign_out(&http, &lock, &*store, legacy, "wide", "a-1.E-1").unwrap();
            assert!(!again.credential_removed && !again.lost, "{fault}");
        }
    }

    /// `auth logout` takes the index row of the sign-in it deleted, and leaves
    /// that of one stored for the patient since.
    #[test]
    fn a_row_goes_only_with_its_sign_in() {
        for stored_since in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let ctx = test_ctx(dir.path());
            let adult1 = add_profile(&ctx, "adult1");
            sign_in(&ctx, &adult1, "a-1.E-1", "first", true);
            let row = ctx.index().unwrap().sessions[0].clone();
            let (lock, store) = (ctx.lock().unwrap(), ctx.sessions(&adult1).unwrap());
            if !stored_since {
                store.delete(&row.key()).unwrap();
            }
            drop_row(&ctx, &lock, &*store, &adult1, &row).unwrap();
            let rows = ctx.index().unwrap().sessions.len();
            assert_eq!(rows, usize::from(stored_since));
        }
    }

    /// `profiles migrate` into a profile that holds the sign-in already reads
    /// both copies to revoke the one it drops. With the key refused it stops:
    /// both copies stay, and nothing is revoked.
    #[test]
    fn a_migration_stops_when_the_vaults_key_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let mut ctx = test_ctx(dir.path());
        let keys = Arc::new(MemoryKeys::new());
        let use_keys = |ctx: &mut Ctx, keys: Arc<dyn KeyStore>| {
            ctx.vault = OnceCell::new();
            let vault = Vault::new(keys, dir.path().join("vault"));
            let _ = ctx.vault.set(Arc::new(vault));
        };
        use_keys(&mut ctx, keys.clone());
        let mut index = SessionIndex::default();
        index.upsert(old_entry("a-1.E-1", "first"));
        index.save(&ctx.sessions_path().unwrap()).unwrap();
        let profile = old_profile(&ctx, "adult1");
        sign_in(&ctx, &profile, "a-1.E-1", "held", false);
        let mut newer = session::test_session("wide", "a-1.E-1", Some(REVOKE), 9_000);
        newer.tokens.access_token = "newer".into();
        let account = session::key("wide", "a-1.E-1");
        let item = Secret::new(serde_json::to_string(&newer).unwrap());
        ctx.outside.keychain.set(&account, &item).unwrap();

        let before = snapshot(dir.path());
        let http = Endpoint::new(dir.path(), "");
        let refused =
            || CliError::Auth("the keychain refused the read".into()).because(Reason::KeyNotRead);
        // Refused once: a person who then allows it must not lose a copy.
        struct Once(Arc<MemoryKeys>, std::sync::Mutex<Option<CliError>>);
        impl KeyStore for Once {
            fn get(&self, account: &str) -> Result<Option<Secret>, CliError> {
                match self.1.lock().unwrap().take() {
                    Some(refusal) => Err(refusal),
                    None => self.0.get(account),
                }
            }
            fn set(&self, account: &str, value: &Secret) -> Result<(), CliError> {
                self.0.set(account, value)
            }
            fn delete(&self, account: &str) -> Result<bool, CliError> {
                self.0.delete(account)
            }
        }
        let once = Once(keys.clone(), std::sync::Mutex::new(Some(refused())));
        use_keys(&mut ctx, Arc::new(once));
        let e = migrate_revoking(&ctx, "adult1", &["first"], &http).unwrap_err();
        assert_eq!(e.exit_code(), 3, "{e}");
        assert_eq!(snapshot(dir.path()), before);
        assert!(http.seen().is_empty());
        assert!(ctx.outside.keychain.get(&account).unwrap().is_some());

        migrate_revoking(&ctx, "adult1", &["first"], &http).unwrap();
        assert_eq!(http.seen(), [("held".to_string(), 1)]);
    }

    /// A sign-in that athenahealth issued and athena does not keep is revoked.
    #[test]
    fn a_sign_in_that_is_not_kept_is_revoked() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("vault")).unwrap();
        for refused in ["", "new"] {
            let http = Endpoint::new(dir.path(), refused);
            let mut new = session::test_session("wide", "a-1.E-1", Some(REVOKE), 2_000);
            new.tokens.access_token = "new".into();
            let e = not_kept(
                &http,
                Some(new),
                CliError::Other("the profile is gone".into()),
            );
            assert_eq!(http.seen(), [("new".to_string(), 0)]);
            assert_eq!(
                e.message().contains("could not be revoked"),
                !refused.is_empty()
            );
        }
    }

    /// The token of each revocation, and the vault's entries as it was asked
    /// for. The token `refused` is answered 503.
    struct Endpoint<'a> {
        dir: &'a Path,
        refused: &'a str,
        seen: std::sync::Mutex<Vec<(String, usize)>>,
    }

    impl<'a> Endpoint<'a> {
        fn new(dir: &'a Path, refused: &'a str) -> Self {
            let seen = Default::default();
            Endpoint { dir, refused, seen }
        }

        fn seen(&self) -> Vec<(String, usize)> {
            let mut seen = self.seen.lock().unwrap().clone();
            seen.sort();
            seen
        }
    }

    impl crate::http::Http for Endpoint<'_> {
        fn call(
            &self,
            request: pk_cli_core::transport::HttpRequest,
        ) -> Result<pk_cli_core::transport::HttpResponse, CliError> {
            assert_eq!(request.url, REVOKE);
            let body = request.body.clone().unwrap_or_default();
            let token = body.split('&').find_map(|p| p.strip_prefix("token="));
            let token = token.unwrap().to_string();
            let status = if token == self.refused { 503 } else { 200 };
            let held = entries(self.dir).len();
            self.seen.lock().unwrap().push((token, held));
            Ok(pk_cli_core::transport::HttpResponse::new(status, ""))
        }
    }

    const REVOKE: &str = "https://idp.example.test/revoke";

    /// Store a sign-in of `patient` whose access token is `token`, with an
    /// index row when `listed`.
    fn sign_in(ctx: &Ctx, profile: &StoredProfile, patient: &str, token: &str, listed: bool) {
        let mut s = session::test_session("wide", patient, Some(REVOKE), 1_000);
        s.tokens.access_token = token.into();
        ctx.sessions(profile).unwrap().save(&s).unwrap();
        if listed {
            let mut entry = old_entry(patient, token);
            entry.storage = Some(profile.storage().clone());
            ctx.update_index(|index| {
                index.upsert(entry);
                Ok(())
            })
            .unwrap();
        }
    }

    fn add_profile(ctx: &Ctx, name: &str) -> StoredProfile {
        let parsed = ProfileName::parse(name).unwrap();
        ctx.update(|c| Ok(c.profiles.add(parsed))).unwrap();
        stored(ctx, name)
    }

    /// `profiles remove` of a signed-in profile: every sign-in it has in the
    /// vault is revoked while its entry is still there, the one the index
    /// does not name too. Another profile's sign-in and row stay.
    #[test]
    fn a_removal_revokes_each_sign_in_before_it_deletes_it() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = test_ctx(dir.path());
        let (adult1, adult2) = (add_profile(&ctx, "adult1"), add_profile(&ctx, "adult2"));
        sign_in(&ctx, &adult1, "a-1.E-1", "listed", true);
        sign_in(&ctx, &adult1, "a-1.E-2", "unlisted", false);
        sign_in(&ctx, &adult2, "a-1.E-1", "other", true);
        let http = Endpoint::new(dir.path(), "");
        let drop_entry = || {
            assert_eq!(entries(dir.path()).len(), 1, "dropped before the deletes");
            ctx.update(|c| Ok(c.profiles.remove(adult1.name())))
                .map(drop)
        };
        Host(&ctx, &http).remove_data(&adult1, &drop_entry).unwrap();

        // Three entries were there for the first one, two for the second.
        let revoked = [("listed".to_string(), 3), ("unlisted".to_string(), 2)];
        assert_eq!(http.seen(), revoked);
        let vault = ctx.vault().unwrap();
        let kept = adult2.storage().entry("wide/a-1.E-1");
        assert_eq!(vault.names().unwrap(), [kept]);
        let rows = ctx.index().unwrap().sessions;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].storage.as_ref(), Some(adult2.storage()));
        let profiles = ctx.profiles().unwrap();
        assert_eq!(profiles.names().collect::<Vec<_>>(), [adult2.name()]);
    }

    /// A v0.2.x item the keychain will not delete keeps the profile listed,
    /// and its index row, so the same command finishes the removal.
    #[test]
    fn a_removal_that_leaves_an_item_behind_keeps_the_profile() {
        let dir = tempfile::tempdir().unwrap();
        let mut ctx = test_ctx(dir.path());
        let adult1 = add_profile(&ctx, "adult1");
        sign_in(&ctx, &adult1, "a-1.E-1", "listed", true);
        let item = logout::legacy_account("wide", "a-1.E-1");
        let keychain = Arc::new(StopAt {
            items: MemoryKeys::new(),
            at: std::sync::Mutex::new(Some((Step::Copied, item.clone()))),
        });
        let old = json!({"access_token": "old", "client_id": "c", "revocation_endpoint": REVOKE});
        let old = Secret::new(old.to_string());
        keychain.items.set(&item, &old).unwrap();
        ctx.outside.keychain = keychain.clone();

        let http = Endpoint::new(dir.path(), "");
        let drop_entry = || panic!("the profile was dropped");
        let left = Host(&ctx, &http)
            .remove_data(&adult1, &drop_entry)
            .unwrap_err();
        let remedy = left.remedy().unwrap();
        assert!(remedy.contains("profiles remove adult1` again"), "{left}");
        assert!(ctx.profiles().unwrap().contains(adult1.name()));
        assert_eq!(ctx.index().unwrap().sessions.len(), 1);
        assert!(keychain.items.get(&item).unwrap().is_some());

        let drop_entry = || {
            ctx.update(|c| Ok(c.profiles.remove(adult1.name())))
                .map(drop)
        };
        Host(&ctx, &http).remove_data(&adult1, &drop_entry).unwrap();
        assert!(keychain.items.get(&item).unwrap().is_none());
        assert!(ctx.index().unwrap().sessions.is_empty());
        assert!(ctx.profiles().unwrap().is_empty());
    }

    /// What a config made anew leaves: `profiles leftovers` lists the old
    /// profile's entries and rows, and removing them revokes each sign-in
    /// first, a refused one and an unreadable one no less removed. The new
    /// profile of the same name keeps its own.
    #[test]
    fn a_leftover_is_listed_and_revoked_before_it_is_removed() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = test_ctx(dir.path());
        let old = add_profile(&ctx, "adult1");
        sign_in(&ctx, &old, "a-1.E-1", "listed", true);
        sign_in(&ctx, &old, "a-1.E-2", "refused", true);
        let vault = ctx.vault().unwrap();
        let odd = old.storage().entry("wide/a-1.E-3");
        vault.put(&odd, &Secret::new("not a session")).unwrap();
        std::fs::remove_file(ctx.config_path().unwrap()).unwrap();
        let new = add_profile(&ctx, "adult1");
        sign_in(&ctx, &new, "a-1.E-1", "new", true);

        let http = Endpoint::new(dir.path(), "refused");
        let host = Host(&ctx, &http);
        let mut found = Leftovers::new(BIN, &ctx.profiles().unwrap()).unwrap();
        host.leftovers(&LeftoversArgs::default(), &mut found)
            .unwrap();
        let left = found.list().leftovers;
        assert_eq!(left.len(), 1);
        assert_eq!(&left[0].storage_name, old.storage());
        assert_eq!((left[0].entries, left[0].files), (3, 2));

        host.remove_leftover(&left[0]).unwrap();
        let revoked = [("listed".to_string(), 4), ("refused".to_string(), 4)];
        assert_eq!(http.seen(), revoked);
        let kept = new.storage().entry("wide/a-1.E-1");
        assert_eq!(vault.names().unwrap(), [kept]);
        let rows = ctx.index().unwrap().sessions;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].storage.as_ref(), Some(new.storage()));
    }

    /// The two sign-ins of one storage name that cannot be revoked are
    /// counted, for the warning.
    #[test]
    fn what_could_not_be_revoked_is_counted() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = test_ctx(dir.path());
        let adult1 = add_profile(&ctx, "adult1");
        sign_in(&ctx, &adult1, "a-1.E-1", "listed", true);
        sign_in(&ctx, &adult1, "a-1.E-2", "refused", true);
        let vault = ctx.vault().unwrap();
        let odd = adult1.storage().entry("wide/a-1.E-3");
        vault.put(&odd, &Secret::new("not a session")).unwrap();
        let http = Endpoint::new(dir.path(), "refused");
        let count = revoke_under(&vault, adult1.storage(), &http).unwrap();
        assert_eq!(count, 2);
    }

    /// A second sign-in whose index write fails: the tokens it replaced are
    /// revoked all the same, and then the command fails.
    #[test]
    fn a_failed_index_write_still_revokes_the_replaced_sign_in() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = test_ctx(dir.path());
        let adult1 = add_profile(&ctx, "adult1");
        sign_in(&ctx, &adult1, "a-1.E-1", "replaced", true);
        std::fs::write(ctx.sessions_path().unwrap(), "{").unwrap();

        let args = ["athena", "auth", "login", "--org", "wide"];
        let cli = Cli::try_parse_from(args).unwrap();
        let Command::Auth(AuthCmd::Login(args)) = cli.command else {
            panic!("not a sign-in")
        };
        let mut session = session::test_session("wide", "a-1.E-1", Some(REVOKE), 2_000);
        session.tokens.access_token = "new".into();
        let outcome = login::Outcome {
            session,
            relationship: None,
            not_granted: Vec::new(),
        };
        let store = ctx.sessions(&adult1).unwrap();
        let practice = Practice::default();
        let kept = keep_sign_in(&ctx, &args, &practice, &adult1, &*store, outcome).unwrap();
        let http = Endpoint::new(dir.path(), "");
        let failed = settle(&http, &kept).unwrap_err();
        assert!(failed.message().contains("in the vault"), "{failed}");
        assert_eq!(http.seen(), [("replaced".to_string(), 1)]);
        let now = store.load(&session::key("wide", "a-1.E-1")).unwrap();
        assert_eq!(now.unwrap().tokens.access_token, "new");
    }

    /// Sign-ins of one profile that overlap: each is stored and indexed under
    /// the lock by its practice and patient, whatever its label. So of one
    /// patient the last is kept, with the tokens it replaced revoked, and
    /// `auth logout --all` and `profiles remove` find every entry.
    #[test]
    fn overlapping_sign_ins_leave_nothing_behind() {
        for removal in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let ctx = test_ctx(dir.path());
            let adult1 = add_profile(&ctx, "adult1");
            let http = Endpoint::new(dir.path(), "");
            let store = ctx.sessions(&adult1).unwrap();
            // All three read the profile before any of them ended.
            let ended = [
                ("a-1.E-1", "kid1", "first"),
                ("a-1.E-1", "kid2", "second"),
                ("a-1.E-2", "kid2", "third"),
            ];
            for (patient, label, token) in ended {
                let args = ["athena", "auth", "login", "--org", "wide", "--label", label];
                let cli = Cli::try_parse_from(args).unwrap();
                let Command::Auth(AuthCmd::Login(args)) = cli.command else {
                    panic!("not a sign-in")
                };
                let mut session = session::test_session("wide", patient, Some(REVOKE), 2_000);
                session.tokens.access_token = token.into();
                let outcome = login::Outcome {
                    session,
                    relationship: None,
                    not_granted: Vec::new(),
                };
                let practice = Practice::default();
                let keep = || keep_sign_in(&ctx, &args, &practice, &adult1, &*store, outcome);
                let kept = ctx.lock().unwrap().hold(keep).unwrap();
                settle(&http, &kept).unwrap();
            }
            assert_eq!(http.seen(), [("first".to_string(), 1)]);
            assert_eq!(entries(dir.path()).len(), 2);
            let rows = ctx.index().unwrap().sessions;
            assert_eq!(rows.len(), 2);

            if removal {
                let drop_entry = || {
                    ctx.update(|c| Ok(c.profiles.remove(adult1.name())))
                        .map(drop)
                };
                Host(&ctx, &http).remove_data(&adult1, &drop_entry).unwrap();
            } else {
                let (lock, keychain) = (ctx.lock().unwrap(), &*ctx.outside.keychain);
                for row in &rows {
                    logout::sign_out(&http, &lock, &*store, keychain, &row.org, &row.patient)
                        .unwrap();
                }
            }
            assert!(entries(dir.path()).is_empty(), "removal: {removal}");
            let seen = http.seen();
            let revoked: Vec<&str> = seen.iter().map(|(token, _)| token.as_str()).collect();
            assert_eq!(revoked, ["first", "second", "third"]);
        }
    }

    /// `auth reset` clears the one vault every `--config` uses, so it says
    /// how many entries no profile of this config has. With the key lost it
    /// cannot tell, and still asks.
    #[test]
    fn a_reset_says_what_it_takes_from_other_configs() {
        let dir = tempfile::tempdir().unwrap();
        let (ctx, keys) = upgraded(dir.path());
        assert!(!reset_question(&ctx).contains("of them"));
        // Another config, with adult2 alone, beside the same vault.
        std::fs::write(ctx.config_path().unwrap(), r#"{"profiles":{"adult2":{}}}"#).unwrap();
        let asked = reset_question(&ctx);
        assert!(asked.contains(", 2 of them of no profile"), "{asked}");
        assert!(asked.contains("Every --config shares the vault"), "{asked}");
        keys.forget();
        let mut lost = test_ctx(dir.path());
        lost.vault = OnceCell::new();
        let vault = Vault::new(keys, dir.path().join("vault"));
        let _ = lost.vault.set(Arc::new(vault));
        let asked = reset_question(&lost);
        assert!(!asked.contains("of them"), "{asked}");
        assert!(asked.contains("Every --config shares the vault"), "{asked}");
    }

    /// A keychain whose item opens only through a dialog, as after an
    /// upgrade: each `get` is one.
    struct Asks(MemoryKeys, std::sync::atomic::AtomicUsize);

    impl KeyStore for Asks {
        fn get(&self, account: &str) -> Result<Option<Secret>, CliError> {
            self.1.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.0.get(account)
        }
        fn set(&self, account: &str, value: &Secret) -> Result<(), CliError> {
            self.0.set(account, value)
        }
        fn delete(&self, account: &str) -> Result<bool, CliError> {
            self.0.delete(account)
        }
        fn get_quiet(&self, _: &str) -> Result<pk_cli_secrets::QuietRead, CliError> {
            Ok(pk_cli_secrets::QuietRead::NeedsPerson)
        }
    }

    /// Counting the other configs' entries asks the person nothing: with a
    /// keychain that would show a dialog, the question leaves the number out.
    #[test]
    fn a_resets_question_raises_no_keychain_dialog() {
        let dir = tempfile::tempdir().unwrap();
        let keys = Arc::new(Asks(MemoryKeys::new(), Default::default()));
        let vault = || Arc::new(Vault::new(keys.clone(), dir.path().join("vault")));
        // An entry of another config's profile.
        let held = Secret::new("{}");
        vault().put("adult9/wide/a-1.E-1", &held).unwrap();
        keys.1.store(0, std::sync::atomic::Ordering::SeqCst);

        let mut ctx = test_ctx(dir.path());
        ctx.vault = OnceCell::new();
        let _ = ctx.vault.set(vault());
        let asked = reset_question(&ctx);
        assert!(!asked.contains("of them"), "{asked}");
        assert_eq!(
            keys.1.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "a dialog"
        );
    }

    /// A keychain that stops `profiles migrate` at one step of `account`'s
    /// move, once, as a kill there would.
    struct StopAt {
        items: MemoryKeys,
        at: std::sync::Mutex<Option<(Step, String)>>,
    }

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Step {
        /// The profile is added; the item is not read.
        Added,
        /// The copy is in the vault; the item is still there.
        Copied,
        /// The item is deleted; the index still has it in no profile.
        Deleted,
    }

    impl StopAt {
        fn stop(&self, step: Step, account: &str) -> Result<(), CliError> {
            let mut at = self.at.lock().unwrap();
            if *at == Some((step, account.to_string())) {
                *at = None;
                return Err(CliError::Other("stopped".into()));
            }
            Ok(())
        }
    }

    impl KeyStore for StopAt {
        fn get(&self, account: &str) -> Result<Option<Secret>, CliError> {
            self.stop(Step::Added, account)?;
            self.items.get(account)
        }
        fn set(&self, account: &str, value: &Secret) -> Result<(), CliError> {
            self.items.set(account, value)
        }
        fn delete(&self, account: &str) -> Result<bool, CliError> {
            self.stop(Step::Copied, account)?;
            let found = self.items.delete(account)?;
            self.stop(Step::Deleted, account)?;
            Ok(found)
        }
    }

    /// `profiles migrate` stopped after any step of either sign-in: the same
    /// command finishes it, each sign-in ends in the one profile, once, and
    /// meanwhile no other profile takes it and the profile cannot be
    /// removed with the only copy.
    #[test]
    fn a_migration_stopped_at_any_step_is_finished_by_the_same_command() {
        let patients = ["a-1.E-1", "a-1.E-2"];
        for (n, step) in [Step::Added, Step::Copied, Step::Deleted]
            .into_iter()
            .flat_map(|s| [(0, s), (1, s)])
        {
            let dir = tempfile::tempdir().unwrap();
            let mut ctx = test_ctx(dir.path());
            let at = Some((step, session::key("wide", patients[n])));
            let keychain = Arc::new(StopAt {
                items: MemoryKeys::new(),
                at: std::sync::Mutex::new(at),
            });
            let mut index = SessionIndex::default();
            for (patient, label) in patients.iter().zip(["first", "second"]) {
                index.upsert(old_entry(patient, label));
                old_item(&keychain.items, patient, "login-a");
            }
            index.save(&ctx.sessions_path().unwrap()).unwrap();
            old_profile(&ctx, "adult2");
            ctx.outside.keychain = keychain.clone();

            let what = format!("{step:?} of {}", patients[n]);
            let stopped = migrate(&ctx, "adult1", &["first", "second"]).unwrap_err();
            assert!(stopped.message().contains("stopped"), "{what}: {stopped}");
            // Still listed, and `n` moved whole before it.
            let adult1 = stored(&ctx, "adult1");
            assert_eq!(ctx.index().unwrap().unassigned(), 2 - n, "{what}");

            if step != Step::Added {
                let before = snapshot(dir.path());
                let other = migrate(&ctx, "adult2", &[patients[n]]).unwrap_err();
                assert_eq!(other.exit_code(), 2, "{what}: {other}");
                let finish = other.remedy().unwrap().to_string();
                assert!(finish.contains("profiles migrate adult1 --org wide"));
                let drop_entry = || panic!("the profile was dropped");
                let kept = removing(&ctx)
                    .remove_data(&adult1, &drop_entry)
                    .unwrap_err();
                assert_eq!(kept.remedy(), Some(finish.as_str()), "{what}");
                assert_eq!(snapshot(dir.path()), before, "{what}");
            }

            migrate(&ctx, "adult1", &["first", "second"]).unwrap();
            let index = ctx.index().unwrap();
            assert_eq!(index.sessions.len(), 2, "{what}");
            let store = ctx.sessions(&adult1).unwrap();
            for patient in patients {
                let entry = index.resolve(&adult1, Some(patient), None).unwrap();
                assert!(entry.login.is_some(), "{what}");
                let session = store.load(&entry.key()).unwrap().unwrap();
                assert_eq!(session.patient.as_deref(), Some(patient), "{what}");
                assert!(keychain.items.get(&entry.key()).unwrap().is_none());
            }
            assert_eq!(entries(dir.path()).len(), 2, "{what}");
        }
    }

    /// Stopped before the profile is added, nothing has changed; stopped
    /// before the tokens of a replaced copy are revoked, the move is whole.
    #[test]
    fn a_migration_stopped_at_either_end_is_whole() {
        struct Killed;
        impl crate::http::Http for Killed {
            fn call(
                &self,
                _: pk_cli_core::transport::HttpRequest,
            ) -> Result<pk_cli_core::transport::HttpResponse, CliError> {
                panic!("killed before the revocation")
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let ctx = test_ctx(dir.path());
        let mut index = SessionIndex::default();
        index.upsert(old_entry("a-1.E-1", "first"));
        index.save(&ctx.sessions_path().unwrap()).unwrap();
        let adult1 = old_profile(&ctx, "adult1");
        let revoke = Some("https://idp.example.test/revoke");
        let mut held = session::test_session("wide", "a-1.E-1", revoke, 500);
        held.tokens.access_token = "access-held".into();
        ctx.sessions(&adult1).unwrap().save(&held).unwrap();
        let newer = session::test_session("wide", "a-1.E-1", revoke, 900);
        let item = Secret::new(serde_json::to_string(&newer).unwrap());
        let account = session::key("wide", "a-1.E-1");
        ctx.outside.keychain.set(&account, &item).unwrap();

        // The config's lock file cannot be made: the add fails.
        let before = snapshot(dir.path());
        let mut blocked = test_ctx(dir.path());
        blocked.outside.keychain = ctx.outside.keychain.clone();
        let store = ConfigStore::new(BIN).with_override(Some(dir.path().join("config.json")));
        blocked.store = Arc::new(store.with_lock_dir(dir.path().join("config.json")));
        assert!(migrate(&blocked, "adult3", &["first"]).is_err());
        assert_eq!(snapshot(dir.path()), before);

        let killed = std::panic::AssertUnwindSafe(|| {
            let _ = migrate_revoking(&ctx, "adult1", &["first"], &Killed);
        });
        assert!(std::panic::catch_unwind(killed).is_err());
        let index = ctx.index().unwrap();
        assert_eq!(index.unassigned(), 0);
        let entry = index.resolve(&adult1, Some("first"), None).unwrap();
        let kept = ctx.sessions(&adult1).unwrap().load(&entry.key());
        assert_eq!(kept.unwrap().unwrap().tokens.access_token, "access-1");
        migrate(&ctx, "adult1", &["first"]).unwrap();
        assert_eq!(ctx.index().unwrap(), index);
    }

    /// A renewal writes its session back while `auth reset` runs: the reset
    /// waits for it and removes that one too.
    #[test]
    fn a_reset_during_a_renewal_leaves_no_sign_in() {
        let dir = tempfile::tempdir().unwrap();
        let (ctx, keys) = upgraded(dir.path());
        let renewing = ctx.sessions(&stored(&ctx, "adult1")).unwrap();
        let account = session::key("wide", KID1);
        let session = renewing.load(&account).unwrap().unwrap();
        std::thread::scope(|s| {
            let reset = ctx
                .lock()
                .unwrap()
                .hold(|| {
                    let reset = s.spawn(|| {
                        let mut other = test_ctx(dir.path());
                        other.vault = OnceCell::new();
                        let vault = Vault::new(keys.clone(), dir.path().join("vault"));
                        let _ = other.vault.set(Arc::new(vault));
                        auth_reset(&other)
                    });
                    let started = std::time::Instant::now();
                    while !entries(dir.path()).is_empty() {
                        assert!(started.elapsed().as_secs() < 10, "nothing was removed");
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    renewing.save(&session)?;
                    Ok(reset)
                })
                .unwrap();
            reset.join().unwrap().unwrap();
        });
        assert!(entries(dir.path()).is_empty());
    }

    #[test]
    fn the_command_tree_is_consistent() {
        Cli::command().debug_assert();
    }

    #[test]
    fn labels_are_checked() {
        assert!(validate_label("--label", "kid1").is_ok());
        assert!(validate_label("--label", "kid_2").is_ok());
        assert!(validate_label("--label", "two words").is_err());
        assert!(validate_label("--label", "").is_err());
    }

    /// `documents download --all` stops after one try where the token cannot be
    /// renewed, and does not skip the files that are left.
    #[test]
    fn a_download_that_cannot_renew_its_token_stops() {
        use super::mock;
        let m = mock::Mock::start(0);
        let dir = tempfile::tempdir().unwrap();
        let ctx = test_ctx(dir.path());
        let mut session = session::test_session("wide", mock::PATIENT, None, unix_secs());
        session.fhir_base = m.fhir_base();
        session.token_endpoint = format!("{}/oauth2/v1/token", m.origin());
        session.client_id = mock::CLIENT_ID.into();
        session.tokens.access_token = "access".into();
        session.tokens.refresh_token = Some("refresh".into());
        session.tokens.expires_at = Some(unix_secs() + 3_600);
        m.accept("access", "refresh");
        let store = Arc::new(pk_med_smart::MemoryStore::default());
        store.save(&session).unwrap();
        let http = BlockingTransport::new().unwrap();
        let lock = RefreshLock::at(dir.path().join("refresh.lock"));
        let live = Live::start(store, lock, http.clone(), session).unwrap();
        let client = Client::new(http, live).unwrap().sleeper(|_| {});
        m.set_mode("token-down");
        let out = dir.path().join("files");
        let e = download_all(&ctx, &client, &out, &RangeArgs::default()).unwrap_err();
        assert_eq!(e.exit_code(), 5, "{e}");
        assert_eq!(m.token_requests(), 1);
    }

    /// `profiles remove --force` as the binary runs it, which a test of the binary
    /// cannot: its HOME is a scratch folder, where macOS has no keychain.
    #[test]
    fn a_removal_rewrites_the_config_whole_and_for_its_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let (ctx, _) = upgraded(dir.path());
        let path = dir.path().join("config.json");
        let mut config: Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        config["profiles"]["adult1"]["a_later_setting"] = json!(true);
        std::fs::write(&path, config.to_string()).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let before = entries(dir.path()).len();

        // Its sign-in's server is a closed port: the tokens are deleted unrevoked.
        let remove = ProfilesCmd::Shared(ProfilesWithoutAdopt::Remove {
            name: "adult2".into(),
            force: true,
        });
        profiles_cmd(&ctx, &CommonArgs::default(), remove).unwrap();
        let left = ctx.load().unwrap().profiles;
        let names: Vec<_> = left.names().map(|n| n.to_string()).collect();
        assert_eq!(names, ["adult1"]);
        assert_eq!(entries(dir.path()).len(), before - 1);
        assert!(token(&ctx, "adult1", KID1).is_some());
        let now: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(now["profiles"]["adult1"], config["profiles"]["adult1"]);
        assert_eq!(now["practices"], config["practices"]);
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    /// A key that the keychain did not give, or that is lost, is the error of `auth
    /// status`: no profile shows as signed out for it. A sign-in that is damaged, or
    /// that a newer athena stored, is in its own row, beside the good ones.
    #[test]
    fn auth_status_does_not_take_a_keychain_for_signed_out() {
        let dir = tempfile::tempdir().unwrap();
        let (mut ctx, keys) = upgraded(dir.path());
        ctx.profile = Some("adult1".into());
        let select = Select::default();
        auth_status(&ctx, &select).unwrap();
        let reopen = |ctx: &mut Ctx| {
            ctx.vault = OnceCell::new();
            let vault = Vault::new(keys.clone(), dir.path().join("vault"));
            let _ = ctx.vault.set(Arc::new(vault));
        };
        for (how, code, reason) in [
            (Some(Refusal::Denied), 1, Some(Reason::KeyNotRead)),
            (None, 5, None),
        ] {
            match how {
                Some(how) => keys.refuse(how),
                None => keys.cut_off(),
            }
            reopen(&mut ctx);
            let e = auth_status(&ctx, &select).unwrap_err();
            assert_eq!(e.exit_code(), code, "{e}");
            assert!(reason.is_none() || e.reason() == reason, "{e}");
            keys.reconnect();
        }
        reopen(&mut ctx);
        let profile = stored(&ctx, "adult1");
        let entry = ctx
            .index()
            .unwrap()
            .resolve(&profile, Some("kid1"), None)
            .unwrap();
        let name = session::sessions(&ctx.vault().unwrap(), &profile, &ctx.store)
            .entry_name(&entry.key())
            .unwrap();
        let vault = ctx.vault().unwrap();
        let newer = r#"{"format":99,"another":"shape"}"#;
        for kept in ["not a session", newer] {
            vault.put(&name, &Secret::new(kept)).unwrap();
            auth_status(&ctx, &select).unwrap();
            let index = ctx.index().unwrap();
            let entries = index.matching(Some(profile.storage()), None, None);
            let store = ctx.sessions(&profile).unwrap();
            let held = store.load(&session::key("wide", KID2)).unwrap().unwrap();
            let now = held.tokens.obtained_at + 1;
            let (rows, usable) = sign_in_rows(&*store, &entries, now).unwrap();
            assert!(usable, "the other one is");
            let row = |label: &str| rows.iter().find(|r| r["label"] == label).unwrap();
            assert_eq!(row("kid1")["usable"], false, "{kept}");
            assert!(row("kid1")["error"].is_string(), "{kept}");
            assert_eq!(row("kid2")["usable"], true, "{kept}");
            assert!(row("kid2").get("error").is_none());
        }
        keys.forget();
        reopen(&mut ctx);
        let e = auth_status(&ctx, &select).unwrap_err();
        assert!(e.remedy().unwrap().contains("athena auth reset"), "{e}");
    }
}
