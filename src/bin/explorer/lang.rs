//! Interface languages. The English text is the key for the other languages.

use std::{
    fmt::Display,
    sync::atomic::{AtomicUsize, Ordering},
};
use windows_sys::Win32::Globalization::GetUserDefaultUILanguage;

/// (code saved in the settings, name shown to the user). The order matches the columns of TEXTS.
pub const LANGUAGES: [(&str, &str); 5] =
    [("en", "English"), ("ko", "한국어"), ("ja", "日本語"), ("zh", "简体中文"), ("es", "Español")];

static CURRENT: AtomicUsize = AtomicUsize::new(0);

pub fn current() -> usize {
    CURRENT.load(Ordering::Relaxed)
}

pub fn set(language: usize) {
    CURRENT.store(language, Ordering::Relaxed);
}

/// The Windows display language, or English if it is not supported.
pub fn system() -> usize {
    // SAFETY: a query without arguments.
    match unsafe { GetUserDefaultUILanguage() } & 0x3FF {
        0x12 => 1,
        0x11 => 2,
        0x04 => 3,
        0x0A => 4,
        _ => 0,
    }
}

pub fn t(key: &'static str) -> &'static str {
    TEXTS.iter().find(|row| row[0] == key).map_or(key, |row| row[current()])
}

/// Like t, with each {} replaced by the next argument.
pub fn tf(key: &'static str, args: &[&dyn Display]) -> String {
    let mut parts = t(key).split("{}");
    let mut out = parts.next().unwrap_or_default().to_owned();
    for (arg, part) in args.iter().zip(parts) {
        out += &format!("{arg}{part}");
    }
    out
}

#[rustfmt::skip]
const TEXTS: &[[&str; 5]] = &[
    ["File Explorer", "파일 탐색기", "ファイル エクスプローラー", "文件资源管理器", "Explorador de archivos"],
    // Places
    ["Home", "홈", "ホーム", "主文件夹", "Inicio"],
    ["Desktop", "바탕 화면", "デスクトップ", "桌面", "Escritorio"],
    ["Downloads", "다운로드", "ダウンロード", "下载", "Descargas"],
    ["Documents", "문서", "ドキュメント", "文档", "Documentos"],
    ["Pictures", "사진", "ピクチャ", "图片", "Imágenes"],
    ["Music", "음악", "ミュージック", "音乐", "Música"],
    ["Videos", "동영상", "ビデオ", "视频", "Vídeos"],
    // Toolbar and tabs
    ["Back", "뒤로", "戻る", "后退", "Atrás"],
    ["Forward", "앞으로", "進む", "前进", "Adelante"],
    ["Up", "위로", "上へ", "向上", "Subir"],
    ["Refresh", "새로 고침", "最新の情報に更新", "刷新", "Actualizar"],
    ["New tab", "새 탭", "新しいタブ", "新建标签页", "Nueva pestaña"],
    ["Close tab", "탭 닫기", "タブを閉じる", "关闭标签页", "Cerrar pestaña"],
    ["Search this folder", "이 폴더에서 찾기", "このフォルダーを検索", "搜索此文件夹", "Buscar en esta carpeta"],
    ["Search whole PC", "PC 전체 검색", "PC 全体を検索", "搜索整台电脑", "Buscar en todo el PC"],
    ["Find file names on every local drive", "모든 로컬 드라이브에서 파일명 찾기", "すべてのローカル ドライブでファイル名を検索", "在所有本地驱动器中查找文件名", "Buscar nombres de archivo en todas las unidades locales"],
    ["New folder", "새 폴더", "新しいフォルダー", "新建文件夹", "Nueva carpeta"],
    ["Cut", "잘라내기", "切り取り", "剪切", "Cortar"],
    ["Copy", "복사", "コピー", "复制", "Copiar"],
    ["Paste", "붙여넣기", "貼り付け", "粘贴", "Pegar"],
    ["Rename", "이름 바꾸기", "名前の変更", "重命名", "Cambiar nombre"],
    ["Delete", "삭제", "削除", "删除", "Eliminar"],
    ["Move to the Recycle Bin", "휴지통으로 보내기", "ごみ箱に移動", "移到回收站", "Mover a la papelera de reciclaje"],
    ["Show hidden files", "숨김 파일 표시", "隠しファイルを表示", "显示隐藏的文件", "Mostrar archivos ocultos"],
    // Views
    ["View", "보기", "表示", "查看", "Vista"],
    ["You can also use Ctrl+wheel over the list", "목록 위에서 Ctrl+휠로도 바꿀 수 있습니다", "一覧の上で Ctrl+ホイールでも変更できます", "也可以在列表上使用 Ctrl+滚轮", "También puede usar Ctrl+rueda sobre la lista"],
    ["Extra large icons", "아주 큰 아이콘", "特大アイコン", "超大图标", "Iconos muy grandes"],
    ["Large icons", "큰 아이콘", "大アイコン", "大图标", "Iconos grandes"],
    ["Medium icons", "보통 아이콘", "中アイコン", "中等图标", "Iconos medianos"],
    ["Small icons", "작은 아이콘", "小アイコン", "小图标", "Iconos pequeños"],
    ["List", "목록", "一覧", "列表", "Lista"],
    ["Details", "자세히", "詳細", "详细信息", "Detalles"],
    ["Tiles", "타일", "並べて表示", "平铺", "Mosaicos"],
    ["Content", "내용", "コンテンツ", "内容", "Contenido"],
    // Updates
    ["Check for updates daily", "매일 업데이트 확인", "毎日更新を確認", "每天检查更新", "Buscar actualizaciones cada día"],
    ["New version {}", "새 버전 {}", "新しいバージョン {}", "新版本 {}", "Nueva versión {}"],
    ["Open the download page", "다운로드 페이지 열기", "ダウンロード ページを開く", "打开下载页面", "Abrir la página de descarga"],
    ["Download, install and restart", "내려받아 설치하고 다시 시작", "ダウンロードしてインストールし、再起動", "下载、安装并重新启动", "Descargar, instalar y reiniciar"],
    ["Updating…", "업데이트 중…", "更新中…", "正在更新…", "Actualizando…"],
    ["Download failed", "내려받지 못했습니다", "ダウンロードに失敗しました", "下载失败", "Error de descarga"],
    ["The downloaded file is damaged", "내려받은 파일이 손상되었습니다", "ダウンロードしたファイルが破損しています", "下载的文件已损坏", "El archivo descargado está dañado"],
    ["Could not update: {}. Click the button again to open the download page.", "업데이트하지 못했습니다: {}. 버튼을 다시 누르면 다운로드 페이지가 열립니다.", "更新できませんでした: {}。もう一度ボタンを押すとダウンロード ページが開きます。", "无法更新：{}。再次点击按钮可打开下载页面。", "No se pudo actualizar: {}. Pulse de nuevo el botón para abrir la página de descarga."],
    // Listing
    ["Name", "이름", "名前", "名称", "Nombre"],
    ["Date modified", "수정한 날짜", "更新日時", "修改日期", "Modificado"],
    ["Type", "유형", "種類", "类型", "Tipo"],
    ["Location", "위치", "場所", "位置", "Ubicación"],
    ["Size", "크기", "サイズ", "大小", "Tamaño"],
    ["File folder", "파일 폴더", "フォルダー", "文件夹", "Carpeta"],
    ["File", "파일", "ファイル", "文件", "Archivo"],
    ["{} file", "{} 파일", "{} ファイル", "{} 文件", "Archivo {}"],
    ["Open", "열기", "開く", "打开", "Abrir"],
    ["Open in new tab", "새 탭에서 열기", "新しいタブで開く", "在新标签页中打开", "Abrir en una pestaña nueva"],
    ["Open file location", "파일 위치 열기", "ファイルの場所を開く", "打开文件所在的位置", "Abrir la ubicación del archivo"],
    ["Loading extraction menu…", "압축 풀기 메뉴 불러오는 중…", "展開メニューを読み込み中…", "正在加载解压菜单…", "Cargando el menú de extracción…"],
    // Date groups
    ["Today", "오늘", "今日", "今天", "Hoy"],
    ["Yesterday", "어제", "昨日", "昨天", "Ayer"],
    ["Earlier this week", "이번 주 초", "今週の初め", "本周早些时候", "A principios de esta semana"],
    ["Last week", "지난주", "先週", "上周", "La semana pasada"],
    ["Earlier this month", "이번 달 초", "今月の初め", "本月早些时候", "A principios de este mes"],
    ["Last month", "지난달", "先月", "上月", "El mes pasado"],
    ["Earlier this year", "올해 초", "今年の初め", "今年早些时候", "A principios de este año"],
    ["A long time ago", "오래 전", "ずっと前", "很久以前", "Hace mucho tiempo"],
    // Status bar
    ["{} items", "{}개 항목", "{} 個の項目", "{} 个项目", "{} elementos"],
    ["{} selected ({})", "{}개 선택 ({})", "{} 個を選択 ({})", "已选择 {} 个 ({})", "{} seleccionados ({})"],
    ["Search for “{}” on this PC: {} s", "PC 전체에서 “{}” 검색 {}초", "PC 全体で「{}」を検索: {} 秒", "在整台电脑中搜索“{}”：{} 秒", "Búsqueda de «{}» en el PC: {} s"],
    ["({} folders without access skipped)", "(권한 없는 폴더 {}개 제외)", "(アクセスできないフォルダー {} 個を除く)", "（已跳过 {} 个无权访问的文件夹）", "({} carpetas sin acceso omitidas)"],
    ["Working on files…", "파일 작업 중…", "ファイルを処理中…", "正在处理文件…", "Procesando archivos…"],
    ["Too many results, stopped at {}", "결과가 많아 {}개에서 멈췄습니다", "結果が多すぎるため {} 個で停止しました", "结果过多，已在 {} 个时停止", "Demasiados resultados: se detuvo en {}"],
    // Dialogs
    ["OK", "확인", "OK", "确定", "Aceptar"],
    ["Cancel", "취소", "キャンセル", "取消", "Cancelar"],
    ["Close", "닫기", "閉じる", "关闭", "Cerrar"],
    ["Save", "저장", "保存", "保存", "Guardar"],
    ["Don't save", "저장 안 함", "保存しない", "不保存", "No guardar"],
    ["Save changes?", "저장할까요?", "変更を保存しますか?", "是否保存更改？", "¿Guardar los cambios?"],
    ["{} has unsaved changes.", "{} 파일에 저장하지 않은 내용이 있습니다.", "{} に保存されていない変更があります。", "{} 有未保存的更改。", "{} tiene cambios sin guardar."],
    ["The file has changed", "파일이 바뀌었습니다", "ファイルが変更されました", "文件已更改", "El archivo ha cambiado"],
    ["Another program changed or deleted {}.", "{} 파일을 다른 프로그램이 바꾸거나 지웠습니다.", "別のプログラムが {} を変更または削除しました。", "其他程序更改或删除了 {}。", "Otro programa modificó o eliminó {}."],
    ["Overwrite with my version", "내 내용으로 덮어쓰기", "自分の内容で上書き", "用我的内容覆盖", "Sobrescribir con mi versión"],
    ["Discard my changes and reload", "내 수정을 버리고 다시 읽기", "自分の変更を破棄して再読み込み", "放弃我的更改并重新加载", "Descartar mis cambios y recargar"],
    // Editor
    ["Preview", "미리보기", "プレビュー", "预览", "Vista previa"],
    ["Show as text", "글자로 보기", "テキストで表示", "以文本显示", "Ver como texto"],
    ["First {} of {} (read-only)", "앞부분 {} / 전체 {} (읽기 전용)", "先頭 {} / 全体 {} (読み取り専用)", "前 {} / 共 {}（只读）", "Primeros {} de {} (solo lectura)"],
    // Errors
    ["Could not open (error {})", "열 수 없습니다 (오류 {})", "開けませんでした (エラー {})", "无法打开（错误 {}）", "No se pudo abrir (error {})"],
    ["Invalid path", "잘못된 경로입니다", "パスが正しくありません", "路径无效", "Ruta no válida"],
    ["The operation was cancelled", "작업이 취소되었습니다", "操作は取り消されました", "操作已取消", "La operación se canceló"],
    ["The operation failed (error {})", "작업에 실패했습니다 (오류 {})", "操作に失敗しました (エラー {})", "操作失败（错误 {}）", "La operación falló (error {})"],
    ["This name cannot be used", "사용할 수 없는 이름입니다", "この名前は使用できません", "无法使用此名称", "No se puede usar este nombre"],
    ["Could not save: {}", "저장하지 못했습니다: {}", "保存できませんでした: {}", "无法保存：{}", "No se pudo guardar: {}"],
    ["The text has characters that this file's encoding (CP949) cannot store, such as emoji", "이 파일의 인코딩(CP949)으로 저장할 수 없는 글자가 있습니다 (예: 이모지)", "このファイルのエンコード (CP949) では保存できない文字があります (絵文字など)", "文本中有此文件的编码 (CP949) 无法保存的字符，例如表情符号", "El texto contiene caracteres que la codificación del archivo (CP949) no admite, como emojis"],
];

#[test]
fn every_text_is_translated_and_used() {
    let sources = [include_str!("main.rs"), include_str!("editor.rs"), include_str!("update.rs")];
    for (i, row) in TEXTS.iter().enumerate() {
        assert!(TEXTS[..i].iter().all(|r| r[0] != row[0]), "duplicate: {}", row[0]);
        for text in row {
            assert!(!text.is_empty(), "{}", row[0]);
            assert_eq!(text.matches("{}").count(), row[0].matches("{}").count(), "{text}");
        }
        let (quoted, place) = (format!("\"{}\"", row[0]), format!(" {}\", FOLDERID_", row[0]));
        assert!(sources.iter().any(|s| s.contains(&quoted) || s.contains(&place)), "unused: {}", row[0]);
    }
    for source in sources {
        for call in ["t(\"", "tf(\""] {
            for (at, _) in source.match_indices(call) {
                if source[..at].ends_with(|c: char| c.is_alphanumeric() || c == '_') {
                    continue;
                }
                let key = source[at + call.len()..].split('"').next().unwrap();
                assert!(TEXTS.iter().any(|r| r[0] == key), "missing: {key}");
            }
        }
    }
    assert_eq!(tf("{} selected ({})", &[&2, &"1 KB"]), "2 selected (1 KB)");
}
