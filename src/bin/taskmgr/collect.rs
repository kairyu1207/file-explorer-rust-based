//! 프로세스와 하드웨어 정보를 1초마다 모으는 작업 스레드.

use eframe::egui::{self, Color32, ColorImage, TextureHandle, TextureOptions};
use rust_desktop_tools::{human_size, wide};
use std::{
    collections::{HashMap, HashSet},
    mem::{size_of, size_of_val, zeroed},
    ptr::{null, null_mut},
    sync::{Arc, Mutex, mpsc},
    time::{Duration, Instant},
};
use sysinfo::{Gpus, InterfaceOperationalState, Networks, System};
use windows_sys::{
    Wdk::System::SystemInformation::NtQuerySystemInformation,
    Win32::{
        Foundation::{
            CloseHandle, ERROR_INVALID_PARAMETER, GetLastError, HANDLE, HWND,
            INVALID_HANDLE_VALUE, LPARAM, UNICODE_STRING,
        },
        Graphics::{
            Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute},
            Gdi::{
                BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection,
                DIB_RGB_COLORS, DeleteDC, DeleteObject, GdiFlush, SelectObject,
            },
        },
        Storage::FileSystem::{
            CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, GetFileVersionInfoSizeW,
            GetFileVersionInfoW, OPEN_EXISTING, QueryDosDeviceW, VerQueryValueW,
        },
        System::{
            Com::CoInitializeEx,
            IO::DeviceIoControl,
            Ioctl::{
                DISK_GEOMETRY_EX, DISK_PERFORMANCE, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX,
                IOCTL_DISK_PERFORMANCE, IOCTL_STORAGE_GET_DEVICE_NUMBER,
                IOCTL_STORAGE_QUERY_PROPERTY, STORAGE_DEVICE_DESCRIPTOR, STORAGE_DEVICE_NUMBER,
                STORAGE_PROPERTY_QUERY,
            },
            ProcessStatus::{K32GetPerformanceInfo, PERFORMANCE_INFORMATION},
            Threading::{
                GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
                PROCESS_TERMINATE, TerminateProcess,
            },
        },
        UI::{
            Shell::{SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGetFileInfoW},
            WindowsAndMessaging::{
                DI_NORMAL, DestroyIcon, DrawIconEx, EnumWindows, GW_OWNER, GetShellWindow,
                GetWindow, GetWindowTextLengthW, GetWindowThreadProcessId, IsWindowVisible,
            },
        },
    },
};

// ---------- 프로세스 ----------

/// 같은 실행 파일을 쓰는 프로세스들이 공유하는 정보.
pub struct App {
    /// 실행 파일 경로. 경로가 없는 시스템 프로세스는 이름.
    pub key: String,
    pub label: String,
    pub icon: Option<TextureHandle>,
    pub system: bool,
}

pub struct Proc {
    pub pid: u32,
    /// 시작 시각(FILETIME). PID는 재사용되므로 함께 써야 프로세스를 구별할 수 있다.
    pub start: u64,
    pub name: String,
    pub cpu: f32,
    pub memory: u64,
    pub disk: u64,
    pub threads: u32,
    pub handles: u32,
    pub window: bool,
    pub app: Arc<App>,
}

/// SYSTEM_PROCESS_INFORMATION. windows-sys의 정의는 아래 필드 대부분을 Reserved로 가린다.
#[repr(C)]
struct RawProcess {
    next: u32,
    threads: u32,
    private_working_set: i64,
    _faults: [u32; 2],
    _cycles: u64,
    created: i64,
    user: i64,
    kernel: i64,
    name: UNICODE_STRING,
    _priority: i32,
    pid: usize,
    _parent: usize,
    handles: u32,
    _session: u32,
    _key: usize,
    _virtual: [usize; 2],
    _page_faults: u32,
    _memory: [usize; 9],
    _operations: [i64; 3],
    read: i64,
    written: i64,
    _other: i64,
}

struct Sample {
    pid: u32,
    start: u64,
    name: String,
    cpu_time: u64,
    io: u64,
    memory: u64,
    threads: u32,
    handles: u32,
}

/// 권한과 관계없이 모든 프로세스를 한 번에 읽는다. 작업 관리자도 이 호출을 쓴다.
fn sample_processes() -> Vec<Sample> {
    const PROCESS_INFORMATION: i32 = 5;
    const LENGTH_MISMATCH: i32 = 0xC000_0004_u32 as i32;
    let mut buffer = vec![0u64; 64 * 1024];
    loop {
        let mut needed = 0;
        let bytes = size_of_val(buffer.as_slice()) as u32;
        // SAFETY: 버퍼는 8바이트로 정렬되어 있고 길이를 함께 넘긴다.
        let status = unsafe {
            let out = buffer.as_mut_ptr().cast();
            NtQuerySystemInformation(PROCESS_INFORMATION as _, out, bytes, &mut needed)
        };
        match status {
            LENGTH_MISMATCH => buffer.resize(needed as usize / 8 + 8 * 1024, 0),
            0 => break,
            _ => return Vec::new(),
        }
    }
    let mut out = Vec::new();
    let mut at = buffer.as_ptr().cast::<u8>();
    loop {
        // SAFETY: 커널이 채운 목록이고, next는 버퍼 안의 다음 항목까지의 거리다. 이름은 같은 버퍼를 가리킨다.
        unsafe {
            let p = &*at.cast::<RawProcess>();
            if p.pid != 0 {
                let name = if p.name.Buffer.is_null() {
                    String::new()
                } else {
                    let len = p.name.Length as usize / 2;
                    String::from_utf16_lossy(std::slice::from_raw_parts(p.name.Buffer, len))
                };
                out.push(Sample {
                    pid: p.pid as u32,
                    start: p.created as u64,
                    name,
                    cpu_time: (p.user + p.kernel) as u64,
                    io: (p.read + p.written) as u64,
                    memory: p.private_working_set as u64,
                    threads: p.threads,
                    handles: p.handles,
                });
            }
            if p.next == 0 {
                return out;
            }
            at = at.add(p.next as usize);
        }
    }
}

/// 프로세스를 열지 않고 실행 파일 경로를 얻으므로 시스템 프로세스에도 통한다.
fn image_path(pid: u32, devices: &[(String, String)]) -> Option<String> {
    const PROCESS_ID_INFORMATION: i32 = 88;
    #[repr(C)]
    struct Query {
        pid: usize,
        name: UNICODE_STRING,
    }
    let mut buffer = [0u16; 1024];
    let mut query = Query {
        pid: pid as usize,
        name: UNICODE_STRING {
            Length: 0,
            MaximumLength: size_of_val(&buffer) as u16,
            Buffer: buffer.as_mut_ptr(),
        },
    };
    // SAFETY: query와 buffer는 호출이 끝날 때까지 살아 있고 크기를 정확히 넘긴다.
    let status = unsafe {
        let size = size_of::<Query>() as u32;
        NtQuerySystemInformation(PROCESS_ID_INFORMATION as _, (&raw mut query).cast(), size, null_mut())
    };
    if status != 0 {
        return None;
    }
    let path = String::from_utf16_lossy(&buffer[..query.name.Length as usize / 2]);
    devices.iter().find_map(|(device, drive)| {
        let rest = path.strip_prefix(device.as_str())?;
        rest.starts_with('\\').then(|| format!("{drive}{rest}"))
    })
}

/// (\Device\HarddiskVolume3, C:) 목록
fn device_names() -> Vec<(String, String)> {
    ('A'..='Z')
        .filter_map(|letter| {
            let drive = format!("{letter}:");
            let mut buffer = [0u16; 512];
            // SAFETY: 버퍼 길이를 함께 넘긴다.
            let len = unsafe {
                QueryDosDeviceW(wide(&drive).as_ptr(), buffer.as_mut_ptr(), buffer.len() as u32)
            };
            let end = buffer.iter().position(|&c| c == 0)?;
            (len > 0).then(|| (String::from_utf16_lossy(&buffer[..end]), drive))
        })
        .collect()
}

/// 실행 파일의 설명("Google Chrome" 등). 작업 관리자가 이름으로 보여 주는 값이다.
fn file_description(path: &str) -> Option<String> {
    let path = wide(path);
    // SAFETY: 버퍼는 안내받은 크기로 만들고, VerQueryValueW가 주는 포인터는 그 버퍼 안을 가리킨다.
    unsafe {
        let size = GetFileVersionInfoSizeW(path.as_ptr(), null_mut());
        if size == 0 {
            return None;
        }
        let mut data = vec![0u32; size as usize / 4 + 1];
        if GetFileVersionInfoW(path.as_ptr(), 0, size, data.as_mut_ptr().cast()) == 0 {
            return None;
        }
        let query = |key: &str| {
            let (mut value, mut len) = (null_mut(), 0);
            let ok = VerQueryValueW(data.as_ptr().cast(), wide(key).as_ptr(), &mut value, &mut len);
            (ok != 0 && len > 0).then_some((value, len as usize))
        };
        let (language, len) = query("\\VarFileInfo\\Translation")?;
        if len < 4 {
            return None;
        }
        let [lang, page] = *language.cast::<[u16; 2]>();
        let (text, len) =
            query(&format!("\\StringFileInfo\\{lang:04x}{page:04x}\\FileDescription"))?;
        let text = std::slice::from_raw_parts(text.cast::<u16>(), len);
        let text = String::from_utf16_lossy(text);
        let text = text.trim_matches(|c: char| c == '\0' || c.is_whitespace());
        (!text.is_empty()).then(|| text.to_owned())
    }
}

fn load_icon(path: &str) -> Option<ColorImage> {
    const SIZE: usize = 32;
    // SAFETY: 만든 GDI 객체와 아이콘은 이 함수 안에서 모두 해제하고, bits는 해제 전에만 읽는다.
    unsafe {
        let mut info: SHFILEINFOW = zeroed();
        let size = size_of::<SHFILEINFOW>() as u32;
        let flags = SHGFI_ICON | SHGFI_LARGEICON;
        if SHGetFileInfoW(wide(path).as_ptr(), 0, &mut info, size, flags) == 0
            || info.hIcon.is_null()
        {
            return None;
        }
        let mut header: BITMAPINFO = zeroed();
        header.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
        header.bmiHeader.biWidth = SIZE as i32;
        header.bmiHeader.biHeight = -(SIZE as i32); // 위에서 아래로
        header.bmiHeader.biPlanes = 1;
        header.bmiHeader.biBitCount = 32;
        let dc = CreateCompatibleDC(null_mut());
        let mut bits = null_mut();
        let bitmap = CreateDIBSection(dc, &header, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
        let mut image = None;
        if !bitmap.is_null() {
            let old = SelectObject(dc, bitmap);
            let n = SIZE as i32;
            DrawIconEx(dc, 0, 0, info.hIcon, n, n, 0, null_mut(), DI_NORMAL);
            GdiFlush();
            let pixels = std::slice::from_raw_parts(bits.cast::<[u8; 4]>(), SIZE * SIZE);
            // 알파 채널이 없는 옛 아이콘은 알파가 모두 0으로 그려진다.
            let opaque = pixels.iter().all(|p| p[3] == 0);
            let color = |&[b, g, r, a]: &[u8; 4]| {
                let a = if opaque && (r, g, b) != (0, 0, 0) { 255 } else { a };
                Color32::from_rgba_premultiplied(r, g, b, a)
            };
            image = Some(ColorImage::new([SIZE, SIZE], pixels.iter().map(color).collect()));
            SelectObject(dc, old);
            DeleteObject(bitmap);
        }
        DeleteDC(dc);
        DestroyIcon(info.hIcon);
        image
    }
}

/// 작업 표시줄에 나올 만한 창을 가진 프로세스.
fn window_owners() -> HashSet<u32> {
    unsafe extern "system" fn visit(hwnd: HWND, out: LPARAM) -> i32 {
        // SAFETY: out은 아래 EnumWindows 호출 동안 살아 있는 HashSet이다.
        unsafe {
            let mut cloaked = 0u32;
            DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED as _, (&raw mut cloaked).cast(), 4);
            if IsWindowVisible(hwnd) != 0
                && cloaked == 0
                && GetWindow(hwnd, GW_OWNER).is_null()
                && GetWindowTextLengthW(hwnd) > 0
                && hwnd != GetShellWindow()
            {
                let mut pid = 0;
                GetWindowThreadProcessId(hwnd, &mut pid);
                (*(out as *mut HashSet<u32>)).insert(pid);
            }
        }
        1
    }
    let mut out = HashSet::new();
    // SAFETY: 콜백은 이 호출이 끝나기 전에만 불린다.
    unsafe { EnumWindows(Some(visit), &raw mut out as LPARAM) };
    out
}

/// 그 프로세스가 맞으면 끝낸다. 이미 끝났거나 PID가 재사용되었으면 아무것도 하지 않고 Ok(false).
pub fn terminate(pid: u32, start: u64) -> Result<bool, String> {
    let error = || std::io::Error::last_os_error().to_string();
    // SAFETY: 핸들은 여기서 열고 닫으며, FILETIME 포인터는 모두 지역 변수를 가리킨다.
    unsafe {
        let access = PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION;
        let handle = OpenProcess(access, 0, pid);
        if handle.is_null() {
            return if GetLastError() == ERROR_INVALID_PARAMETER { Ok(false) } else { Err(error()) };
        }
        let mut times: [windows_sys::Win32::Foundation::FILETIME; 4] = zeroed();
        let [created, exited, kernel, user] = &mut times;
        let result = if GetProcessTimes(handle, created, exited, kernel, user) == 0 {
            Err(error())
        } else if (created.dwHighDateTime as u64) << 32 | created.dwLowDateTime as u64 != start {
            Ok(false)
        } else if TerminateProcess(handle, 1) == 0 {
            Err(error())
        } else {
            Ok(true)
        };
        CloseHandle(handle);
        result
    }
}

pub struct Processes {
    ctx: egui::Context,
    devices: Vec<(String, String)>,
    windows_dir: String,
    apps: HashMap<String, Arc<App>>,
    /// 이전 측정값: (CPU 시간, 입출력 바이트, 앱)
    last: HashMap<(u32, u64), (u64, u64, Arc<App>)>,
    when: Instant,
}

impl Processes {
    pub fn new(ctx: egui::Context) -> Self {
        let windows = std::env::var("SystemRoot").unwrap_or("C:\\Windows".into());
        Self {
            ctx,
            devices: device_names(),
            windows_dir: windows.to_lowercase() + "\\",
            apps: HashMap::new(),
            last: HashMap::new(),
            when: Instant::now(),
        }
    }

    fn app(&mut self, sample: &Sample) -> Arc<App> {
        let path = image_path(sample.pid, &self.devices);
        let key = path.clone().unwrap_or_else(|| sample.name.clone());
        if let Some(app) = self.apps.get(&key) {
            return app.clone();
        }
        let path = path.as_deref();
        let app = Arc::new(App {
            label: path.and_then(file_description).unwrap_or_else(|| sample.name.clone()),
            icon: path.and_then(load_icon).map(|image| {
                self.ctx.load_texture(&key, image, TextureOptions::LINEAR)
            }),
            // 경로가 없는 것은 System, Registry 같은 커널 프로세스다.
            system: path.is_none_or(|p| p.to_lowercase().starts_with(&self.windows_dir)),
            key: key.clone(),
        });
        self.apps.insert(key, app.clone());
        app
    }

    pub fn refresh(&mut self) -> Vec<Proc> {
        let samples = sample_processes();
        let seconds = self.when.elapsed().as_secs_f64().max(0.001);
        self.when = Instant::now();
        let cores = std::thread::available_parallelism().map_or(1, |n| n.get()) as f64;
        let windows = window_owners();
        let mut next = HashMap::with_capacity(samples.len());
        let procs = samples
            .into_iter()
            .map(|s| {
                let id = (s.pid, s.start);
                let (cpu_time, io, app) = match self.last.remove(&id) {
                    Some(last) => last,
                    None => (s.cpu_time, s.io, self.app(&s)),
                };
                next.insert(id, (s.cpu_time, s.io, app.clone()));
                let busy = s.cpu_time.saturating_sub(cpu_time) as f64 / 1e7;
                Proc {
                    pid: s.pid,
                    start: s.start,
                    name: s.name,
                    cpu: (busy / seconds / cores * 100.0) as f32,
                    memory: s.memory,
                    disk: (s.io.saturating_sub(io) as f64 / seconds) as u64,
                    threads: s.threads,
                    handles: s.handles,
                    window: windows.contains(&s.pid),
                    app,
                }
            })
            .collect();
        self.last = next;
        procs
    }
}

// ---------- 디스크 ----------

struct Disk {
    handle: HANDLE,
    title: String,
    model: String,
    size: u64,
    last: DISK_PERFORMANCE,
}

/// 권한이 필요 없는 조회용으로만 장치를 연다.
fn open_device(name: &str) -> Option<HANDLE> {
    let share = FILE_SHARE_READ | FILE_SHARE_WRITE;
    // SAFETY: 이름은 NUL로 끝난다.
    let handle = unsafe {
        CreateFileW(wide(name).as_ptr(), 0, share, null(), OPEN_EXISTING, 0, null_mut())
    };
    (handle != INVALID_HANDLE_VALUE).then_some(handle)
}

fn ioctl<I, O>(handle: HANDLE, code: u32, input: Option<&I>, output: &mut O) -> bool {
    let (input, input_size) = input.map_or((null(), 0), |i| (&raw const *i, size_of::<I>()));
    let mut returned = 0;
    // SAFETY: 입출력 포인터와 크기는 같은 값에서 얻었다.
    unsafe {
        DeviceIoControl(
            handle,
            code,
            input.cast(),
            input_size as u32,
            (&raw mut *output).cast(),
            size_of::<O>() as u32,
            &mut returned,
            null_mut(),
        ) != 0
    }
}

// shortcut: 시작할 때 한 번만 찾으므로 그 뒤에 꽂은 디스크는 안 나온다. 필요하면 주기적으로 다시 찾을 것.
fn find_disks() -> Vec<Disk> {
    let mut letters: HashMap<u32, Vec<String>> = HashMap::new();
    for letter in 'A'..='Z' {
        if let Some(handle) = open_device(&format!("\\\\.\\{letter}:")) {
            // SAFETY: 정수만 있는 구조체라 0이 유효하고, 핸들은 방금 열었다.
            unsafe {
                let mut number: STORAGE_DEVICE_NUMBER = zeroed();
                if ioctl(handle, IOCTL_STORAGE_GET_DEVICE_NUMBER, None::<&()>, &mut number) {
                    letters.entry(number.DeviceNumber).or_default().push(format!("{letter}:"));
                }
                CloseHandle(handle);
            }
        }
    }
    (0..16)
        .filter_map(|n| {
            let handle = open_device(&format!("\\\\.\\PhysicalDrive{n}"))?;
            // SAFETY: 모두 정수만 있는 구조체라 0이 유효하다.
            let (mut last, mut geometry, query): (DISK_PERFORMANCE, DISK_GEOMETRY_EX, STORAGE_PROPERTY_QUERY) =
                unsafe { zeroed() };
            if !ioctl(handle, IOCTL_DISK_PERFORMANCE, None::<&()>, &mut last) {
                // SAFETY: 방금 연 핸들이다.
                unsafe { CloseHandle(handle) };
                return None;
            }
            ioctl(handle, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, None::<&()>, &mut geometry);
            let mut raw = [0u32; 256];
            ioctl(handle, IOCTL_STORAGE_QUERY_PROPERTY, Some(&query), &mut raw);
            // SAFETY: raw는 구조체보다 크고 4바이트로 정렬되어 있다. 바이트로 다시 읽는 것도 항상 유효하다.
            let (offset, bytes) = unsafe {
                let header = &*raw.as_ptr().cast::<STORAGE_DEVICE_DESCRIPTOR>();
                let bytes = std::slice::from_raw_parts(raw.as_ptr().cast::<u8>(), 1024);
                (header.ProductIdOffset as usize, bytes)
            };
            let model = match bytes.get(offset..) {
                Some(rest) if offset > 0 => {
                    let end = rest.iter().position(|&b| b == 0).unwrap_or(rest.len());
                    String::from_utf8_lossy(&rest[..end]).trim().to_owned()
                }
                _ => String::new(),
            };
            let drives = letters.remove(&n).unwrap_or_default().join(" ");
            let title = if drives.is_empty() {
                format!("디스크 {n}")
            } else {
                format!("디스크 {n} ({drives})")
            };
            Some(Disk { handle, title, model, size: geometry.DiskSize as u64, last })
        })
        .collect()
}

// ---------- 성능 항목 ----------

pub struct Chart {
    pub label: &'static str,
    /// None이면 값에 맞춰 자동으로 늘어난다.
    pub max: Option<f32>,
    pub values: Vec<f32>,
    pub unit: fn(f32) -> String,
}

pub struct Metric {
    pub title: String,
    pub model: String,
    pub summary: String,
    pub color: Color32,
    pub charts: Vec<Chart>,
    /// 크게 보여 줄 현재 값
    pub live: Vec<(&'static str, String)>,
    /// 잘 바뀌지 않는 사양
    pub facts: Vec<(&'static str, String)>,
}

pub struct Snapshot {
    pub procs: Vec<Proc>,
    pub cpu: f32,
    pub memory: f32,
    pub disk: f32,
    pub metrics: Vec<Metric>,
}

fn percent(v: f32) -> String {
    format!("{v:.0}%")
}

fn byte_rate(v: f32) -> String {
    format!("{}/s", human_size(v as u64))
}

/// 네트워크는 작업 관리자처럼 비트 단위로 쓴다.
fn bit_rate(v: f32) -> String {
    match v {
        v if v >= 1e9 => format!("{:.1} Gbps", v / 1e9),
        v if v >= 1e6 => format!("{:.1} Mbps", v / 1e6),
        v => format!("{:.0} Kbps", v / 1e3),
    }
}

fn disk_metric(disk: &mut Disk) -> (Metric, f32) {
    let mut now = disk.last;
    ioctl(disk.handle, IOCTL_DISK_PERFORMANCE, None::<&()>, &mut now);
    let last = std::mem::replace(&mut disk.last, now);
    let ticks = (now.QueryTime - last.QueryTime).max(1) as f32;
    let active = (1.0 - (now.IdleTime - last.IdleTime) as f32 / ticks).clamp(0.0, 1.0) * 100.0;
    let rate = |bytes: i64| bytes.max(0) as f32 / (ticks / 1e7);
    let read = rate(now.BytesRead - last.BytesRead);
    let written = rate(now.BytesWritten - last.BytesWritten);
    let count = now.ReadCount.wrapping_sub(last.ReadCount) as i64
        + now.WriteCount.wrapping_sub(last.WriteCount) as i64;
    let waited = now.ReadTime - last.ReadTime + now.WriteTime - last.WriteTime;
    let response = waited as f32 / count.max(1) as f32 / 1e4;
    let metric = Metric {
        title: disk.title.clone(),
        model: disk.model.clone(),
        summary: percent(active),
        color: Color32::from_rgb(108, 203, 95),
        charts: vec![
            Chart { label: "활성 시간", max: Some(100.0), values: vec![active], unit: percent },
            Chart {
                label: "전송 속도 (읽기 + 쓰기)",
                max: None,
                values: vec![read + written],
                unit: byte_rate,
            },
        ],
        live: vec![
            ("활성 시간", percent(active)),
            ("평균 응답 시간", format!("{response:.1} ms")),
            ("읽기 속도", byte_rate(read)),
            ("쓰기 속도", byte_rate(written)),
        ],
        facts: vec![("용량", human_size(disk.size))],
    };
    (metric, active)
}

/// SHGetFileInfoW가 COM을 쓰므로 아이콘을 읽는 스레드마다 부른다.
fn init_com() {
    const APARTMENT_THREADED: u32 = 2;
    // SAFETY: 인자가 유효하고, COM은 스레드가 끝날 때까지 유지한다.
    unsafe { CoInitializeEx(null(), APARTMENT_THREADED) };
}

struct GpuInfo {
    model: String,
    usage: f32,
    memory: Option<u64>,
}

/// GPU 정보는 준비에 2초쯤 걸리므로 따로 읽는다. 얻지 못하면 목록이 빈 채로 남는다.
fn watch_gpus() -> Arc<Mutex<Vec<GpuInfo>>> {
    let shared = Arc::new(Mutex::new(Vec::new()));
    let weak = Arc::downgrade(&shared);
    std::thread::spawn(move || {
        let Ok(mut gpus) = Gpus::new_with_refreshed_list() else { return };
        while let Some(shared) = weak.upgrade() {
            gpus.refresh(true);
            *shared.lock().unwrap() = gpus
                .iter()
                .map(|g| GpuInfo {
                    model: g.model().unwrap_or_default().to_owned(),
                    usage: g.usage().unwrap_or(0.0),
                    memory: g.total_memory(),
                })
                .collect();
            drop(shared);
            std::thread::sleep(Duration::from_secs(1));
        }
    });
    shared
}

pub fn run(tx: mpsc::SyncSender<Snapshot>, ctx: egui::Context) -> Result<(), sysinfo::Error> {
    init_com();
    // CPU 이용률은 두 번 재야 나온다. 준비가 느린 것들은 동시에 시작해 첫 화면을 앞당긴다.
    let mut processes = Processes::new(ctx.clone());
    let loader = std::thread::spawn(move || {
        init_com();
        processes.refresh();
        processes
    });
    let gpus = watch_gpus();
    let mut sys = System::new()?;
    sys.refresh_cpu_all();
    let mut processes = loader.join().expect("프로세스 정보 스레드");
    std::thread::sleep(sysinfo::MINIMUM_CPU_UPDATE_INTERVAL);
    let mut networks = Networks::new_with_refreshed_list()?;
    let mut disks = find_disks();
    let physical = System::physical_core_count().ok();
    let mut last = Instant::now();
    loop {
        sys.refresh_cpu_all();
        sys.refresh_memory();
        networks.refresh(true);
        let procs = processes.refresh();
        let seconds = last.elapsed().as_secs_f32().max(0.1);
        last = Instant::now();
        // SAFETY: 정수만 있는 구조체이고 크기를 정확히 넘긴다.
        let info = unsafe {
            let mut info: PERFORMANCE_INFORMATION = zeroed();
            K32GetPerformanceInfo(&mut info, size_of::<PERFORMANCE_INFORMATION>() as u32);
            info
        };
        let pages = |n: usize| human_size((n * info.PageSize) as u64);

        let cpu = sys.global_cpu_usage();
        let uptime = System::uptime().unwrap_or(0);
        let mut facts = vec![("논리 프로세서", sys.cpus().len().to_string())];
        if let Some(n) = physical {
            facts.insert(0, ("코어", n.to_string()));
        }
        let first = sys.cpus().first();
        let mut metrics = vec![Metric {
            title: "CPU".into(),
            model: first.map_or(String::new(), |c| c.brand().trim().to_owned()),
            summary: percent(cpu),
            color: Color32::from_rgb(76, 194, 255),
            charts: vec![Chart {
                label: "이용률",
                max: Some(100.0),
                values: vec![cpu],
                unit: percent,
            }],
            live: vec![
                ("이용률", percent(cpu)),
                ("속도", first.map_or(String::new(), |c| format!("{:.2} GHz", c.frequency() as f32 / 1000.0))),
                ("프로세스", info.ProcessCount.to_string()),
                ("스레드", info.ThreadCount.to_string()),
                ("핸들", info.HandleCount.to_string()),
                (
                    "작동 시간",
                    format!(
                        "{}:{:02}:{:02}:{:02}",
                        uptime / 86400,
                        uptime / 3600 % 24,
                        uptime / 60 % 60,
                        uptime % 60
                    ),
                ),
            ],
            facts,
        }];

        let (used, total) = (sys.used_memory(), sys.total_memory());
        let memory = used as f32 / total.max(1) as f32 * 100.0;
        metrics.push(Metric {
            title: "메모리".into(),
            model: human_size(total),
            summary: format!("{} / {} ({memory:.0}%)", human_size(used), human_size(total)),
            color: Color32::from_rgb(180, 130, 255),
            charts: vec![Chart {
                label: "메모리 사용량",
                max: Some(100.0),
                values: vec![memory],
                unit: percent,
            }],
            live: vec![
                ("사용 중", human_size(used)),
                ("사용 가능", pages(info.PhysicalAvailable)),
                ("커밋됨", format!("{} / {}", pages(info.CommitTotal), pages(info.CommitLimit))),
                ("캐시됨", pages(info.SystemCache)),
                ("페이징 풀", pages(info.KernelPaged)),
                ("비페이징 풀", pages(info.KernelNonpaged)),
            ],
            facts: vec![],
        });

        let mut busiest = 0.0f32;
        for disk in &mut disks {
            let (metric, active) = disk_metric(disk);
            busiest = busiest.max(active);
            metrics.push(metric);
        }

        let mut names: Vec<_> = networks
            .iter()
            .filter(|(_, n)| {
                matches!(n.operational_state(), InterfaceOperationalState::Up)
                    && n.ip_networks().iter().any(|ip| !ip.addr.is_loopback())
            })
            .collect();
        names.sort_by_key(|(name, _)| *name);
        for (name, n) in names {
            let bits = |bytes: u64| bytes as f32 * 8.0 / seconds;
            let (received, sent) = (bits(n.received()), bits(n.transmitted()));
            let ips = |v4: bool| {
                let list: Vec<_> = n
                    .ip_networks()
                    .iter()
                    .filter(|ip| ip.addr.is_ipv4() == v4)
                    .map(|ip| ip.addr.to_string())
                    .collect();
                list.join("\n")
            };
            let mut facts = vec![("MAC 주소", n.mac_address().to_string())];
            if let Some(speed) = n.receive_link_speed() {
                facts.push(("링크 속도", bit_rate(speed as f32)));
            }
            for (label, list) in [("IPv4 주소", ips(true)), ("IPv6 주소", ips(false))] {
                if !list.is_empty() {
                    facts.push((label, list));
                }
            }
            metrics.push(Metric {
                title: name.to_string_lossy().into_owned(),
                model: String::new(),
                summary: format!("보냄 {}  받음 {}", bit_rate(sent), bit_rate(received)),
                color: Color32::from_rgb(232, 152, 80),
                charts: vec![Chart {
                    label: "처리량 (받기 + 보내기)",
                    max: None,
                    values: vec![received + sent],
                    unit: bit_rate,
                }],
                live: vec![
                    ("보내기", bit_rate(sent)),
                    ("받기", bit_rate(received)),
                    ("보낸 양(부팅 후)", human_size(n.total_transmitted())),
                    ("받은 양(부팅 후)", human_size(n.total_received())),
                ],
                facts,
            });
        }

        for (i, gpu) in gpus.lock().unwrap().iter().enumerate() {
            let usage = gpu.usage;
            metrics.push(Metric {
                title: format!("GPU {i}"),
                model: gpu.model.clone(),
                summary: percent(usage),
                color: Color32::from_rgb(90, 160, 250),
                charts: vec![Chart {
                    label: "이용률",
                    max: Some(100.0),
                    values: vec![usage],
                    unit: percent,
                }],
                live: vec![("이용률", percent(usage))],
                facts: gpu
                    .memory
                    .map(|m| ("전용 GPU 메모리", human_size(m)))
                    .into_iter()
                    .collect(),
            });
        }

        // 창이 닫히면 보내기가 실패하고, 창이 숨겨져 있으면 여기서 기다린다.
        if tx.send(Snapshot { procs, cpu, memory, disk: busiest, metrics }).is_err() {
            return Ok(());
        }
        ctx.request_repaint();
        if cfg!(test) {
            return Ok(());
        }
        std::thread::sleep(Duration::from_secs(1));
    }
}

#[test]
fn reads_every_process_with_path_icon_and_description() {
    let ctx = egui::Context::default();
    let procs = Processes::new(ctx).refresh();
    let me = procs.iter().find(|p| p.pid == std::process::id()).unwrap();
    assert!(me.memory > 0 && me.threads > 0 && me.app.key.ends_with(".exe"));
    let system = procs.iter().find(|p| p.pid == 4).unwrap();
    assert!(system.name == "System" && system.app.system && system.threads > 0);
    // 권한 없이는 열 수 없는 프로세스도 경로와 메모리를 읽는다.
    let lsass = procs.iter().find(|p| p.name.eq_ignore_ascii_case("lsass.exe")).unwrap();
    assert!(lsass.memory > 0 && lsass.app.key.to_lowercase().ends_with("system32\\lsass.exe"));
    let explorer = format!("{}\\explorer.exe", std::env::var("SystemRoot").unwrap());
    assert!(file_description(&explorer).is_some());
    let icon = load_icon(&explorer).unwrap();
    assert!(icon.pixels().iter().any(|p| p.a() == 255) && icon.pixels().iter().any(|p| p.a() == 0));
}

#[test]
fn first_snapshot_has_real_values() {
    let (tx, rx) = mpsc::sync_channel(1);
    let start = Instant::now();
    run(tx, egui::Context::default()).unwrap();
    println!("첫 화면까지 {} ms", start.elapsed().as_millis());
    let first = rx.recv().unwrap();
    assert!(first.cpu < 100.0 && first.memory > 0.0 && first.memory < 100.0);
    let titles: Vec<_> = first.metrics.iter().map(|m| m.title.as_str()).collect();
    assert_eq!(titles[..2], ["CPU", "메모리"]);
    assert!(titles.iter().any(|t| t.starts_with("디스크 ") && t.contains("C:")));
}

#[test]
fn terminate_only_the_matching_process() {
    let mut child = std::process::Command::new("ping")
        .args(["-n", "30", "127.0.0.1"])
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let start = sample_processes().iter().find(|p| p.pid == child.id()).unwrap().start;
    assert_eq!(terminate(child.id(), start + 1), Ok(false));
    assert!(child.try_wait().unwrap().is_none());
    assert_eq!(terminate(child.id(), start), Ok(true));
    assert_eq!(child.wait().unwrap().code(), Some(1));
}
