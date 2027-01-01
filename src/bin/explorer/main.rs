#![windows_subsystem = "windows"]

mod editor;

use editor::{Click, Editor};
use eframe::egui::{self, Key, Modifiers};
use egui_extras::{Column, TableBuilder};
use rust_desktop_tools::{human_size, setup, sort_header, wide, window};
use std::{
    collections::HashSet,
    fs, io,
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
    time::{Duration, Instant},
};
use windows_sys::{
    Win32::{
        Foundation::{ERROR_CANCELLED, FILETIME, SYSTEMTIME},
        Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives, MoveFileW},
        System::{
            Com::CoTaskMemFree,
            Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime},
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

// ---------- Windows 호출 ----------

fn known_folder(id: &GUID) -> Option<PathBuf> {
    let mut raw = std::ptr::null_mut();
    // SAFETY: 성공하면 raw는 NUL로 끝나는 문자열이고, 성패와 관계없이 CoTaskMemFree로 해제해야 한다.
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
    // SAFETY: 인자가 없는 조회 함수다.
    let mask = unsafe { GetLogicalDrives() };
    (0..26u8)
        .filter(|i| mask & (1 << i) != 0)
        .map(|i| format!("{}:\\", (b'A' + i) as char).into())
        .collect()
}

fn local_time(filetime: u64) -> String {
    let ft = FILETIME {
        dwLowDateTime: filetime as u32,
        dwHighDateTime: (filetime >> 32) as u32,
    };
    // SAFETY: SYSTEMTIME은 정수만 있는 구조체이고, 포인터는 모두 지역 변수를 가리킨다.
    unsafe {
        let (mut utc, mut t): (SYSTEMTIME, SYSTEMTIME) = std::mem::zeroed();
        if FileTimeToSystemTime(&ft, &mut utc) == 0
            || SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut t) == 0
        {
            return String::new();
        }
        format!(
            "{}-{:02}-{:02} {:02}:{:02}",
            t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute
        )
    }
}

fn open_file(path: &Path) -> Result<(), String> {
    let (file, dir) = (wide(path), path.parent().map(wide));
    // SAFETY: 문자열은 모두 NUL로 끝나고 호출이 끝날 때까지 살아 있다.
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
        Err(format!("열 수 없습니다 (오류 {code})"))
    }
}

/// 윈도우 셸에 복사/이동/삭제를 맡긴다. 진행률, 덮어쓰기 확인, 휴지통은 셸이 처리한다.
fn shell_op(
    owner: isize,
    func: u32,
    from: &[PathBuf],
    to: Option<&Path>,
    flags: u32,
) -> Result<(), String> {
    // 상대 경로를 넘기면 FOF_ALLOWUNDO가 무시되어 휴지통을 거치지 않고 영구 삭제된다.
    if from.is_empty() || from.iter().any(|p| !p.is_absolute()) {
        return Err("잘못된 경로입니다".into());
    }
    let mut list: Vec<u16> = from.iter().flat_map(|p| wide(p)).collect();
    list.push(0);
    let to = to.map(|p| {
        let mut w = wide(p);
        w.push(0);
        w
    });
    // SAFETY: 두 목록은 이중 NUL로 끝나고 호출이 끝날 때까지 살아 있다. 나머지 필드는 0이 유효하다.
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
        0 if aborted => Err("작업이 취소되었습니다".into()),
        0 => Ok(()),
        c if c as u32 == ERROR_CANCELLED => Err("작업이 취소되었습니다".into()),
        c => Err(format!("작업에 실패했습니다 (오류 0x{c:X})")),
    }
}

fn rename(old: &Path, name: &str) -> Result<(), String> {
    let bad = |c: char| c.is_control() || "\\/:*?\"<>|".contains(c);
    if name.trim().is_empty() || name.contains(bad) || name.ends_with(['.', ' ']) {
        return Err("사용할 수 없는 이름입니다".into());
    }
    let (from, to) = (wide(old), wide(&old.with_file_name(name)));
    // fs::rename은 같은 이름의 파일을 덮어쓰므로, 이미 있으면 실패하는 MoveFileW를 쓴다.
    // SAFETY: 두 문자열 모두 NUL로 끝나고 호출이 끝날 때까지 살아 있다.
    if unsafe { MoveFileW(from.as_ptr(), to.as_ptr()) } == 0 {
        return Err(io::Error::last_os_error().to_string());
    }
    Ok(())
}

fn new_folder(dir: &Path) -> io::Result<PathBuf> {
    let mut n = 1;
    loop {
        let path = dir.join(if n == 1 {
            "새 폴더".to_owned()
        } else {
            format!("새 폴더 ({n})")
        });
        match fs::create_dir(&path) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => n += 1,
            result => return result.map(|_| path),
        }
    }
}

// ---------- 목록 ----------

struct Entry {
    path: PathBuf,
    name: String,
    lower: String,
    /// 검색 결과에서는 유형 대신 들어 있는 폴더.
    kind: String,
    is_dir: bool,
    size: u64,
    modified: u64,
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
    // meta.is_dir()은 정션과 폴더 심볼릭 링크를 폴더로 보지 않는다.
    let is_dir = meta.file_attributes() & DIRECTORY != 0;
    let kind = if is_dir {
        "파일 폴더".into()
    } else {
        path.extension().map_or("파일".into(), |e| {
            format!("{} 파일", e.to_string_lossy().to_uppercase())
        })
    };
    Entry {
        lower: name.to_lowercase(),
        size: meta.file_size(),
        modified: meta.last_write_time(),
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

fn sort_entries(entries: &mut [Entry], (key, desc): (SortKey, bool)) {
    entries.sort_by(|a, b| {
        let by_key = match key {
            SortKey::Name => a.lower.cmp(&b.lower),
            SortKey::Modified => a.modified.cmp(&b.modified),
            SortKey::Kind => a.kind.cmp(&b.kind),
            SortKey::Size => a.size.cmp(&b.size),
        };
        b.is_dir
            .cmp(&a.is_dir)
            .then(if desc { by_key.reverse() } else { by_key })
            .then_with(|| a.lower.cmp(&b.lower))
    });
}

// ---------- PC 전체 검색 ----------

// shortcut: 결과가 이보다 많으면 멈춘다. 더 많은 결과가 필요하면 필터와 정렬을 UI 스레드 밖으로 옮길 것.
const MAX_RESULTS: usize = 50_000;

struct Search {
    query: String,
    /// 검색이 끝나면 None.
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

/// 네트워크 드라이브와 CD를 뺀 로컬 드라이브.
fn local_drives() -> Vec<PathBuf> {
    const REMOVABLE: u32 = 2;
    const FIXED: u32 = 3;
    let mut all = drives();
    // SAFETY: 문자열은 NUL로 끝나고 호출이 끝날 때까지 살아 있다.
    all.retain(|d| matches!(unsafe { GetDriveTypeW(wide(d).as_ptr()) }, REMOVABLE | FIXED));
    all
}

/// 이름에 needle(소문자)이 들어간 항목을 모두 보낸다. 열 수 없는 폴더는 denied에 센다.
fn walk(
    roots: Vec<PathBuf>,
    needle: &str,
    tx: &mpsc::SyncSender<Entry>,
    stop: &AtomicBool,
    denied: &AtomicUsize,
) {
    // (읽을 폴더, 아직 끝나지 않은 폴더 수)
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
                            // 정션과 심볼릭 링크를 따라가면 같은 곳을 반복하거나 끝나지 않는다.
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

// ---------- 앱 ----------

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
}

/// 저장하지 않은 내용을 어떻게 할지 물어본 뒤에 할 일.
#[derive(Clone, Copy, PartialEq)]
enum Leave {
    /// 선택한 다른 파일을 연다.
    Switch,
    CloseEditor,
    Quit,
}

enum Answer {
    Save,
    Discard,
    Cancel,
}

struct Explorer {
    editor: Option<Editor>,
    /// 하나만 선택한 파일과, 그 파일을 열 시각(이미 처리했으면 None).
    target: Option<PathBuf>,
    open_at: Option<f64>,
    leaving: Option<Leave>,
    /// 저장하려는 파일을 다른 프로그램이 바꿨다.
    conflict: bool,
    /// 있으면 entries는 현재 폴더가 아니라 검색 결과다.
    search: Option<Search>,
    places: Vec<(&'static str, PathBuf)>,
    dir: PathBuf,
    history: Vec<PathBuf>,
    pos: usize,
    address: String,
    filter: String,
    show_hidden: bool,
    sort: (SortKey, bool),
    entries: Vec<Entry>,
    selected: HashSet<PathBuf>,
    /// Shift 선택의 시작점과 키보드 커서.
    anchor: Option<PathBuf>,
    cursor: Option<PathBuf>,
    scroll: bool,
    /// (경로, 잘라내기 여부)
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

impl Explorer {
    fn new() -> Self {
        let places: Vec<_> = [
            ("🏠 홈", FOLDERID_Profile),
            ("🖥 바탕 화면", FOLDERID_Desktop),
            ("📥 다운로드", FOLDERID_Downloads),
            ("📄 문서", FOLDERID_Documents),
            ("🖼 사진", FOLDERID_Pictures),
            ("🎵 음악", FOLDERID_Music),
            ("🎬 동영상", FOLDERID_Videos),
        ]
        .into_iter()
        .filter_map(|(label, id)| Some((label, known_folder(&id)?)))
        .collect();
        let start = std::env::args_os()
            .nth(1)
            .and_then(|p| std::path::absolute(p).ok())
            .filter(|p| p.is_dir())
            .or_else(|| places.first().map(|p| p.1.clone()))
            .unwrap_or_else(|| "C:\\".into());
        let (done_tx, done_rx) = mpsc::channel();
        let mut app = Self {
            editor: None,
            target: None,
            open_at: None,
            leaving: None,
            conflict: false,
            search: None,
            places,
            dir: start.clone(),
            history: vec![start],
            pos: 0,
            address: String::new(),
            filter: String::new(),
            show_hidden: false,
            sort: (SortKey::Name, false),
            entries: Vec::new(),
            selected: HashSet::new(),
            anchor: None,
            cursor: None,
            scroll: false,
            clip: None,
            renaming: None,
            status: String::new(),
            running: 0,
            done_tx,
            done_rx,
        };
        app.load(app.dir.clone());
        app
    }

    /// 성공했을 때만 현재 폴더를 바꾼다.
    // shortcut: UI 스레드에서 읽으므로 응답 없는 네트워크 폴더에서는 창이 멈춘다. 그런 폴더를 자주 쓰면 스레드로 옮길 것.
    fn load(&mut self, dir: PathBuf) -> bool {
        match list_dir(&dir, self.show_hidden) {
            Ok(mut entries) => {
                sort_entries(&mut entries, self.sort);
                if self.search.take().is_some() || dir != self.dir {
                    self.filter.clear();
                    self.status.clear();
                }
                self.address = dir.display().to_string();
                self.dir = dir;
                self.entries = entries;
                let alive: HashSet<_> = self.entries.iter().map(|e| &e.path).collect();
                self.selected.retain(|p| alive.contains(p));
                true
            }
            Err(e) => {
                self.status = format!("{}: {e}", dir.display());
                false
            }
        }
    }

    /// 디스크의 변경을 반영한다. 검색 결과에서는 사라진 항목만 뺀다.
    fn sync(&mut self) {
        if self.editor.as_mut().is_some_and(|e| !e.refresh()) {
            self.editor = None;
        }
        if self.search.is_some() {
            self.entries.retain(|e| e.path.symlink_metadata().is_ok());
        } else {
            self.load(self.dir.clone());
        }
    }

    fn start_search(&mut self, ctx: &egui::Context, roots: Vec<PathBuf>) {
        let query = self.filter.trim().to_owned();
        if query.is_empty() {
            return;
        }
        self.entries.clear();
        self.selected.clear();
        (self.anchor, self.cursor) = (None, None);
        self.status.clear();
        self.search = Some(Search::start(ctx, roots, query));
    }

    fn receive_results(&mut self, ctx: &egui::Context) {
        let Some(search) = &mut self.search else { return };
        let Some(rx) = &search.rx else { return };
        let before = self.entries.len();
        let finished = loop {
            if self.entries.len() >= MAX_RESULTS {
                search.stop.store(true, Ordering::Relaxed);
                self.status = format!("결과가 많아 {MAX_RESULTS}개에서 멈췄습니다");
                break true;
            }
            match rx.try_recv() {
                Ok(entry) => self.entries.push(entry),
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
        if self.entries.len() != before {
            sort_entries(&mut self.entries, self.sort);
        }
    }

    fn go(&mut self, dir: PathBuf) {
        if self.load(dir.clone()) && self.history[self.pos] != dir {
            self.history.truncate(self.pos + 1);
            self.history.push(dir);
            self.pos += 1;
        }
    }

    fn go_history(&mut self, pos: usize) {
        if let Some(dir) = self.history.get(pos).cloned()
            && self.load(dir)
        {
            self.pos = pos;
        }
    }

    fn submit_address(&mut self) {
        let mut text = self.address.trim().trim_matches('"').to_owned();
        if text.ends_with(':') {
            text.push('\\');
        }
        match std::path::absolute(self.dir.join(text)) {
            Ok(path) if path.is_file() => self.report(open_file(&path)),
            Ok(path) => self.go(path),
            Err(e) => self.status = e.to_string(),
        }
    }

    fn report(&mut self, result: Result<(), String>) {
        self.status = result.err().unwrap_or_default();
    }

    fn rows(&self) -> Vec<usize> {
        let needle = self.filter.trim().to_lowercase();
        (0..self.entries.len())
            .filter(|&i| self.entries[i].lower.contains(&needle))
            .collect()
    }

    /// 화면에 보이는 선택 항목만 돌려준다. 필터에 가려진 파일이 함께 삭제되면 안 된다.
    fn selection(&self) -> Vec<PathBuf> {
        self.rows()
            .into_iter()
            .map(|i| &self.entries[i].path)
            .filter(|p| self.selected.contains(*p))
            .cloned()
            .collect()
    }

    fn select(&mut self, rows: &[usize], row: usize, modifiers: Modifiers) {
        let path = self.entries[rows[row]].path.clone();
        let anchor = self
            .anchor
            .as_ref()
            .and_then(|a| rows.iter().position(|&i| self.entries[i].path == *a));
        if let (true, Some(anchor)) = (modifiers.shift, anchor) {
            self.selected = rows[anchor.min(row)..=anchor.max(row)]
                .iter()
                .map(|&i| self.entries[i].path.clone())
                .collect();
        } else {
            if !modifiers.command {
                self.selected.clear();
            }
            if !self.selected.remove(&path) {
                self.selected.insert(path.clone());
            }
            self.anchor = Some(path.clone());
        }
        self.cursor = Some(path);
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
        // SAFETY: 인자가 없고, UI 스레드에서 호출한다.
        let owner = unsafe { GetActiveWindow() } as isize;
        let (tx, ctx) = (self.done_tx.clone(), ctx.clone());
        self.running += 1;
        self.status.clear();
        std::thread::spawn(move || {
            let _ = tx.send(shell_op(owner, func, &from, to.as_deref(), flags));
            ctx.request_repaint();
        });
    }

    fn run(&mut self, ctx: &egui::Context, act: Act) {
        match act {
            Act::Go(dir) => self.go(dir),
            Act::Search => self.start_search(ctx, local_drives()),
            // 검색 결과의 항목은 여러 폴더에 있어 붙여넣거나 만들 위치가 분명하지 않다.
            Act::Paste | Act::NewFolder if self.search.is_some() => {}
            Act::Back => {
                if self.search.is_some() {
                    self.load(self.dir.clone());
                } else if self.pos > 0 {
                    self.go_history(self.pos - 1)
                }
            }
            Act::Forward => self.go_history(self.pos + 1),
            Act::Up => {
                if let Some(parent) = self.dir.parent() {
                    self.go(parent.to_owned())
                }
            }
            Act::Refresh => self.sync(),
            Act::Open => {
                let paths = self.selection();
                let is_dir = |p: &PathBuf| self.entries.iter().any(|e| e.is_dir && e.path == *p);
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
                let same_dir = paths[0].parent() == Some(&self.dir);
                if cut {
                    self.clip = None;
                    if !same_dir {
                        self.start_op(ctx, FO_MOVE, paths, Some(self.dir.clone()), FOF_ALLOWUNDO as u32);
                    }
                } else {
                    let rename = if same_dir { FOF_RENAMEONCOLLISION as u32 } else { 0 };
                    let flags = FOF_ALLOWUNDO as u32 | rename;
                    self.start_op(ctx, FO_COPY, paths, Some(self.dir.clone()), flags);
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
            Act::NewFolder => match new_folder(&self.dir) {
                Ok(path) => {
                    self.filter.clear();
                    self.load(self.dir.clone());
                    self.selected = HashSet::from([path.clone()]);
                    self.anchor = Some(path.clone());
                    self.cursor = Some(path);
                    self.scroll = true;
                    self.run(ctx, Act::Rename);
                }
                Err(e) => self.status = e.to_string(),
            },
        }
    }

    fn keyboard(&mut self, ctx: &egui::Context, rows: &[usize], acts: &mut Vec<Act>) {
        let asking = self.renaming.is_some() || self.leaving.is_some() || self.conflict;
        if ctx.egui_wants_keyboard_input() || asking {
            return;
        }
        let (events, modifiers) = ctx.input(|i| (i.events.clone(), i.modifiers));
        for event in events {
            match event {
                egui::Event::Copy => acts.push(Act::Copy),
                egui::Event::Cut => acts.push(Act::Cut),
                // 다른 프로그램에서 그 뒤에 복사한 글자가 있으면 예전 파일 목록을 붙여넣지 않는다.
                egui::Event::Paste(text)
                    if self.clip.as_ref().is_some_and(|c| clip_text(&c.0) == text) =>
                {
                    acts.push(Act::Paste)
                }
                egui::Event::Key {
                    key, pressed: true, ..
                } => match key {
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
                        self.selected = rows.iter().map(|&i| self.entries[i].path.clone()).collect()
                    }
                    Key::ArrowUp | Key::ArrowDown if !rows.is_empty() => {
                        let current = self.cursor.as_ref().and_then(|c| {
                            rows.iter().position(|&i| self.entries[i].path == *c)
                        });
                        let next = match current {
                            None => 0,
                            Some(i) if key == Key::ArrowUp => i.saturating_sub(1),
                            Some(i) => (i + 1).min(rows.len() - 1),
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

    fn toolbar(&mut self, ui: &mut egui::Ui, acts: &mut Vec<Act>) {
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let mut button = |enabled, text: &str, tip: &str, act| {
                let button = egui::Button::new(text).frame_when_inactive(enabled);
                if ui.add_enabled(enabled, button).on_hover_text(tip).clicked() {
                    acts.push(act);
                }
            };
            let searching = self.search.is_some();
            button(self.pos > 0 || searching, "←", "뒤로 (Alt+←)", Act::Back);
            button(self.pos + 1 < self.history.len(), "→", "앞으로 (Alt+→)", Act::Forward);
            button(self.dir.parent().is_some(), "↑", "위로 (Alt+↑)", Act::Up);
            button(true, "⟲", "새로 고침 (F5)", Act::Refresh);
            let width = (ui.available_width() - 310.0).max(100.0);
            let address = ui.add(egui::TextEdit::singleline(&mut self.address).desired_width(width));
            if address.lost_focus() {
                if ui.input(|i| i.key_pressed(Key::Enter)) {
                    self.submit_address();
                } else {
                    self.address = self.dir.display().to_string();
                }
            }
            let filter = egui::TextEdit::singleline(&mut self.filter)
                .hint_text("🔍 이 폴더에서 찾기")
                .desired_width(ui.available_width() - 110.0);
            let filter = ui.add(filter);
            if filter.changed() {
                self.selected.clear();
            }
            let enter = filter.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            let ready = !self.filter.trim().is_empty();
            let search = ui
                .add_enabled(ready, egui::Button::new("PC 전체 검색").frame_when_inactive(ready))
                .on_hover_text("모든 로컬 드라이브에서 파일명 찾기 (Enter)");
            if enter || search.clicked() {
                acts.push(Act::Search);
            }
        });
        ui.horizontal(|ui| {
            let count = self.selection().len();
            let in_folder = self.search.is_none();
            let mut button = |enabled, text: &str, tip: &str, act| {
                let button = egui::Button::new(text).frame_when_inactive(enabled);
                if ui.add_enabled(enabled, button).on_hover_text(tip).clicked() {
                    acts.push(act);
                }
            };
            button(in_folder, "새 폴더", "Ctrl+Shift+N", Act::NewFolder);
            button(count > 0, "잘라내기", "Ctrl+X", Act::Cut);
            button(count > 0, "복사", "Ctrl+C", Act::Copy);
            button(in_folder && self.clip.is_some(), "붙여넣기", "Ctrl+V", Act::Paste);
            button(count == 1, "이름 바꾸기", "F2", Act::Rename);
            button(count > 0, "삭제", "휴지통으로 보내기 (Delete)", Act::Delete);
            if in_folder && ui.checkbox(&mut self.show_hidden, "숨김 파일 표시").changed() {
                acts.push(Act::Refresh);
            }
        });
        ui.add_space(4.0);
    }

    fn sidebar(&self, ui: &mut egui::Ui, acts: &mut Vec<Act>) {
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            ui.add_space(4.0);
            for (label, path) in &self.places {
                if ui.selectable_label(self.dir == *path, *label).clicked() {
                    acts.push(Act::Go(path.clone()));
                }
            }
            ui.separator();
            for drive in drives() {
                let label = format!("💽 {}", drive.display());
                if ui.selectable_label(self.dir == drive, label).clicked() {
                    acts.push(Act::Go(drive));
                }
            }
        });
    }

    fn table(&mut self, ui: &mut egui::Ui, rows: &[usize], acts: &mut Vec<Act>) {
        // 표보다 먼저 등록해야 행이 클릭을 먼저 받고, 빈 곳만 여기로 온다.
        let background = ui.interact(ui.max_rect(), egui::Id::unique("bg"), egui::Sense::click());
        if background.clicked() {
            self.selected.clear();
        }
        let in_folder = self.search.is_none();
        background.context_menu(|ui| {
            let can_paste = in_folder && self.clip.is_some();
            if can_paste && ui.button("붙여넣기").clicked() {
                acts.push(Act::Paste);
            }
            if in_folder && ui.button("새 폴더").clicked() {
                acts.push(Act::NewFolder);
            }
            if ui.button("새로 고침").clicked() {
                acts.push(Act::Refresh);
            }
        });

        let (kind, kind_width) = if in_folder { ("유형", 110.0) } else { ("위치", 340.0) };
        let mut table = TableBuilder::new(ui)
            .id_salt(kind)
            .striped(true)
            .resizable(true)
            .auto_shrink(false)
            .sense(egui::Sense::click())
            .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
            // 크기를 바꿀 수 있는 열은 편집 창이 열려도 줄지 않아 나머지 열을 밀어낸다.
            .column(Column::remainder().at_least(120.0).clip(true).resizable(false))
            .column(Column::initial(130.0).clip(true))
            .column(Column::initial(kind_width).clip(true))
            .column(Column::initial(90.0).clip(true));
        if std::mem::take(&mut self.scroll)
            && let Some(row) = self
                .cursor
                .as_ref()
                .and_then(|c| rows.iter().position(|&i| self.entries[i].path == *c))
        {
            table = table.scroll_to_row(row, None);
        }
        let mut sort = self.sort;
        let mut clicked = None;
        table
            .header(24.0, |mut header| {
                for (label, key, desc) in [
                    ("이름", SortKey::Name, false),
                    ("수정한 날짜", SortKey::Modified, true),
                    (kind, SortKey::Kind, false),
                    ("크기", SortKey::Size, true),
                ] {
                    header.col(|ui| {
                        sort_header(ui, label, key, &mut sort, desc);
                    });
                }
            })
            .body(|body| {
                body.rows(22.0, rows.len(), |mut row| {
                    let index = row.index();
                    let entry = &self.entries[rows[index]];
                    let is_selected = self.selected.contains(&entry.path);
                    row.set_selected(is_selected);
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
                    let response = row.response();
                    if response.double_clicked() {
                        clicked = Some((index, Modifiers::NONE));
                        acts.push(Act::Open);
                    } else if response.clicked() {
                        clicked = Some((index, response.ctx.input(|i| i.modifiers)));
                    } else if response.secondary_clicked() && !is_selected {
                        clicked = Some((index, Modifiers::NONE));
                    }
                    response.context_menu(|ui| {
                        if !in_folder && ui.button("파일 위치 열기").clicked() {
                            acts.extend(entry.path.parent().map(|p| Act::Go(p.to_owned())));
                        }
                        for (label, act) in [
                            ("열기", Act::Open),
                            ("잘라내기", Act::Cut),
                            ("복사", Act::Copy),
                            ("이름 바꾸기", Act::Rename),
                            ("삭제", Act::Delete),
                        ] {
                            if ui.button(label).clicked() {
                                acts.push(act);
                            }
                        }
                    });
                });
            });
        if let Some((row, modifiers)) = clicked {
            self.select(rows, row, modifiers);
        }
        if sort != self.sort {
            self.sort = sort;
            sort_entries(&mut self.entries, sort);
        }
    }

    fn rename_dialog(&mut self, ctx: &egui::Context) {
        let Some((path, mut name, first)) = self.renaming.take() else {
            return;
        };
        let (mut ok, mut cancel) = (false, false);
        let modal = egui::Modal::new(egui::Id::unique("rename")).show(ctx, |ui| {
            ui.set_width(360.0);
            ui.heading("이름 바꾸기");
            let edit = ui.add(egui::TextEdit::singleline(&mut name).desired_width(f32::INFINITY));
            if first {
                edit.request_focus();
            }
            ok = edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            ui.horizontal(|ui| {
                ok |= ui.button("확인").clicked();
                cancel = ui.button("취소").clicked();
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
                // 편집 중인 파일이나 그 파일이 든 폴더의 이름이 바뀌었다.
                let new = path.with_file_name(&name);
                editor.path = if rest.as_os_str().is_empty() { new } else { new.join(rest) };
            }
            self.selected = HashSet::from([path.with_file_name(&name)]);
            self.cursor = Some(path.with_file_name(&name));
            self.anchor = self.cursor.clone();
            if self.search.is_some() {
                if let Some(e) = self.entries.iter_mut().find(|e| e.path == path) {
                    e.path = path.with_file_name(&name);
                    e.lower = name.to_lowercase();
                    e.name = name;
                }
            } else {
                self.load(self.dir.clone());
            }
        } else {
            self.renaming = Some((path, name, true));
        }
        self.report(result);
    }

    fn unsaved(&self) -> bool {
        self.editor.as_ref().is_some_and(Editor::dirty)
    }

    /// 하나만 선택한 파일을 편집 창에 연다.
    fn update_editor(&mut self, ctx: &egui::Context) {
        let target = match self.selection().as_slice() {
            [one] => self.entries.iter().find(|e| e.path == *one && !e.is_dir).map(|e| e.path.clone()),
            _ => None,
        };
        let now = ctx.input(|i| i.time);
        if target != self.target {
            // 창이 바로 생기면 더블클릭의 두 번째 클릭이 파일이 아니라 새 창에 떨어진다.
            self.open_at = Some(if self.editor.is_some() { now } else { now + 0.35 });
            self.target = target;
        }
        let Some(open_at) = self.open_at else { return };
        if now < open_at {
            ctx.request_repaint_after(Duration::from_secs_f64(open_at - now));
            return;
        }
        let same = self.editor.as_ref().map(|e| &e.path) == self.target.as_ref();
        if self.unsaved() && !same && self.target.is_some() {
            self.leaving = Some(Leave::Switch);
            return;
        }
        self.open_at = None;
        // 고른 파일이 없어도 저장하지 않은 내용은 남겨 둔다.
        if !same && !self.unsaved() {
            self.editor = self.target.clone().and_then(Editor::open);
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
        let go = match answer {
            Answer::Save => self.save_editor(false),
            Answer::Discard => true,
            Answer::Cancel => false,
        };
        if go {
            self.editor = None;
            if leave == Leave::Quit {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        } else if leave == Leave::Switch
            && let Some(editor) = &self.editor
        {
            self.selected = HashSet::from([editor.path.clone()]);
            self.cursor = Some(editor.path.clone());
            self.anchor = self.cursor.clone();
        }
    }

    fn editor_dialogs(&mut self, ctx: &egui::Context) {
        let Some(editor) = &self.editor else { return };
        let name = editor.path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        if self.conflict {
            let (mut overwrite, mut reload, mut cancel) = (false, false, false);
            let modal = egui::Modal::new(egui::Id::unique("conflict")).show(ctx, |ui| {
                ui.set_width(380.0);
                ui.heading("파일이 바뀌었습니다");
                ui.label(format!("{name} 파일을 다른 프로그램이 바꾸거나 지웠습니다."));
                ui.horizontal(|ui| {
                    overwrite = ui.button("내 내용으로 덮어쓰기").clicked();
                    reload = ui.button("내 수정을 버리고 다시 읽기").clicked();
                    cancel = ui.button("취소").clicked();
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
                ui.heading("저장할까요?");
                ui.label(format!("{name} 파일에 저장하지 않은 내용이 있습니다."));
                ui.horizontal(|ui| {
                    for (label, value) in
                        [("저장", Answer::Save), ("저장 안 함", Answer::Discard), ("취소", Answer::Cancel)]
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
    // 창 크기·위치·최대화만 저장하고, 스크롤 위치 같은 화면 상태는 저장하지 않는다.
    fn persist_egui_memory(&self) -> bool {
        false
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        while let Ok(result) = self.done_rx.try_recv() {
            self.running -= 1;
            self.sync();
            self.report(result);
        }
        if ctx.input(|i| i.events.contains(&egui::Event::WindowFocused(true))) {
            self.sync();
        }
        self.receive_results(&ctx);

        if self.unsaved() && ctx.input(|i| i.viewport().close_requested()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.leaving = Some(Leave::Quit);
        }
        let asking = self.leaving.is_some() || self.conflict;
        if !asking && ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::S)) && self.unsaved() {
            self.save_editor(false);
        }

        let mut acts = Vec::new();
        let rows = self.rows();
        self.keyboard(&ctx, &rows, &mut acts);
        egui::Panel::top("toolbar").show(ui, |ui| self.toolbar(ui, &mut acts));
        // 도구 모음에서 필터나 폴더가 바뀌었을 수 있으므로 다시 계산한다.
        let rows = self.rows();
        egui::Panel::bottom("status").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(format!("{}개 항목", rows.len()));
                let chosen: Vec<_> = rows
                    .iter()
                    .map(|&i| &self.entries[i])
                    .filter(|e| self.selected.contains(&e.path))
                    .collect();
                if !chosen.is_empty() {
                    let size = chosen.iter().filter(|e| !e.is_dir).map(|e| e.size).sum();
                    ui.label(format!("{}개 선택 ({})", chosen.len(), human_size(size)));
                }
                if let Some(search) = &self.search {
                    if search.rx.is_some() {
                        ui.spinner();
                    }
                    let seconds = search.elapsed.as_secs_f32();
                    ui.label(format!("PC 전체에서 “{}” 검색 {seconds:.1}초", search.query));
                    let denied = search.denied.load(Ordering::Relaxed);
                    if denied > 0 {
                        ui.label(format!("(권한 없는 폴더 {denied}개 제외)"));
                    }
                }
                if self.running > 0 {
                    ui.spinner();
                    ui.label("파일 작업 중…");
                }
                ui.colored_label(ui.visuals().error_fg_color, &self.status);
            });
        });
        egui::Panel::left("places")
            .default_size(150.0)
            .show(ui, |ui| self.sidebar(ui, &mut acts));
        if let Some(editor) = &mut self.editor {
            let width = ui.available_width();
            let click = egui::Panel::right("editor")
                .default_size(width * 0.4)
                .size_range(200.0..=(width - 250.0).max(200.0))
                .show(ui, |ui| editor.ui(ui))
                .inner;
            match click {
                Some(Click::Save) => _ = self.save_editor(false),
                Some(Click::Close) if self.unsaved() => self.leaving = Some(Leave::CloseEditor),
                Some(Click::Close) => self.editor = None,
                None => {}
            }
        }
        // 저장하면 목록을 다시 읽으므로 줄을 다시 계산한다.
        let rows = self.rows();
        egui::CentralPanel::default().show(ui, |ui| self.table(ui, &rows, &mut acts));
        self.rename_dialog(&ctx);
        for act in acts {
            self.run(&ctx, act);
        }
        self.update_editor(&ctx);
        self.editor_dialogs(&ctx);
    }
}

fn main() -> eframe::Result {
    eframe::run_native(
        "rust-explorer",
        window("파일 탐색기", [1000.0, 640.0], include_bytes!("../../../assets/explorer.png")),
        Box::new(|cc| {
            setup(&cc.egui_ctx);
            Ok(Box::new(Explorer::new()))
        }),
    )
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
            sort_entries(&mut list, sort);
            list.iter().map(|e| e.name.clone()).collect::<Vec<_>>()
        };
        assert_eq!(names((SortKey::Name, false)), ["새 폴더", "새 폴더 (2)", "big", "Small"]);
        assert_eq!(names((SortKey::Size, false))[2..], ["Small", "big"]);
        assert_eq!(names((SortKey::Name, true)), ["새 폴더 (2)", "새 폴더", "Small", "big"]);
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
        // 같은 폴더에 복사하면 원본을 두고 사본이 생긴다.
        shell_op(0, FO_COPY, &[src.clone()], Some(&dir), FOF_RENAMEONCOLLISION as u32).unwrap();
        assert_eq!(list_dir(&dir, false).unwrap().len(), 3);
        fs::remove_file(dst.join("원본 1.txt")).unwrap();
        shell_op(0, FO_MOVE, &[src.clone()], Some(&dst), 0).unwrap();
        assert!(!src.exists() && dst.join("원본 1.txt").exists());
        assert!(shell_op(0, FO_DELETE, &["a.txt".into()], None, FOF_ALLOWUNDO as u32).is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn filtered_out_files_are_not_acted_on() {
        let dir = temp("filter");
        fs::write(dir.join("keep.txt"), "").unwrap();
        fs::write(dir.join("drop.txt"), "").unwrap();
        let mut app = Explorer::new();
        app.go(dir.clone());
        app.selected = app.entries.iter().map(|e| e.path.clone()).collect();
        app.filter = "DROP".into();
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
            app.selected = name.iter().map(|n| dir.join(n)).collect();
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

        // 고친 뒤에는 선택을 풀어도 남고, 다른 파일을 고르면 먼저 묻는다.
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

        // 저장하는 사이 파일이 바뀌었으면 덮어쓰지 않고 내용을 그대로 둔다.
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
        // 대화 상자는 맨 위에 그려지므로 같은 글자가 여럿이면 마지막 것을 누른다.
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
        let read = || fs::read_to_string(&file).unwrap();
        click(&mut app, "b.txt");
        let texts = click(&mut app, "a.txt");
        // 편집 창이 열려도 마지막 열까지 보인다. 마지막 a.txt는 편집 창의 제목이다.
        let x = |label: &str| texts.iter().rfind(|t| t.0 == label).expect(label).1.x;
        assert!(x("크기") < x("a.txt"), "{} {}", x("크기"), x("a.txt"));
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
        // 편집 중의 Delete 키가 파일을 지우면 안 된다.
        send(&mut app, Modifiers::NONE, key(Key::Delete, Modifiers::NONE));
        assert!(app.running == 0 && file.exists());
        assert_eq!(read(), "start");
        send(&mut app, ctrl, key(Key::S, ctrl));
        assert_eq!(read(), "start가");

        send(&mut app, Modifiers::NONE, egui::Event::Text("나".into()));
        click(&mut app, "b.txt");
        assert!(app.leaving == Some(Leave::Switch));
        click(&mut app, "저장");
        assert_eq!(read(), "start가나");
        assert_eq!(app.editor.as_ref().unwrap().path, dir.join("b.txt"));
        fs::remove_dir_all(&dir).unwrap();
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

        // 앱을 통한 검색: 결과 표시, 삭제된 항목 제거, 뒤로 가면 원래 폴더.
        let ctx = egui::Context::default();
        let mut app = Explorer::new();
        app.go(dir.clone());
        app.filter = "final".into();
        app.start_search(&ctx, vec![dir.clone()]);
        while app.search.as_ref().unwrap().rx.is_some() {
            app.receive_results(&ctx);
        }
        assert_eq!(app.entries.len(), 1);
        fs::remove_file(deep.join("보고서 Final.TXT")).unwrap();
        app.sync();
        assert!(app.entries.is_empty());
        app.run(&ctx, Act::Back);
        assert!(app.search.is_none() && app.filter.is_empty() && app.dir == dir);
        assert_eq!(app.entries.len(), 2);
        fs::remove_dir(deep.join("loop")).unwrap();
        fs::remove_dir_all(dir).unwrap();
    }

    /// cargo test --release --bin explorer -- --ignored --nocapture
    #[test]
    #[ignore = "PC 전체를 읽는 속도 측정"]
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
            // 화면에 그려진 글자와 위치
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
        click(&mut app, "sub", Primary, Modifiers::NONE, 1); // 메뉴 닫기
        click(&mut app, "sub", Primary, Modifiers::NONE, 2);
        assert_eq!(app.dir, dir.join("sub"));

        let mut press = |app: &mut Explorer, key, modifiers| {
            let event = egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers };
            frame(app, modifiers, vec![event]);
        };
        press(&mut app, Key::ArrowLeft, Modifiers::ALT);
        assert_eq!(app.dir, dir);
        press(&mut app, Key::A, Modifiers::COMMAND | Modifiers::CTRL);
        assert_eq!(names(&app).len(), 4);
        app.cursor = None;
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