use eframe::egui::{self, Color32, FontData, FontDefinitions, FontFamily, Theme};
use std::{ffi::OsStr, os::windows::ffi::OsStrExt, sync::Arc};

/// NUL-terminated UTF-16 string.
pub fn wide(text: impl AsRef<OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().chain([0]).collect()
}

/// Colors close to the Windows dark theme, white text and the Segoe UI font.
pub fn setup(ctx: &egui::Context) {
    ctx.set_theme(Theme::Dark);
    ctx.style_mut_of(Theme::Dark, |style| {
        let visuals = &mut style.visuals;
        visuals.override_text_color = Some(Color32::WHITE);
        visuals.weak_text_color = Some(Color32::WHITE);
        // Disabled buttons lose their background through frame_when_inactive instead of having faded text.
        visuals.disabled_alpha = 1.0;
        visuals.panel_fill = Color32::from_gray(32);
        visuals.faint_bg_color = Color32::from_gray(40);
        visuals.selection.bg_fill = Color32::from_rgb(0, 90, 158);
        for font in style.text_styles.values_mut() {
            font.size = font.size.max(13.0);
        }
    });
    // egui finds Korean glyphs in the system fonts.
    let windows = std::env::var("SystemRoot").unwrap_or("C:\\Windows".into());
    if let Ok(bytes) = std::fs::read(format!("{windows}\\Fonts\\segoeui.ttf")) {
        let mut fonts = FontDefinitions::default();
        fonts.font_data.insert("segoe".into(), Arc::new(FontData::from_owned(bytes)));
        fonts.families.entry(FontFamily::Proportional).or_default().insert(0, "segoe".into());
        ctx.set_fonts(fonts);
    }
}

pub fn window(title: &str, size: [f32; 2], icon_png: &[u8]) -> eframe::NativeOptions {
    eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(title)
            .with_inner_size(size)
            // winit's handler does not report the drop position or copy/move, so the app registers its own.
            .with_drag_and_drop(false)
            .with_icon(eframe::icon_data::from_png_bytes(icon_png).expect("embedded icon")),
        ..Default::default()
    }
}

pub fn human_size(bytes: u64) -> String {
    let mut value = bytes as f64;
    for unit in ["B", "KB", "MB", "GB"] {
        if value < 1024.0 {
            return if unit == "B" {
                format!("{bytes} B")
            } else {
                format!("{value:.1} {unit}")
            };
        }
        value /= 1024.0;
    }
    format!("{value:.1} TB")
}

/// Sortable table header. Clicking the same column reverses the order; another column starts with its default order.
pub fn sort_header<K: Copy + PartialEq>(
    ui: &mut egui::Ui,
    label: &str,
    key: K,
    sort: &mut (K, bool),
    default_desc: bool,
) {
    let arrow = match *sort {
        (k, true) if k == key => " ▼",
        (k, false) if k == key => " ▲",
        _ => "",
    };
    let text = egui::RichText::new(format!("{label}{arrow}")).strong();
    if ui.add(egui::Button::new(text).frame(false)).clicked() {
        let desc = if sort.0 == key { !sort.1 } else { default_desc };
        *sort = (key, desc);
    }
}

#[test]
fn sizes() {
    assert_eq!(human_size(0), "0 B");
    assert_eq!(human_size(1023), "1023 B");
    assert_eq!(human_size(1536), "1.5 KB");
    assert_eq!(human_size(5 << 40), "5.0 TB");
}
