//! 윈도우 셸(COM) 호출: 압축 프로그램 메뉴, 미리보기 그림, 끌어다 놓기.

use eframe::egui::{self, Color32, ColorImage, TextureHandle};
use std::{
    collections::{HashMap, HashSet},
    os::windows::ffi::OsStringExt,
    path::{Component, Path, PathBuf},
    sync::{Arc, Condvar, Mutex, mpsc},
};
use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, POINT, POINTL, SIZE, WPARAM},
        Graphics::Gdi::*,
        System::{
            Com::{
                COINIT_APARTMENTTHREADED, CoInitializeEx, DVASPECT_CONTENT, FORMATETC, IDataObject,
                TYMED_HGLOBAL,
            },
            Ole::*,
            SystemServices::{MK_CONTROL, MK_SHIFT, MODIFIERKEYS_FLAGS},
        },
        UI::{Shell::Common::ITEMIDLIST, Shell::*, WindowsAndMessaging::*},
    },
    core::{GUID, HSTRING, Interface, PCSTR, PCWSTR, PWSTR, Ref, Result, implement},
};

/// 여러 파일을 한꺼번에 다루는 셸 개체(우클릭 메뉴, 끌기 데이터)를 얻는다.
fn handler<T: Interface>(paths: &[PathBuf], id: &GUID) -> Result<T> {
    struct Pidl(*mut ITEMIDLIST);
    impl Drop for Pidl {
        fn drop(&mut self) {
            // SAFETY: SHParseDisplayName이 준 포인터이고 한 번만 해제한다.
            unsafe { ILFree(Some(self.0)) }
        }
    }
    let mut pidls = Vec::new();
    for path in paths {
        let mut pidl = std::ptr::null_mut();
        // SAFETY: 이름은 NUL로 끝나고, 성공했을 때만 pidl을 쓴다.
        unsafe { SHParseDisplayName(&HSTRING::from(path.as_os_str()), None, &mut pidl, 0, None)? };
        pidls.push(Pidl(pidl));
    }
    let list: Vec<*const ITEMIDLIST> = pidls.iter().map(|p| p.0 as _).collect();
    // SAFETY: list의 포인터는 pidls가 살아 있는 동안 유효하다.
    unsafe { SHCreateShellItemArrayFromIDLists(&list)?.BindToHandler(None, id) }
}

// ---------- 압축 풀기 ----------

/// 여는 데 시간이 걸리는 우클릭 메뉴를 압축 파일에만 불러온다.
pub fn is_archive(path: &Path) -> bool {
    const ARCHIVES: [&str; 22] = [
        "zip", "7z", "rar", "alz", "egg", "tar", "gz", "tgz", "bz2", "tbz", "tbz2", "xz", "txz", "zst",
        "lzh", "lha", "cab", "iso", "arj", "z", "jar", "zipx",
    ];
    let extension = path.extension().unwrap_or_default().to_string_lossy().to_lowercase();
    ARCHIVES.contains(&extension.as_str())
}

/// 설치된 압축 프로그램이 윈도우 우클릭 메뉴에 등록한 압축 풀기 항목.
/// 처음 불러올 때는 몇 초 걸릴 수 있어 따로 만든 스레드가 메뉴를 갖고 있는다.
pub struct Extract {
    /// 아직 불러오는 중이면 None.
    pub items: Option<Vec<(String, u32)>>,
    rx: mpsc::Receiver<Vec<(String, u32)>>,
    run: mpsc::Sender<(u32, mpsc::Sender<std::result::Result<(), String>>)>,
}

impl Extract {
    pub fn start(ctx: &egui::Context, hwnd: HWND, paths: Vec<PathBuf>) -> Self {
        let (tx, rx) = mpsc::channel();
        let (run, runs) = mpsc::channel::<(u32, mpsc::Sender<_>)>();
        let (ctx, owner) = (ctx.clone(), hwnd.0 as isize);
        std::thread::spawn(move || {
            // SAFETY: 이 스레드의 첫 COM 호출이다.
            _ = unsafe { OleInitialize(None) };
            let menu = ExtractMenu::load(&paths);
            _ = tx.send(menu.as_ref().map(|m| m.items.clone()).unwrap_or_default());
            ctx.request_repaint();
            // 메뉴에서 고르지 않고 Extract가 사라지면 recv가 실패해 스레드가 끝난다.
            if let (Ok(menu), Ok((id, done))) = (menu, runs.recv()) {
                let dir = paths[0].parent().unwrap_or(Path::new(""));
                _ = done.send(menu.run(HWND(owner as _), id, dir).map_err(|e| e.message()));
                ctx.request_repaint();
            }
        });
        Self { items: None, rx, run }
    }

    pub fn update(&mut self) {
        if let Ok(items) = self.rx.try_recv() {
            self.items = Some(items);
        }
    }

    /// 끝나면 결과를 done으로 보낸다.
    pub fn run(self, id: u32, done: mpsc::Sender<std::result::Result<(), String>>) {
        _ = self.run.send((id, done));
    }
}

struct ExtractMenu {
    menu: IContextMenu,
    handle: HMENU,
    items: Vec<(String, u32)>,
}

impl Drop for ExtractMenu {
    fn drop(&mut self) {
        // SAFETY: load에서 만든 메뉴이고 한 번만 해제한다.
        _ = unsafe { DestroyMenu(self.handle) };
    }
}

const FIRST_ID: u32 = 1;

impl ExtractMenu {
    fn load(paths: &[PathBuf]) -> Result<Self> {
        let menu: IContextMenu = handler(paths, &BHID_SFUIObject)?;
        // SAFETY: 새 메뉴의 소유권은 바로 Self로 넘어간다.
        let mut this = Self { menu, handle: unsafe { CreatePopupMenu()? }, items: Vec::new() };
        // SAFETY: 방금 만든 메뉴에 항목을 채운다.
        unsafe { this.menu.QueryContextMenu(this.handle, 0, FIRST_ID, 0x7FFF, CMF_NORMAL).ok()? };
        this.collect(this.handle);
        Ok(this)
    }

    fn collect(&mut self, menu: HMENU) {
        // SAFETY: menu는 self.handle이거나 그 하위 메뉴이고, 글자 버퍼의 길이를 함께 넘긴다.
        unsafe {
            for i in 0..GetMenuItemCount(Some(menu)).max(0) as u32 {
                let mut text = [0u16; 512];
                let mut info = MENUITEMINFOW {
                    cbSize: size_of::<MENUITEMINFOW>() as u32,
                    fMask: MIIM_STRING | MIIM_ID | MIIM_SUBMENU | MIIM_STATE,
                    dwTypeData: PWSTR(text.as_mut_ptr()),
                    cch: text.len() as u32,
                    ..Default::default()
                };
                if GetMenuItemInfoW(menu, i, true, &mut info).is_err() {
                    continue;
                }
                if !info.hSubMenu.is_invalid() {
                    // 7-Zip처럼 하위 메뉴를 펼칠 때 항목을 채우는 프로그램이 있다.
                    if let Ok(menu2) = self.menu.cast::<IContextMenu2>() {
                        let (w, l) = (WPARAM(info.hSubMenu.0 as usize), LPARAM(i as isize));
                        _ = menu2.HandleMenuMsg(WM_INITMENUPOPUP, w, l);
                    }
                    self.collect(info.hSubMenu);
                    continue;
                }
                let label = clean_label(&String::from_utf16_lossy(&text[..info.cch as usize]));
                let enabled = info.fState.0 & MFS_DISABLED.0 == 0;
                // 반디집은 사용자와 PC 양쪽에 등록되어 같은 항목이 두 번 나온다.
                let new = self.items.iter().all(|i| i.0 != label);
                if enabled && new && info.wID >= FIRST_ID && is_extract(&label) {
                    self.items.push((label, info.wID));
                }
            }
        }
    }

    fn run(&self, hwnd: HWND, id: u32, dir: &Path) -> Result<()> {
        let dir = HSTRING::from(dir.as_os_str());
        let verb = (id - FIRST_ID) as usize;
        let info = CMINVOKECOMMANDINFOEX {
            cbSize: size_of::<CMINVOKECOMMANDINFOEX>() as u32,
            fMask: SEE_MASK_UNICODE, // CMIC_MASK_UNICODE와 같은 값
            hwnd,
            lpVerb: PCSTR(verb as _),
            lpVerbW: PCWSTR(verb as _),
            lpDirectoryW: PCWSTR(dir.as_ptr()),
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        // SAFETY: cbSize로 확장 구조체임을 알리고, 문자열은 호출이 끝날 때까지 살아 있다.
        unsafe { self.menu.InvokeCommand(&info as *const _ as _) }
    }
}

/// "여기에 풀기(&X)\tCtrl+E" → "여기에 풀기"
fn clean_label(raw: &str) -> String {
    let mut text = raw.split('\t').next().unwrap_or_default().to_owned();
    if let Some(at) = text.find("(&")
        && let Some(end) = text[at..].find(')')
    {
        text.replace_range(at..at + end + 1, "");
    }
    text.replace("&&", "\0").replace('&', "").replace('\0', "&").trim().to_owned()
}

fn is_extract(label: &str) -> bool {
    let label = label.to_lowercase();
    ["풀기", "풀어", "압축 해제", "extract", "unzip", "decompress", "unpack"].iter().any(|w| label.contains(w))
}

// ---------- 미리보기 그림 ----------

const MAX_THUMBS: usize = 300;

/// (경로, 수정 시각, 픽셀 크기). 내용이 바뀐 파일은 수정 시각이 달라 새로 읽는다.
pub type ThumbKey = (PathBuf, u64, i32);

/// (읽을 파일, 읽는 중인 파일)
type Queue = Arc<(Mutex<(Vec<ThumbKey>, HashSet<ThumbKey>)>, Condvar)>;

pub struct Thumbs {
    /// 지금 화면에 필요한 그림만 들어 있다. 스크롤해서 지나간 파일은 읽지 않는다.
    queue: Queue,
    rx: mpsc::Receiver<(ThumbKey, Option<ColorImage>)>,
    /// 그림을 만들 수 없는 파일이면 None.
    cache: HashMap<ThumbKey, Option<TextureHandle>>,
}

impl Thumbs {
    pub fn new(ctx: &egui::Context) -> Self {
        let queue = Queue::default();
        let (tx, rx) = mpsc::channel();
        for _ in 0..3 {
            let (queue, tx, ctx) = (queue.clone(), tx.clone(), ctx.clone());
            std::thread::spawn(move || {
                // SAFETY: 이 스레드의 첫 COM 호출이다. 스레드는 프로그램이 끝날 때까지 산다.
                _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
                loop {
                    let key = {
                        let mut wanted = queue.0.lock().unwrap();
                        loop {
                            match wanted.0.pop() {
                                Some(key) => {
                                    wanted.1.insert(key.clone());
                                    break key;
                                }
                                None => wanted = queue.1.wait(wanted).unwrap(),
                            }
                        }
                    };
                    let image = thumbnail(&key.0, key.2).ok();
                    if tx.send((key.clone(), image)).is_err() {
                        return;
                    }
                    queue.0.lock().unwrap().1.remove(&key);
                    ctx.request_repaint();
                }
            });
        }
        Self { queue, rx, cache: HashMap::new() }
    }

    /// 보이는 파일의 그림을 요청하고, 준비된 그림을 받는다.
    pub fn update(&mut self, ctx: &egui::Context, visible: Vec<ThumbKey>) {
        for (key, image) in self.rx.try_iter() {
            let texture = image.map(|i| ctx.load_texture("thumbnail", i, Default::default()));
            self.cache.insert(key, texture);
        }
        if self.cache.len() > MAX_THUMBS {
            let keep: HashSet<_> = visible.iter().collect();
            self.cache.retain(|key, _| keep.contains(key));
        }
        let mut queue = self.queue.0.lock().unwrap();
        // 뒤에서부터 꺼내므로 뒤집어야 화면 위쪽이 먼저 나온다.
        let missing = |k: &ThumbKey| !self.cache.contains_key(k) && !queue.1.contains(k);
        let wanted: Vec<_> = visible.into_iter().rev().filter(missing).collect();
        let any = !wanted.is_empty();
        queue.0 = wanted;
        drop(queue);
        if any {
            self.queue.1.notify_all();
        }
    }

    /// 맞는 크기가 아직 없으면 다른 크기라도 돌려줘서, 확대할 때 그림이 깜빡이지 않게 한다.
    pub fn get(&self, key: &ThumbKey) -> Option<&TextureHandle> {
        let sizes = [key.2, 256, 96, 32];
        sizes.iter().find_map(|&px| self.cache.get(&(key.0.clone(), key.1, px))?.as_ref())
    }
}

/// 사진·동영상은 내용, 나머지는 파일 아이콘. 탐색기와 같은 그림이다.
fn thumbnail(path: &Path, pixels: i32) -> Result<ColorImage> {
    struct Bitmap(HBITMAP);
    impl Drop for Bitmap {
        fn drop(&mut self) {
            // SAFETY: GetImage가 소유권을 넘긴 비트맵이고 한 번만 해제한다.
            _ = unsafe { DeleteObject(self.0.into()) };
        }
    }
    let size = SIZE { cx: pixels, cy: pixels };
    // SAFETY: 버퍼 크기는 비트맵에서 읽은 너비와 높이로 정하고, DC는 바로 해제한다.
    unsafe {
        let factory: IShellItemImageFactory =
            SHCreateItemFromParsingName(&HSTRING::from(path.as_os_str()), None)?;
        let bitmap = Bitmap(factory.GetImage(size, SIIGBF_RESIZETOFIT)?);
        let mut info = BITMAP::default();
        GetObjectW(bitmap.0.into(), size_of::<BITMAP>() as i32, Some(&mut info as *mut _ as _));
        let (width, height) = (info.bmWidth, info.bmHeight.abs());
        let mut pixels = vec![[0u8; 4]; (width * height) as usize];
        let mut format = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height, // 위에서 아래로
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            },
            ..Default::default()
        };
        let dc = GetDC(None);
        let lines = GetDIBits(
            dc,
            bitmap.0,
            0,
            height as u32,
            Some(pixels.as_mut_ptr() as _),
            &mut format,
            DIB_RGB_COLORS,
        );
        ReleaseDC(None, dc);
        if lines == 0 {
            return Err(windows::core::Error::from_thread());
        }
        // 투명도가 없는 그림은 알파가 모두 0으로 온다.
        let opaque = pixels.iter().all(|p| p[3] == 0);
        let color = |&[b, g, r, a]: &[u8; 4]| {
            Color32::from_rgba_premultiplied(r, g, b, if opaque { 255 } else { a })
        };
        Ok(ColorImage::new([width as usize, height as usize], pixels.iter().map(color).collect()))
    }
}

// ---------- 끌어다 놓기 ----------

pub struct Dropped {
    pub paths: Vec<PathBuf>,
    pub to: PathBuf,
    pub moving: bool,
}

/// 화면과 윈도우의 끌어다 놓기 처리기가 함께 쓰는 상태.
#[derive(Default)]
pub struct DropState {
    /// 파일을 놓을 수 있는 폴더들의 위치 (창 안쪽 픽셀).
    pub zones: Vec<(egui::Rect, PathBuf)>,
    /// 폴더가 아닌 곳에 놓으면 가는 곳.
    pub current: Option<PathBuf>,
    pub hover: Option<PathBuf>,
    pub dropped: Vec<Dropped>,
}

/// 복사(false)와 이동(true) 중 무엇을 할지. 탐색기처럼 같은 드라이브면 이동한다. 할 일이 없으면 None.
fn choose(paths: &[PathBuf], to: &Path, keys: MODIFIERKEYS_FLAGS, allowed: DROPEFFECT) -> Option<bool> {
    // 폴더를 자기 자신이나 자기 안으로 옮길 수 없다.
    if paths.is_empty() || paths.iter().any(|p| to.starts_with(p)) {
        return None;
    }
    let drive = |p: &Path| match p.components().next() {
        Some(Component::Prefix(prefix)) => prefix.as_os_str().to_ascii_lowercase(),
        _ => Default::default(),
    };
    let (can_copy, can_move) =
        (allowed.contains(DROPEFFECT_COPY), allowed.contains(DROPEFFECT_MOVE));
    let moving = if keys.contains(MK_CONTROL) {
        false
    } else {
        keys.contains(MK_SHIFT) || paths.iter().all(|p| drive(p) == drive(to))
    };
    let moving = if moving { can_move } else { !can_copy };
    if !can_copy && !can_move || moving && paths.iter().all(|p| p.parent() == Some(to)) {
        return None;
    }
    Some(moving)
}

fn dropped_paths(data: &IDataObject) -> Vec<PathBuf> {
    let format = FORMATETC {
        cfFormat: CF_HDROP.0,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    };
    // SAFETY: CF_HDROP으로 받은 전역 메모리는 HDROP이고, 다 읽은 뒤 해제한다.
    unsafe {
        let Ok(mut medium) = data.GetData(&format) else { return Vec::new() };
        let drop = HDROP(medium.u.hGlobal.0);
        let paths = (0..DragQueryFileW(drop, u32::MAX, None))
            .map(|i| {
                let mut name = vec![0; DragQueryFileW(drop, i, None) as usize + 1];
                let len = DragQueryFileW(drop, i, Some(&mut name)) as usize;
                std::ffi::OsString::from_wide(&name[..len]).into()
            })
            .collect();
        ReleaseStgMedium(&mut medium);
        paths
    }
}

#[implement(IDropTarget)]
struct Target {
    hwnd: HWND,
    ctx: egui::Context,
    state: Arc<Mutex<DropState>>,
    paths: Mutex<Vec<PathBuf>>,
}

impl Target {
    fn find(&self, keys: MODIFIERKEYS_FLAGS, pt: &POINTL, allowed: DROPEFFECT) -> Option<(PathBuf, bool)> {
        let mut point = POINT { x: pt.x, y: pt.y };
        // SAFETY: 창이 살아 있는 동안만 불린다.
        _ = unsafe { ScreenToClient(self.hwnd, &mut point) };
        let pos = egui::pos2(point.x as f32, point.y as f32);
        let mut state = self.state.lock().unwrap();
        let zone = state.zones.iter().find(|z| z.0.contains(pos)).map(|z| z.1.clone());
        let found = zone.or(state.current.clone()).and_then(|to| {
            let moving = choose(&self.paths.lock().unwrap(), &to, keys, allowed)?;
            Some((to, moving))
        });
        let hover = found.as_ref().map(|f| f.0.clone());
        if state.hover != hover {
            state.hover = hover;
            self.ctx.request_repaint();
        }
        found
    }

    /// SAFETY: effect는 OLE가 넘긴 유효한 포인터여야 한다.
    unsafe fn show(&self, keys: MODIFIERKEYS_FLAGS, pt: &POINTL, effect: *mut DROPEFFECT) {
        unsafe {
            *effect = match self.find(keys, pt, *effect) {
                Some((_, true)) => DROPEFFECT_MOVE,
                Some((_, false)) => DROPEFFECT_COPY,
                None => DROPEFFECT_NONE,
            }
        }
    }
}

impl IDropTarget_Impl for Target_Impl {
    fn DragEnter(&self, data: Ref<IDataObject>, keys: MODIFIERKEYS_FLAGS, pt: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
        *self.paths.lock().unwrap() = data.as_ref().map(dropped_paths).unwrap_or_default();
        // SAFETY: OLE가 넘긴 포인터다.
        unsafe { self.show(keys, pt, effect) };
        Ok(())
    }

    fn DragOver(&self, keys: MODIFIERKEYS_FLAGS, pt: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
        // SAFETY: OLE가 넘긴 포인터다.
        unsafe { self.show(keys, pt, effect) };
        Ok(())
    }

    fn DragLeave(&self) -> Result<()> {
        self.state.lock().unwrap().hover = None;
        self.ctx.request_repaint();
        Ok(())
    }

    fn Drop(&self, data: Ref<IDataObject>, keys: MODIFIERKEYS_FLAGS, pt: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
        *self.paths.lock().unwrap() = data.as_ref().map(dropped_paths).unwrap_or_default();
        // SAFETY: OLE가 넘긴 포인터다.
        let found = self.find(keys, pt, unsafe { *effect });
        let moving = found.as_ref().is_some_and(|f| f.1);
        // 이동은 우리가 끝내므로 MOVE라고 답하면 안 된다. 그러면 보낸 쪽이 원본을 지운다.
        let answer = if found.is_some() && !moving { DROPEFFECT_COPY } else { DROPEFFECT_NONE };
        // SAFETY: OLE가 넘긴 포인터다.
        unsafe { *effect = answer };
        let paths = std::mem::take(&mut *self.paths.lock().unwrap());
        if let Some((to, moving)) = found {
            // 압축 프로그램은 끌어온 파일을 임시 폴더에 풀고, 여기서 돌아가면 바로 지우기도 한다.
            if paths.iter().any(|p| p.starts_with(std::env::temp_dir())) {
                let (func, flags) = crate::transfer_flags(&paths, &to, moving);
                _ = crate::shell_op(self.hwnd.0 as isize, func, &paths, Some(&to), flags);
            } else {
                self.state.lock().unwrap().dropped.push(Dropped { paths, to, moving });
            }
        }
        self.state.lock().unwrap().hover = None;
        self.ctx.request_repaint();
        Ok(())
    }
}

/// UI 스레드에서 한 번 부른다.
pub fn accept_drops(hwnd: HWND, ctx: &egui::Context, state: &Arc<Mutex<DropState>>) -> Result<()> {
    let target: IDropTarget =
        Target { hwnd, ctx: ctx.clone(), state: state.clone(), paths: Default::default() }.into();
    // SAFETY: 창을 만든 스레드에서 부르고, 등록하면 OLE가 target의 참조를 갖는다.
    unsafe {
        OleInitialize(None)?;
        RegisterDragDrop(hwnd, &target)
    }
}

/// 파일을 끌기 시작한다. 놓거나 취소할 때까지 돌아오지 않는다.
pub fn drag(hwnd: HWND, paths: &[PathBuf]) -> Result<()> {
    let data: IDataObject = handler(paths, &BHID_DataObject)?;
    let effects = DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK;
    // SAFETY: UI 스레드에서 부르고 data는 끝날 때까지 살아 있다.
    unsafe {
        let result = SHDoDragDrop(Some(hwnd), &data, None, effects);
        // 단추를 뗀 것을 OLE가 가져가서, 알려 주지 않으면 화면은 계속 누른 줄 안다.
        _ = PostMessageW(Some(hwnd), WM_LBUTTONUP, WPARAM(0), LPARAM(0));
        result.map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rust-shell-{name}-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn labels_lose_shortcuts_and_only_extraction_is_kept() {
        assert_eq!(clean_label("여기에 풀기(&X)\tCtrl+E"), "여기에 풀기");
        assert_eq!(clean_label("Extract &Here"), "Extract Here");
        assert_eq!(clean_label("R&&D"), "R&D");
        assert!(is_extract("Extract to \"a\\\"") && is_extract("알아서 풀기"));
        assert!(!is_extract("압축하기") && !is_extract("속성"));
    }

    #[test]
    fn drop_rules_match_explorer() {
        let paths = [PathBuf::from("C:\\a\\x.txt")];
        let both = DROPEFFECT_COPY | DROPEFFECT_MOVE;
        let none = MODIFIERKEYS_FLAGS(0);
        let to = |p: &str, keys, allowed| choose(&paths, Path::new(p), keys, allowed);
        assert_eq!(to("C:\\b", none, both), Some(true));
        assert_eq!(to("c:\\b", none, both), Some(true));
        assert_eq!(to("D:\\b", none, both), Some(false));
        assert_eq!(to("D:\\b", MK_SHIFT, both), Some(true));
        assert_eq!(to("C:\\b", MK_CONTROL, both), Some(false));
        assert_eq!(to("C:\\b", none, DROPEFFECT_COPY), Some(false));
        assert_eq!(to("C:\\b", none, DROPEFFECT_LINK), None);
        assert_eq!(to("C:\\a", none, both), None); // 제자리
        assert_eq!(to("C:\\a", MK_CONTROL, both), Some(false));
        let folder = [PathBuf::from("C:\\a")];
        assert_eq!(choose(&folder, Path::new("C:\\a\\b"), none, both), None);
        assert_eq!(choose(&[], Path::new("C:\\a"), none, both), None);
    }

    #[test]
    fn shell_gives_thumbnails_and_drag_data() {
        // SAFETY: 시험 스레드의 첫 COM 호출이다.
        _ = unsafe { OleInitialize(None) };
        let dir = temp("thumb");
        let red = dir.join("빨강.png");
        fs::write(&red, include_bytes!("../../../assets/explorer.png")).unwrap();
        let image = thumbnail(&red, 96).unwrap();
        assert!(image.width() > 16 && image.height() > 16, "{:?}", image.resolution());
        assert!(image.pixels().iter().any(|p| p.r() > 200 && p.b() < 120), "노란 폴더 그림");
        assert!(thumbnail(&dir.join("없음.png"), 96).is_err());

        let paths = [red, dir.clone()];
        let data: IDataObject = handler(&paths[..1], &BHID_DataObject).unwrap();
        assert_eq!(dropped_paths(&data), paths[..1]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn dropping_moves_or_copies_and_never_lets_the_source_delete() {
        // SAFETY: 시험 스레드의 첫 COM 호출이다.
        _ = unsafe { OleInitialize(None) };
        let dir = temp("drop");
        let (left, right) = (dir.join("왼쪽"), dir.join("오른쪽"));
        fs::create_dir(&left).unwrap();
        fs::create_dir(&right).unwrap();
        let file = dir.join("a.txt");
        fs::write(&file, "x").unwrap();
        let area = |x: f32| egui::Rect::from_min_size(egui::pos2(x, 0.0), egui::Vec2::splat(10.0));
        let state = Arc::new(Mutex::new(DropState {
            zones: vec![(area(0.0), left.clone()), (area(20.0), right.clone())],
            ..Default::default()
        }));
        let target: IDropTarget = Target {
            hwnd: HWND::default(),
            ctx: Default::default(),
            state: state.clone(),
            paths: Default::default(),
        }
        .into();
        let data: IDataObject = handler(std::slice::from_ref(&file), &BHID_DataObject).unwrap();
        let drop = |x, keys| {
            let (at, all) = (POINTL { x, y: 5 }, DROPEFFECT_COPY | DROPEFFECT_MOVE);
            let (mut shown, mut done) = (all, all);
            // SAFETY: 모두 지역 변수를 가리킨다.
            unsafe {
                target.DragEnter(&data, keys, at, &mut shown).unwrap();
                target.Drop(&data, keys, at, &mut done).unwrap();
            }
            (shown, done)
        };
        let none = MODIFIERKEYS_FLAGS(0);
        assert_eq!(drop(15, none), (DROPEFFECT_NONE, DROPEFFECT_NONE)); // 놓을 곳이 아니다.
        assert!(file.exists());
        assert_eq!(drop(5, MK_CONTROL), (DROPEFFECT_COPY, DROPEFFECT_COPY));
        assert!(file.exists() && left.join("a.txt").exists());
        assert_eq!(drop(25, none), (DROPEFFECT_MOVE, DROPEFFECT_NONE));
        assert!(!file.exists() && right.join("a.txt").exists());
        assert!(state.lock().unwrap().hover.is_none());
        fs::remove_dir_all(dir).unwrap();
    }
    /// cargo test --release --bin explorer -- --ignored --nocapture archive
    #[test]
    #[ignore = "설치된 압축 프로그램에 따라 결과가 다르다"]
    fn archive_menu_lists_installed_programs() {
        // SAFETY: 시험 스레드의 첫 COM 호출이다.
        _ = unsafe { OleInitialize(None) };
        let dir = temp("archive");
        let zip = dir.join("시험.zip");
        fs::write(dir.join("안.txt"), "x").unwrap();
        let tar = std::process::Command::new("tar").args(["-a", "-cf", "시험.zip", "안.txt"]).current_dir(&dir).status();
        assert!(tar.unwrap().success());
        fs::remove_file(dir.join("안.txt")).unwrap();
        let start = std::time::Instant::now();
        let menu = ExtractMenu::load(&[zip.clone()]).unwrap();
        println!("처음 {:?} {:?}", start.elapsed(), menu.items);
        let start = std::time::Instant::now();
        ExtractMenu::load(&[zip]).unwrap();
        println!("다음 {:?}", start.elapsed());
        let here = menu.items.iter().find(|i| i.0.contains("여기에")).expect("여기에 풀기");
        menu.run(HWND::default(), here.1, &dir).unwrap();
        let start = std::time::Instant::now();
        while !dir.join("안.txt").exists() {
            assert!(start.elapsed().as_secs() < 20, "압축이 풀리지 않음");
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        std::thread::sleep(std::time::Duration::from_secs(1)); // 압축 프로그램이 파일을 놓을 때까지
        fs::remove_dir_all(dir).unwrap();
    }
}
