//! One visit to athenahealth quick pay's page for one statement, in a Chrome
//! window athena opens and closes (`docs/api.md`, "Quick pay").
//!
//! The owner runs the command with their statement's code, and the page it
//! opens is their own bill. athena navigates once, reads what the page
//! itself loads and closes the window: it clicks and fills nothing, sends no
//! request of its own, and does not try again.
//!
//! The address only fills in the page's form. The bill loads once Continue is
//! pressed, behind a reCAPTCHA check that a person is there, so the owner
//! presses it: athena never does.
//!
//! The code opens the bill with no sign-in, so it is handled as a
//! credential. Chrome starts on an empty page athena serves on 127.0.0.1,
//! and the code goes to it over the debugging connection, so it is in no
//! process's arguments. No error holds an address. The browser profile,
//! whose history has the address, is removed when the window closes.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use base64::Engine as _;
use pk_cli_browser::{BrowserError, HostRule, Launch};
use pk_cli_core::CliError;
use pk_cli_secrets::Secret;
use serde_json::{json, Value};
use tungstenite::{Message, WebSocket};

/// The page, without its query.
pub const PAGE: &str = "https://payment.patient.athenahealth.com/statement/";
const PAGE_HOST: &str = "payment.patient.athenahealth.com";
/// The name the visit's own browser profile is kept under while it runs.
const BROWSER: &str = "athena-quickpay";
/// How long the owner has to press Continue and the page to load its bill.
pub const TIMEOUT: Duration = Duration::from_secs(300);
const CALL_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_BODY: usize = 10 * 1024 * 1024;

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

    fn address(&self) -> Secret {
        Secret::new(format!("{PAGE}?code={}&src=statement", self.0.expose()))
    }
}

/// A response the page loaded.
pub struct Loaded {
    pub method: String,
    pub host: String,
    /// Without the query.
    pub path: String,
    pub status: u64,
    pub mime: String,
    pub body: Vec<u8>,
}

fn upstream(what: impl Into<String>) -> CliError {
    CliError::Upstream(what.into())
}

/// Open the page for `code` once and hand each response it loads from
/// `hosts` to `read`, until `read` has what it wants.
pub fn visit<T>(
    code: &Code,
    hosts: &[HostRule],
    mut read: impl FnMut(Loaded) -> Result<Option<T>, CliError>,
) -> Result<T, CliError> {
    let blank = BlankPage::serve()?;
    // Removed on every way out, once Chrome has gone: declared before it.
    let _profile = VisitProfile;
    let browser = Launch::new(BROWSER)
        .url(&blank.address)
        .quiet(true)
        .ctrl_c(true)
        .spawn()
        .map_err(|e: BrowserError| CliError::from(e))?;
    let result = watch(code, hosts, &mut read);
    drop(browser);
    result
}

fn watch<T>(
    code: &Code,
    hosts: &[HostRule],
    read: &mut impl FnMut(Loaded) -> Result<Option<T>, CliError>,
) -> Result<T, CliError> {
    let mut chrome = Chrome::connect()?;
    let session = chrome.attach()?;
    chrome.call(Some(&session), "Network.enable", json!({}))?;
    let address = code.address();
    let sent = chrome.call(
        Some(&session),
        "Page.navigate",
        json!({ "url": address.expose() }),
    )?;
    if sent.get("errorText").is_some() {
        return Err(upstream("quick pay's page did not open"));
    }
    let deadline = Instant::now() + TIMEOUT;
    let mut methods: HashMap<String, String> = HashMap::new();
    let mut pending: HashMap<String, Loaded> = HashMap::new();
    while Instant::now() < deadline {
        let Some(event) = chrome.event()? else {
            continue;
        };
        let params = &event["params"];
        let id = params["requestId"].as_str().unwrap_or_default().to_string();
        match event["method"].as_str().unwrap_or_default() {
            "Network.requestWillBeSent" => {
                let method = params["request"]["method"].as_str().unwrap_or_default();
                methods.insert(id, method.to_string());
            }
            "Network.responseReceived" => {
                let response = &params["response"];
                let url = response["url"].as_str().unwrap_or_default();
                let Some((host, path)) = host_and_path(url) else {
                    continue;
                };
                if hosts.iter().any(|h| h.matches_url(url)) {
                    let loaded = Loaded {
                        method: methods.remove(&id).unwrap_or_default(),
                        host,
                        path,
                        status: response["status"].as_f64().unwrap_or_default() as u64,
                        mime: response["mimeType"].as_str().unwrap_or_default().into(),
                        body: Vec::new(),
                    };
                    pending.insert(id, loaded);
                }
            }
            "Network.loadingFinished" => {
                let Some(mut loaded) = pending.remove(&id) else {
                    continue;
                };
                // A preflight or a redirect has no body to give.
                let body = match chrome.call(
                    Some(&session),
                    "Network.getResponseBody",
                    json!({ "requestId": id }),
                ) {
                    Ok(body) => body,
                    Err(_) => continue,
                };
                let text = body["body"].as_str().unwrap_or_default();
                loaded.body = if body["base64Encoded"] == true {
                    base64::engine::general_purpose::STANDARD
                        .decode(text)
                        .unwrap_or_default()
                } else {
                    text.as_bytes().to_vec()
                };
                if loaded.body.len() > MAX_BODY {
                    continue;
                }
                if let Some(found) = read(loaded)? {
                    return Ok(found);
                }
            }
            _ => {}
        }
    }
    Err(upstream(
        "quick pay's page showed no bill within 5 minutes: press Continue in the window it opens",
    ))
}

fn host_and_path(url: &str) -> Option<(String, String)> {
    let rest = url.strip_prefix("https://")?;
    let rest = rest.split(['?', '#']).next()?;
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    Some((host.to_ascii_lowercase(), format!("/{path}")))
}

/// Whether the visit's own page is the one a host rule is for.
pub fn page_rule() -> HostRule {
    HostRule::exact(PAGE_HOST).expect("a host")
}

/// The visit's browser profile, removed when dropped.
struct VisitProfile;

impl Drop for VisitProfile {
    fn drop(&mut self) {
        if let Err(e) = pk_cli_browser::forget_profile(BROWSER) {
            eprintln!("warning: the visit's browser profile could not be removed: {e}");
        }
    }
}

/// Where pk-cli-browser keeps that profile.
fn profile_dir() -> Result<PathBuf, CliError> {
    let home = std::env::var_os("HOME").filter(|h| !h.is_empty());
    let home = PathBuf::from(home.ok_or_else(|| CliError::Other("$HOME is not set".into()))?);
    let data = if cfg!(target_os = "macos") {
        home.join("Library/Application Support")
    } else {
        std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| home.join(".local/share"))
    };
    Ok(data
        .join(format!("piekstra.{BROWSER}"))
        .join("browser-profile"))
}

/// An empty page on 127.0.0.1 for Chrome to start on.
struct BlankPage {
    address: String,
}

impl BlankPage {
    fn serve() -> Result<BlankPage, CliError> {
        let failed = |e| CliError::Other(format!("the start page could not be served: {e}"));
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(failed)?;
        let port = listener.local_addr().map_err(failed)?.port();
        // Ends with the process: nothing here is worth a shutdown.
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
                let _ = stream.read(&mut [0; 2048]);
                let _ = stream.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
            }
        });
        Ok(BlankPage {
            address: format!("http://127.0.0.1:{port}/"),
        })
    }
}

/// Chrome's debugging connection. Its errors name the call, never what was
/// sent or answered.
struct Chrome {
    socket: WebSocket<TcpStream>,
    next: u64,
    events: std::collections::VecDeque<Value>,
}

impl Chrome {
    fn connect() -> Result<Chrome, CliError> {
        let failed = || CliError::Other("Chrome's debugging connection did not open".into());
        let active = std::fs::read_to_string(profile_dir()?.join("DevToolsActivePort"))
            .map_err(|_| failed())?;
        let mut lines = active.lines();
        let port: u16 = lines
            .next()
            .and_then(|p| p.trim().parse().ok())
            .ok_or_else(failed)?;
        let path = lines.next().map(str::trim).ok_or_else(failed)?;
        let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        let stream =
            TcpStream::connect_timeout(&address, Duration::from_secs(5)).map_err(|_| failed())?;
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .map_err(|_| failed())?;
        let (socket, _) = tungstenite::client(format!("ws://127.0.0.1:{port}{path}"), stream)
            .map_err(|_| failed())?;
        socket
            .get_ref()
            .set_read_timeout(Some(Duration::from_millis(250)))
            .map_err(|_| failed())?;
        Ok(Chrome {
            socket,
            next: 0,
            events: Default::default(),
        })
    }

    /// The window's one tab.
    fn attach(&mut self) -> Result<String, CliError> {
        let deadline = Instant::now() + CALL_TIMEOUT;
        while Instant::now() < deadline {
            let targets = self.call(None, "Target.getTargets", json!({}))?;
            let page = targets["targetInfos"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|t| {
                    t["type"] == "page"
                        && t["url"]
                            .as_str()
                            .is_some_and(|u| u.starts_with("http://127.0.0.1:"))
                })
                .map(|t| t["targetId"].clone());
            if let Some(target) = page {
                let params = json!({ "targetId": target, "flatten": true });
                let attached = self.call(None, "Target.attachToTarget", params)?;
                if let Some(session) = attached["sessionId"].as_str() {
                    return Ok(session.to_string());
                }
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        Err(CliError::Other("Chrome opened no window".into()))
    }

    fn receive(&mut self) -> Result<Option<Value>, CliError> {
        match self.socket.read() {
            Ok(Message::Text(text)) => Ok(serde_json::from_str(text.as_str()).ok()),
            Ok(Message::Close(_)) => Err(closed()),
            Ok(_) => Ok(None),
            Err(tungstenite::Error::Io(e))
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                Ok(None)
            }
            Err(_) => Err(closed()),
        }
    }

    fn event(&mut self) -> Result<Option<Value>, CliError> {
        if let Some(event) = self.events.pop_front() {
            return Ok(Some(event));
        }
        Ok(self.receive()?.filter(|v| v.get("method").is_some()))
    }

    fn call(
        &mut self,
        session: Option<&str>,
        method: &str,
        params: Value,
    ) -> Result<Value, CliError> {
        self.next += 1;
        let id = self.next;
        let mut message = json!({ "id": id, "method": method, "params": params });
        if let Some(session) = session {
            message["sessionId"] = session.into();
        }
        self.socket
            .send(Message::text(message.to_string()))
            .map_err(|_| closed())?;
        let deadline = Instant::now() + CALL_TIMEOUT;
        while Instant::now() < deadline {
            let Some(mut answer) = self.receive()? else {
                continue;
            };
            if answer["id"] == id {
                if answer.get("error").is_some() {
                    return Err(CliError::Other(format!("Chrome refused {method}")));
                }
                return Ok(answer["result"].take());
            }
            if answer.get("method").is_some() {
                self.events.push_back(answer);
            }
        }
        Err(CliError::Other(format!("Chrome did not answer {method}")))
    }
}

fn closed() -> CliError {
    CliError::Other("the Chrome window closed before the bill was read".into())
}
