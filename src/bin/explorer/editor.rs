//! Right-hand pane for viewing and editing the selected text file.

use crate::lang::{t, tf};
use eframe::egui::{self, Color32, text::LayoutJob};
use egui_commonmark::{CommonMarkCache, CommonMarkScrollOptions, CommonMarkViewer};
use egui_extras::syntax_highlighting::{CodeTheme, TokenType, highlight};
use rust_desktop_tools::human_size;
use std::{
    fs,
    io::{Read, Write},
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
    ptr::{null, null_mut},
};
use windows_sys::Win32::Globalization::{
    MB_ERR_INVALID_CHARS, MultiByteToWideChar, WC_NO_BEST_FIT_CHARS, WideCharToMultiByte,
};

// shortcut: reads and lays out the whole file on the UI thread. For larger files, draw only the visible part.
const MAX_SIZE: u64 = 1 << 20;
/// How much of a larger file is shown.
const PART_SIZE: u64 = 1 << 18;
/// Cloud-only files that would start downloading when read (OFFLINE, RECALL_ON_OPEN, RECALL_ON_DATA_ACCESS).
const NOT_LOCAL: u32 = 0x1000 | 0x4_0000 | 0x40_0000;
const CP949: u32 = 949;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Encoding {
    Utf8,
    Utf8Bom,
    Utf16Le,
    Utf16Be,
    /// Encoding used by older Korean Windows programs.
    Cp949,
}

/// None if this is not text.
fn decode(bytes: &[u8]) -> Option<(String, Encoding)> {
    let utf16 = |body: &[u8], unit: fn([u8; 2]) -> u16| {
        let (pairs, rest) = body.as_chunks::<2>();
        let units: Vec<u16> = pairs.iter().map(|p| unit(*p)).collect();
        rest.is_empty().then(|| String::from_utf16(&units).ok())?
    };
    let (text, encoding) = match bytes {
        [0xEF, 0xBB, 0xBF, body @ ..] => (str::from_utf8(body).ok()?.into(), Encoding::Utf8Bom),
        [0xFF, 0xFE, body @ ..] => (utf16(body, u16::from_le_bytes)?, Encoding::Utf16Le),
        [0xFE, 0xFF, body @ ..] => (utf16(body, u16::from_be_bytes)?, Encoding::Utf16Be),
        _ => match str::from_utf8(bytes) {
            Ok(text) => (text.to_owned(), Encoding::Utf8),
            Err(_) => (from_cp949(bytes)?, Encoding::Cp949),
        },
    };
    let binary = |c: char| c.is_control() && !"\t\n\r\u{c}\u{1b}".contains(c);
    (!text.contains(binary)).then_some((text, encoding))
}

/// Decodes the beginning of a file, up to the last complete line if there is one.
fn decode_part(bytes: &[u8]) -> Option<(String, Encoding)> {
    let end = bytes.iter().rposition(|b| *b == b'\n').map_or(bytes.len(), |i| i + 1);
    // The cut may still be inside a character of up to 4 bytes.
    (0..4).find_map(|cut| decode(&bytes[..end.saturating_sub(cut)]))
}

fn is_markdown(path: &Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case("md") || e.eq_ignore_ascii_case("markdown"))
}

fn encode(text: &str, encoding: Encoding) -> Result<Vec<u8>, String> {
    Ok(match encoding {
        Encoding::Utf8 => text.into(),
        Encoding::Utf8Bom => [b"\xEF\xBB\xBF", text.as_bytes()].concat(),
        Encoding::Utf16Le => "\u{FEFF}".encode_utf16().chain(text.encode_utf16()).flat_map(u16::to_le_bytes).collect(),
        Encoding::Utf16Be => "\u{FEFF}".encode_utf16().chain(text.encode_utf16()).flat_map(u16::to_be_bytes).collect(),
        Encoding::Cp949 => to_cp949(text)
            .ok_or(t("The text has characters that this file's encoding (CP949) cannot store, such as emoji"))?,
    })
}

fn from_cp949(bytes: &[u8]) -> Option<String> {
    let len = bytes.len() as i32;
    let call = |out: *mut u16, size| {
        // SAFETY: the input length is passed along, and out is null or writable for size units.
        unsafe { MultiByteToWideChar(CP949, MB_ERR_INVALID_CHARS, bytes.as_ptr(), len, out, size) }
    };
    let mut wide = vec![0; call(null_mut(), 0) as usize];
    call(wide.as_mut_ptr(), wide.len() as i32);
    let text = String::from_utf16(&wide).ok()?;
    // Must round-trip, so that saving leaves the unedited parts unchanged.
    (to_cp949(&text)? == bytes).then_some(text)
}

fn to_cp949(text: &str) -> Option<Vec<u8>> {
    let wide: Vec<u16> = text.encode_utf16().collect();
    if wide.is_empty() {
        return Some(Vec::new());
    }
    let mut lost = 0;
    let mut call = |out: *mut u8, size| {
        // SAFETY: the input length is passed along, and out is null or writable for size bytes.
        unsafe {
            WideCharToMultiByte(CP949, WC_NO_BEST_FIT_CHARS, wide.as_ptr(), wide.len() as i32, out, size, null(), &mut lost)
        }
    };
    let mut bytes = vec![0; call(null_mut(), 0) as usize];
    call(bytes.as_mut_ptr(), bytes.len() as i32);
    (lost == 0 && !bytes.is_empty()).then_some(bytes)
}

fn language(extension: &str) -> &str {
    match extension {
        "cc" | "cxx" | "hxx" | "cs" | "java" | "kt" | "go" | "swift" | "php" | "dart" => "cpp",
        "cjs" | "mts" | "cts" => "js",
        "ps1" | "psm1" | "env" => "sh",
        "ini" | "cfg" | "conf" => "toml",
        "pyw" => "py",
        other => other,
    }
}

fn theme(style: &egui::Style) -> CodeTheme {
    let mut theme = CodeTheme::dark(egui::TextStyle::Monospace.resolve(style).size);
    for (token, color) in [
        (TokenType::Comment, Color32::from_rgb(125, 200, 105)),
        (TokenType::Function, Color32::from_rgb(230, 225, 160)),
        (TokenType::Keyword, Color32::from_rgb(105, 180, 245)),
        (TokenType::StringLiteral, Color32::from_rgb(235, 165, 135)),
        (TokenType::Literal, Color32::WHITE),
        (TokenType::Punctuation, Color32::WHITE),
    ] {
        theme.format_mut(token).color = color;
    }
    theme
}

pub struct Editor {
    pub path: PathBuf,
    /// Line breaks are always \n here and are restored to the original style on save.
    pub text: String,
    saved: String,
    /// File contents as last read or written, to detect changes made by other programs.
    disk: Vec<u8>,
    encoding: Encoding,
    crlf: bool,
    /// True until first drawn. Clears the previous file's cursor, undo history and scroll position.
    fresh: bool,
    /// Full size of a file that is too large to edit. Only its beginning is in text.
    partial: Option<u64>,
    /// Markdown is shown formatted instead of as text.
    preview: bool,
    markdown: CommonMarkCache,
}

#[derive(PartialEq)]
pub enum Click {
    Save,
    Close,
}

impl Editor {
    /// None if the file is not text or unreadable.
    pub fn open(path: PathBuf) -> Option<Self> {
        let meta = fs::metadata(&path).ok()?;
        if !meta.is_file() || meta.file_attributes() & NOT_LOCAL != 0 {
            return None;
        }
        let partial = (meta.len() > MAX_SIZE).then_some(meta.len());
        let mut disk = Vec::new();
        let limit = if partial.is_some() { PART_SIZE } else { u64::MAX };
        fs::File::open(&path).ok()?.take(limit).read_to_end(&mut disk).ok()?;
        let (raw, encoding) = if partial.is_some() { decode_part(&disk)? } else { decode(&disk)? };
        let text = raw.replace("\r\n", "\n");
        // Mixed line breaks are unified to the more common style. Files without any use the Windows style.
        let crlf = (raw.len() - text.len()) * 2 >= text.matches('\n').count();
        let preview = is_markdown(&path);
        let (saved, markdown) = (text.clone(), CommonMarkCache::default());
        Some(Self { path, saved, text, disk, encoding, crlf, fresh: true, partial, preview, markdown })
    }

    pub fn dirty(&self) -> bool {
        self.text != self.saved
    }

    /// Shows new contents when an unedited file changed on disk. False if it can no longer be opened.
    pub fn refresh(&mut self) -> bool {
        if self.dirty() {
            return true;
        }
        let Some(new) = Self::open(self.path.clone()) else { return false };
        if new.disk != self.disk || new.partial != self.partial {
            *self = Self { fresh: self.fresh, preview: self.preview, ..new };
        }
        true
    }

    /// Returns Ok(false) without writing if another program changed the file in the meantime.
    pub fn save(&mut self, overwrite: bool) -> Result<bool, String> {
        // Writing the shown part would cut off the rest of the file.
        if self.partial.is_some() {
            return Ok(true);
        }
        let mut text = self.text.replace("\r\n", "\n");
        if self.crlf {
            text = text.replace('\n', "\r\n");
        }
        let bytes = encode(&text, self.encoding)?;
        if !overwrite && fs::read(&self.path).ok().as_ref() != Some(&self.disk) {
            return Ok(false);
        }
        // fs::write truncates the file first, and cannot write to hidden files.
        let write = || {
            let mut file = fs::OpenOptions::new().write(true).create(true).truncate(false).open(&self.path)?;
            file.write_all(&bytes)?;
            file.set_len(bytes.len() as u64)
        };
        write().map_err(|e| tf("Could not save: {}", &[&e]))?;
        self.disk = bytes;
        self.saved = self.text.clone();
        Ok(true)
    }

    pub fn ui(&mut self, ui: &mut egui::Ui) -> Option<Click> {
        let mut click = None;
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("✕").on_hover_text(t("Close")).clicked() {
                    click = Some(Click::Close);
                }
                let dirty = self.dirty();
                let save = egui::Button::new(t("Save")).frame_when_inactive(dirty);
                if let Some(size) = self.partial {
                    ui.label(tf("First {} of {} (read-only)", &[&human_size(PART_SIZE), &human_size(size)]));
                } else if ui.add_enabled(dirty, save).on_hover_text("Ctrl+S").clicked() {
                    click = Some(Click::Save);
                }
                if is_markdown(&self.path) {
                    let label = if self.preview { t("Show as text") } else { t("Preview") };
                    if ui.button(label).clicked() {
                        self.preview = !self.preview;
                        self.fresh = true;
                        self.markdown = CommonMarkCache::default();
                    }
                }
                let encoding = match self.encoding {
                    Encoding::Utf8 => "UTF-8",
                    Encoding::Utf8Bom => "UTF-8 BOM",
                    Encoding::Utf16Le => "UTF-16 LE",
                    Encoding::Utf16Be => "UTF-16 BE",
                    Encoding::Cp949 => "CP949",
                };
                ui.label(format!("{encoding} · {}", if self.crlf { "CRLF" } else { "LF" }));
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    let name = self.path.file_name().unwrap_or_default().to_string_lossy();
                    let mark = if dirty { "● " } else { "" };
                    ui.add(egui::Label::new(format!("{mark}{name}")).truncate())
                        .on_hover_text(self.path.display().to_string());
                });
            });
        });
        ui.separator();
        if self.preview && is_markdown(&self.path) {
            self.markdown_ui(ui);
        } else {
            self.text_ui(ui);
        }
        click
    }

    fn markdown_ui(&mut self, ui: &mut egui::Ui) {
        // The theme makes all text white, which would hide bold text and links.
        let visuals = ui.visuals_mut();
        visuals.override_text_color = None;
        visuals.widgets.noninteractive.fg_stroke.color = Color32::WHITE;
        visuals.widgets.active.fg_stroke.color = Color32::from_rgb(255, 215, 130);
        visuals.hyperlink_color = Color32::from_rgb(105, 180, 245);
        let id = egui::Id::unique(("markdown", &self.path));
        let options = CommonMarkScrollOptions::default().viewport_cache(true);
        CommonMarkViewer::new().show_scrollable(id, ui, &mut self.markdown, &options, &self.text);
    }

    fn text_ui(&mut self, ui: &mut egui::Ui) {
        let id = egui::Id::unique("editor text");
        let mut scroll = egui::ScrollArea::both().id_salt("editor").auto_shrink(false);
        if std::mem::take(&mut self.fresh) {
            egui::TextEdit::store_state(ui.ctx(), id, Default::default());
            scroll = scroll.scroll_offset(egui::Vec2::ZERO);
        }
        let extension = self.path.extension().unwrap_or_default().to_string_lossy().to_lowercase();
        let theme = theme(ui.style());
        let mut layouter = |ui: &egui::Ui, text: &dyn egui::TextBuffer, _wrap: f32| {
            let mut job: LayoutJob =
                highlight(ui.ctx(), ui.style(), &theme, text.as_str(), language(&extension));
            // Unknown languages come back as a single gray section.
            if let [all] = job.sections.as_mut_slice() {
                all.format.color = Color32::WHITE;
            }
            job.wrap.max_width = f32::INFINITY;
            ui.fonts_mut(|f| f.layout_job(job))
        };
        let font = egui::TextStyle::Monospace.resolve(ui.style());
        let digits = (self.text.matches('\n').count() + 1).to_string().len().max(3);
        let gutter = digits as f32 * ui.fonts_mut(|f| f.glyph_width(&font, '0')) + 16.0;
        scroll.show(ui, |ui| {
            let margin = egui::Margin { left: gutter as i8 + 6, right: 8, top: 2, bottom: 2 };
            // A &str can be selected and copied, but not edited.
            let mut fixed = self.text.as_str();
            let text: &mut dyn egui::TextBuffer = if self.partial.is_some() { &mut fixed } else { &mut self.text };
            let output = egui::TextEdit::multiline(text)
                .id(id)
                .code_editor()
                .frame(egui::Frame::NONE.inner_margin(margin))
                .desired_width(f32::INFINITY)
                .min_size(ui.available_size())
                .layouter(&mut layouter)
                .show(ui);
            // Line numbers stay on the left while scrolling horizontally.
            let clip = ui.clip_rect();
            let area = egui::Rect::from_min_max(clip.min, egui::pos2(clip.left() + gutter, clip.bottom()));
            ui.painter().rect_filled(area, 0.0, ui.visuals().panel_fill);
            let top = clip.top() - output.galley_pos.y;
            let first = output.galley.rows.partition_point(|row| row.rect().bottom() < top);
            for (i, row) in output.galley.rows.iter().enumerate().skip(first) {
                let y = output.galley_pos.y + row.pos.y;
                if y > clip.bottom() {
                    break;
                }
                let pos = egui::pos2(area.right() - 8.0, y);
                let color = Color32::from_gray(190);
                ui.painter().text(pos, egui::Align2::RIGHT_TOP, i + 1, font.clone(), color);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_keeps_encoding_and_line_endings() {
        let path = std::env::temp_dir().join(format!("rust-editor-{}.txt", std::process::id()));
        let cp949 = b"\xB0\xA1\r\n\xB3\xAA\r\n"; // two Korean letters
        let utf16: Vec<u8> = "\u{FEFF}가\n".encode_utf16().flat_map(u16::to_le_bytes).collect();
        let utf16be: Vec<u8> = "\u{FEFF}가\n".encode_utf16().flat_map(u16::to_be_bytes).collect();
        for (bytes, encoding, crlf) in [
            ("가\n나\n".as_bytes(), Encoding::Utf8, false),
            ("\u{FEFF}가\r\n나".as_bytes(), Encoding::Utf8Bom, true),
            (cp949, Encoding::Cp949, true),
            (&utf16, Encoding::Utf16Le, false),
            (&utf16be, Encoding::Utf16Be, false),
            (b"", Encoding::Utf8, true),
        ] {
            fs::write(&path, bytes).unwrap();
            let mut editor = Editor::open(path.clone()).unwrap();
            assert_eq!((editor.encoding, editor.crlf), (encoding, crlf));
            assert!(!editor.text.contains('\r') && !editor.dirty());
            assert_eq!(editor.save(false), Ok(true));
            assert_eq!(fs::read(&path).unwrap(), bytes, "{encoding:?}");
        }
        // Shortened contents must match to the end, and unsupported characters must leave the file untouched.
        fs::write(&path, cp949).unwrap();
        let mut editor = Editor::open(path.clone()).unwrap();
        editor.text = "나".into();
        assert_eq!(editor.save(false), Ok(true));
        assert_eq!(fs::read(&path).unwrap(), b"\xB3\xAA");
        editor.text = "😀".into();
        assert!(editor.save(false).is_err() && editor.dirty());
        assert_eq!(fs::read(&path).unwrap(), b"\xB3\xAA");
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn line_numbers_do_not_cover_the_text() {
        let path = std::env::temp_dir().join(format!("rust-editor-c-{}.rs", std::process::id()));
        fs::write(&path, "fn main() {}\n".repeat(1500)).unwrap();
        let mut editor = Editor::open(path.clone()).unwrap();
        let ctx = egui::Context::default();
        let out = ctx.run_ui(Default::default(), |ui| _ = editor.ui(ui));
        let (mut number_end, mut text_start) = (0.0f32, f32::MAX);
        for shape in out.shapes {
            if let egui::Shape::Text(t) = shape.shape {
                if t.galley.text().starts_with("fn main") {
                    text_start = t.pos.x;
                } else if t.galley.text().parse::<usize>().is_ok() {
                    number_end = number_end.max(t.pos.x + t.galley.size().x);
                }
            }
        }
        assert!(0.0 < number_end && number_end < text_start, "{number_end} {text_start}");
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn outside_changes_are_not_overwritten_and_binary_is_refused() {
        let path = std::env::temp_dir().join(format!("rust-editor-b-{}.txt", std::process::id()));
        fs::write(&path, "one").unwrap();
        let mut editor = Editor::open(path.clone()).unwrap();
        fs::write(&path, "two").unwrap();
        assert!(editor.refresh());
        assert_eq!(editor.text, "two");
        editor.text = "mine".into();
        fs::write(&path, "three").unwrap();
        assert!(editor.refresh());
        assert_eq!(editor.text, "mine");
        assert_eq!(editor.save(false), Ok(false));
        assert_eq!(fs::read(&path).unwrap(), b"three");
        assert_eq!(editor.save(true), Ok(true));
        assert_eq!(fs::read(&path).unwrap(), b"mine");

        for binary in [&b"MZ\0\x01"[..], b"\x89PNG\r\n\x1a\n", b"\xFF\xD8\xFF\xE0"] {
            fs::write(&path, binary).unwrap();
            assert!(Editor::open(path.clone()).is_none(), "{binary:?}");
        }
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn large_files_show_the_beginning_and_are_never_written() {
        let path = std::env::temp_dir().join(format!("rust-editor-l-{}.csv", std::process::id()));
        let text = "이름,값 1,2\r\n".repeat(MAX_SIZE as usize / 12);
        let utf16 = |f: fn(u16) -> [u8; 2]| "\u{FEFF}".encode_utf16().chain(text.encode_utf16()).flat_map(f).collect();
        let one_line = "한".repeat(MAX_SIZE as usize / 2).into_bytes();
        let files: [(Vec<u8>, Encoding); 5] = [
            (text.clone().into_bytes(), Encoding::Utf8),
            (to_cp949(&text).unwrap(), Encoding::Cp949),
            (utf16(u16::to_le_bytes), Encoding::Utf16Le),
            (utf16(u16::to_be_bytes), Encoding::Utf16Be),
            (one_line, Encoding::Utf8),
        ];
        for (bytes, encoding) in files {
            assert!(bytes.len() as u64 > MAX_SIZE);
            fs::write(&path, &bytes).unwrap();
            let mut editor = Editor::open(path.clone()).unwrap();
            assert_eq!((editor.encoding, editor.partial), (encoding, Some(bytes.len() as u64)));
            assert!(editor.text.len() > 100_000);
            // Typing has no effect.
            let ctx = egui::Context::default();
            _ = ctx.run_ui(Default::default(), |ui| _ = editor.ui(ui));
            ctx.memory_mut(|m| m.request_focus(egui::Id::unique("editor text")));
            let events = vec![egui::Event::Text("x".into())];
            _ = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| _ = editor.ui(ui));
            assert!(!editor.dirty());
            for overwrite in [false, true] {
                assert_eq!(editor.save(overwrite), Ok(true));
                assert!(fs::read(&path).unwrap() == bytes);
            }
        }
        let mut binary = vec![b'a'; MAX_SIZE as usize + 1];
        binary[100] = 0;
        fs::write(&path, binary).unwrap();
        assert!(Editor::open(path.clone()).is_none());
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn markdown_is_formatted_until_switched_to_text() {
        let path = std::env::temp_dir().join(format!("rust-editor-m-{}.md", std::process::id()));
        fs::write(&path, "# Title\n\nSome **bold** text\n\n| a | b |\n|---|---|\n| 1 | 2 |\n").unwrap();
        let mut editor = Editor::open(path.clone()).unwrap();
        let ctx = egui::Context::default();
        let raw = |editor: &mut Editor| {
            let out = ctx.run_ui(Default::default(), |ui| _ = editor.ui(ui));
            out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(t) if t.galley.text().contains("# Title")))
        };
        assert!(!raw(&mut editor));
        editor.preview = false;
        assert!(raw(&mut editor));
        fs::remove_file(path).unwrap();
    }
}
