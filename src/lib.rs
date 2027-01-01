use eframe::egui::{self, Color32, FontData, FontDefinitions, FontFamily, Theme};
use std::{ffi::OsStr, os::windows::ffi::OsStrExt, sync::Arc};

/// NUL로 끝나는 UTF-16 문자열.
pub fn wide(text: impl AsRef<OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().chain([0]).collect()
}

/// 윈도우 어두운 테마와 비슷한 색, 흰 글씨, Segoe UI 글꼴.
pub fn setup(ctx: &egui::Context) {
    ctx.set_theme(Theme::Dark);
    ctx.style_mut_of(Theme::Dark, |style| {
        let visuals = &mut style.visuals;
        visuals.override_text_color = Some(Color32::WHITE);
        visuals.weak_text_color = Some(Color32::WHITE);
        // 누를 수 없는 버튼은 글자를 흐리게 하는 대신 frame_when_inactive로 배경을 없애 구분한다.
        visuals.disabled_alpha = 1.0;
        visuals.panel_fill = Color32::from_gray(32);
        visuals.faint_bg_color = Color32::from_gray(40);
        visuals.selection.bg_fill = Color32::from_rgb(0, 90, 158);
        for font in style.text_styles.values_mut() {
            font.size = font.size.max(13.0);
        }
    });
    // 한글은 egui가 시스템 글꼴에서 찾는다.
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
            // winit의 처리기는 놓은 위치와 복사·이동 구분을 알려 주지 않아, 앱이 직접 등록한다.
            .with_drag_and_drop(false)
            .with_icon(eframe::icon_data::from_png_bytes(icon_png).expect("내장 아이콘")),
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

/// 정렬 가능한 표 머리글. 클릭하면 같은 열은 방향을 뒤집고, 다른 열은 기본 방향으로 바꾼다.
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
