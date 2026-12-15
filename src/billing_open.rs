//! `athena billing open`: quick pay in the owner's own browser, then the page
//! they save from it (`docs/api.md`, "Quick pay's page").
//!
//! athena opens the address and no more. The owner presses Continue and saves
//! the page; athena reads nothing from the browser and watches one folder for
//! the PDF.
//!
//! The statement's code opens the bill with no sign-in, so it is a credential.
//! An address given to the opener would be in a process's arguments, where
//! other users of the machine can read it. The opener gets an owner-only local
//! file instead, which sends the browser on to the address and is deleted soon
//! after.

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime};

use pk_cli_core::CliError;
use pk_cli_secrets::Secret;

use crate::billing::{self, Page};

/// The page, without its query.
pub const PAGE: &str = "https://payment.patient.athenahealth.com/statement/";
/// How long the redirect file stays for the browser to read it.
const REDIRECT_LIFE: Duration = Duration::from_secs(30);
/// How long the opener gets. One that is still running then is the browser.
const OPENER_WAIT: Duration = Duration::from_secs(10);
/// A file's creation time can trail the clock by a filesystem's tick.
const CLOCK_SLACK: Duration = Duration::from_secs(1);

/// A statement's code.
pub struct Code(Secret);

impl Code {
    /// As the statement prints it (with dashes) or as its address has it.
    pub fn parse(raw: &Secret) -> Result<Code, CliError> {
        let code: String = raw
            .expose()
            .chars()
            .filter(|c| !c.is_whitespace() && *c != '-')
            .collect();
        if !(6..=40).contains(&code.len()) || !code.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return Err(CliError::Usage(
                "that is not a statement code: it is letters and digits, with or without dashes"
                    .into(),
            ));
        }
        Ok(Code(Secret::new(code)))
    }
}

/// The local file that sends the browser to the page, in a directory of its
/// own that only the owner can open. Both go when it is dropped.
struct Redirect {
    dir: PathBuf,
}

impl Redirect {
    fn failed(e: std::io::Error) -> CliError {
        CliError::Other(format!(
            "the page that opens quick pay cannot be written: {e}"
        ))
    }

    fn create() -> Result<Redirect, CliError> {
        let dir = std::env::temp_dir().join(format!(
            "athena-quickpay-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let mut private = std::fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut private, 0o700);
        // Fails if anything is there already, so no one else's directory is
        // ever written to.
        private.create(&dir).map_err(Self::failed)?;
        Ok(Redirect { dir })
    }

    fn write(&self, code: &Code) -> Result<(), CliError> {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        // The code is letters and digits only: nothing here needs escaping.
        let page = Secret::new(format!(
            "<!doctype html><meta charset=\"utf-8\"><meta name=\"referrer\" content=\"no-referrer\">\
             <meta http-equiv=\"refresh\" content=\"0;url={PAGE}?code={}&amp;src=statement\">\
             <title>Quick pay</title>\n",
            code.0.expose()
        ));
        options
            .open(self.file())
            .and_then(|mut f| f.write_all(page.expose().as_bytes()))
            .map_err(Self::failed)
    }

    fn file(&self) -> PathBuf {
        self.dir.join("open.html")
    }
}

impl Drop for Redirect {
    fn drop(&mut self) {
        if let Err(e) = std::fs::remove_dir_all(&self.dir) {
            if e.kind() != std::io::ErrorKind::NotFound {
                eprintln!(
                    "warning: {} holds the statement's code and could not be deleted: {e}",
                    self.dir.display()
                );
            }
        }
    }
}

/// Open `file` in the default browser. `ATHENA_OPENER` names another program
/// to give it to.
pub fn default_browser(file: &Path) -> Result<(), CliError> {
    let named = std::env::var_os("ATHENA_OPENER").filter(|v| !v.is_empty());
    let system = if cfg!(target_os = "macos") {
        "/usr/bin/open"
    } else {
        "xdg-open"
    };
    let failed = |why: String| {
        CliError::Other(format!("the browser did not open: {why}")).with_remedy(format!(
            "open {PAGE} yourself, enter the code, save the page as a PDF, then run `athena billing show <FILE>`"
        ))
    };
    let mut child = Command::new(named.unwrap_or_else(|| OsString::from(system)))
        .arg(file)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| failed(e.to_string()))?;
    let deadline = Instant::now() + OPENER_WAIT;
    while Instant::now() < deadline {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(status)) => return Err(failed(status.to_string())),
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => return Err(failed(e.to_string())),
        }
    }
    Ok(())
}

/// What tells one state of a file from another.
#[derive(Clone, PartialEq, Eq)]
struct Seen {
    size: u64,
    modified: Option<SystemTime>,
}

/// The folder the page is saved in.
pub struct Downloads {
    dir: PathBuf,
    since: SystemTime,
    before: HashSet<(PathBuf, u64)>,
    poll: Duration,
}

/// A file's number on its disk, which a replaced file does not keep.
fn number(meta: &std::fs::Metadata) -> u64 {
    #[cfg(unix)]
    {
        std::os::unix::fs::MetadataExt::ino(meta)
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        0
    }
}

impl Downloads {
    /// The folder as it is now: nothing in it counts as saved later.
    pub fn watch(dir: &Path, poll: Duration) -> Result<Downloads, CliError> {
        let mut out = Downloads {
            dir: dir.to_path_buf(),
            since: SystemTime::now(),
            before: HashSet::new(),
            poll,
        };
        out.before = out
            .pdfs()?
            .into_iter()
            .map(|(path, meta)| (path, number(&meta)))
            .collect();
        Ok(out)
    }

    /// Every PDF in the folder by its name, links left out.
    fn pdfs(&self) -> Result<Vec<(PathBuf, std::fs::Metadata)>, CliError> {
        let shown = self.dir.display();
        let entries = std::fs::read_dir(&self.dir).map_err(|e| {
            let message = format!("the folder {shown} cannot be read: {e}");
            match e.kind() {
                std::io::ErrorKind::NotFound => CliError::NotFound(message),
                _ => CliError::Other(message),
            }
            .with_remedy("name the folder your browser saves to with --downloads <DIR>")
        })?;
        Ok(entries
            .flatten()
            .filter(|e| {
                Path::new(&e.file_name())
                    .extension()
                    .is_some_and(|x| x.eq_ignore_ascii_case("pdf"))
            })
            .filter_map(|e| Some((e.path(), e.metadata().ok()?)))
            .filter(|(_, meta)| meta.is_file())
            .collect())
    }

    /// Whether a file was made since the watch began. One moved in keeps the
    /// date it was made, so an old one is still old.
    fn is_new(&self, path: &Path, meta: &std::fs::Metadata) -> bool {
        !self.before.contains(&(path.to_path_buf(), number(meta)))
            && meta
                .created()
                .or_else(|_| meta.modified())
                .is_ok_and(|made| made + CLOCK_SLACK >= self.since)
    }

    /// Wait for the page. `tick` runs at each look at the folder, and `say`
    /// gets a line for the owner.
    fn wait(
        &self,
        timeout: Duration,
        mut tick: impl FnMut(),
        say: &mut dyn FnMut(&str),
    ) -> Result<(PathBuf, Page), CliError> {
        let deadline = Instant::now() + timeout;
        let mut last: HashMap<PathBuf, Seen> = HashMap::new();
        let mut read: HashMap<PathBuf, Seen> = HashMap::new();
        let mut unreadable: Option<CliError> = None;
        loop {
            tick();
            for (path, meta) in self.pdfs()? {
                if !self.is_new(&path, &meta) {
                    continue;
                }
                let now = Seen {
                    size: meta.len(),
                    modified: meta.modified().ok(),
                };
                // Settled when two looks in a row see the same file.
                let settled = last.insert(path.clone(), now.clone()).as_ref() == Some(&now);
                if !settled || now.size == 0 || read.get(&path) == Some(&now) {
                    continue;
                }
                read.insert(path.clone(), now);
                let left = deadline.saturating_duration_since(Instant::now());
                match billing::recognize(&path, left.max(Duration::from_secs(5))) {
                    Ok(Some(page)) => return Ok((path, page)),
                    Ok(None) => {}
                    Err(e) => {
                        say(&format!("The page you saved cannot be read: {e}"));
                        say("Still waiting: wait for the bill to load, then save it under a new name.");
                        unreadable = Some(e);
                    }
                }
            }
            if Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(
                self.poll
                    .min(deadline.saturating_duration_since(Instant::now())),
            );
        }
        if let Some(e) = unreadable {
            return Err(e);
        }
        // Their number only: a name can say what another document is.
        let others = match read.len() {
            0 => String::new(),
            1 => " (1 other new PDF was left alone)".into(),
            n => format!(" ({n} other new PDFs were left alone)"),
        };
        Err(CliError::Other(format!(
            "no quick pay page was saved to {} within {} seconds{others}",
            self.dir.display(),
            timeout.as_secs()
        ))
        .with_remedy(
            "if you saved it elsewhere, run `athena billing show <FILE>`; --timeout waits longer",
        ))
    }
}

/// Open quick pay for `code` with `opener` and wait for the saved page.
pub fn run(
    code: Code,
    opener: &dyn Fn(&Path) -> Result<(), CliError>,
    downloads: &Downloads,
    timeout: Duration,
    say: &mut dyn FnMut(&str),
) -> Result<(PathBuf, Page), CliError> {
    let redirect = Redirect::create()?;
    // Ctrl-C ends the process without dropping anything, so it has its own
    // way to delete the file, in place before the code is written to it.
    let dir = redirect.dir.clone();
    ctrlc::set_handler(move || {
        let _ = std::fs::remove_dir_all(&dir);
        std::process::exit(130);
    })
    .map_err(|e| CliError::Other(format!("Ctrl-C cannot be handled: {e}")))?;
    redirect.write(&code)?;
    drop(code);
    opener(&redirect.file())?;
    say("Quick pay is opening in your browser. athena clicks nothing and reads nothing there.");
    say("1. Press Continue, and wait for the bill.");
    say("2. Print the page: choose Save as PDF, with \"Headers and footers\" on under More settings.");
    say(&format!(
        "3. Save it to {} under a new name. Waiting up to {} seconds.",
        downloads.dir.display(),
        timeout.as_secs()
    ));
    let opened = Instant::now();
    let mut redirect = Some(redirect);
    downloads.wait(
        timeout,
        || {
            if opened.elapsed() >= REDIRECT_LIFE {
                redirect = None;
            }
        },
        say,
    )
}

#[cfg(test)]
#[path = "billing_open_tests.rs"]
mod tests;
