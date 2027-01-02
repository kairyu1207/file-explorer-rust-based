#![windows_subsystem = "windows"]

mod editor;
mod lang;
mod shell;
mod update;

use editor::{Click, Editor};
use shell::{DropState, Extract, Thumbs, is_archive};
use eframe::egui::{self, Key, Modifiers};
use egui_extras::{Column, TableBuilder};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use lang::{LANGUAGES, t, tf};
use update::{RESTART, Step, TABS, Update};
use rust_desktop_tools::{human_size, setup, sort_header, wide, window};
use std::{
    collections::HashSet,
    fs, io,
    ops::Range,
    os::windows::{
        ffi::OsStringExt,
        fs::MetadataExt,
    },
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
    time::{Duration, Instant, SystemTime},
};
use windows::Win32::Foundation::HWND;
use windows_sys::{
    Win32::{
        Foundation::{ERROR_CANCELLED, FILETIME, SYSTEMTIME},
        Globalization::{GetLocaleInfoEx, LOCALE_IFIRSTDAYOFWEEK, LOCALE_RETURN_NUMBER},
        Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives, MoveFileW},
        System::{
            Com::CoTaskMemFree,
            Time::{FileTimeToSystemTime, SystemTimeToFileTime, SystemTimeToTzSpecificLocalTime},
        },
        UI::{
            Input::KeyboardAndMouse::GetActiveWindow,
            Shell::*,
            WindowsAndMessaging::SW_SHOWNORMAL,
        },
    },
    core::GUID,
};

const HIDDEN: u32 = 0x2;
const DIRECTORY: u32 = 0x10;

// ---------- Windows calls ----------

fn known_folder(id: &GUID) -> Option<PathBuf> {
    let mut raw = std::ptr::null_mut();
    // SAFETY: on success raw is a NUL-terminated string. It must be freed with CoTaskMemFree either way.
    unsafe {
        let ok = SHGetKnownFolderPath(id, 0, std::ptr::null_mut(), &mut raw) >= 0;
        let path = ok.then(|| {
            let len = (0..).take_while(|&i| *raw.add(i) != 0).count();
            std::ffi::OsString::from_wide(std::slice::from_raw_parts(raw, len)).into()
        });
        CoTaskMemFree(raw as _);
        path
    }
}

fn drives() -> Vec<PathBuf> {
    // SAFETY: a query without arguments.
    let mask = unsafe { GetLogicalDrives() };
    (0..26u8)
        .filter(|i| mask & (1 << i) != 0)
        .map(|i| format!("{}:\\", (b'A' + i) as char).into())
        .collect()
}

fn to_local(filetime: u64) -> Option<SYSTEMTIME> {
    let ft = FILETIME {
        dwLowDateTime: filetime as u32,
        dwHighDateTime: (filetime >> 32) as u32,
    };
    // SAFETY: SYSTEMTIME holds only integers, and every pointer refers to a local variable.
    unsafe {
        let (mut utc, mut t): (SYSTEMTIME, SYSTEMTIME) = std::mem::zeroed();
        if FileTimeToSystemTime(&ft, &mut utc) == 0
            || SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut t) == 0
        {
            return None;
        }
        Some(t)
    }
}

fn local_time(filetime: u64) -> String {
    to_local(filetime).map_or(String::new(), |t| {
        format!("{}-{:02}-{:02} {:02}:{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute)
    })
}

/// The local date as (days since Monday 1601-01-01, months since year 0).
fn local_date(filetime: u64) -> (i64, i32) {
    let Some(t) = to_local(filetime) else { return (0, 0) };
    let mut ft = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    // SAFETY: both pointers refer to local variables.
    unsafe { SystemTimeToFileTime(&t, &mut ft) };
    let ticks = (ft.dwHighDateTime as i64) << 32 | ft.dwLowDateTime as i64;
    (ticks / 864_000_000_000, t.wYear as i32 * 12 + t.wMonth as i32 - 1)
}

/// The first day of the week in the Windows settings. 0 is Monday.
fn first_weekday() -> i64 {
    let mut day = 0u32;
    // SAFETY: with LOCALE_RETURN_NUMBER the result is a u32, which is two UTF-16 units long.
    unsafe {
        let kind = LOCALE_IFIRSTDAYOFWEEK | LOCALE_RETURN_NUMBER;
        GetLocaleInfoEx(std::ptr::null(), kind, (&raw mut day).cast(), 2);
    }
    day as i64
}

fn open_file(path: &Path) -> Result<(), String> {
    let (file, dir) = (wide(path), path.parent().filter(|p| p.is_dir()).map(wide));
    // SAFETY: every string is NUL-terminated and outlives the call.
    let code = unsafe {
        ShellExecuteW(
            GetActiveWindow(),
            std::ptr::null(),
            file.as_ptr(),
            std::ptr::null(),
            dir.as_ref().map_or(std::ptr::null(), |d| d.as_ptr()),
            SW_SHOWNORMAL,
        ) as isize
    };
    if code > 32 {
        Ok(())
    } else {
        Err(tf("Could not open (error {})", &[&code]))
    }
}

/// Lets the Windows shell copy, move or delete. It handles progress, overwrite prompts and the Recycle Bin.
fn shell_op(
    owner: isize,
    func: u32,
    from: &[PathBuf],
    to: Option<&Path>,
    flags: u32,
) -> Result<(), String> {
    // With relative paths FOF_ALLOWUNDO is ignored, and files are deleted permanently instead of going to the Recycle Bin.
    if from.is_empty() || from.iter().any(|p| !p.is_absolute()) {
        return Err(t("Invalid path").into());
    }
    let mut list: Vec<u16> = from.iter().flat_map(|p| wide(p)).collect();
    list.push(0);
    let to = to.map(|p| {
        let mut w = wide(p);
        w.push(0);
        w
    });
    // SAFETY: both lists end with a double NUL and outlive the call. Zero is valid for the remaining fields.
    let (code, aborted) = unsafe {
        let mut op: SHFILEOPSTRUCTW = std::mem::zeroed();
        op.hwnd = owner as _;
        op.wFunc = func;
        op.pFrom = list.as_ptr();
        op.pTo = to.as_ref().map_or(std::ptr::null(), |t| t.as_ptr());
        op.fFlags = flags as _;
        let code = SHFileOperationW(&mut op);
        (code, op.fAnyOperationsAborted != 0)
    };
    match code {
        0 if aborted => Err(t("The operation was cancelled").into()),
        0 => Ok(()),
        c if c as u32 == ERROR_CANCELLED => Err(t("The operation was cancelled").into()),
        c => Err(tf("The operation failed (error {})", &[&format!("0x{c:X}")])),
    }
}

/// Copying within the same folder creates a duplicate instead of overwriting.
fn transfer_flags(paths: &[PathBuf], to: &Path, moving: bool) -> (u32, u32) {
    let same_dir = paths.iter().any(|p| p.parent() == Some(to));
    let rename = if same_dir && !moving { FOF_RENAMEONCOLLISION as u32 } else { 0 };
    (if moving { FO_MOVE } else { FO_COPY }, FOF_ALLOWUNDO as u32 | rename)
}

fn rename(old: &Path, name: &str) -> Result<(), String> {
    let bad = |c: char| c.is_control() || "\\/:*?\"<>|".contains(c);
    if name.trim().is_empty() || name.contains(bad) || name.ends_with(['.', ' ']) {
        return Err(t("This name cannot be used").into());
    }
    let (from, to) = (wide(old), wide(&old.with_file_name(name)));
    // fs::rename overwrites an existing file, so use MoveFileW, which fails instead.
    // SAFETY: both strings are NUL-terminated and outlive the call.
    if unsafe { MoveFileW(from.as_ptr(), to.as_ptr()) } == 0 {
        return Err(io::Error::last_os_error().to_string());
    }
    Ok(())
}

fn new_folder(dir: &Path) -> io::Result<PathBuf> {
    let mut n = 1;
    loop {
        let path = dir.join(if n == 1 {
            t("New folder").to_owned()
        } else {
            format!("{} ({n})", t("New folder"))
        });
        match fs::create_dir(&path) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => n += 1,
            result => return result.map(|_| path),
        }
    }
}

// ---------- Listing ----------

struct Entry {
    path: PathBuf,
    name: String,
    lower: String,
    /// In search results, the containing folder instead of the type.
    kind: String,
    is_dir: bool,
    size: u64,
    modified: u64,
    /// Index into DATE_GROUPS plus 1, or 0 in folders that are not grouped. Filled in while sorting.
    group: usize,
}

/// Newest first, as in Windows Explorer.
const DATE_GROUPS: [&str; 8] = [
    "Today",
    "Yesterday",
    "Earlier this week",
    "Last week",
    "Earlier this month",
    "Last month",
    "Earlier this year",
    "A long time ago",
];

/// Dates are those of local_date.
fn date_group((day, month): (i64, i32), (today, this_month): (i64, i32), first_weekday: i64) -> usize {
    let week = today - (today - first_weekday).rem_euclid(7);
    if day >= today {
        1
    } else if day == today - 1 {
        2
    } else if day >= week {
        3
    } else if day >= week - 7 {
        4
    } else if month == this_month {
        5
    } else if month == this_month - 1 {
        6
    } else if month / 12 == this_month / 12 {
        7
    } else {
        8
    }
}

#[derive(Clone, Copy, PartialEq)]
enum SortKey {
    Name,
    Modified,
    Kind,
    Size,
}

fn new_entry(item: &fs::DirEntry, meta: &fs::Metadata) -> Entry {
    let path = item.path();
    let name = item.file_name().to_string_lossy().into_owned();
    // meta.is_dir() is false for junctions and directory symlinks.
    let is_dir = meta.file_attributes() & DIRECTORY != 0;
    let kind = if is_dir {
        t("File folder").into()
    } else {
        path.extension().map_or(t("File").into(), |e| {
            tf("{} file", &[&e.to_string_lossy().to_uppercase()])
        })
    };
    Entry {
        lower: name.to_lowercase(),
        size: meta.file_size(),
        modified: meta.last_write_time(),
        group: 0,
        path,
        name,
        kind,
        is_dir,
    }
}

fn list_dir(dir: &Path, show_hidden: bool) -> io::Result<Vec<Entry>> {
    let mut out = Vec::new();
    for item in fs::read_dir(dir)? {
        let item = item?;
        let Ok(meta) = item.metadata() else { continue };
        let attrs = meta.file_attributes();
        if attrs & HIDDEN != 0 && !show_hidden {
            continue;
        }
        out.push(new_entry(&item, &meta));
    }
    Ok(out)
}

fn sort_entries(entries: &mut [Entry], (key, desc): (SortKey, bool), grouped: bool) {
    let unix = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default();
    let now = (unix.as_nanos() / 100) as u64 + 116_444_736_000_000_000;
    let (today, weekday) = (local_date(now), first_weekday());
    for entry in &mut *entries {
        entry.group = if grouped { date_group(local_date(entry.modified), today, weekday) } else { 0 };
    }
    entries.sort_by(|a, b| {
        let by_key = match key {
            SortKey::Name => a.lower.cmp(&b.lower),
            SortKey::Modified => a.modified.cmp(&b.modified),
            SortKey::Kind => a.kind.cmp(&b.kind),
            SortKey::Size => a.size.cmp(&b.size),
        };
        let by_key = if desc { by_key.reverse() } else { by_key };
        // Sorting by date already puts the groups in order, and mixes folders with files as Windows Explorer does.
        let before = if grouped && key == SortKey::Modified {
            by_key
        } else {
            a.group.cmp(&b.group).then(b.is_dir.cmp(&a.is_dir)).then(by_key)
        };
        before.then_with(|| a.lower.cmp(&b.lower))
    });
}

// ---------- Whole-PC search ----------

// shortcut: stops at this many results. For more, move filtering and sorting off the UI thread.
const MAX_RESULTS: usize = 50_000;

struct Search {
    query: String,
    /// None once the search has finished.
    rx: Option<mpsc::Receiver<Entry>>,
    stop: Arc<AtomicBool>,
    denied: Arc<AtomicUsize>,
    started: Instant,
    elapsed: Duration,
}

impl Drop for Search {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// Local drives, without network drives and CDs.
fn local_drives() -> Vec<PathBuf> {
    const REMOVABLE: u32 = 2;
    const FIXED: u32 = 3;
    let mut all = drives();
    // SAFETY: the string is NUL-terminated and outlives the call.
    all.retain(|d| matches!(unsafe { GetDriveTypeW(wide(d).as_ptr()) }, REMOVABLE | FIXED));
    all
}

/// Sends every item whose name contains needle (lowercase). Folders that cannot be opened are counted in denied.
fn walk(
    roots: Vec<PathBuf>,
    needle: &str,
    tx: &mpsc::SyncSender<Entry>,
    stop: &AtomicBool,
    denied: &AtomicUsize,
) {
    // (folders to read, number of unfinished folders)
    let queue = Mutex::new((roots.clone(), roots.len()));
    let wake = Condvar::new();
    let worker = || {
        loop {
            let dir = {
                let mut q = queue.lock().unwrap();
                loop {
                    if let Some(dir) = q.0.pop() {
                        break dir;
                    }
                    if q.1 == 0 {
                        return;
                    }
                    q = wake.wait(q).unwrap();
                }
            };
            let mut subdirs = Vec::new();
            if !stop.load(Ordering::Relaxed) {
                match fs::read_dir(&dir) {
                    Err(_) => _ = denied.fetch_add(1, Ordering::Relaxed),
                    Ok(items) => {
                        for item in items.flatten() {
                            let Ok(meta) = item.metadata() else { continue };
                            // Following junctions and symlinks would repeat folders or never end.
                            if meta.file_attributes() & DIRECTORY != 0 && !meta.is_symlink() {
                                subdirs.push(item.path());
                            }
                            let mut entry = new_entry(&item, &meta);
                            if entry.lower.contains(needle) {
                                entry.kind = dir.display().to_string();
                                if tx.send(entry).is_err() {
                                    stop.store(true, Ordering::Relaxed);
                                    break;
                                }
                            }
                        }
                    }
                }
            }
            let mut q = queue.lock().unwrap();
            q.1 += subdirs.len();
            q.1 -= 1;
            q.0.append(&mut subdirs);
            drop(q);
            wake.notify_all();
        }
    };
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get());
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(worker);
        }
    });
}

impl Search {
    fn start(ctx: &egui::Context, roots: Vec<PathBuf>, query: String) -> Self {
        let (tx, rx) = mpsc::sync_channel(4096);
        let search = Self {
            rx: Some(rx),
            stop: Default::default(),
            denied: Default::default(),
            started: Instant::now(),
            elapsed: Duration::ZERO,
            query,
        };
        let (stop, denied) = (search.stop.clone(), search.denied.clone());
        let (needle, ctx) = (search.query.to_lowercase(), ctx.clone());
        std::thread::spawn(move || {
            walk(roots, &needle, &tx, &stop, &denied);
            drop(tx);
            ctx.request_repaint();
        });
        search
    }
}

// ---------- App ----------

enum Act {
    Go(PathBuf),
    Back,
    Forward,
    Up,
    Refresh,
    Open,
    Copy,
    Cut,
    Paste,
    Delete,
    Rename,
    NewFolder,
    Search,
    NewTab(PathBuf),
    Tab(usize),
    CloseTab(usize),
    /// Start dragging the selected files to another window or folder.
    Drag,
    /// Load the extraction menu for the selected archives.
    LoadExtract,
    Extract(u32),
}

/// What to do after asking about unsaved changes.
#[derive(Clone, Copy, PartialEq)]
enum Leave {
    /// Open the other file that was selected.
    Switch,
    CloseEditor,
    Quit,
}

enum Answer {
    Save,
    Discard,
    Cancel,
}

/// State kept separately for each tab.
struct Tab {
    /// If set, entries are search results rather than the current folder.
    search: Option<Search>,
    dir: PathBuf,
    history: Vec<PathBuf>,
    pos: usize,
    address: String,
    filter: String,
    entries: Vec<Entry>,
    selected: HashSet<PathBuf>,
    /// Start of a Shift selection, and the keyboard cursor.
    anchor: Option<PathBuf>,
    cursor: Option<PathBuf>,
}

impl Tab {
    fn new(dir: PathBuf) -> Self {
        Self {
            search: None,
            history: vec![dir.clone()],
            dir,
            pos: 0,
            address: String::new(),
            filter: String::new(),
            entries: Vec::new(),
            selected: HashSet::new(),
            anchor: None,
            cursor: None,
        }
    }

    fn title(&self) -> String {
        let name = match &self.search {
            Some(search) => format!("🔍 {}", search.query),
            None => match self.dir.file_name() {
                Some(name) => name.to_string_lossy().into_owned(),
                None => self.dir.display().to_string(),
            },
        };
        if name.chars().count() > 24 { name.chars().take(23).chain(['…']).collect() } else { name }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Layout {
    Content,
    Tiles,
    Details,
    /// Fills top to bottom and scrolls horizontally.
    List,
    Small,
    Icons,
}

/// Order for Ctrl+wheel. The number is the image size.
const VIEWS: [(Layout, f32); 13] = [
    (Layout::Content, 32.0),
    (Layout::Tiles, 48.0),
    (Layout::Details, 16.0),
    (Layout::List, 16.0),
    (Layout::Small, 16.0),
    (Layout::Icons, 48.0),
    (Layout::Icons, 64.0),
    (Layout::Icons, 80.0),
    (Layout::Icons, 96.0),
    (Layout::Icons, 128.0),
    (Layout::Icons, 160.0),
    (Layout::Icons, 208.0),
    (Layout::Icons, 256.0),
];
const DETAILS: usize = 2;
/// Order of the menu and of Ctrl+Shift+1 to 8, as in Windows Explorer.
const VIEW_MENU: [(&str, usize); 8] = [
    ("Extra large icons", 12),
    ("Large icons", 8),
    ("Medium icons", 5),
    ("Small icons", 4),
    ("List", 3),
    ("Details", DETAILS),
    ("Tiles", 1),
    ("Content", 0),
];

/// Row height in the details view.
const ROW: f32 = 22.0;
/// Height of a date heading in the other views.
const HEADING: f32 = 30.0;

/// Folders that accept drops, and where they are on screen.
type Zones = Vec<(egui::Rect, PathBuf)>;

struct Explorer {
    hwnd: HWND,
    /// The visible tab and its position. others holds the remaining tabs in order.
    tab: Tab,
    at: usize,
    others: Vec<Tab>,
    /// Index into VIEWS.
    view: usize,
    /// Ctrl+wheel movement that has not added up to a full step yet.
    wheel: f32,
    /// First visible item, so that changing the view keeps the same place on screen.
    first: usize,
    thumbs: Option<Thumbs>,
    /// Items skipped by the vertical and horizontal arrow keys. 0 disables that direction.
    step: (usize, usize),
    extract: Option<Extract>,
    drops: Arc<Mutex<DropState>>,
    /// Folder under the files being dragged.
    hover: Option<PathBuf>,
    editor: Option<Editor>,
    /// The only selected file, and whether it still has to be opened in the editor.
    target: Option<PathBuf>,
    pending: bool,
    /// When the editor pane last appeared beside the list.
    appeared: f64,
    leaving: Option<Leave>,
    /// Asking for the interface language, on the first start.
    choosing: bool,
    update: Update,
    /// Another program changed the file that is being saved.
    conflict: bool,
    places: Vec<(&'static str, PathBuf)>,
    show_hidden: bool,
    sort: (SortKey, bool),
    /// The Downloads folder has its own order, newest first.
    downloads_sort: (SortKey, bool),
    /// Scroll until the cursor is visible.
    scroll: bool,
    /// Scroll this row to the top.
    scroll_top: Option<usize>,
    /// (paths, whether they were cut)
    clip: Option<(Vec<PathBuf>, bool)>,
    renaming: Option<(PathBuf, String, bool)>,
    status: String,
    running: usize,
    done_tx: mpsc::Sender<Result<(), String>>,
    done_rx: mpsc::Receiver<Result<(), String>>,
}

fn clip_text(paths: &[PathBuf]) -> String {
    let lines: Vec<_> = paths.iter().map(|p| p.to_string_lossy()).collect();
    lines.join("\n")
}

/// A path from the address bar or command line. When Windows passes "C:\", \" is read as a quote and it arrives as C:".
fn typed_path(dir: &Path, text: &str) -> io::Result<PathBuf> {
    let mut text = text.trim().trim_matches('"').to_owned();
    if text.ends_with(':') {
        text.push('\\');
    }
    std::path::absolute(dir.join(text))
}

impl Explorer {
    fn new() -> Self {
        let places: Vec<_> = [
            ("🏠 Home", FOLDERID_Profile),
            ("🖥 Desktop", FOLDERID_Desktop),
            ("📥 Downloads", FOLDERID_Downloads),
            ("📄 Documents", FOLDERID_Documents),
            ("🖼 Pictures", FOLDERID_Pictures),
            ("🎵 Music", FOLDERID_Music),
            ("🎬 Videos", FOLDERID_Videos),
        ]
        .into_iter()
        .filter_map(|(label, id)| Some((label, known_folder(&id)?)))
        .collect();
        // Windows passes one folder. An update passes every open tab, the visible one first.
        let tabs = std::env::var_os(TABS).unwrap_or_default();
        let mut dirs = std::env::args_os()
            .skip(1)
            .take(1)
            .chain(std::env::split_paths(&tabs).map(PathBuf::into_os_string))
            .filter_map(|p| typed_path(Path::new(""), &p.to_string_lossy()).ok())
            .filter(|p| p.is_dir());
        let start = dirs
            .next()
            .or_else(|| places.first().map(|p| p.1.clone()))
            .unwrap_or_else(|| "C:\\".into());
        let (done_tx, done_rx) = mpsc::channel();
        let mut app = Self {
            hwnd: HWND::default(),
            tab: Tab::new(start.clone()),
            at: 0,
            others: Vec::new(),
            view: DETAILS,
            wheel: 0.0,
            first: 0,
            thumbs: None,
            step: (1, 0),
            extract: None,
            drops: Default::default(),
            hover: None,
            editor: None,
            target: None,
            pending: false,
            appeared: f64::NEG_INFINITY,
            leaving: None,
            choosing: false,
            update: Update::load(None),
            conflict: false,
            places,
            show_hidden: false,
            sort: (SortKey::Name, false),
            downloads_sort: (SortKey::Modified, true),
            scroll: false,
            scroll_top: None,
            clip: None,
            renaming: None,
            status: String::new(),
            running: 0,
            done_tx,
            done_rx,
        };
        app.load(start);
        for dir in dirs {
            app.new_tab(dir);
        }
        app.switch_tab(0);
        app
    }

    fn new_tab(&mut self, dir: PathBuf) {
        let old = std::mem::replace(&mut self.tab, Tab::new(dir.clone()));
        self.others.insert(self.at, old);
        self.at += 1;
        self.status.clear();
        self.load(dir);
    }

    fn switch_tab(&mut self, to: usize) {
        if to == self.at || to > self.others.len() {
            return;
        }
        let new = self.others.remove(if to < self.at { to } else { to - 1 });
        let old = std::mem::replace(&mut self.tab, new);
        self.others.insert(if self.at > to { self.at - 1 } else { self.at }, old);
        self.at = to;
        self.status.clear();
        self.scroll = true;
        self.sync();
        // The sort order may have changed in another tab.
        self.sort_tab();
    }

    /// Only the Downloads folder is grouped by date, as in Windows Explorer.
    fn grouped(&self) -> bool {
        let lower = |p: &Path| PathBuf::from(p.as_os_str().to_ascii_lowercase());
        self.tab.search.is_none()
            && self.places.iter().any(|(label, path)| {
                label.ends_with("Downloads") && lower(path) == lower(&self.tab.dir)
            })
    }

    fn sort_mut(&mut self) -> &mut (SortKey, bool) {
        if self.grouped() { &mut self.downloads_sort } else { &mut self.sort }
    }

    fn sort_tab(&mut self) {
        let (sort, grouped) = (*self.sort_mut(), self.grouped());
        sort_entries(&mut self.tab.entries, sort, grouped);
    }

    fn close_tab(&mut self, index: usize) {
        if self.others.is_empty() {
            return;
        }
        if index == self.at {
            self.switch_tab(if index < self.others.len() { index + 1 } else { index - 1 });
        }
        if index < self.at {
            self.others.remove(index);
            self.at -= 1;
        } else {
            self.others.remove(index - 1);
        }
    }

    /// Tabs from left to right.
    fn tabs(&self) -> impl Iterator<Item = &Tab> {
        let (left, right) = self.others.split_at(self.at);
        left.iter().chain([&self.tab]).chain(right)
    }

    fn set_view(&mut self, view: usize) {
        if view != self.view {
            self.view = view;
            // Keep the selected file on screen, or the current place if nothing is selected.
            self.scroll = !self.tab.selected.is_empty();
            self.scroll_top = (!self.scroll).then_some(self.first);
        }
    }

    /// One notch of Ctrl+wheel changes the view by one step.
    fn zoom(&mut self, ctx: &egui::Context) {
        ctx.input(|i| {
            for event in &i.events {
                if let egui::Event::MouseWheel { unit, delta, modifiers, .. } = event
                    && modifiers.command
                {
                    self.wheel += match unit {
                        egui::MouseWheelUnit::Point => delta.y / 50.0,
                        _ => delta.y,
                    };
                }
            }
        });
        let steps = self.wheel.trunc();
        self.wheel -= steps;
        self.set_view((self.view as f32 + steps).clamp(0.0, (VIEWS.len() - 1) as f32) as usize);
    }

    /// Changes the current folder only on success.
    // shortcut: reads on the UI thread, so an unresponsive network folder freezes the window. Move to a thread if that matters.
    fn load(&mut self, dir: PathBuf) -> bool {
        match list_dir(&dir, self.show_hidden) {
            Ok(entries) => {
                if self.tab.search.take().is_some() || dir != self.tab.dir {
                    self.tab.filter.clear();
                    self.status.clear();
                }
                self.tab.address = dir.display().to_string();
                self.tab.dir = dir;
                self.tab.entries = entries;
                self.sort_tab();
                let alive: HashSet<_> = self.tab.entries.iter().map(|e| &e.path).collect();
                self.tab.selected.retain(|p| alive.contains(p));
                true
            }
            Err(e) => {
                self.status = format!("{}: {e}", dir.display());
                false
            }
        }
    }

    /// Picks up changes on disk. In search results, only removes items that are gone.
    fn sync(&mut self) {
        if self.editor.as_mut().is_some_and(|e| !e.refresh()) {
            self.editor = None;
        }
        if self.tab.search.is_some() {
            self.tab.entries.retain(|e| e.path.symlink_metadata().is_ok());
        } else {
            self.load(self.tab.dir.clone());
        }
    }

    fn start_search(&mut self, ctx: &egui::Context, roots: Vec<PathBuf>) {
        let query = self.tab.filter.trim().to_owned();
        if query.is_empty() {
            return;
        }
        self.tab.entries.clear();
        self.tab.selected.clear();
        (self.tab.anchor, self.tab.cursor) = (None, None);
        self.status.clear();
        self.tab.search = Some(Search::start(ctx, roots, query));
    }

    fn receive_results(&mut self, ctx: &egui::Context) {
        let Some(search) = &mut self.tab.search else { return };
        let Some(rx) = &search.rx else { return };
        let before = self.tab.entries.len();
        let finished = loop {
            if self.tab.entries.len() >= MAX_RESULTS {
                search.stop.store(true, Ordering::Relaxed);
                self.status = tf("Too many results, stopped at {}", &[&MAX_RESULTS]);
                break true;
            }
            match rx.try_recv() {
                Ok(entry) => self.tab.entries.push(entry),
                Err(mpsc::TryRecvError::Empty) => break false,
                Err(mpsc::TryRecvError::Disconnected) => break true,
            }
        };
        search.elapsed = search.started.elapsed();
        if finished {
            search.rx = None;
        } else {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        if self.tab.entries.len() != before {
            self.sort_tab();
        }
    }

    fn go(&mut self, dir: PathBuf) {
        if self.load(dir.clone()) && self.tab.history[self.tab.pos] != dir {
            self.tab.history.truncate(self.tab.pos + 1);
            self.tab.history.push(dir);
            self.tab.pos += 1;
        }
    }

    fn go_history(&mut self, pos: usize) {
        if let Some(dir) = self.tab.history.get(pos).cloned()
            && self.load(dir)
        {
            self.tab.pos = pos;
        }
    }

    fn submit_address(&mut self) {
        match typed_path(&self.tab.dir, &self.tab.address) {
            Ok(path) if path.is_file() => self.report(open_file(&path)),
            Ok(path) => self.go(path),
            Err(e) => self.status = e.to_string(),
        }
    }

    fn report(&mut self, result: Result<(), String>) {
        self.status = result.err().unwrap_or_default();
    }

    fn rows(&self) -> Vec<usize> {
        let needle = self.tab.filter.trim().to_lowercase();
        (0..self.tab.entries.len())
            .filter(|&i| self.tab.entries[i].lower.contains(&needle))
            .collect()
    }

    /// Whether a date heading goes above this row.
    // shortcut: the list view is in date order but has no headings. Add them if someone misses them there.
    fn starts_group(&self, rows: &[usize], row: usize) -> bool {
        let group = |row: usize| self.tab.entries[rows[row]].group;
        group(row) != 0 && VIEWS[self.view].0 != Layout::List && (row == 0 || group(row) != group(row - 1))
    }

    fn heading(&self, rows: &[usize], row: usize) -> String {
        let group = self.tab.entries[rows[row]].group;
        let count = rows.iter().filter(|&&i| self.tab.entries[i].group == group).count();
        format!("{} ({count})", t(DATE_GROUPS[group - 1]))
    }

    /// Splits the rows into lines on screen. Each date group starts a new line.
    fn lines(&self, rows: &[usize], per_line: usize) -> Vec<Range<usize>> {
        let mut lines: Vec<Range<usize>> = Vec::new();
        for row in 0..rows.len() {
            match lines.last_mut() {
                Some(line) if line.len() < per_line && !self.starts_group(rows, row) => line.end += 1,
                _ => lines.push(row..row + 1),
            }
        }
        lines
    }

    /// Returns only visible selected items. Files hidden by the filter must never be deleted along with them.
    fn selection(&self) -> Vec<PathBuf> {
        self.rows()
            .into_iter()
            .map(|i| &self.tab.entries[i].path)
            .filter(|p| self.tab.selected.contains(*p))
            .cloned()
            .collect()
    }

    fn select(&mut self, rows: &[usize], row: usize, modifiers: Modifiers) {
        let path = self.tab.entries[rows[row]].path.clone();
        let anchor = self
            .tab.anchor
            .as_ref()
            .and_then(|a| rows.iter().position(|&i| self.tab.entries[i].path == *a));
        if let (true, Some(anchor)) = (modifiers.shift, anchor) {
            self.tab.selected = rows[anchor.min(row)..=anchor.max(row)]
                .iter()
                .map(|&i| self.tab.entries[i].path.clone())
                .collect();
        } else {
            if !modifiers.command {
                self.tab.selected.clear();
            }
            if !self.tab.selected.remove(&path) {
                self.tab.selected.insert(path.clone());
            }
            self.tab.anchor = Some(path.clone());
        }
        self.tab.cursor = Some(path);
    }

    fn start_op(
        &mut self,
        ctx: &egui::Context,
        func: u32,
        from: Vec<PathBuf>,
        to: Option<PathBuf>,
        flags: u32,
    ) {
        if from.is_empty() {
            return;
        }
        let owner = self.hwnd.0 as isize;
        let (tx, ctx) = (self.done_tx.clone(), ctx.clone());
        self.running += 1;
        self.status.clear();
        std::thread::spawn(move || {
            let _ = tx.send(shell_op(owner, func, &from, to.as_deref(), flags));
            ctx.request_repaint();
        });
    }

    fn transfer(&mut self, ctx: &egui::Context, paths: Vec<PathBuf>, to: PathBuf, moving: bool) {
        let (func, flags) = transfer_flags(&paths, &to, moving);
        self.start_op(ctx, func, paths, Some(to), flags);
    }

    fn run(&mut self, ctx: &egui::Context, act: Act) {
        match act {
            Act::NewTab(dir) => self.new_tab(dir),
            Act::Tab(index) => self.switch_tab(index),
            Act::CloseTab(index) => self.close_tab(index),
            Act::Drag => {
                let paths = self.selection();
                if !paths.is_empty() {
                    self.report(shell::drag(self.hwnd, &paths).map_err(|e| e.message()));
                }
            }
            Act::LoadExtract => {
                let paths = self.selection();
                // Hide extraction when the selection includes anything that is not an archive.
                let all = !paths.is_empty() && paths.iter().all(|p| is_archive(p));
                self.extract = all.then(|| Extract::start(ctx, self.hwnd, paths));
            }
            Act::Extract(id) => {
                if let Some(extract) = self.extract.take() {
                    self.running += 1;
                    extract.run(id, self.done_tx.clone());
                }
            }
            Act::Go(dir) => self.go(dir),
            Act::Search => self.start_search(ctx, local_drives()),
            // Search results span many folders, so there is no clear place to paste or create items.
            Act::Paste | Act::NewFolder if self.tab.search.is_some() => {}
            Act::Back => {
                if self.tab.search.is_some() {
                    self.load(self.tab.dir.clone());
                } else if self.tab.pos > 0 {
                    self.go_history(self.tab.pos - 1)
                }
            }
            Act::Forward => self.go_history(self.tab.pos + 1),
            Act::Up => {
                if let Some(parent) = self.tab.dir.parent() {
                    self.go(parent.to_owned())
                }
            }
            Act::Refresh => self.sync(),
            Act::Open => {
                let paths = self.selection();
                let is_dir = |p: &PathBuf| self.tab.entries.iter().any(|e| e.is_dir && e.path == *p);
                match paths.as_slice() {
                    [one] if is_dir(one) => self.go(one.clone()),
                    _ => {
                        let files: Vec<_> = paths.into_iter().filter(|p| !is_dir(p)).collect();
                        for file in files {
                            self.report(open_file(&file));
                        }
                    }
                }
            }
            Act::Copy | Act::Cut => {
                let paths = self.selection();
                if !paths.is_empty() {
                    ctx.copy_text(clip_text(&paths));
                    self.clip = Some((paths, matches!(act, Act::Cut)));
                }
            }
            Act::Paste => {
                let Some((paths, cut)) = self.clip.clone() else {
                    return;
                };
                if cut {
                    self.clip = None;
                }
                if !cut || paths[0].parent() != Some(&self.tab.dir) {
                    self.transfer(ctx, paths, self.tab.dir.clone(), cut);
                }
            }
            Act::Delete => {
                let flags = FOF_ALLOWUNDO as u32 | FOF_WANTNUKEWARNING as u32;
                self.start_op(ctx, FO_DELETE, self.selection(), None, flags);
            }
            Act::Rename => {
                if let [path] = self.selection().as_slice() {
                    let name = path.file_name().unwrap_or_default().to_string_lossy();
                    self.renaming = Some((path.clone(), name.into_owned(), true));
                }
            }
            Act::NewFolder => match new_folder(&self.tab.dir) {
                Ok(path) => {
                    self.tab.filter.clear();
                    self.load(self.tab.dir.clone());
                    self.tab.selected = HashSet::from([path.clone()]);
                    self.tab.anchor = Some(path.clone());
                    self.tab.cursor = Some(path);
                    self.scroll = true;
                    self.run(ctx, Act::Rename);
                }
                Err(e) => self.status = e.to_string(),
            },
        }
    }

    fn keyboard(&mut self, ctx: &egui::Context, rows: &[usize], acts: &mut Vec<Act>) {
        let asking = self.renaming.is_some() || self.leaving.is_some() || self.conflict || self.choosing;
        if ctx.egui_wants_keyboard_input() || asking {
            return;
        }
        let (events, modifiers) = ctx.input(|i| (i.events.clone(), i.modifiers));
        for event in events {
            match event {
                egui::Event::Copy => acts.push(Act::Copy),
                egui::Event::Cut => acts.push(Act::Cut),
                // Do not paste an old file list if another program has copied text since.
                egui::Event::Paste(text)
                    if self.clip.as_ref().is_some_and(|c| clip_text(&c.0) == text) =>
                {
                    acts.push(Act::Paste)
                }
                egui::Event::Key {
                    key, physical_key, pressed: true, ..
                } => match key {
                    // With Shift held, key is a symbol rather than a digit.
                    _ if modifiers.command
                        && modifiers.shift
                        && let Some(n) = [
                            Key::Num1, Key::Num2, Key::Num3, Key::Num4,
                            Key::Num5, Key::Num6, Key::Num7, Key::Num8,
                        ]
                        .iter()
                        .position(|k| *k == physical_key.unwrap_or(key)) =>
                    {
                        self.set_view(VIEW_MENU[n].1)
                    }
                    Key::ArrowLeft if modifiers.alt => acts.push(Act::Back),
                    Key::ArrowRight if modifiers.alt => acts.push(Act::Forward),
                    Key::ArrowUp if modifiers.alt => acts.push(Act::Up),
                    Key::Backspace => acts.push(Act::Back),
                    Key::F5 => acts.push(Act::Refresh),
                    Key::F2 => acts.push(Act::Rename),
                    Key::Enter => acts.push(Act::Open),
                    Key::Delete => acts.push(Act::Delete),
                    Key::N if modifiers.command && modifiers.shift => acts.push(Act::NewFolder),
                    Key::A if modifiers.command => {
                        self.tab.selected = rows.iter().map(|&i| self.tab.entries[i].path.clone()).collect()
                    }
                    Key::ArrowLeft | Key::ArrowRight if self.step.1 == 0 => {}
                    Key::ArrowUp | Key::ArrowDown | Key::ArrowLeft | Key::ArrowRight if !rows.is_empty() => {
                        let vertical = matches!(key, Key::ArrowUp | Key::ArrowDown);
                        let step = if vertical { self.step.0 } else { self.step.1 };
                        let current = self.tab.cursor.as_ref().and_then(|c| {
                            rows.iter().position(|&i| self.tab.entries[i].path == *c)
                        });
                        let next = match current {
                            None => 0,
                            Some(i) => {
                                let lines = self.lines(rows, step);
                                let at = lines.partition_point(|l| l.end <= i);
                                let back = matches!(key, Key::ArrowUp | Key::ArrowLeft);
                                let to = if back { at.checked_sub(1) } else { Some(at + 1) };
                                to.and_then(|to| lines.get(to))
                                    .map_or(i, |l| (l.start + i - lines[at].start).min(l.end - 1))
                            }
                        };
                        let shift = Modifiers { shift: modifiers.shift, ..Modifiers::NONE };
                        self.select(rows, next, shift);
                        self.scroll = true;
                    }
                    _ => {}
                },
                _ => {}
            }
        }
    }

    fn language_buttons(&mut self, ui: &mut egui::Ui) {
        for (i, (_, name)) in LANGUAGES.into_iter().enumerate() {
            if ui.add(egui::Button::new(name).selected(lang::current() == i)).clicked() {
                lang::set(i);
                self.choosing = false;
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::Title(t("File Explorer").into()));
                self.status.clear();
                self.sync(); // The type column is filled in while listing.
            }
        }
    }

    fn language_dialog(&mut self, ctx: &egui::Context) {
        if !self.choosing {
            return;
        }
        let modal = egui::Modal::new(egui::Id::unique("language")).show(ctx, |ui| {
            ui.set_width(240.0);
            ui.heading("Language");
            ui.with_layout(egui::Layout::top_down_justified(egui::Align::Center), |ui| {
                ui.spacing_mut().button_padding.y = 6.0;
                self.language_buttons(ui);
            });
        });
        if modal.should_close() {
            self.choosing = false;
        }
    }

    fn home(&self) -> PathBuf {
        self.places.first().map_or_else(|| self.tab.dir.clone(), |p| p.1.clone())
    }

    fn tab_bar(&self, ui: &mut egui::Ui, acts: &mut Vec<Act>, zones: &mut Zones) {
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            for (i, tab) in self.tabs().enumerate() {
                let label = ui.selectable_label(i == self.at, tab.title());
                self.drop_zone(&label, &tab.dir, zones);
                if label.clicked() {
                    acts.push(Act::Tab(i));
                }
                if label.middle_clicked() {
                    acts.push(Act::CloseTab(i));
                }
                label.on_hover_text(tab.dir.display().to_string());
                if !self.others.is_empty() {
                    let close = ui.add(egui::Button::new("✕").frame(false));
                    if close.on_hover_text(format!("{} (Ctrl+W)", t("Close tab"))).clicked() {
                        acts.push(Act::CloseTab(i));
                    }
                }
                ui.separator();
            }
            if ui.button("+").on_hover_text(format!("{} (Ctrl+T)", t("New tab"))).clicked() {
                acts.push(Act::NewTab(self.home()));
            }
        });
    }

    fn toolbar(&mut self, ui: &mut egui::Ui, acts: &mut Vec<Act>) {
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let mut button = |enabled, text: &str, tip: &str, act| {
                let button = egui::Button::new(text).frame_when_inactive(enabled);
                if ui.add_enabled(enabled, button).on_hover_text(tip).clicked() {
                    acts.push(act);
                }
            };
            let searching = self.tab.search.is_some();
            button(self.tab.pos > 0 || searching, "←", &format!("{} (Alt+←)", t("Back")), Act::Back);
            button(self.tab.pos + 1 < self.tab.history.len(), "→", &format!("{} (Alt+→)", t("Forward")), Act::Forward);
            button(self.tab.dir.parent().is_some(), "↑", &format!("{} (Alt+↑)", t("Up")), Act::Up);
            button(true, "⟲", &format!("{} (F5)", t("Refresh")), Act::Refresh);
            let width = (ui.available_width() - 360.0).max(100.0);
            let address = ui.add(egui::TextEdit::singleline(&mut self.tab.address).desired_width(width));
            if address.lost_focus() {
                if ui.input(|i| i.key_pressed(Key::Enter)) {
                    self.submit_address();
                } else {
                    self.tab.address = self.tab.dir.display().to_string();
                }
            }
            let filter = egui::TextEdit::singleline(&mut self.tab.filter)
                .hint_text(format!("🔍 {}", t("Search this folder")))
                .desired_width(ui.available_width() - 160.0);
            let filter = ui.add(filter);
            if filter.changed() {
                self.tab.selected.clear();
            }
            let enter = filter.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            let ready = !self.tab.filter.trim().is_empty();
            let search = ui
                .add_enabled(ready, egui::Button::new(t("Search whole PC")).frame_when_inactive(ready))
                .on_hover_text(format!("{} (Enter)", t("Find file names on every local drive")));
            if enter || search.clicked() {
                acts.push(Act::Search);
            }
        });
        ui.horizontal(|ui| {
            let count = self.selection().len();
            let in_folder = self.tab.search.is_none();
            let mut button = |enabled, text: &str, tip: &str, act| {
                let button = egui::Button::new(text).frame_when_inactive(enabled);
                if ui.add_enabled(enabled, button).on_hover_text(tip).clicked() {
                    acts.push(act);
                }
            };
            button(in_folder, t("New folder"), "Ctrl+Shift+N", Act::NewFolder);
            button(count > 0, t("Cut"), "Ctrl+X", Act::Cut);
            button(count > 0, t("Copy"), "Ctrl+C", Act::Copy);
            button(in_folder && self.clip.is_some(), t("Paste"), "Ctrl+V", Act::Paste);
            button(count == 1, t("Rename"), "F2", Act::Rename);
            button(count > 0, t("Delete"), &format!("{} (Delete)", t("Move to the Recycle Bin")), Act::Delete);
            if in_folder && ui.checkbox(&mut self.show_hidden, t("Show hidden files")).changed() {
                acts.push(Act::Refresh);
            }
            ui.menu_button(t("View"), |ui| {
                for (i, (label, view)) in VIEW_MENU.into_iter().enumerate() {
                    let key = format!("Ctrl+Shift+{}", i + 1);
                    let button = egui::Button::new(t(label)).selected(self.view == view).shortcut_text(key);
                    if ui.add(button).clicked() {
                        self.set_view(view);
                    }
                }
                ui.separator();
                if ui.checkbox(&mut self.update.enabled, t("Check for updates daily")).changed() {
                    self.update.start(ui.ctx());
                }
            })
            .response
            .on_hover_text(t("You can also use Ctrl+wheel over the list"));
            // Not translated, so that it can be found in a language the user cannot read.
            ui.menu_button("Language", |ui| self.language_buttons(ui));
            if matches!(self.update.step, Step::Loading(_) | Step::Restart(_)) {
                ui.spinner();
                ui.label(t("Updating…"));
            } else if let Some(tag) = self.update.available() {
                let button = egui::Button::new(tf("New version {}", &[&tag])).selected(true);
                let failed = matches!(self.update.step, Step::Failed);
                let tip = if failed { t("Open the download page") } else { t("Download, install and restart") };
                if ui.add(button).on_hover_text(tip).clicked() {
                    self.status.clear();
                    match &self.update.step {
                        Step::Failed => self.report(open_file(Path::new(&update::page()))),
                        Step::Ready(setup) => self.update.step = Step::Restart(setup.clone()),
                        _ => self.update.install(ui.ctx()),
                    }
                }
            }
        });
        ui.add_space(4.0);
    }

    fn sidebar(&self, ui: &mut egui::Ui, acts: &mut Vec<Act>, zones: &mut Zones) {
        let mut place = |ui: &mut egui::Ui, label: &str, path: &PathBuf| {
            let response = ui.selectable_label(self.tab.dir == *path, label);
            self.drop_zone(&response, path, zones);
            if response.clicked() {
                acts.push(Act::Go(path.clone()));
            }
            if response.middle_clicked() {
                acts.push(Act::NewTab(path.clone()));
            }
        };
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            ui.add_space(4.0);
            for (label, path) in &self.places {
                let (icon, name) = label.split_once(' ').unwrap();
                place(ui, &format!("{icon} {}", t(name)), path);
            }
            ui.separator();
            for drive in drives() {
                place(ui, &format!("💽 {}", drive.display()), &drive);
            }
        });
    }

    fn drop_zone(&self, response: &egui::Response, path: &Path, zones: &mut Zones) {
        zones.push((response.interact_rect, path.to_owned()));
        if self.hover.as_deref() == Some(path) {
            let stroke = egui::Stroke::new(1.5, egui::Color32::WHITE);
            let painter = response.ctx.layer_painter(response.layer_id);
            painter.rect_stroke(response.interact_rect, 2.0, stroke, egui::StrokeKind::Inside);
        }
    }

    /// Makes items behave the same in every view. Returns the held modifiers if this item should be selected.
    fn item_input(
        &self,
        response: &egui::Response,
        entry: &Entry,
        acts: &mut Vec<Act>,
        zones: &mut Zones,
    ) -> Option<Modifiers> {
        let is_selected = self.tab.selected.contains(&entry.path);
        let mut clicked = None;
        if response.double_clicked() {
            clicked = Some(Modifiers::NONE);
            acts.push(Act::Open);
        } else if response.clicked() {
            clicked = Some(response.ctx.input(|i| i.modifiers));
        } else if response.secondary_clicked() && !is_selected {
            clicked = Some(Modifiers::NONE);
        } else if response.drag_started_by(egui::PointerButton::Primary) {
            clicked = (!is_selected).then_some(Modifiers::NONE);
            acts.push(Act::Drag);
        }
        if entry.is_dir {
            self.drop_zone(response, &entry.path, zones);
            if response.middle_clicked() {
                acts.push(Act::NewTab(entry.path.clone()));
            }
        }
        let archive = !entry.is_dir && is_archive(&entry.path);
        if archive && response.secondary_clicked() {
            acts.push(Act::LoadExtract);
        }
        response.context_menu(|ui| {
            if self.tab.search.is_some() && ui.button(t("Open file location")).clicked() {
                acts.extend(entry.path.parent().map(|p| Act::Go(p.to_owned())));
            }
            if entry.is_dir && ui.button(t("Open in new tab")).clicked() {
                acts.push(Act::NewTab(entry.path.clone()));
            }
            for (label, act) in [
                (t("Open"), Act::Open),
                (t("Cut"), Act::Cut),
                (t("Copy"), Act::Copy),
                (t("Rename"), Act::Rename),
                (t("Delete"), Act::Delete),
            ] {
                if ui.button(label).clicked() {
                    acts.push(act);
                }
            }
            // Kept at the bottom so that late items do not shift the others under the pointer.
            if let (true, Some(extract)) = (archive, &self.extract) {
                ui.separator();
                match &extract.items {
                    None => _ = ui.label(t("Loading extraction menu…")),
                    Some(items) => {
                        for (label, id) in items {
                            if ui.button(label).clicked() {
                                acts.push(Act::Extract(*id));
                            }
                        }
                    }
                }
            }
        });
        clicked
    }

    fn cursor_row(&self, rows: &[usize]) -> Option<usize> {
        let cursor = self.tab.cursor.as_ref()?;
        rows.iter().position(|&i| self.tab.entries[i].path == *cursor)
    }

    /// Every view except details.
    fn grid(&mut self, ui: &mut egui::Ui, rows: &[usize], acts: &mut Vec<Act>, zones: &mut Zones) {
        let ctx = ui.ctx().clone();
        let (layout, image) = VIEWS[self.view];
        let space = ui.available_size() - egui::Vec2::splat(16.0); // room for the scroll bar
        let cell = match layout {
            Layout::Content => egui::vec2(space.x.max(200.0), 46.0),
            Layout::Tiles => egui::vec2(250.0, 60.0),
            Layout::Icons => egui::vec2(image.max(64.0) + 28.0, image + 32.0),
            _ => egui::vec2(240.0, 22.0),
        };
        // Only the list view fills columns first. Lay out items per line and line thickness along that direction.
        let down = layout == Layout::List;
        let (length, item, thick) =
            if down { (space.y, cell.y, cell.x) } else { (space.x, cell.x, cell.y) };
        let per_line = (length / item).max(1.0) as usize;
        self.step = if down { (1, per_line) } else { (per_line, 1) };
        let pixels = match image * ctx.pixels_per_point() {
            p if p <= 32.0 => 32,
            p if p <= 96.0 => 96,
            _ => 256,
        };
        let mut thumbs = self.thumbs.take().unwrap_or_else(|| Thumbs::new(&ctx));
        let target = if std::mem::take(&mut self.scroll) { self.cursor_row(rows) } else { None };
        let (mut clicked, mut visible, mut top) = (None, Vec::new(), 0);
        // Where each line starts, leaving room for the date headings.
        let mut total = 0.0;
        let mut lines = Vec::new();
        for line in self.lines(rows, per_line) {
            if self.starts_group(rows, line.start) {
                total += HEADING;
            }
            lines.push((total, line));
            total += thick;
        }
        let line_of = |row: usize| &lines[lines.partition_point(|(_, l)| l.end <= row)];
        ui.style_mut().always_scroll_the_only_direction = true;
        let mut area = egui::ScrollArea::new([down, !down]).id_salt(("grid", down)).auto_shrink(false);
        if let Some(row) = self.scroll_top.take().filter(|row| *row < rows.len()) {
            area = area.scroll_offset(egui::Vec2::splat(line_of(row).0));
        }
        area.show_viewport(ui, |ui, view| {
            let origin = ui.min_rect().min;
            ui.set_min_size(if down { egui::vec2(total, 0.0) } else { egui::vec2(0.0, total) });
            let place = |start: f32, along: usize| {
                let along = along as f32 * item;
                let at = if down { egui::vec2(start, along) } else { egui::vec2(along, start) };
                egui::Rect::from_min_size(origin + at, cell).shrink(1.0)
            };
            if let Some(row) = target {
                let (start, line) = line_of(row);
                let mut rect = place(*start, row - line.start);
                if self.starts_group(rows, line.start) {
                    rect.min.y -= HEADING;
                }
                ui.scroll_to_rect(rect, None);
            }
            let (from, to) = if down { (view.left(), view.right()) } else { (view.top(), view.bottom()) };
            let start = lines.partition_point(|l| l.0 + thick <= from + 0.5);
            let end = lines.partition_point(|l| l.0 - HEADING < to).max(start);
            top = lines.get(start).map_or(0, |l| l.1.start);
            for (start, line) in &lines[start..end] {
                if self.starts_group(rows, line.start) {
                    let y = origin.y + start - HEADING;
                    let stroke = ui.visuals().widgets.noninteractive.bg_stroke;
                    ui.painter().hline(ui.max_rect().x_range(), y + 3.0, stroke);
                    ui.painter().text(
                        egui::pos2(origin.x + 4.0, y + HEADING / 2.0 + 2.0),
                        egui::Align2::LEFT_CENTER,
                        self.heading(rows, line.start),
                        egui::TextStyle::Body.resolve(ui.style()),
                        ui.visuals().text_color(),
                    );
                }
            }
            for (start, index) in lines[start..end].iter().flat_map(|(s, l)| l.clone().map(move |i| ((*s, i - l.start), i))) {
                let entry = &self.tab.entries[rows[index]];
                let rect = place(start.0, start.1);
                let response = ui.interact(rect, ui.scope_id().with(&entry.path), egui::Sense::click_and_drag());
                if self.tab.selected.contains(&entry.path) {
                    ui.painter().rect_filled(rect, 4.0, ui.visuals().selection.bg_fill);
                } else if response.hovered() {
                    ui.painter().rect_filled(rect, 4.0, ui.visuals().widgets.hovered.weak_bg_fill);
                }

                let below = layout == Layout::Icons;
                let center = if below {
                    egui::pos2(rect.center().x, rect.top() + 4.0 + image / 2.0)
                } else {
                    egui::pos2(rect.left() + 4.0 + image / 2.0, rect.center().y)
                };
                let key = (entry.path.clone(), entry.modified, pixels);
                if let Some(texture) = thumbs.get(&key) {
                    let size = texture.resolution_vec2();
                    let limit = if size.max_elem() >= pixels as f32 { f32::INFINITY } else { 1.0 };
                    // Files that only have a small icon keep its original size, to avoid blurring.
                    let size = size * (image / size.max_elem()).min(limit);
                    let uv = egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0));
                    let at = egui::Rect::from_center_size(center, size);
                    ui.painter().image(texture.id(), at, uv, egui::Color32::WHITE);
                }
                visible.push(key);

                let size = if entry.is_dir { String::new() } else { human_size(entry.size) };
                let left = if below { rect.left() + 2.0 } else { rect.left() + image + 10.0 };
                let middle = left + (rect.right() - left) * 0.6;
                let texts = match layout {
                    Layout::Content => vec![
                        (left, middle - 8.0, vec![entry.name.clone(), entry.kind.clone()]),
                        (middle, rect.right(), vec![local_time(entry.modified), size]),
                    ],
                    Layout::Tiles => {
                        vec![(left, rect.right(), vec![entry.name.clone(), entry.kind.clone(), size])]
                    }
                    _ => vec![(left, rect.right() - 2.0, vec![entry.name.clone()])],
                };
                for (column, (left, right, lines)) in texts.into_iter().enumerate() {
                    let height = lines.iter().filter(|l| !l.is_empty()).count() as f32 * 18.0;
                    let y = if below { rect.top() + image + 7.0 } else { rect.center().y - height / 2.0 };
                    let area = egui::Rect::from_min_max(egui::pos2(left, y), egui::pos2(right, y + height));
                    let align = if below { egui::Align::Center } else { egui::Align::Min };
                    let builder = egui::UiBuilder::new()
                        .id_salt((index, column))
                        .max_rect(area)
                        .layout(egui::Layout::top_down(align));
                    let mut text = ui.new_child(builder);
                    text.spacing_mut().item_spacing.y = 0.0;
                    for line in lines.iter().filter(|l| !l.is_empty()) {
                        text.add(egui::Label::new(line).selectable(false).truncate());
                    }
                }
                if let Some(modifiers) = self.item_input(&response, entry, acts, zones) {
                    clicked = Some((index, modifiers));
                }
            }
        });
        self.first = top;
        thumbs.update(&ctx, visible);
        self.thumbs = Some(thumbs);
        if let Some((row, modifiers)) = clicked {
            self.select(rows, row, modifiers);
        }
    }

    fn table(&mut self, ui: &mut egui::Ui, rows: &[usize], acts: &mut Vec<Act>, zones: &mut Zones) {
        if ui.rect_contains_pointer(ui.max_rect()) {
            self.zoom(&ui.ctx().clone());
        }
        // Registered before the table so that rows get clicks first and only empty space reaches this.
        let background = ui.interact(ui.max_rect(), egui::Id::unique("bg"), egui::Sense::click());
        if background.clicked() {
            self.tab.selected.clear();
        }
        let in_folder = self.tab.search.is_none();
        background.context_menu(|ui| {
            let can_paste = in_folder && self.clip.is_some();
            if can_paste && ui.button(t("Paste")).clicked() {
                acts.push(Act::Paste);
            }
            if in_folder && ui.button(t("New folder")).clicked() {
                acts.push(Act::NewFolder);
            }
            if ui.button(t("Refresh")).clicked() {
                acts.push(Act::Refresh);
            }
        });

        if self.view != DETAILS {
            self.grid(ui, rows, acts, zones);
            return;
        }
        self.step = (1, 0);
        let (kind, kind_width) = if in_folder { (t("Type"), 110.0) } else { (t("Location"), 340.0) };
        let row_height = ROW + ui.spacing().item_spacing.y;
        // None is a date heading for the row below it.
        let mut lines = Vec::with_capacity(rows.len());
        for row in 0..rows.len() {
            if self.starts_group(rows, row) {
                lines.push(None);
            }
            lines.push(Some(row));
        }
        let line_of = |row: usize| lines.iter().position(|l| *l == Some(row)).unwrap_or(0);
        let mut table = TableBuilder::new(ui)
            .id_salt(in_folder)
            .striped(true)
            .resizable(true)
            .auto_shrink(false)
            .sense(egui::Sense::click_and_drag())
            .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
            // Resizable columns do not shrink when the editor opens and would push the others out of view.
            .column(Column::remainder().at_least(120.0).clip(true).resizable(false))
            .column(Column::initial(130.0).clip(true))
            .column(Column::initial(kind_width).clip(true))
            .column(Column::initial(90.0).clip(true));
        if let Some(row) = self.scroll_top.take() {
            table = table.vertical_scroll_offset(line_of(row) as f32 * row_height);
        } else if std::mem::take(&mut self.scroll)
            && let Some(row) = self.cursor_row(rows)
        {
            // Going to the first file also shows the heading above it.
            table = table.scroll_to_row(if row == 0 { 0 } else { line_of(row) }, None);
        }
        let mut first = usize::MAX;
        let old_sort = *self.sort_mut();
        let mut sort = old_sort;
        let mut clicked = None;
        table
            .header(24.0, |mut header| {
                for (label, key, desc) in [
                    (t("Name"), SortKey::Name, false),
                    (t("Date modified"), SortKey::Modified, true),
                    (kind, SortKey::Kind, false),
                    (t("Size"), SortKey::Size, true),
                ] {
                    header.col(|ui| {
                        sort_header(ui, label, key, &mut sort, desc);
                    });
                }
            })
            .body(|body| {
                body.rows(ROW, lines.len(), |mut row| {
                    let Some(index) = lines[row.index()] else {
                        row.set_hovered(false);
                        row.set_overline(true);
                        let heading = self.heading(rows, lines[row.index() + 1].unwrap());
                        row.col(|ui| _ = ui.add(egui::Label::new(heading).selectable(false).truncate()));
                        for _ in 0..3 {
                            row.col(|_| {});
                        }
                        return;
                    };
                    first = first.min(index);
                    let entry = &self.tab.entries[rows[index]];
                    row.set_selected(self.tab.selected.contains(&entry.path));
                    let icon = if entry.is_dir { "📁" } else { "📄" };
                    let size = if entry.is_dir { String::new() } else { human_size(entry.size) };
                    for text in [
                        format!("{icon} {}", entry.name),
                        local_time(entry.modified),
                        entry.kind.clone(),
                        size,
                    ] {
                        row.col(|ui| {
                            ui.add(egui::Label::new(text).selectable(false).truncate());
                        });
                    }
                    if let Some(modifiers) = self.item_input(&row.response(), entry, acts, zones) {
                        clicked = Some((index, modifiers));
                    }
                });
            });
        if let Some((row, modifiers)) = clicked {
            self.select(rows, row, modifiers);
        }
        self.first = if first == usize::MAX { 0 } else { first };
        if sort != old_sort {
            *self.sort_mut() = sort;
            self.sort_tab();
        }
    }

    fn rename_dialog(&mut self, ctx: &egui::Context) {
        let Some((path, mut name, first)) = self.renaming.take() else {
            return;
        };
        let (mut ok, mut cancel) = (false, false);
        let modal = egui::Modal::new(egui::Id::unique("rename")).show(ctx, |ui| {
            ui.set_width(360.0);
            ui.heading(t("Rename"));
            let edit = ui.add(egui::TextEdit::singleline(&mut name).desired_width(f32::INFINITY));
            if first {
                edit.request_focus();
            }
            ok = edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            ui.horizontal(|ui| {
                ok |= ui.button(t("OK")).clicked();
                cancel = ui.button(t("Cancel")).clicked();
            });
            if !self.status.is_empty() {
                ui.colored_label(ui.visuals().error_fg_color, &self.status);
            }
        });
        if cancel || (!ok && modal.should_close()) {
            self.status.clear();
            return;
        }
        if !ok {
            self.renaming = Some((path, name, false));
            return;
        }
        let result = rename(&path, &name);
        if result.is_ok() {
            if let Some(editor) = &mut self.editor
                && let Ok(rest) = editor.path.strip_prefix(&path)
            {
                // The file being edited, or a folder containing it, was renamed.
                let new = path.with_file_name(&name);
                editor.path = if rest.as_os_str().is_empty() { new } else { new.join(rest) };
            }
            self.tab.selected = HashSet::from([path.with_file_name(&name)]);
            self.tab.cursor = Some(path.with_file_name(&name));
            self.tab.anchor = self.tab.cursor.clone();
            if self.tab.search.is_some() {
                if let Some(e) = self.tab.entries.iter_mut().find(|e| e.path == path) {
                    e.path = path.with_file_name(&name);
                    e.lower = name.to_lowercase();
                    e.name = name;
                }
            } else {
                self.load(self.tab.dir.clone());
            }
        } else {
            self.renaming = Some((path, name, true));
        }
        self.report(result);
    }

    fn unsaved(&self) -> bool {
        self.editor.as_ref().is_some_and(Editor::dirty)
    }

    /// Opens the only selected file in the editor.
    fn update_editor(&mut self, ctx: &egui::Context) {
        let target = match self.selection().as_slice() {
            [one] => self.tab.entries.iter().find(|e| e.path == *one && !e.is_dir).map(|e| e.path.clone()),
            _ => None,
        };
        if target != self.target {
            self.pending = true;
            self.target = target;
        }
        if !self.pending {
            return;
        }
        let same = self.editor.as_ref().map(|e| &e.path) == self.target.as_ref();
        if self.unsaved() && !same && self.target.is_some() {
            self.leaving = Some(Leave::Switch);
            return;
        }
        self.pending = false;
        // Keep unsaved changes even when nothing is selected.
        if !same && !self.unsaved() {
            let hidden = self.editor.is_none();
            self.editor = self.target.clone().and_then(Editor::open);
            if hidden && self.editor.is_some() {
                self.appeared = ctx.input(|i| i.time);
            }
            ctx.request_repaint();
        }
    }

    fn save_editor(&mut self, overwrite: bool) -> bool {
        let Some(editor) = &mut self.editor else { return true };
        let result = editor.save(overwrite);
        self.conflict = result == Ok(false);
        let saved = result == Ok(true);
        self.report(result.map(|_| ()));
        if saved {
            self.sync();
        }
        saved
    }

    fn leave(&mut self, ctx: &egui::Context, leave: Leave, answer: Answer) {
        self.leaving = None;
        // Set again below if the window does close.
        let restart = RESTART.lock().unwrap().take();
        let go = match answer {
            Answer::Save => self.save_editor(false),
            Answer::Discard => true,
            Answer::Cancel => false,
        };
        if go {
            self.editor = None;
            if leave == Leave::Quit {
                *RESTART.lock().unwrap() = restart;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        } else if leave == Leave::Switch
            && let Some(editor) = &self.editor
        {
            self.tab.selected = HashSet::from([editor.path.clone()]);
            self.tab.cursor = Some(editor.path.clone());
            self.tab.anchor = self.tab.cursor.clone();
        }
    }

    fn editor_dialogs(&mut self, ctx: &egui::Context) {
        let Some(editor) = &self.editor else { return };
        let name = editor.path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        if self.conflict {
            let (mut overwrite, mut reload, mut cancel) = (false, false, false);
            let modal = egui::Modal::new(egui::Id::unique("conflict")).show(ctx, |ui| {
                ui.set_width(380.0);
                ui.heading(t("The file has changed"));
                ui.label(tf("Another program changed or deleted {}.", &[&name]));
                ui.horizontal(|ui| {
                    overwrite = ui.button(t("Overwrite with my version")).clicked();
                    reload = ui.button(t("Discard my changes and reload")).clicked();
                    cancel = ui.button(t("Cancel")).clicked();
                });
            });
            if overwrite {
                self.save_editor(true);
            } else if reload {
                self.editor = Editor::open(editor.path.clone());
                self.conflict = false;
            } else if cancel || modal.should_close() {
                self.conflict = false;
            }
        } else if let Some(leave) = self.leaving {
            let mut answer = None;
            let modal = egui::Modal::new(egui::Id::unique("unsaved")).show(ctx, |ui| {
                ui.set_width(360.0);
                ui.heading(t("Save changes?"));
                ui.label(tf("{} has unsaved changes.", &[&name]));
                ui.horizontal(|ui| {
                    for (label, value) in
                        [(t("Save"), Answer::Save), (t("Don't save"), Answer::Discard), (t("Cancel"), Answer::Cancel)]
                    {
                        if ui.button(label).clicked() {
                            answer = Some(value);
                        }
                    }
                });
            });
            if answer.is_none() && modal.should_close() {
                answer = Some(Answer::Cancel);
            }
            if let Some(answer) = answer {
                self.leave(ctx, leave, answer);
            }
        }
    }
}

impl eframe::App for Explorer {
    // Save only window size, position and maximized state, not UI state such as scroll positions.
    fn persist_egui_memory(&self) -> bool {
        false
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        storage.set_string("view", self.view.to_string());
        self.update.save(storage);
        if !self.choosing {
            storage.set_string("language", LANGUAGES[lang::current()].0.into());
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let dropped = {
            let mut drops = self.drops.lock().unwrap();
            self.hover = drops.hover.clone();
            std::mem::take(&mut drops.dropped)
        };
        if let Some(extract) = &mut self.extract {
            extract.update();
        }
        for drop in dropped {
            self.transfer(&ctx, drop.paths, drop.to, drop.moving);
        }
        while let Ok(result) = self.done_rx.try_recv() {
            self.running -= 1;
            self.sync();
            self.report(result);
        }
        if ctx.input(|i| i.events.contains(&egui::Event::WindowFocused(true))) {
            self.sync();
        }
        self.receive_results(&ctx);
        if let Err(e) = self.update.finish() {
            self.status = e;
        }
        // Closing would stop a copy or move halfway.
        if let Step::Restart(setup) = &self.update.step
            && self.running == 0
        {
            let dirs = [&self.tab].into_iter().chain(&self.others).map(|tab| tab.dir.clone());
            *RESTART.lock().unwrap() = Some((setup.clone(), dirs.collect()));
            self.update.step = Step::Ready(setup.clone());
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }

        if self.unsaved() && ctx.input(|i| i.viewport().close_requested()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.leaving = Some(Leave::Quit);
        }
        let asking = self.leaving.is_some() || self.conflict || self.choosing;
        if !asking && ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::S)) && self.unsaved() {
            self.save_editor(false);
        }

        // The pane appears on the first click of a double-click and moves the list, so the second click may
        // land on the pane or on another item. It still means the file that was clicked first.
        let second_click = ctx.input(|i| {
            i.time - self.appeared < 0.5 && i.pointer.button_double_clicked(egui::PointerButton::Primary)
        });
        let first_click =
            second_click.then(|| (self.tab.selected.clone(), self.tab.anchor.clone(), self.tab.cursor.clone()));
        let mut acts = Vec::new();
        let mut zones = Vec::new();
        if !asking && self.renaming.is_none() {
            let count = self.others.len() + 1;
            let shift = Modifiers::COMMAND | Modifiers::SHIFT;
            ctx.input_mut(|i| {
                if i.consume_key(shift, Key::Tab) {
                    acts.push(Act::Tab((self.at + count - 1) % count));
                } else if i.consume_key(Modifiers::COMMAND, Key::Tab) {
                    acts.push(Act::Tab((self.at + 1) % count));
                } else if i.consume_key(Modifiers::COMMAND, Key::T) {
                    acts.push(Act::NewTab(self.home()));
                } else if i.consume_key(Modifiers::COMMAND, Key::W) {
                    acts.push(Act::CloseTab(self.at));
                }
            });
        }
        let rows = self.rows();
        self.keyboard(&ctx, &rows, &mut acts);
        egui::Panel::top("tabs").show(ui, |ui| self.tab_bar(ui, &mut acts, &mut zones));
        egui::Panel::top("toolbar").show(ui, |ui| self.toolbar(ui, &mut acts));
        // The toolbar may have changed the filter or folder, so compute the rows again.
        let rows = self.rows();
        egui::Panel::bottom("status").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(tf("{} items", &[&rows.len()]));
                let chosen: Vec<_> = rows
                    .iter()
                    .map(|&i| &self.tab.entries[i])
                    .filter(|e| self.tab.selected.contains(&e.path))
                    .collect();
                if !chosen.is_empty() {
                    let size = chosen.iter().filter(|e| !e.is_dir).map(|e| e.size).sum();
                    ui.label(tf("{} selected ({})", &[&chosen.len(), &human_size(size)]));
                }
                if let Some(search) = &self.tab.search {
                    if search.rx.is_some() {
                        ui.spinner();
                    }
                    let seconds = search.elapsed.as_secs_f32();
                    ui.label(tf("Search for “{}” on this PC: {} s", &[&search.query, &format!("{seconds:.1}")]));
                    let denied = search.denied.load(Ordering::Relaxed);
                    if denied > 0 {
                        ui.label(tf("({} folders without access skipped)", &[&denied]));
                    }
                }
                if self.running > 0 {
                    ui.spinner();
                    ui.label(t("Working on files…"));
                }
                ui.colored_label(ui.visuals().error_fg_color, &self.status);
            });
        });
        egui::Panel::left("places")
            .default_size(150.0)
            .show(ui, |ui| self.sidebar(ui, &mut acts, &mut zones));
        if let Some(editor) = &mut self.editor {
            let width = ui.available_width();
            let click = egui::Panel::right("editor")
                .default_size(width * 0.4)
                .size_range(200.0..=(width - 250.0).max(200.0))
                .show(ui, |ui| editor.ui(ui))
                .inner;
            // Links in a document must not start programs or open files on this PC.
            let web = |url: &str| ["https://", "http://", "mailto:"].iter().any(|s| url.starts_with(s));
            for command in ctx.output_mut(|o| std::mem::take(&mut o.commands)) {
                match command {
                    egui::OutputCommand::OpenUrl(link) => {
                        if web(&link.url) && !second_click {
                            self.report(open_file(Path::new(&link.url)));
                        }
                    }
                    other => ctx.output_mut(|o| o.commands.push(other)),
                }
            }
            match click.filter(|_| !second_click) {
                Some(Click::Save) => _ = self.save_editor(false),
                Some(Click::Close) if self.unsaved() => self.leaving = Some(Leave::CloseEditor),
                Some(Click::Close) => self.editor = None,
                None => {}
            }
        }
        // Saving reloads the listing, so compute the rows again.
        let rows = self.rows();
        egui::CentralPanel::default().show(ui, |ui| self.table(ui, &rows, &mut acts, &mut zones));
        {
            // Do not accept files while a dialog is waiting for an answer.
            let ready = self.renaming.is_none() && !asking;
            let scale = ctx.pixels_per_point();
            let mut drops = self.drops.lock().unwrap();
            drops.zones = zones.into_iter().filter(|_| ready).map(|(r, p)| (r * scale, p)).collect();
            // Search results have no single folder to drop into.
            drops.current = (ready && self.tab.search.is_none()).then(|| self.tab.dir.clone());
        }
        if let Some(before) = first_click {
            (self.tab.selected, self.tab.anchor, self.tab.cursor) = before;
            acts = vec![Act::Open];
            // Keep keys such as Delete away from the text that was under the second click.
            if let Some(id) = ctx.memory(|m| m.focused()) {
                ctx.memory_mut(|m| m.surrender_focus(id));
            }
        }
        self.language_dialog(&ctx);
        self.rename_dialog(&ctx);
        for act in acts {
            self.run(&ctx, act);
        }
        self.update_editor(&ctx);
        self.editor_dialogs(&ctx);
    }
}

fn main() -> eframe::Result {
    let result = eframe::run_native(
        "rust-explorer",
        window("File Explorer", [1000.0, 640.0], include_bytes!("../../../assets/explorer.png")),
        Box::new(|cc| {
            setup(&cc.egui_ctx);
            let saved = cc.storage.and_then(|s| s.get_string("language"));
            let first = saved.is_none();
            // The installer leaves the language chosen there next to the exe.
            let saved = saved.or_else(|| {
                fs::read_to_string(std::env::current_exe().ok()?.with_file_name("language")).ok()
            });
            let saved = saved.and_then(|code| LANGUAGES.iter().position(|l| l.0 == code.trim()));
            lang::set(saved.unwrap_or_else(lang::system));
            cc.egui_ctx.send_viewport_cmd(egui::ViewportCommand::Title(t("File Explorer").into()));
            let mut app = Explorer::new();
            app.choosing = saved.is_none();
            app.update = Update::load(cc.storage);
            // SAFETY: nothing else has started a thread that reads the environment. Programs opened from here
            // must not inherit the tabs.
            unsafe { std::env::remove_var(TABS) };
            // Not on the very first start, so that checking can be turned off before it ever connects.
            if !first {
                app.update.start(&cc.egui_ctx);
            }
            let view = cc.storage.and_then(|s| s.get_string("view")?.parse().ok());
            app.view = view.filter(|v| *v < VIEWS.len()).unwrap_or(DETAILS);
            if let Ok(RawWindowHandle::Win32(handle)) = cc.window_handle().map(|h| h.as_raw()) {
                app.hwnd = HWND(handle.hwnd.get() as _);
                shell::accept_drops(app.hwnd, &cc.egui_ctx, &app.drops)?;
            }
            Ok(Box::new(app))
        }),
    );
    // Only now are the settings saved for the new version to read.
    if let Some((setup, dirs)) = RESTART.lock().unwrap().take() {
        // Folder names may contain ";" but not quotes, so this cannot fail. Never empty: the installer checks it.
        let tabs = std::env::join_paths(dirs).unwrap_or_default();
        let lang = format!("/LANG={}", LANGUAGES[lang::current()].0);
        _ = std::process::Command::new(setup).args(["/SILENT", &lang]).env(TABS, tabs).spawn();
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rust-explorer-{name}-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn rename_never_overwrites_or_escapes() {
        let dir = temp("rename");
        let (a, b) = (dir.join("a.txt"), dir.join("b.txt"));
        fs::write(&a, "a").unwrap();
        fs::write(&b, "b").unwrap();
        assert!(rename(&a, "b.txt").is_err());
        assert_eq!(fs::read_to_string(&b).unwrap(), "b");
        for bad in ["", " ", "..", "..\\x", "x/y", "x:y", "x?"] {
            assert!(rename(&a, bad).is_err(), "{bad:?}");
        }
        rename(&a, "가.txt").unwrap();
        assert!(dir.join("가.txt").exists() && !a.exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn list_sorts_folders_first_and_new_folder_is_unique() {
        let dir = temp("list");
        fs::write(dir.join("big"), [0; 9]).unwrap();
        fs::write(dir.join("Small"), [0; 1]).unwrap();
        new_folder(&dir).unwrap();
        new_folder(&dir).unwrap();
        let mut list = list_dir(&dir, false).unwrap();
        let mut names = |sort| {
            sort_entries(&mut list, sort, false);
            list.iter().map(|e| e.name.clone()).collect::<Vec<_>>()
        };
        assert_eq!(names((SortKey::Name, false)), ["New folder", "New folder (2)", "big", "Small"]);
        assert_eq!(names((SortKey::Size, false))[2..], ["Small", "big"]);
        assert_eq!(names((SortKey::Name, true)), ["New folder (2)", "New folder", "Small", "big"]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn shell_copies_and_moves_but_rejects_relative_paths() {
        let dir = temp("shell");
        let (src, dst) = (dir.join("원본 1.txt"), dir.join("dst"));
        fs::write(&src, "x").unwrap();
        fs::create_dir(&dst).unwrap();
        shell_op(0, FO_COPY, &[src.clone()], Some(&dst), 0).unwrap();
        assert!(src.exists() && dst.join("원본 1.txt").exists());
        // Copying into the same folder keeps the original and creates a duplicate.
        shell_op(0, FO_COPY, &[src.clone()], Some(&dir), FOF_RENAMEONCOLLISION as u32).unwrap();
        assert_eq!(list_dir(&dir, false).unwrap().len(), 3);
        fs::remove_file(dst.join("원본 1.txt")).unwrap();
        shell_op(0, FO_MOVE, &[src.clone()], Some(&dst), 0).unwrap();
        assert!(!src.exists() && dst.join("원본 1.txt").exists());
        assert!(shell_op(0, FO_DELETE, &["a.txt".into()], None, FOF_ALLOWUNDO as u32).is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn typed_paths_accept_drives_and_quotes() {
        let dir = Path::new("C:\\Windows");
        for (text, path) in [
            ("C:\"", "C:\\"),
            ("C:", "C:\\"),
            ("\"C:\\새 폴더\"", "C:\\새 폴더"),
            ("System32", "C:\\Windows\\System32"),
        ] {
            assert_eq!(typed_path(dir, text).unwrap(), Path::new(path));
        }
    }

    #[test]
    fn first_start_asks_for_the_language() {
        let ctx = egui::Context::default();
        let mut app = Explorer::new();
        app.choosing = true;
        let mut texts = Vec::new();
        for _ in 0..5 {
            let out = ctx.run_ui(Default::default(), |ui| {
                eframe::App::ui(&mut app, ui, &mut eframe::Frame::_new_kittest())
            });
            texts = out.shapes.iter().filter_map(|s| match &s.shape {
                egui::Shape::Text(t) => Some(t.galley.text().to_owned()),
                _ => None,
            }).collect();
        }
        for (_, name) in LANGUAGES {
            assert!(texts.iter().any(|t| t == name), "{name}");
        }
        // Keys must not reach the files behind the dialog.
        app.tab.selected = app.tab.entries.iter().map(|e| e.path.clone()).collect();
        let mut acts = Vec::new();
        let (key, modifiers) = (Key::Delete, Modifiers::NONE);
        let events = vec![egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }];
        _ = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| {
            app.keyboard(&ui.ctx().clone(), &[], &mut acts)
        });
        assert!(acts.is_empty());
    }

    #[test]
    fn filtered_out_files_are_not_acted_on() {
        let dir = temp("filter");
        fs::write(dir.join("keep.txt"), "").unwrap();
        fs::write(dir.join("drop.txt"), "").unwrap();
        let mut app = Explorer::new();
        app.go(dir.clone());
        app.tab.selected = app.tab.entries.iter().map(|e| e.path.clone()).collect();
        app.tab.filter = "DROP".into();
        assert_eq!(app.selection(), [dir.join("drop.txt")]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn editor_opens_text_and_never_loses_unsaved_changes() {
        let dir = temp("editor");
        for (name, text) in [("a.rs", "fn main() {}\n"), ("b.txt", "b"), ("c.bin", "\0")] {
            fs::write(dir.join(name), text).unwrap();
        }
        let ctx = egui::Context::default();
        let mut app = Explorer::new();
        app.go(dir.clone());
        let mut time = 0.0;
        let mut select = |app: &mut Explorer, name: Option<&str>| {
            app.tab.selected = name.iter().map(|n| dir.join(n)).collect();
            for _ in 0..5 {
                time += 0.1;
                let input = egui::RawInput { time: Some(time), ..Default::default() };
                let mut host = eframe::Frame::_new_kittest();
                _ = ctx.run_ui(input, |ui| eframe::App::ui(app, ui, &mut host));
            }
            app.editor.as_ref().map(|e| e.path.file_name().unwrap().to_string_lossy().into_owned())
        };
        let (a, b) = (Some("a.rs".to_owned()), Some("b.txt".to_owned()));
        assert_eq!(select(&mut app, Some("a.rs")), a);
        assert_eq!(select(&mut app, Some("c.bin")), None);
        assert_eq!(select(&mut app, Some("b.txt")), b);
        assert_eq!(select(&mut app, None), None);

        // After an edit the file stays open when deselected, and selecting another file asks first.
        select(&mut app, Some("a.rs"));
        app.editor.as_mut().unwrap().text = "new\n".into();
        assert_eq!(select(&mut app, None), a);
        assert!(app.leaving.is_none());
        assert_eq!(select(&mut app, Some("b.txt")), a);
        assert!(app.leaving == Some(Leave::Switch));
        app.leave(&ctx, Leave::Switch, Answer::Cancel);
        assert_eq!(app.selection(), [dir.join("a.rs")]);
        select(&mut app, Some("b.txt"));
        app.leave(&ctx, Leave::Switch, Answer::Save);
        assert_eq!(fs::read_to_string(dir.join("a.rs")).unwrap(), "new\n");
        assert_eq!(select(&mut app, Some("b.txt")), b);

        // If the file changed while saving, do not overwrite it and keep the edited text.
        app.editor.as_mut().unwrap().text = "mine".into();
        fs::write(dir.join("b.txt"), "other").unwrap();
        app.leave(&ctx, Leave::Quit, Answer::Save);
        assert!(app.conflict && app.unsaved());
        assert_eq!(fs::read_to_string(dir.join("b.txt")).unwrap(), "other");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn typing_ctrl_s_and_dialog_buttons_write_the_file() {
        let dir = temp("typing");
        let file = dir.join("a.txt");
        fs::write(&file, "start").unwrap();
        fs::write(dir.join("b.txt"), "b").unwrap();
        let ctx = egui::Context::default();
        let mut app = Explorer::new();
        app.go(dir.clone());
        let mut time = 0.0;
        let mut frame = |app: &mut Explorer, modifiers, mut events: Vec<egui::Event>| {
            time += 0.1;
            events.insert(0, egui::Event::ModifiersChanged(modifiers));
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1000.0, 640.0));
            let input = egui::RawInput { time: Some(time), events, screen_rect: Some(screen), ..Default::default() };
            let mut host = eframe::Frame::_new_kittest();
            let out = ctx.run_ui(input, |ui| eframe::App::ui(app, ui, &mut host));
            let texts = out.shapes.into_iter().filter_map(|shape| match shape.shape {
                egui::Shape::Text(t) => Some((t.galley.text().to_owned(), t.pos + t.galley.size() / 2.0)),
                _ => None,
            });
            texts.collect::<Vec<_>>()
        };
        // The pane opens at once, and a second click that lands on it still opens the file.
        frame(&mut app, Modifiers::NONE, vec![]);
        let pressed = |pos, pressed| {
            let (button, modifiers) = (egui::PointerButton::Primary, Modifiers::NONE);
            vec![egui::Event::PointerMoved(pos), egui::Event::PointerButton { pos, button, pressed, modifiers }]
        };
        let texts = frame(&mut app, Modifiers::NONE, vec![]);
        let pos = egui::pos2(900.0, texts.iter().find(|t| t.0.ends_with("b.txt")).unwrap().1.y);
        for down in [true, false] {
            frame(&mut app, Modifiers::NONE, pressed(pos, down));
        }
        assert!(app.editor.as_ref().is_some_and(|e| e.path.ends_with("b.txt")));
        // A missing file reports an error instead of starting a program.
        fs::remove_file(dir.join("b.txt")).unwrap();
        for down in [true, false] {
            frame(&mut app, Modifiers::NONE, pressed(pos, down));
        }
        assert!(app.status.contains("error 2"), "{}", app.status);
        assert!(app.tab.selected.contains(&dir.join("b.txt")) && ctx.memory(|m| m.focused()).is_none());
        fs::write(dir.join("b.txt"), "b").unwrap();
        app.sync();
        app.tab.selected.clear();
        // Dialogs are drawn on top, so click the last of several identical labels.
        let mut click = |app: &mut Explorer, label: &str| {
            for _ in 0..8 {
                frame(app, Modifiers::NONE, vec![]);
            }
            let texts = frame(app, Modifiers::NONE, vec![]);
            let pos = texts.iter().rfind(|t| t.0 == label || t.0.ends_with(&format!(" {label}"))).expect(label).1;
            frame(app, Modifiers::NONE, vec![egui::Event::PointerMoved(pos)]);
            for pressed in [true, false] {
                let (button, modifiers) = (egui::PointerButton::Primary, Modifiers::NONE);
                frame(app, modifiers, vec![egui::Event::PointerButton { pos, button, pressed, modifiers }]);
            }
            for _ in 0..8 {
                frame(app, Modifiers::NONE, vec![]);
            }
            frame(app, Modifiers::NONE, vec![])
        };
        app.choosing = true;
        click(&mut app, "English");
        assert!(!app.choosing && app.tab.selected.is_empty());
        let read = || fs::read_to_string(&file).unwrap();
        click(&mut app, "b.txt");
        let texts = click(&mut app, "a.txt");
        // The last column stays visible with the editor open. The last a.txt is the editor's title.
        let x = |label: &str| texts.iter().rfind(|t| t.0 == label).expect(label).1.x;
        assert!(x("Size") < x("a.txt"), "{} {}", x("Size"), x("a.txt"));
        click(&mut app, "start");
        let key = |key, modifiers| egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers };
        let ctrl = Modifiers::COMMAND | Modifiers::CTRL;
        let send = |app: &mut Explorer, modifiers, event| {
            let input = egui::RawInput {
                events: vec![egui::Event::ModifiersChanged(modifiers), event],
                ..Default::default()
            };
            _ = ctx.run_ui(input, |ui| eframe::App::ui(app, ui, &mut eframe::Frame::_new_kittest()));
        };
        send(&mut app, Modifiers::NONE, key(Key::End, Modifiers::NONE));
        send(&mut app, Modifiers::NONE, egui::Event::Text("가".into()));
        assert_eq!(app.editor.as_ref().unwrap().text, "start가");
        // The Delete key must not delete the file while editing.
        send(&mut app, Modifiers::NONE, key(Key::Delete, Modifiers::NONE));
        assert!(app.running == 0 && file.exists());
        assert_eq!(read(), "start");
        send(&mut app, ctrl, key(Key::S, ctrl));
        assert_eq!(read(), "start가");

        send(&mut app, Modifiers::NONE, egui::Event::Text("나".into()));
        click(&mut app, "b.txt");
        assert!(app.leaving == Some(Leave::Switch));
        click(&mut app, "Save");
        assert_eq!(read(), "start가나");
        assert_eq!(app.editor.as_ref().unwrap().path, dir.join("b.txt"));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn tabs_keep_their_own_state_and_order() {
        let dir = temp("tabs");
        for name in ["a", "b", "c"] {
            fs::create_dir(dir.join(name)).unwrap();
            fs::write(dir.join(name).join("x.txt"), "").unwrap();
        }
        let titles = |app: &Explorer| app.tabs().map(Tab::title).collect::<Vec<_>>().join(" ");
        let mut app = Explorer::new();
        app.go(dir.join("a"));
        app.tab.selected = HashSet::from([dir.join("a").join("x.txt")]);
        app.tab.filter = "x".into();
        app.new_tab(dir.join("b"));
        app.new_tab(dir.join("c"));
        assert_eq!((titles(&app).as_str(), app.at), ("a b c", 2));
        assert!(app.selection().is_empty());
        for to in [0, 2, 1, 0] {
            app.switch_tab(to);
            assert_eq!((titles(&app).as_str(), app.at), ("a b c", to));
            assert_eq!(app.tab.dir, dir.join(["a", "b", "c"][to]));
        }
        assert_eq!((app.selection().len(), app.tab.filter.as_str()), (1, "x"));
        app.close_tab(0);
        assert_eq!((titles(&app).as_str(), app.at, &app.tab.dir), ("b c", 0, &dir.join("b")));
        app.switch_tab(1);
        app.close_tab(0);
        assert_eq!((titles(&app).as_str(), app.at, &app.tab.dir), ("c", 0, &dir.join("c")));
        app.close_tab(0);
        assert_eq!(titles(&app), "c");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn wheel_views_thumbnails_and_drops() {
        let dir = temp("grid");
        fs::create_dir(dir.join("0")).unwrap();
        for i in 1..90 {
            fs::write(dir.join(format!("{i:02}.png")), include_bytes!("../../../assets/explorer.png")).unwrap();
        }
        let ctx = egui::Context::default();
        let mut app = Explorer::new();
        app.go(dir.clone());
        let frame = |app: &mut Explorer, events| {
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1000.0, 640.0));
            let input = egui::RawInput { events, screen_rect: Some(screen), ..Default::default() };
            _ = ctx.run_ui(input, |ui| eframe::App::ui(app, ui, &mut eframe::Frame::_new_kittest()));
        };
        let wheel = |app: &mut Explorer, y: f32, modifiers| {
            let (unit, delta) = (egui::MouseWheelUnit::Line, egui::vec2(0.0, y));
            let (phase, source) = (egui::TouchPhase::Move, egui::MouseWheelSource::Wheel);
            frame(app, vec![egui::Event::MouseWheel { unit, delta, modifiers, phase, source }]);
            for _ in 0..10 {
                frame(app, vec![]);
            }
        };
        let ctrl = Modifiers::COMMAND | Modifiers::CTRL;
        frame(&mut app, vec![egui::Event::PointerMoved(egui::pos2(600.0, 400.0))]);
        frame(&mut app, vec![]);
        wheel(&mut app, -1.0, Modifiers::NONE);
        assert_eq!(app.view, DETAILS);
        // The same place stays on screen when the view changes.
        app.scroll_top = Some(40);
        for _ in 0..30 {
            frame(&mut app, vec![]);
        }
        assert_eq!(app.first, 40);
        wheel(&mut app, 3.0, ctrl);
        assert_eq!(app.view, 5);
        for _ in 0..30 {
            frame(&mut app, vec![]);
        }
        assert!(app.first <= 40 && app.first + app.step.0 > 40, "{}", app.first);
        for (y, view) in [(0.5, 5), (0.5, 6), (-2.0, 4), (-1.0, 3), (-1.0, DETAILS), (-9.0, 0), (99.0, 12)] {
            wheel(&mut app, y, ctrl);
            assert_eq!(app.view, view);
        }

        let press = |app: &mut Explorer, key| {
            let modifiers = Modifiers::NONE;
            frame(app, vec![egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }]);
            app.tab.entries.iter().position(|e| Some(&e.path) == app.tab.cursor.as_ref()).unwrap()
        };
        app.set_view(8);
        frame(&mut app, vec![]);
        let columns = app.step.0;
        assert!(columns > 2);
        assert_eq!(press(&mut app, Key::ArrowDown), 0);
        assert_eq!(press(&mut app, Key::ArrowRight), 1);
        assert_eq!(press(&mut app, Key::ArrowDown), columns + 1);
        assert_eq!(press(&mut app, Key::ArrowUp), 1);
        assert_eq!(press(&mut app, Key::ArrowUp), 1);
        app.set_view(3); // The list view fills downwards first.
        frame(&mut app, vec![]);
        assert_eq!(press(&mut app, Key::ArrowDown), 2);
        assert_eq!(press(&mut app, Key::ArrowRight), 2 + app.step.1);
        assert_eq!(press(&mut app, Key::ArrowLeft), 2);
        app.set_view(8);
        let first = &app.tab.entries[1];
        let key = (first.path.clone(), first.modified, 96);
        let start = Instant::now();
        while app.thumbs.as_ref().unwrap().get(&key).is_none() {
            assert!(start.elapsed() < Duration::from_secs(20), "thumbnail never appeared");
            std::thread::sleep(Duration::from_millis(20));
            frame(&mut app, vec![]);
        }

        // Drop targets are registered, and dropped files go to that folder.
        assert!(app.drops.lock().unwrap().zones.iter().any(|z| z.1 == dir.join("0")));
        let drop = shell::Dropped { paths: vec![dir.join("01.png")], to: dir.join("0"), moving: true };
        app.drops.lock().unwrap().dropped.push(drop);
        frame(&mut app, vec![]);
        while app.running > 0 {
            std::thread::sleep(Duration::from_millis(20));
            frame(&mut app, vec![]);
        }
        assert!(app.status.is_empty(), "{}", app.status);
        assert!(dir.join("0").join("01.png").exists() && !dir.join("01.png").exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn dates_fall_into_the_right_group() {
        // Wednesday (day 0 is a Monday), in the third month of a year.
        let (today, month) = (702, 24 + 2);
        let group = |day, month| date_group((day, month), (today, 26), 0);
        assert_eq!([703, 702, 701, 700, 699, 693, 692].map(|d| group(d, month)), [1, 1, 2, 3, 4, 4, 5]);
        assert_eq!([25, 24, 23].map(|m| group(600, m)), [6, 7, 8]);
        // With weeks starting on Sunday.
        assert_eq!([699, 698, 692, 691].map(|d| date_group((d, month), (today, 26), 6)), [3, 4, 4, 5]);
        // In January, last month is in the previous year.
        assert_eq!([11, 10].map(|m| date_group((600, m), (today, 12), 0)), [6, 8]);
        assert!((0..7).contains(&first_weekday()));
        let monday = local_date(133_801_632_000_000_000); // 2025-01-01 12:00 UTC, a Wednesday
        assert!((1..=3).contains(&(monday.0 % 7)) && monday.1 == 2025 * 12, "{monday:?}");
    }

    #[test]
    fn only_downloads_is_grouped_by_date() {
        let dir = temp("groups");
        let file = |name: &str, days: u64| {
            let path = dir.join(name);
            fs::write(&path, "\0").unwrap();
            let time = SystemTime::now() - Duration::from_secs(days * 86400);
            fs::File::options().write(true).open(path).unwrap().set_modified(time).unwrap();
        };
        for (name, days) in [("z", 0), ("b", 0), ("c", 0), ("old1", 900), ("old2", 901), ("old3", 902)] {
            file(name, days);
        }
        fs::create_dir(dir.join("new")).unwrap();
        fs::create_dir(dir.join("other")).unwrap();
        let ctx = egui::Context::default();
        let mut app = Explorer::new();
        app.places = vec![("📥 Downloads", dir.to_str().unwrap().to_uppercase().into())];
        app.go(dir.clone());
        let names = |app: &Explorer| app.tab.entries.iter().map(|e| e.name.clone()).collect::<Vec<_>>();
        assert_eq!(names(&app)[5..], ["old1", "old2", "old3"]);
        app.downloads_sort = (SortKey::Name, false);
        app.sort_tab();
        assert_eq!(names(&app), ["new", "other", "b", "c", "z", "old1", "old2", "old3"]);
        let rows = app.rows();
        let starts = |app: &Explorer| (0..rows.len()).filter(|&r| app.starts_group(&rows, r)).collect::<Vec<_>>();
        assert_eq!(starts(&app), [0, 5]);
        assert_eq!(app.heading(&rows, 5), "A long time ago (3)");
        assert_eq!(app.lines(&rows, 3), [0..3, 3..5, 5..8]);

        let frame = |app: &mut Explorer, events| {
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1000.0, 640.0));
            let input = egui::RawInput { events, screen_rect: Some(screen), ..Default::default() };
            _ = ctx.run_ui(input, |ui| eframe::App::ui(app, ui, &mut eframe::Frame::_new_kittest()));
        };
        for view in 0..VIEWS.len() {
            app.set_view(view);
            app.tab.cursor = Some(dir.join("c"));
            app.scroll = true;
            frame(&mut app, vec![]);
            frame(&mut app, vec![]);
            assert_eq!(app.first, 0);
        }
        // The arrow keys keep the column when they cross a heading.
        app.set_view(8);
        frame(&mut app, vec![]);
        for (key, name) in [(Key::ArrowUp, "c"), (Key::ArrowDown, "old3"), (Key::ArrowUp, "b"), (Key::ArrowRight, "c")] {
            let modifiers = Modifiers::NONE;
            frame(&mut app, vec![egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }]);
            assert_eq!(app.tab.cursor, Some(dir.join(name)), "{key:?}");
        }

        app.go(dir.join("other"));
        assert!(!app.grouped() && *app.sort_mut() == (SortKey::Name, false));
        file("other\\x", 900);
        app.sync();
        assert_eq!(app.tab.entries[0].group, 0);
        fs::remove_dir_all(dir).unwrap();
    }

    fn find_all(roots: Vec<PathBuf>, needle: &str) -> (Vec<PathBuf>, usize) {
        let (tx, rx) = mpsc::sync_channel::<Entry>(4096);
        let denied = AtomicUsize::new(0);
        let found = std::thread::scope(|scope| {
            let reader = scope.spawn(move || rx.iter().map(|e| e.path).collect::<Vec<_>>());
            walk(roots, needle, &tx, &AtomicBool::new(false), &denied);
            drop(tx);
            reader.join().unwrap()
        });
        (found, denied.into_inner())
    }

    #[test]
    fn search_finds_nested_names_once_and_ignores_junction_loops() {
        let dir = temp("search");
        let deep = dir.join("a").join("b");
        fs::create_dir_all(&deep).unwrap();
        fs::write(deep.join("보고서 Final.TXT"), "").unwrap();
        fs::write(dir.join("other.txt"), "").unwrap();
        let status = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([deep.join("loop"), dir.clone()])
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(status.success());
        let (found, denied) = find_all(vec![dir.clone()], "보고서 final");
        assert_eq!(found, [deep.join("보고서 Final.TXT")]);
        assert_eq!(denied, 0);
        assert_eq!(find_all(vec![dir.clone()], "없는 이름").0.len(), 0);

        // Search through the app: shows results, removes deleted items, and Back returns to the folder.
        let ctx = egui::Context::default();
        let mut app = Explorer::new();
        app.go(dir.clone());
        app.tab.filter = "final".into();
        app.start_search(&ctx, vec![dir.clone()]);
        while app.tab.search.as_ref().unwrap().rx.is_some() {
            app.receive_results(&ctx);
        }
        assert_eq!(app.tab.entries.len(), 1);
        fs::remove_file(deep.join("보고서 Final.TXT")).unwrap();
        app.sync();
        assert!(app.tab.entries.is_empty());
        app.run(&ctx, Act::Back);
        assert!(app.tab.search.is_none() && app.tab.filter.is_empty() && app.tab.dir == dir);
        assert_eq!(app.tab.entries.len(), 2);
        fs::remove_dir(deep.join("loop")).unwrap();
        fs::remove_dir_all(dir).unwrap();
    }

    /// cargo test --release --bin explorer -- --ignored --nocapture
    #[test]
    #[ignore = "benchmark that reads the whole PC"]
    fn bench_search() {
        let query = std::env::var("QUERY").unwrap_or("notepad.exe".into());
        for _ in 0..3 {
            let start = Instant::now();
            let (found, denied) = find_all(local_drives(), &query);
            println!("{:.2}s found={} denied={denied}", start.elapsed().as_secs_f32(), found.len());
        }
    }

    #[test]
    fn mouse_and_keyboard() {
        let dir = temp("input");
        fs::create_dir(dir.join("sub")).unwrap();
        for name in ["a.txt", "b.txt", "c.txt"] {
            fs::write(dir.join(name), "").unwrap();
        }
        let ctx = egui::Context::default();
        let mut app = Explorer::new();
        app.go(dir.clone());
        let mut time = 0.0;
        let mut frame = |app: &mut Explorer, modifiers: Modifiers, mut events: Vec<egui::Event>| {
            time += 0.05;
            events.insert(0, egui::Event::ModifiersChanged(modifiers));
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1000.0, 640.0),
                )),
                time: Some(time),
                events,
                ..Default::default()
            };
            let mut host = eframe::Frame::_new_kittest();
            let out = ctx.run_ui(input, |ui| eframe::App::ui(app, ui, &mut host));
            // Text drawn on screen, with positions
            let mut texts = Vec::new();
            for shape in out.shapes {
                if let egui::Shape::Text(t) = shape.shape {
                    texts.push((t.galley.text().to_owned(), t.pos + t.galley.size() / 2.0));
                }
            }
            texts
        };
        for _ in 0..3 {
            frame(&mut app, Modifiers::NONE, vec![]);
        }
        let texts = frame(&mut app, Modifiers::NONE, vec![]);
        let at = |name: &str| texts.iter().find(|t| t.0.ends_with(name)).expect(name).1;
        let mut click = |app: &mut Explorer, name, button, modifiers, times| {
            let pos = at(name);
            frame(app, modifiers, vec![egui::Event::PointerMoved(pos)]);
            for _ in 0..times {
                for pressed in [true, false] {
                    let event = egui::Event::PointerButton { pos, button, pressed, modifiers };
                    frame(app, modifiers, vec![event]);
                }
            }
            for _ in 0..12 {
                frame(app, Modifiers::NONE, vec![]);
            }
        };
        use egui::PointerButton::{Primary, Secondary};
        let names = |app: &Explorer| -> Vec<String> {
            let name = |p: &PathBuf| p.file_name().unwrap().to_string_lossy().into_owned();
            app.selection().iter().map(name).collect()
        };
        click(&mut app, "b.txt", Primary, Modifiers::NONE, 1);
        assert_eq!(names(&app), ["b.txt"]);
        click(&mut app, "c.txt", Primary, Modifiers::SHIFT, 1);
        assert_eq!(names(&app), ["b.txt", "c.txt"]);
        click(&mut app, "b.txt", Primary, Modifiers::COMMAND | Modifiers::CTRL, 1);
        assert_eq!(names(&app), ["c.txt"]);
        click(&mut app, "a.txt", Secondary, Modifiers::NONE, 1);
        assert_eq!(names(&app), ["a.txt"]);
        click(&mut app, "sub", Primary, Modifiers::NONE, 1); // close the menu
        click(&mut app, "sub", Primary, Modifiers::NONE, 2);
        assert_eq!(app.tab.dir, dir.join("sub"));

        let mut press = |app: &mut Explorer, key, modifiers| {
            let event = egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers };
            frame(app, modifiers, vec![event]);
        };
        press(&mut app, Key::ArrowLeft, Modifiers::ALT);
        assert_eq!(app.tab.dir, dir);
        press(&mut app, Key::A, Modifiers::COMMAND | Modifiers::CTRL);
        assert_eq!(names(&app).len(), 4);
        app.tab.cursor = None;
        press(&mut app, Key::ArrowDown, Modifiers::NONE);
        press(&mut app, Key::ArrowDown, Modifiers::NONE);
        assert_eq!(names(&app), ["a.txt"]);
        press(&mut app, Key::ArrowDown, Modifiers::SHIFT);
        assert_eq!(names(&app), ["a.txt", "b.txt"]);
        press(&mut app, Key::ArrowUp, Modifiers::NONE);
        press(&mut app, Key::F2, Modifiers::NONE);
        assert!(app.renaming.is_some());
        fs::remove_dir_all(dir).unwrap();
    }
}