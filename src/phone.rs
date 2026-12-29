//! Lets a phone on the same network use the app in its web browser.
//!
//! The link contains a random part, so that nobody else on the network can find
//! the page. It then asks for a short passkey, and gives the phone a
//! long random token in exchange, which every further request must carry.

mod api;
mod http;

use std::net::{IpAddr, Ipv4Addr, UdpSocket};
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use self::http::{Request, Server};
use crate::engine::Engine;
use crate::lists::Lists;
use crate::store;

/// The first is tried first, so that the link usually stays the same.
pub const PORTS: Range<u16> = 47_310..47_320;
/// Short enough to type, and with 50 random bits far too many to guess over a
/// network.
const LINK_LENGTH: usize = 10;
/// Without letters and digits that are easily mixed up.
const PASSKEY_LETTERS: &[u8; 32] = b"23456789ABCDEFGHJKLMNPQRSTUVWXYZ";
const PASSKEY_LENGTH: usize = 4;
/// Wrong passkeys in a row before a pause, and the first pause. It doubles
/// with every further mistake.
const TRIES: u32 = 5;
const PAUSE: Duration = Duration::from_secs(60);
const LONGEST_PAUSE: Duration = Duration::from_secs(3600);
const LARGEST_REQUEST: usize = 64 << 10;
const LARGEST_PHOTO: usize = 24 << 20;

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Device {
    pub name: String,
    /// Seconds since 1970.
    pub since: u64,
    pub token: String,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Config {
    on: bool,
    /// The secret part of the link.
    link: String,
    passkey: String,
    picture: bool,
    devices: Vec<Device>,
}

/// Counts wrong passkeys.
#[derive(Default)]
struct Guard {
    wrong: u32,
    closed_until: Option<Instant>,
}

impl Guard {
    /// Time until another passkey may be tried.
    fn wait(&self, now: Instant) -> Option<Duration> {
        self.closed_until?.checked_duration_since(now).filter(|wait| !wait.is_zero())
    }

    fn failed(&mut self, now: Instant) {
        self.wrong += 1;
        if self.wrong >= TRIES {
            let pause = PAUSE * 2u32.pow((self.wrong - TRIES).min(6));
            self.closed_until = Some(now + pause.min(LONGEST_PAUSE));
        }
    }
}

struct Shared {
    engine: Engine,
    config: Mutex<Config>,
    guard: Mutex<Guard>,
    lists: Mutex<Lists>,
    /// Decks that may be downloaded, each with a secret name of its own.
    decks: Mutex<Vec<(String, std::path::PathBuf, Instant)>>,
    /// Photos are read one at a time.
    photo: Mutex<()>,
    stopped: AtomicBool,
    /// Whether another device has got through to this app.
    reached: AtomicBool,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn random<const N: usize>() -> [u8; N] {
    let mut bytes = [0; N];
    // Without randomness the link would not be secret.
    getrandom::fill(&mut bytes).expect("the system provides random numbers");
    bytes
}

/// 128 random bits.
fn secret() -> String {
    random::<16>().iter().map(|b| format!("{b:02x}")).collect()
}

fn letters<const N: usize>() -> String {
    random::<N>().iter().map(|b| char::from(PASSKEY_LETTERS[usize::from(b % 32)])).collect()
}

fn passkey() -> String {
    letters::<PASSKEY_LENGTH>()
}

fn new_link() -> String {
    letters::<LINK_LENGTH>().to_lowercase()
}

/// Compares without revealing by the time it takes how much was right.
fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0, |difference, (a, b)| difference | (a ^ b)) == 0
}

/// Whether an address is on a home or office network, or this computer.
fn is_near(ip: IpAddr) -> bool {
    let near = |ip: Ipv4Addr| {
        let shared = ip.octets()[0] == 100 && (64..128).contains(&ip.octets()[1]);
        ip.is_private() || ip.is_loopback() || ip.is_link_local() || shared
    };
    match ip {
        IpAddr::V4(ip) => near(ip),
        IpAddr::V6(ip) => ip.is_loopback() || ip.to_ipv4_mapped().is_some_and(near),
    }
}

/// The switch and the settings for phones, as the desktop sees them.
pub struct Phone {
    shared: Arc<Shared>,
    server: Option<Server>,
    problem: Option<String>,
    addresses: Option<(Vec<(Ipv4Addr, String)>, Instant)>,
}

impl Phone {
    pub fn start(engine: Engine) -> Phone {
        let config: Config = store::load("phone.json");
        let on = config.on;
        let shared = Shared {
            engine,
            config: Mutex::new(config),
            guard: Mutex::default(),
            lists: Mutex::default(),
            decks: Mutex::default(),
            photo: Mutex::default(),
            stopped: AtomicBool::new(false),
            reached: AtomicBool::new(false),
        };
        let mut phone = Phone { shared: Arc::new(shared), server: None, problem: None, addresses: None };
        if on {
            phone.listen();
        }
        phone
    }

    pub fn is_on(&self) -> bool {
        lock(&self.shared.config).on
    }

    pub fn is_running(&self) -> bool {
        self.server.is_some()
    }

    pub fn problem(&self) -> Option<&str> {
        self.problem.as_deref()
    }

    pub fn switch(&mut self, on: bool) {
        self.change(|config| config.on = on);
        self.stop();
        if on {
            self.listen();
        }
    }

    fn change(&mut self, change: impl FnOnce(&mut Config)) {
        change(&mut lock(&self.shared.config));
        self.problem = self.shared.save().err().map(|p| format!("{p:#}"));
    }

    fn listen(&mut self) {
        self.change(|config| {
            if config.passkey.len() != PASSKEY_LENGTH {
                config.passkey = passkey();
                config.devices.clear();
            }
            // Links were longer before 0.0.4.1.
            if config.link.len() != LINK_LENGTH {
                config.link = new_link();
                config.devices.clear();
            }
        });
        self.shared.stopped.store(false, Ordering::Relaxed);
        let shared = self.shared.clone();
        // Another program, or a second copy of this one, may use the first port.
        self.server = Server::start(PORTS, move |request| {
            // The phone may have gone away meanwhile.
            let _ = shared.answer(request);
        });
        if self.server.is_none() {
            self.problem = Some("Phones can't connect: no free network port was found.".into());
        }
    }

    fn stop(&mut self) {
        self.shared.stopped.store(true, Ordering::Relaxed);
        self.server = None;
    }

    /// Whether another device has got through to this app since it started.
    pub fn was_reached(&self) -> bool {
        self.shared.reached.load(Ordering::Relaxed)
    }

    /// This computer's addresses on private networks, the likeliest first.
    pub fn addresses(&mut self) -> Vec<(Ipv4Addr, String)> {
        match &self.addresses {
            Some((addresses, at)) if at.elapsed() < Duration::from_secs(5) => addresses.clone(),
            _ => {
                let addresses = find_addresses();
                self.addresses = Some((addresses.clone(), Instant::now()));
                addresses
            }
        }
    }

    pub fn link(&self, address: Ipv4Addr) -> String {
        let port = self.server.as_ref().map_or(PORTS.start, |s| s.port);
        format!("http://{address}:{port}/{}", lock(&self.shared.config).link)
    }

    pub fn passkey(&self) -> String {
        lock(&self.shared.config).passkey.clone()
    }

    /// Phones must enter the new one, also those that were connected.
    pub fn new_passkey(&mut self) {
        self.change(|config| {
            config.passkey = passkey();
            config.devices.clear();
        });
        *lock(&self.shared.guard) = Guard::default();
    }

    pub fn devices(&self) -> Vec<Device> {
        lock(&self.shared.config).devices.clone()
    }

    pub fn disconnect(&mut self, token: &str) {
        self.change(|config| config.devices.retain(|d| d.token != token));
    }

    pub fn shares_picture(&self) -> bool {
        lock(&self.shared.config).picture
    }

    pub fn share_picture(&mut self, on: bool) {
        self.change(|config| config.picture = on);
    }
}

impl Drop for Phone {
    fn drop(&mut self) {
        self.stop();
    }
}

fn is_this_computer(ip: IpAddr) -> bool {
    ip.is_loopback() || if_addrs::get_if_addrs().unwrap_or_default().iter().any(|i| i.ip() == ip)
}

fn find_addresses() -> Vec<(Ipv4Addr, String)> {
    // Asks the system which address it would use; nothing is sent.
    let usual = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))
        .and_then(|socket| socket.connect((Ipv4Addr::new(192, 0, 2, 1), 9)).and_then(|()| socket.local_addr()))
        .ok()
        .map(|address| address.ip());
    // Networks to virtual machines and through a VPN, where no phone is.
    let is_virtual = |name: &str| {
        let name = name.to_lowercase();
        let virtual_names = ["docker", "veth", "br-", "vethernet", "virtual", "vmware", "vmnet", "virbr", "hyper-v", "wsl"];
        let tunnels = ["vpn", "tun", "tap", "wg", "wireguard", "tailscale", "zerotier", "nordlynx", "proton", "mullvad"];
        virtual_names.iter().any(|v| name.contains(v)) || tunnels.iter().any(|t| name.starts_with(t) || name.contains("vpn"))
    };
    let mut found: Vec<(u8, Ipv4Addr, String)> = if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|interface| match interface.ip() {
            IpAddr::V4(ip) if !ip.is_loopback() && !ip.is_link_local() && is_near(ip.into()) => {
                let rank = u8::from(usual != Some(ip.into())) + 2 * u8::from(is_virtual(&interface.name));
                Some((rank, ip, interface.name))
            }
            _ => None,
        })
        .collect();
    found.sort();
    found.into_iter().map(|(_, ip, name)| (ip, name)).collect()
}

const PAGE: &str = include_str!("phone/page.html");
const ICON: &[u8] = include_bytes!("../assets/icon.png");

/// For a link that was not typed or copied completely.
const WRONG_LINK: &str = "<!DOCTYPE html><html lang=\"en\"><meta charset=\"utf-8\">\
<meta name=\"viewport\" content=\"width=device-width\"><meta name=\"color-scheme\" content=\"light dark\">\
<title>Furigana Overlay</title><body style=\"font: 18px/1.5 system-ui, sans-serif; margin: 2em\">\
<h1 style=\"font-size: 1.3em\">This link is not complete</h1>\
<p>Your phone can reach the desktop app, but the end of the link is not right. Scan the code under Settings, Phone, or enter the whole link again.";

/// What to send back, and as which type.
enum Reply {
    Page(&'static str, Vec<u8>),
    Json(u16, serde_json::Value),
    File(String, Vec<u8>),
    /// To the page's own address, with a slash at the end.
    Elsewhere(String),
    WrongLink,
}

impl Shared {
    fn save(&self) -> Result<()> {
        store::save("phone.json", || lock(&self.config).clone())
    }

    fn answer(&self, mut request: Request) -> Result<()> {
        // Others don't even learn that this app is here.
        if !is_near(request.from) {
            return Ok(());
        }
        if !self.reached.load(Ordering::Relaxed) && !is_this_computer(request.from) {
            self.reached.store(true, Ordering::Relaxed);
            self.engine.refresh();
        }
        let path = request.path.clone();
        let (link, rest) = match path.trim_start_matches('/').split_once('/') {
            Some((link, rest)) => (link, Some(rest)),
            None => (path.trim_start_matches('/'), None),
        };
        // Phones like to begin with a capital letter.
        let right = link.len() == LINK_LENGTH && same(&link.to_lowercase(), &lock(&self.config).link);
        let reply = match (request.method.as_str(), rest) {
            _ if !right => Reply::WrongLink,
            ("GET", None) => Reply::Elsewhere(format!("/{}/", link.to_lowercase())),
            ("GET" | "HEAD", Some("")) => Reply::Page("text/html; charset=utf-8", PAGE.as_bytes().to_vec()),
            ("GET", Some("icon.png")) => Reply::Page("image/png", ICON.to_vec()),
            ("GET", Some("app.webmanifest")) => Reply::Page("application/manifest+json", manifest()),
            ("GET", Some(file)) if file.starts_with("deck/") => match self.deck(file) {
                Some((name, bytes)) => Reply::File(name, bytes),
                None => Reply::WrongLink,
            },
            ("POST", Some(call)) if call.starts_with("api/") => self.api(&mut request, &call["api/".len()..]),
            _ => Reply::WrongLink,
        };
        let (status, kind, body, extra) = match reply {
            Reply::Page(kind, body) => (200, kind, body, None),
            Reply::Json(status, value) => (status, "application/json", value.to_string().into_bytes(), None),
            Reply::File(name, body) => {
                let extra = ("Content-Disposition", format!("attachment; filename=\"{name}\""));
                (200, "application/octet-stream", body, Some(extra))
            }
            Reply::Elsewhere(link) => (302, "text/plain", Vec::new(), Some(("Location", link))),
            Reply::WrongLink => (404, "text/html; charset=utf-8", WRONG_LINK.into(), None),
        };
        let headers = [
            ("Content-Type", kind),
            ("Cache-Control", "no-store"),
            ("Referrer-Policy", "no-referrer"),
            ("X-Content-Type-Options", "nosniff"),
            ("X-Frame-Options", "DENY"),
            (
                "Content-Security-Policy",
                "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; \
                 img-src 'self' data: blob:; connect-src 'self'; manifest-src 'self'; form-action 'none'; base-uri 'none'",
            ),
        ];
        let extra = extra.iter().map(|(name, value)| (*name, value.as_str()));
        let headers: Vec<(&str, &str)> = headers.into_iter().chain(extra).collect();
        Ok(request.respond(status, &headers, &body)?)
    }

    fn api(&self, request: &mut Request, call: &str) -> Reply {
        let error = |status: u16, text: &str| Reply::Json(status, serde_json::json!({ "error": text }));
        let token = request.header("Authorization").and_then(|value| value.strip_prefix("Bearer ")).map(String::from);
        if call != "unlock" {
            let known = |token: &String| lock(&self.config).devices.iter().any(|d| same(&d.token, token));
            if !token.as_ref().is_some_and(known) {
                return error(401, "Enter the passkey first.");
            }
        }
        let limit = if call == "photo" { LARGEST_PHOTO } else { LARGEST_REQUEST };
        let Some(body) = request.body(limit) else {
            return error(413, "That is too large.");
        };
        let result = if call == "photo" {
            self.photo(&body)
        } else {
            let body = if body.is_empty() { Ok(serde_json::Value::Null) } else { serde_json::from_slice(&body) };
            match body {
                Ok(body) if call == "unlock" => return self.unlock(&body),
                Ok(body) => self.call(call, &body, token.as_deref().unwrap_or_default()),
                Err(_) => return error(400, "That request was not understood."),
            }
        };
        match result {
            Ok(value) => Reply::Json(200, value),
            Err(problem) => error(400, &format!("{problem:#}")),
        }
    }

    fn unlock(&self, body: &serde_json::Value) -> Reply {
        let now = Instant::now();
        // Held until the end, so that tries can't be made side by side.
        let mut guard = lock(&self.guard);
        let wait = |guard: &Guard| guard.wait(now).map_or(0, |wait| wait.as_secs() + 1);
        if wait(&guard) > 0 {
            return Reply::Json(429, serde_json::json!({ "wait": wait(&guard) }));
        }
        let entered = body["passkey"].as_str().unwrap_or_default().trim().to_uppercase();
        if !same(&entered, &lock(&self.config).passkey) {
            guard.failed(now);
            let left = TRIES.saturating_sub(guard.wrong);
            return Reply::Json(403, serde_json::json!({ "wait": wait(&guard), "left": left }));
        }
        *guard = Guard::default();
        let name: String = body["device"].as_str().unwrap_or("Phone").chars().filter(|c| !c.is_control()).take(40).collect();
        let device = Device { name, since: store::now(), token: secret() };
        let token = device.token.clone();
        {
            let mut config = lock(&self.config);
            config.devices.push(device);
            // The oldest make room; nobody has this many phones.
            let extra = config.devices.len().saturating_sub(12);
            config.devices.drain(..extra);
        }
        if let Err(problem) = self.save() {
            eprintln!("{problem:#}");
        }
        self.engine.refresh();
        Reply::Json(200, serde_json::json!({ "token": token }))
    }

    /// Makes a deck available for ten minutes. Returns the end of its link.
    fn offer(&self, path: std::path::PathBuf) -> String {
        let name = secret();
        let mut decks = lock(&self.decks);
        decks.retain(|(_, _, at)| at.elapsed() < Duration::from_secs(600));
        decks.push((name.clone(), path, Instant::now()));
        format!("deck/{name}/Japanese.apkg")
    }

    fn deck(&self, file: &str) -> Option<(String, Vec<u8>)> {
        let wanted = file.split('/').nth(1)?;
        let path = {
            let decks = lock(&self.decks);
            let fresh = |at: &Instant| at.elapsed() < Duration::from_secs(600);
            decks.iter().find(|(name, _, at)| fresh(at) && same(name, wanted))?.1.clone()
        };
        let name = path.file_name()?.to_string_lossy().into_owned();
        Some((name, std::fs::read(&path).context("the deck is gone").ok()?))
    }
}

/// Lets the page be kept on the home screen like an app.
fn manifest() -> Vec<u8> {
    serde_json::json!({
        "name": "Furigana Overlay",
        "short_name": "Furigana",
        "start_url": "./",
        "scope": "./",
        "display": "standalone",
        "background_color": "#1e2027",
        "theme_color": "#1e2027",
        "icons": [{ "src": "icon.png", "sizes": "256x256", "type": "image/png" }],
    })
    .to_string()
    .into_bytes()
}

#[cfg(test)]
mod tests;
