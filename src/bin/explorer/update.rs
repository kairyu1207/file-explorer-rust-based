//! Looks for a newer release on GitHub, at most once a day.

use eframe::{Storage, egui};
use rust_desktop_tools::wide;
use std::{ffi::c_void, ptr::null, sync::mpsc, time::SystemTime};
use windows_sys::Win32::Networking::WinHttp::*;

const HOST: &str = "github.com";
const PAGE: &str = "/kairyu1207/file-explorer-rust-based/releases/latest";

pub fn page() -> String {
    format!("https://{HOST}{PAGE}")
}

pub struct Update {
    pub enabled: bool,
    /// Day of the last successful check, counted from 1970.
    day: u64,
    latest: String,
    found: Option<mpsc::Receiver<String>>,
}

impl Update {
    pub fn load(storage: Option<&dyn Storage>) -> Self {
        let get = |key| storage.and_then(|s| s.get_string(key)).unwrap_or_default();
        Self {
            enabled: get("update_check") != "off",
            day: get("update_day").parse().unwrap_or(0),
            latest: get("update_latest"),
            found: None,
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

/// GitHub redirects releases/latest to releases/tag/<tag>, and a renamed repository to its new name,
/// so the final address is enough.
fn latest_tag() -> Option<String> {
    let (agent, host, head, page) = (wide("rust-explorer"), wide(HOST), wide("HEAD"), wide(PAGE));
    let mut url = [0u16; 2048];
    let mut bytes = size_of_val(&url) as u32;
    // SAFETY: strings are NUL-terminated and outlive the calls, the buffer length is passed in bytes,
    // and the handles are closed in reverse order. WinHTTP calls fail safely on null handles.
    let ok = unsafe {
        let session = Handle(WinHttpOpen(agent.as_ptr(), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, null(), null(), 0));
        let connection = Handle(WinHttpConnect(session.0, host.as_ptr(), INTERNET_DEFAULT_HTTPS_PORT, 0));
        let request = Handle(WinHttpOpenRequest(
            connection.0,
            head.as_ptr(),
            page.as_ptr(),
            null(),
            null(),
            null(),
            WINHTTP_FLAG_SECURE,
        ));
        WinHttpSendRequest(request.0, null(), 0, null(), 0, 0, 0) != 0
            && WinHttpReceiveResponse(request.0, std::ptr::null_mut()) != 0
            && WinHttpQueryOption(request.0, WINHTTP_OPTION_URL, url.as_mut_ptr().cast(), &mut bytes) != 0
    };
    let url = String::from_utf16_lossy(url.split(|c| *c == 0).next()?);
    let tag = url.rsplit('/').next()?;
    (ok && version(tag).is_some()).then(|| tag.to_owned())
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
#[ignore = "needs an internet connection"]
fn github_reports_the_latest_release() {
    assert!(latest_tag().is_some());
}
