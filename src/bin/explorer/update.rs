//! Looks for a newer release on GitHub, at most once a day, and installs it when asked to.

use crate::lang::{t, tf};
use eframe::{Storage, egui};
use rust_desktop_tools::wide;
use std::{
    ffi::c_void,
    fs,
    path::PathBuf,
    ptr::null,
    sync::{Mutex, mpsc},
    time::SystemTime,
};
use windows_sys::Win32::{
    Networking::WinHttp::*,
    Security::Cryptography::{BCRYPT_SHA256_ALG_HANDLE, BCryptHash},
};

const HOST: &str = "github.com";
const PAGE: &str = "/kairyu1207/file-explorer-rust-based/releases/latest";
const FILES: &str = "/kairyu1207/file-explorer-rust-based/releases/download";
const MAX_SIZE: usize = 200 << 20;

/// The installer to run once the window has closed and saved its settings, and the folders to open afterwards.
pub static RESTART: Mutex<Option<(PathBuf, Vec<PathBuf>)>> = Mutex::new(None);
/// Passes those folders through the installer to the new version, like PATH.
pub const TABS: &str = "RUST_EXPLORER_TABS";

pub enum Step {
    Idle,
    /// Receives the path of the installer.
    Loading(mpsc::Receiver<Result<PathBuf, String>>),
    /// The installer is ready, and this window should close as soon as possible.
    Restart(PathBuf),
    /// The installer is ready, but the user chose to keep this window open.
    Ready(PathBuf),
    Failed,
}

pub fn page() -> String {
    format!("https://{HOST}{PAGE}")
}

pub struct Update {
    pub enabled: bool,
    /// Day of the last successful check, counted from 1970.
    day: u64,
    latest: String,
    found: Option<mpsc::Receiver<String>>,
    pub step: Step,
}

impl Update {
    pub fn load(storage: Option<&dyn Storage>) -> Self {
        let get = |key| storage.and_then(|s| s.get_string(key)).unwrap_or_default();
        Self {
            enabled: get("update_check") != "off",
            day: get("update_day").parse().unwrap_or(0),
            latest: get("update_latest"),
            found: None,
            step: Step::Idle,
        }
    }

    pub fn save(&self, storage: &mut dyn Storage) {
        storage.set_string("update_check", if self.enabled { "on" } else { "off" }.into());
        storage.set_string("update_day", self.day.to_string());
        storage.set_string("update_latest", self.latest.clone());
    }

    /// Checks on a separate thread. Without a connection, the next start tries again.
    pub fn start(&mut self, ctx: &egui::Context) {
        if !self.enabled || self.day == today() || self.found.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.found = Some(rx);
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            if let Some(tag) = latest_tag() {
                _ = tx.send(tag);
                ctx.request_repaint();
            }
        });
    }

    /// The latest release, if it is newer than this program.
    pub fn available(&mut self) -> Option<&str> {
        if let Some(tag) = self.found.as_ref().and_then(|f| f.try_recv().ok()) {
            self.latest = tag;
            self.day = today();
        }
        (self.enabled && version(&self.latest) > version(concat!("v", env!("CARGO_PKG_VERSION"))))
            .then_some(self.latest.as_str())
    }

    pub fn install(&mut self, ctx: &egui::Context) {
        let (tx, rx) = mpsc::channel();
        self.step = Step::Loading(rx);
        let (ctx, tag) = (ctx.clone(), self.latest.clone());
        std::thread::spawn(move || {
            _ = tx.send(download(&tag));
            ctx.request_repaint();
        });
    }

    /// Picks up a finished download.
    pub fn finish(&mut self) -> Result<(), String> {
        let Step::Loading(rx) = &self.step else { return Ok(()) };
        let Ok(result) = rx.try_recv() else { return Ok(()) };
        let (step, result) = match result {
            Ok(setup) => (Step::Restart(setup), Ok(())),
            Err(e) => {
                let text = "Could not update: {}. Click the button again to open the download page.";
                (Step::Failed, Err(tf(text, &[&e])))
            }
        };
        self.step = step;
        result
    }
}

fn download(tag: &str) -> Result<PathBuf, String> {
    let get = |name| fetch(&format!("{FILES}/{tag}/{name}")).ok_or(t("Download failed"));
    let expected = get("rust-explorer-setup.exe.sha256")?;
    let bytes = get("rust-explorer-setup.exe")?;
    if sha256(&bytes).is_none_or(|hash| !expected.trim_ascii().eq_ignore_ascii_case(hash.as_bytes())) {
        return Err(t("The downloaded file is damaged").into());
    }
    let setup = std::env::temp_dir().join("rust-explorer-setup.exe");
    fs::write(&setup, bytes).map_err(|e| e.to_string())?;
    Ok(setup)
}

fn sha256(bytes: &[u8]) -> Option<String> {
    let mut hash = [0u8; 32];
    // SAFETY: the lengths match the buffers, and the handle is a constant that Windows provides.
    let status = unsafe {
        BCryptHash(
            BCRYPT_SHA256_ALG_HANDLE,
            null(),
            0,
            bytes.as_ptr(),
            bytes.len().try_into().ok()?,
            hash.as_mut_ptr(),
            32,
        )
    };
    (status == 0).then(|| hash.iter().map(|b| format!("{b:02x}")).collect())
}

fn today() -> u64 {
    SystemTime::UNIX_EPOCH.elapsed().map_or(0, |t| t.as_secs() / 86400)
}

/// "v1.2.3" → [1, 2, 3]
fn version(tag: &str) -> Option<[u64; 3]> {
    let parts: Option<Vec<u64>> = tag.strip_prefix('v')?.split('.').map(|n| n.parse().ok()).collect();
    parts?.try_into().ok()
}

struct Handle(*mut c_void);

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: the handle came from WinHTTP and is closed only once. Null is refused without harm.
        unsafe { WinHttpCloseHandle(self.0) };
    }
}

/// Sends a request to GitHub and lets read use the answer.
fn request<T>(verb: &str, page: &str, read: impl FnOnce(&Handle) -> Option<T>) -> Option<T> {
    let (agent, host, verb, page) = (wide("rust-explorer"), wide(HOST), wide(verb), wide(page));
    // SAFETY: strings are NUL-terminated and outlive the calls, and the handles are closed in reverse order.
    // WinHTTP calls fail safely on null handles.
    unsafe {
        let session = Handle(WinHttpOpen(agent.as_ptr(), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, null(), null(), 0));
        let connection = Handle(WinHttpConnect(session.0, host.as_ptr(), INTERNET_DEFAULT_HTTPS_PORT, 0));
        let request = Handle(WinHttpOpenRequest(
            connection.0,
            verb.as_ptr(),
            page.as_ptr(),
            null(),
            null(),
            null(),
            WINHTTP_FLAG_SECURE,
        ));
        let answered = WinHttpSendRequest(request.0, null(), 0, null(), 0, 0, 0) != 0
            && WinHttpReceiveResponse(request.0, std::ptr::null_mut()) != 0;
        if answered { read(&request) } else { None }
    }
}

/// GitHub redirects releases/latest to releases/tag/<tag>, and a renamed repository to its new name,
/// so the final address is enough.
fn latest_tag() -> Option<String> {
    request("HEAD", PAGE, |request| {
        let mut url = [0u16; 2048];
        let mut bytes = size_of_val(&url) as u32;
        // SAFETY: the buffer length is passed in bytes.
        let ok = unsafe { WinHttpQueryOption(request.0, WINHTTP_OPTION_URL, url.as_mut_ptr().cast(), &mut bytes) };
        let url = String::from_utf16_lossy(url.split(|c| *c == 0).next()?);
        let tag = url.rsplit('/').next()?;
        (ok != 0 && version(tag).is_some()).then(|| tag.to_owned())
    })
}

/// The whole file at this address. WinHTTP follows redirects, but never from https to http.
fn fetch(page: &str) -> Option<Vec<u8>> {
    request("GET", page, |request| {
        let (mut status, mut size) = (0u32, 4u32);
        let kind = WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER;
        // SAFETY: with WINHTTP_QUERY_FLAG_NUMBER the result is a u32, and the other pointers may be null.
        let ok = unsafe {
            let status = (&raw mut status).cast();
            WinHttpQueryHeaders(request.0, kind, null(), status, &mut size, std::ptr::null_mut())
        };
        if ok == 0 || status != 200 {
            return None;
        }
        let (mut out, mut part) = (Vec::new(), vec![0u8; 64 << 10]);
        loop {
            let mut read = 0;
            // SAFETY: the length matches the buffer.
            let ok = unsafe {
                WinHttpReadData(request.0, part.as_mut_ptr().cast(), part.len() as u32, &mut read)
            };
            match read as usize {
                _ if ok == 0 || out.len() > MAX_SIZE => return None,
                0 => return Some(out),
                read => out.extend_from_slice(&part[..read]),
            }
        }
    })
}

#[test]
fn only_newer_versions_are_offered() {
    assert!(version("v0.10.0") > version("v0.9.9") && version("v1.0.0") > version("v0.99.0"));
    for bad in ["", "latest", "1.2.3", "v1.2", "v1.2.3.4", "v1.2.x"] {
        assert_eq!(version(bad), None, "{bad}");
    }
    let (tx, rx) = mpsc::channel();
    let mut update = Update { found: Some(rx), ..Update::load(None) };
    assert_eq!(update.available(), None);
    tx.send(concat!("v", env!("CARGO_PKG_VERSION")).to_owned()).unwrap();
    assert_eq!(update.available(), None);
    assert_eq!(update.day, today());
    tx.send("v999.0.0".to_owned()).unwrap();
    assert_eq!(update.available(), Some("v999.0.0"));
    update.enabled = false;
    assert_eq!(update.available(), None);
}

#[test]
fn sha256_matches_the_published_form() {
    let abc = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    assert_eq!(sha256(b"abc").as_deref(), Some(abc));
}

#[test]
#[ignore = "needs an internet connection"]
fn github_reports_the_latest_release() {
    let tag = latest_tag().unwrap();
    // A file that does not exist is an error, not a page to install.
    assert!(fetch(&format!("{FILES}/{tag}/missing.exe")).is_none());
    // The release has the files that the button needs.
    let setup = download(&tag).unwrap();
    assert!(fs::read(setup).unwrap().starts_with(b"MZ"));
}
