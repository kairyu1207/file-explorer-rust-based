#![windows_subsystem = "windows"]

mod collect;

use collect::{App, Metric, Proc, Snapshot, terminate};
use eframe::egui::{self, Color32, CornerRadius, Key, Rect, RichText, Stroke, StrokeKind, pos2, vec2};
use egui_extras::{Column, TableBuilder, TableRow};
use rust_desktop_tools::{human_size, setup, sort_header, window};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    os::windows::process::CommandExt,
    sync::{Arc, mpsc},
};

const HISTORY: usize = 60;
const SECTIONS: [&str; 3] = ["앱", "백그라운드 프로세스", "Windows 프로세스"];

#[derive(Clone, Copy, PartialEq)]
enum Page {
    Processes,
    Performance,
    Details,
}

#[derive(Clone, Copy, PartialEq)]
enum SortKey {
    Name,
    Pid,
    Cpu,
    Memory,
    Disk,
    Threads,
    Handles,
}

#[derive(Clone, PartialEq)]
enum Target {
    /// App::key
    Group(String),
    /// (PID, 시작 시각)
    Process(u32, u64),
}

#[derive(Default)]
struct Usage {
    cpu: f32,
    memory: u64,
    disk: u64,
}

struct Group<'a> {
    app: &'a Arc<App>,
    procs: Vec<&'a Proc>,
    usage: Usage,
}

enum Row<'a> {
    Section(&'static str, usize),
    Group(Group<'a>),
    Child(&'a Proc),
}

fn compare(key: SortKey, a: &Proc, b: &Proc) -> std::cmp::Ordering {
    match key {
        SortKey::Name => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
        SortKey::Pid => a.pid.cmp(&b.pid),
        SortKey::Cpu => a.cpu.total_cmp(&b.cpu),
        SortKey::Memory => a.memory.cmp(&b.memory),
        SortKey::Disk => a.disk.cmp(&b.disk),
        SortKey::Threads => a.threads.cmp(&b.threads),
        SortKey::Handles => a.handles.cmp(&b.handles),
    }
}

fn matches(p: &Proc, needle: &str) -> bool {
    p.name.to_lowercase().contains(needle)
        || p.app.label.to_lowercase().contains(needle)
        || p.pid.to_string() == needle
}

/// 실행 파일별로 묶고 앱 / 백그라운드 / Windows로 나눈다. 창이 하나라도 있으면 앱이다.
fn build_rows<'a>(
    procs: &'a [Proc],
    filter: &str,
    (key, desc): (SortKey, bool),
    expanded: &HashSet<String>,
) -> Vec<Row<'a>> {
    let needle = filter.trim().to_lowercase();
    let mut groups: HashMap<&str, Group> = HashMap::new();
    for p in procs.iter().filter(|p| matches(p, &needle)) {
        let group = groups.entry(&p.app.key).or_insert_with(|| Group {
            app: &p.app,
            procs: Vec::new(),
            usage: Usage::default(),
        });
        group.usage.cpu += p.cpu;
        group.usage.memory += p.memory;
        group.usage.disk += p.disk;
        group.procs.push(p);
    }
    let mut sections: [Vec<Group>; 3] = Default::default();
    for mut group in groups.into_values() {
        group.procs.sort_by(|a, b| {
            let order = compare(key, a, b);
            if desc { order.reverse() } else { order }.then(a.pid.cmp(&b.pid))
        });
        let section = if group.procs.iter().any(|p| p.window) {
            0
        } else if group.app.system {
            2
        } else {
            1
        };
        sections[section].push(group);
    }
    let mut rows = Vec::new();
    for (name, mut groups) in SECTIONS.into_iter().zip(sections) {
        if groups.is_empty() {
            continue;
        }
        groups.sort_by(|a, b| {
            let by_name = || a.app.label.to_lowercase().cmp(&b.app.label.to_lowercase());
            let order = match key {
                SortKey::Cpu => a.usage.cpu.total_cmp(&b.usage.cpu),
                SortKey::Memory => a.usage.memory.cmp(&b.usage.memory),
                SortKey::Disk => a.usage.disk.cmp(&b.usage.disk),
                _ => by_name(),
            };
            if desc { order.reverse() } else { order }
                .then_with(by_name)
                .then_with(|| a.app.key.cmp(&b.app.key))
        });
        rows.push(Row::Section(name, groups.len()));
        for group in groups {
            let children = if group.procs.len() > 1 && expanded.contains(&group.app.key) {
                group.procs.clone()
            } else {
                Vec::new()
            };
            rows.push(Row::Group(group));
            rows.extend(children.into_iter().map(Row::Child));
        }
    }
    rows
}

struct Confirm {
    label: String,
    targets: Vec<(u32, u64)>,
    system: bool,
}

struct TaskManager {
    rx: mpsc::Receiver<Snapshot>,
    now: Option<Snapshot>,
    /// (항목 이름, 차트 번호, 선 번호)별 최근 값
    history: HashMap<(String, usize, usize), VecDeque<f32>>,
    page: Page,
    metric: String,
    filter: String,
    sort: (SortKey, bool),
    details_sort: (SortKey, bool),
    expanded: HashSet<String>,
    selected: Option<Target>,
    confirm: Option<Confirm>,
    status: String,
}

fn icon(ui: &mut egui::Ui, app: &App) {
    let size = vec2(18.0, 18.0);
    match &app.icon {
        Some(texture) => ui.add(egui::Image::new((texture.id(), size))),
        None => ui.add_sized(size, egui::Label::new("⚙").selectable(false)),
    };
}

fn label(ui: &mut egui::Ui, text: impl Into<egui::WidgetText>) {
    ui.add(egui::Label::new(text).selectable(false).truncate());
}

/// 사용량이 클수록 진한 파란 배경을 깐다.
fn usage_cells(row: &mut TableRow, usage: &Usage) {
    let heat = |value: f32, full: f32| (value / full).clamp(0.0, 1.0).sqrt();
    for (text, heat) in [
        (format!("{:.1}%", usage.cpu), heat(usage.cpu, 50.0)),
        (human_size(usage.memory), heat(usage.memory as f32, 2e9)),
        (format!("{}/s", human_size(usage.disk)), heat(usage.disk as f32, 5e7)),
    ] {
        row.col(|ui| {
            let color = Color32::from_rgb(0, 120, 212).gamma_multiply(0.12 + 0.6 * heat);
            let cell = ui.max_rect().expand2(ui.spacing().item_spacing / 2.0);
            ui.painter().rect_filled(cell, 0.0, color);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| label(ui, text));
        });
    }
}

impl TaskManager {
    fn new(ctx: egui::Context) -> Self {
        let (tx, rx) = mpsc::sync_channel(1);
        std::thread::spawn(move || collect::run(tx, ctx));
        Self::with_receiver(rx)
    }

    fn with_receiver(rx: mpsc::Receiver<Snapshot>) -> Self {
        Self {
            rx,
            now: None,
            history: HashMap::new(),
            page: Page::Processes,
            metric: "CPU".into(),
            filter: String::new(),
            sort: (SortKey::Name, false),
            details_sort: (SortKey::Name, false),
            expanded: HashSet::new(),
            selected: None,
            confirm: None,
            status: String::new(),
        }
    }

    fn selected_procs(&self) -> Vec<&Proc> {
        let procs = self.now.iter().flat_map(|n| &n.procs);
        match &self.selected {
            Some(Target::Group(key)) => procs.filter(|p| p.app.key == *key).collect(),
            Some(Target::Process(pid, start)) => {
                procs.filter(|p| (p.pid, p.start) == (*pid, *start)).collect()
            }
            None => Vec::new(),
        }
    }

    fn ask_kill(&mut self) {
        let procs = self.selected_procs();
        if let Some(first) = procs.first() {
            self.confirm = Some(Confirm {
                label: if procs.len() > 1 {
                    format!("{} (프로세스 {}개)", first.app.label, procs.len())
                } else {
                    format!("{} (PID {})", first.app.label, first.pid)
                },
                targets: procs.iter().map(|p| (p.pid, p.start)).collect(),
                system: first.app.system,
            });
        }
    }

    fn show_file(&mut self) {
        if let Some(p) = self.selected_procs().first() {
            let args = format!("/select,\"{}\"", p.app.key);
            if let Err(e) = std::process::Command::new("explorer.exe").raw_arg(args).spawn() {
                self.status = e.to_string();
            }
        }
    }

    /// 메뉴를 연 뒤 정렬이 바뀌어 다른 행이 될 수 있으므로, 메뉴는 행이 아니라 선택된 대상에 적용한다.
    fn row_menu(response: &egui::Response, kill: &mut bool, reveal: &mut bool) {
        response.context_menu(|ui| {
            *kill |= ui.button("작업 끝내기").clicked();
            *reveal |= ui.button("파일 위치 열기").clicked();
        });
    }

    fn processes(&mut self, ui: &mut egui::Ui) {
        let Some(now) = &self.now else {
            ui.centered_and_justified(|ui| ui.spinner());
            return;
        };
        let rows = build_rows(&now.procs, &self.filter, self.sort, &self.expanded);
        let mut sort = self.sort;
        let mut toggle = None;
        let (mut kill, mut reveal) = (false, false);
        TableBuilder::new(ui)
            .id_salt("processes")
            .resizable(true)
            .auto_shrink(false)
            .sense(egui::Sense::click())
            .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
            .column(Column::remainder().at_least(200.0).clip(true))
            .columns(Column::initial(95.0).at_least(70.0).clip(true), 3)
            .header(48.0, |mut header| {
                header.col(|ui| {
                    ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
                        sort_header(ui, "이름", SortKey::Name, &mut sort, false);
                    });
                });
                for (name, key, total) in [
                    ("CPU", SortKey::Cpu, now.cpu),
                    ("메모리", SortKey::Memory, now.memory),
                    ("디스크", SortKey::Disk, now.disk),
                ] {
                    header.col(|ui| {
                        ui.with_layout(egui::Layout::bottom_up(egui::Align::Max), |ui| {
                            sort_header(ui, name, key, &mut sort, true);
                            ui.label(RichText::new(format!("{total:.0}%")).size(18.0));
                        });
                    });
                }
            })
            .body(|body| {
                body.rows(28.0, rows.len(), |mut row| match &rows[row.index()] {
                    Row::Section(name, count) => {
                        row.col(|ui| label(ui, RichText::new(format!("{name} ({count})")).strong().size(15.0)));
                        for _ in 0..3 {
                            row.col(|_| {});
                        }
                    }
                    Row::Group(group) => {
                        // 하나뿐인 프로세스는 그 프로세스를, 여럿이면 묶음 전체를 고른다.
                        let many = group.procs.len() > 1;
                        let target = if many {
                            Target::Group(group.app.key.clone())
                        } else {
                            Target::Process(group.procs[0].pid, group.procs[0].start)
                        };
                        row.set_selected(self.selected.as_ref() == Some(&target));
                        row.col(|ui| {
                            let size = vec2(18.0, 18.0);
                            if many {
                                let open = self.expanded.contains(&group.app.key);
                                let arrow = egui::Button::new(if open { "▼" } else { "▶" });
                                let arrow = ui.add_sized(size, arrow.frame(false));
                                if arrow.clicked() {
                                    toggle = Some(group.app.key.clone());
                                }
                            } else {
                                ui.allocate_space(size);
                            }
                            icon(ui, group.app);
                            let count = if many { format!(" ({})", group.procs.len()) } else { String::new() };
                            label(ui, format!("{}{count}", group.app.label));
                        });
                        usage_cells(&mut row, &group.usage);
                        let response = row.response();
                        if response.clicked() || response.secondary_clicked() {
                            self.selected = Some(target);
                        }
                        if many && response.double_clicked() {
                            toggle = Some(group.app.key.clone());
                        }
                        Self::row_menu(&response, &mut kill, &mut reveal);
                    }
                    Row::Child(p) => {
                        let target = Target::Process(p.pid, p.start);
                        row.set_selected(self.selected.as_ref() == Some(&target));
                        row.col(|ui| {
                            ui.add_space(44.0);
                            icon(ui, &p.app);
                            label(ui, format!("{} (PID {})", p.name, p.pid));
                        });
                        usage_cells(&mut row, &Usage { cpu: p.cpu, memory: p.memory, disk: p.disk });
                        let response = row.response();
                        if response.clicked() || response.secondary_clicked() {
                            self.selected = Some(target);
                        }
                        Self::row_menu(&response, &mut kill, &mut reveal);
                    }
                });
            });
        self.sort = sort;
        if let Some(key) = toggle
            && !self.expanded.remove(&key)
        {
            self.expanded.insert(key);
        }
        self.after_menu(kill, reveal);
    }

    fn after_menu(&mut self, kill: bool, reveal: bool) {
        if kill {
            self.ask_kill();
        }
        if reveal {
            self.show_file();
        }
    }

    fn details(&mut self, ui: &mut egui::Ui) {
        let Some(now) = &self.now else {
            ui.centered_and_justified(|ui| ui.spinner());
            return;
        };
        let needle = self.filter.trim().to_lowercase();
        let mut procs: Vec<_> = now.procs.iter().filter(|p| matches(p, &needle)).collect();
        let (key, desc) = self.details_sort;
        procs.sort_by(|a, b| {
            let order = compare(key, a, b);
            if desc { order.reverse() } else { order }.then(a.pid.cmp(&b.pid))
        });
        let mut sort = self.details_sort;
        let (mut kill, mut reveal) = (false, false);
        TableBuilder::new(ui)
            .id_salt("details")
            .striped(true)
            .resizable(true)
            .auto_shrink(false)
            .sense(egui::Sense::click())
            .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
            .column(Column::initial(190.0).clip(true))
            .columns(Column::initial(68.0).clip(true), 5)
            .column(Column::remainder().at_least(120.0).clip(true))
            .header(26.0, |mut header| {
                for (name, key, desc) in [
                    ("이름", SortKey::Name, false),
                    ("PID", SortKey::Pid, false),
                    ("CPU", SortKey::Cpu, true),
                    ("메모리", SortKey::Memory, true),
                    ("스레드", SortKey::Threads, true),
                    ("핸들", SortKey::Handles, true),
                ] {
                    header.col(|ui| sort_header(ui, name, key, &mut sort, desc));
                }
                header.col(|ui| _ = ui.strong("설명"));
            })
            .body(|body| {
                body.rows(24.0, procs.len(), |mut row| {
                    let p = procs[row.index()];
                    let target = Target::Process(p.pid, p.start);
                    row.set_selected(self.selected.as_ref() == Some(&target));
                    row.col(|ui| {
                        icon(ui, &p.app);
                        label(ui, &p.name);
                    });
                    for text in [
                        p.pid.to_string(),
                        format!("{:.1}%", p.cpu),
                        human_size(p.memory),
                        p.threads.to_string(),
                        p.handles.to_string(),
                        p.app.label.clone(),
                    ] {
                        row.col(|ui| label(ui, text));
                    }
                    let response = row.response();
                    if response.clicked() || response.secondary_clicked() {
                        self.selected = Some(target);
                    }
                    Self::row_menu(&response, &mut kill, &mut reveal);
                });
            });
        self.details_sort = sort;
        self.after_menu(kill, reveal);
    }

    fn performance(&mut self, ui: &mut egui::Ui) {
        let Some(now) = &self.now else {
            ui.centered_and_justified(|ui| ui.spinner());
            return;
        };
        let mut picked = None;
        egui::Panel::left("metrics").default_size(230.0).show(ui, |ui| {
            egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                for m in &now.metrics {
                    let (rect, response) =
                        ui.allocate_exact_size(vec2(ui.available_width(), 62.0), egui::Sense::click());
                    let chosen = self.metric == m.title;
                    response.widget_info(|| {
                        egui::WidgetInfo::selected(egui::Role::Button, true, chosen, &m.title)
                    });
                    if response.clicked() {
                        picked = Some(m.title.clone());
                    }
                    if chosen || response.hovered() {
                        let fill = ui.visuals().widgets.hovered.weak_bg_fill;
                        ui.painter().rect_filled(rect, 4.0, fill);
                    }
                    let thumb = Rect::from_min_size(rect.min + vec2(8.0, 8.0), vec2(70.0, 46.0));
                    self.chart(ui, thumb, m, 0, false);
                    let mut text = ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_min_max(
                        pos2(thumb.right() + 8.0, rect.top() + 8.0),
                        rect.max,
                    )));
                    label(&mut text, RichText::new(&m.title).size(15.0));
                    label(&mut text, RichText::new(&m.summary).size(12.0));
                }
            });
        });
        if let Some(title) = picked {
            self.metric = title;
        }
        egui::CentralPanel::default().show(ui, |ui| {
            // 선택한 네트워크가 끊기는 등 항목이 사라지면 첫 항목을 보여 준다.
            let metric = now.metrics.iter().find(|m| m.title == self.metric);
            let Some(m) = metric.or(now.metrics.first()) else { return };
            ui.horizontal(|ui| {
                ui.label(RichText::new(&m.title).size(26.0));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    label(ui, RichText::new(&m.model).size(15.0));
                });
            });
            let space = (ui.available_height() - 190.0).max(120.0);
            for (i, c) in m.charts.iter().enumerate() {
                // 첫 차트를 가장 크게 그린다.
                let share = match (m.charts.len(), i) {
                    (1, _) => 1.0,
                    (_, 0) => 0.62,
                    (n, _) => 0.38 / (n - 1) as f32,
                };
                ui.horizontal(|ui| {
                    ui.label(c.label);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label((c.unit)(self.scale(m, i)));
                    });
                });
                let size = vec2(ui.available_width(), (space * share - 24.0).max(40.0));
                let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
                self.chart(ui, rect, m, i, true);
            }
            ui.horizontal(|ui| {
                ui.label("60초");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| ui.label("0"));
            });
            ui.add_space(6.0);
            egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                ui.columns(2, |columns| {
                    egui::Grid::new("live").spacing([24.0, 8.0]).show(&mut columns[0], |ui| {
                        for pair in m.live.chunks(3) {
                            for (name, value) in pair {
                                ui.vertical(|ui| {
                                    ui.add(egui::Label::new(RichText::new(*name).size(12.0)).extend());
                                    ui.add(egui::Label::new(RichText::new(value).size(19.0)).extend());
                                });
                            }
                            ui.end_row();
                        }
                    });
                    egui::Grid::new("facts").spacing([16.0, 6.0]).show(&mut columns[1], |ui| {
                        for (name, value) in &m.facts {
                            ui.add(egui::Label::new(format!("{name}:")).extend());
                            ui.add(egui::Label::new(value).extend());
                            ui.end_row();
                        }
                    });
                });
            });
        });
    }

    fn lines(&self, m: &Metric, chart: usize) -> Vec<&VecDeque<f32>> {
        (0..m.charts[chart].values.len())
            .filter_map(|line| self.history.get(&(m.title.clone(), chart, line)))
            .collect()
    }

    fn scale(&self, m: &Metric, chart: usize) -> f32 {
        m.charts[chart].max.unwrap_or_else(|| {
            let peak = self.lines(m, chart).into_iter().flatten().copied().fold(0.0, f32::max);
            (peak * 1.1).max(100_000.0)
        })
    }

    fn chart(&self, ui: &egui::Ui, rect: Rect, m: &Metric, chart: usize, grid: bool) {
        let max = self.scale(m, chart);
        let painter = ui.painter_at(rect);
        let faint = Stroke::new(1.0, m.color.gamma_multiply(0.25));
        if grid {
            for i in 1..10 {
                let t = i as f32 / 10.0;
                painter.hline(rect.x_range(), rect.top() + rect.height() * t, faint);
                painter.vline(rect.left() + rect.width() * t, rect.y_range(), faint);
            }
        }
        for line in self.lines(m, chart) {
            // 가장 최근 값이 오른쪽 끝에 온다.
            let first = HISTORY - line.len();
            let points: Vec<_> = line
                .iter()
                .enumerate()
                .map(|(i, v)| {
                    let x = (first + i) as f32 / (HISTORY - 1) as f32;
                    let y = (v / max).clamp(0.0, 1.0);
                    pos2(rect.left() + rect.width() * x, rect.bottom() - rect.height() * y)
                })
                .collect();
            let mut area = egui::Mesh::default();
            for p in &points {
                let n = area.vertices.len() as u32;
                area.colored_vertex(*p, m.color.gamma_multiply(0.2));
                area.colored_vertex(pos2(p.x, rect.bottom()), m.color.gamma_multiply(0.2));
                if n > 0 {
                    area.add_triangle(n - 2, n - 1, n);
                    area.add_triangle(n - 1, n, n + 1);
                }
            }
            painter.add(area);
            painter.line(points, Stroke::new(1.5, m.color));
        }
        painter.rect_stroke(rect, 0.0, Stroke::new(1.0, m.color), StrokeKind::Inside);
    }

    fn confirm_dialog(&mut self, ctx: &egui::Context) {
        let Some(confirm) = self.confirm.take() else {
            return;
        };
        let (mut ok, mut cancel) = (false, false);
        let modal = egui::Modal::new(egui::Id::unique("confirm")).show(ctx, |ui| {
            ui.set_width(380.0);
            ui.heading("작업 끝내기");
            ui.label(format!("{}을(를) 강제로 끝낼까요?", confirm.label));
            ui.label("저장하지 않은 내용은 사라집니다.");
            if confirm.system {
                let warn = ui.visuals().warn_fg_color;
                ui.label(RichText::new("⚠ Windows 구성 요소입니다. 시스템이 불안정해지거나 꺼질 수 있습니다.").color(warn));
            }
            ui.horizontal(|ui| {
                ok = ui.button("끝내기").clicked();
                cancel = ui.button("취소").clicked();
            });
        });
        if ok {
            let results = confirm.targets.iter().map(|&(pid, start)| terminate(pid, start));
            let errors: Vec<_> = results.filter_map(Result::err).collect();
            self.status = match errors.first() {
                None => format!("{} 종료됨", confirm.label),
                Some(e) => format!(
                    "{}: {}개를 끝내지 못했습니다. {e} 관리자 권한으로 실행해야 할 수 있습니다.",
                    confirm.label,
                    errors.len()
                ),
            };
        } else if !cancel && !modal.should_close() {
            self.confirm = Some(confirm);
        }
    }
}

impl eframe::App for TaskManager {
    // 창 크기·위치·최대화만 저장하고, 스크롤 위치 같은 화면 상태는 저장하지 않는다.
    fn persist_egui_memory(&self) -> bool {
        false
    }

    fn logic(&mut self, _ctx: &egui::Context, _frame: &mut eframe::Frame) {
        while let Ok(snapshot) = self.rx.try_recv() {
            for m in &snapshot.metrics {
                for (i, chart) in m.charts.iter().enumerate() {
                    for (line, &value) in chart.values.iter().enumerate() {
                        let history = self.history.entry((m.title.clone(), i, line)).or_default();
                        history.push_back(value);
                        if history.len() > HISTORY {
                            history.pop_front();
                        }
                    }
                }
            }
            self.now = Some(snapshot);
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        egui::Panel::left("pages").exact_size(132.0).resizable(false).show(ui, |ui| {
            ui.add_space(8.0);
            ui.spacing_mut().button_padding = vec2(10.0, 8.0);
            ui.with_layout(egui::Layout::top_down_justified(egui::Align::Min), |ui| {
                for (page, text) in [
                    (Page::Processes, "💻  프로세스"),
                    (Page::Performance, "📈  성능"),
                    (Page::Details, "📋  세부 정보"),
                ] {
                    let chosen = self.page == page;
                    let response = ui.selectable_label(chosen, text);
                    if chosen {
                        // 선택된 메뉴 왼쪽의 파란 막대
                        let r = response.rect;
                        let bar = Rect::from_min_max(
                            pos2(r.left(), r.top() + 8.0),
                            pos2(r.left() + 3.0, r.bottom() - 8.0),
                        );
                        let accent = Color32::from_rgb(76, 194, 255);
                        ui.painter().rect_filled(bar, CornerRadius::same(2), accent);
                    }
                    if response.clicked() {
                        self.page = page;
                    }
                }
            });
        });
        egui::Panel::top("commands").show(ui, |ui| {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                let title = match self.page {
                    Page::Processes => "프로세스",
                    Page::Performance => "성능",
                    Page::Details => "세부 정보",
                };
                ui.label(RichText::new(title).size(18.0));
                if self.page != Page::Performance {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let button = egui::Button::new("⊘ 작업 끝내기");
                        if ui.add_enabled(self.selected.is_some(), button.frame_when_inactive(self.selected.is_some())).clicked() {
                            self.ask_kill();
                        }
                        ui.add(
                            egui::TextEdit::singleline(&mut self.filter)
                                .hint_text("🔍 이름 또는 PID 검색")
                                .desired_width(240.0),
                        );
                    });
                }
            });
            ui.add_space(6.0);
        });
        if !self.status.is_empty() {
            egui::Panel::bottom("status").show(ui, |ui| ui.label(&self.status));
        }
        egui::CentralPanel::default().show(ui, |ui| match self.page {
            Page::Processes => self.processes(ui),
            Page::Performance => self.performance(ui),
            Page::Details => self.details(ui),
        });
        if self.page != Page::Performance
            && self.confirm.is_none()
            && !ctx.egui_wants_keyboard_input()
            && ctx.input(|i| i.key_pressed(Key::Delete))
        {
            self.ask_kill();
        }
        self.confirm_dialog(&ctx);
    }
}

fn main() -> eframe::Result {
    eframe::run_native(
        "rust-taskmgr",
        window("작업 관리자", [960.0, 680.0], include_bytes!("../../../assets/taskmgr.png")),
        Box::new(|cc| {
            setup(&cc.egui_ctx);
            Ok(Box::new(TaskManager::new(cc.egui_ctx.clone())))
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proc(pid: u32, app: &Arc<App>, cpu: f32, window: bool) -> Proc {
        Proc {
            pid,
            start: 1,
            name: app.key.clone(),
            cpu,
            memory: 10,
            disk: 0,
            threads: 1,
            handles: 1,
            window,
            app: app.clone(),
        }
    }

    fn app(key: &str, system: bool) -> Arc<App> {
        Arc::new(App { key: key.into(), label: key.to_uppercase(), icon: None, system })
    }

    fn sample() -> Vec<Proc> {
        let (web, tool, svc) = (app("web.exe", false), app("tool.exe", false), app("svc.exe", true));
        vec![
            proc(1, &web, 1.0, false),
            proc(2, &web, 3.0, true),
            proc(3, &tool, 9.0, false),
            proc(4, &svc, 0.0, false),
        ]
    }

    fn describe(rows: &[Row]) -> Vec<String> {
        rows.iter()
            .map(|r| match r {
                Row::Section(name, n) => format!("{name}:{n}"),
                Row::Group(g) => format!("{}x{} {}", g.app.label, g.procs.len(), g.usage.cpu),
                Row::Child(p) => format!("-{}", p.pid),
            })
            .collect()
    }

    #[test]
    fn groups_by_app_and_section() {
        let procs = sample();
        let open = HashSet::from(["web.exe".to_owned()]);
        let rows = build_rows(&procs, "", (SortKey::Cpu, true), &open);
        assert_eq!(
            describe(&rows),
            ["앱:1", "WEB.EXEx2 4", "-2", "-1", "백그라운드 프로세스:1", "TOOL.EXEx1 9", "Windows 프로세스:1", "SVC.EXEx1 0"]
        );
        let rows = build_rows(&procs, " Tool ", (SortKey::Name, false), &open);
        assert_eq!(describe(&rows), ["백그라운드 프로세스:1", "TOOL.EXEx1 9"]);
    }

    #[test]
    fn killing_a_group_targets_all_of_its_processes_and_nothing_else() {
        let (_tx, rx) = mpsc::sync_channel(1);
        let mut tm = TaskManager::with_receiver(rx);
        tm.now = Some(Snapshot { procs: sample(), cpu: 0.0, memory: 0.0, disk: 0.0, metrics: vec![] });
        let mut targets = |target| {
            tm.selected = Some(target);
            tm.confirm = None;
            tm.ask_kill();
            tm.confirm.take().map(|c| (c.targets, c.system))
        };
        assert_eq!(targets(Target::Group("web.exe".into())), Some((vec![(1, 1), (2, 1)], false)));
        assert_eq!(targets(Target::Process(4, 1)), Some((vec![(4, 1)], true)));
        assert_eq!(targets(Target::Process(4, 2)), None);
    }

    #[test]
    fn mouse_opens_each_metric_and_kills_after_confirming() {
        let mut child = std::process::Command::new("ping")
            .args(["-n", "60", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let ctx = egui::Context::default();
        setup(&ctx);
        let (tx, rx) = mpsc::sync_channel(1);
        collect::run(tx, ctx.clone()).unwrap();
        let mut tm = TaskManager::with_receiver(rx);
        let mut host = eframe::Frame::_new_kittest();
        eframe::App::logic(&mut tm, &ctx, &mut host);

        let mut time = 0.0;
        let mut frame = |tm: &mut TaskManager, events: Vec<egui::Event>| {
            time += 0.05;
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(960.0, 680.0))),
                time: Some(time),
                events,
                ..Default::default()
            };
            let out = ctx.run_ui(input, |ui| eframe::App::ui(tm, ui, &mut host));
            let mut texts = Vec::new();
            for shape in out.shapes {
                if let egui::Shape::Text(t) = shape.shape {
                    texts.push((t.galley.text().to_owned(), t.pos + t.galley.size() / 2.0));
                }
            }
            texts
        };
        // 글자를 눌러 보고, 누른 뒤 화면의 글자를 돌려준다.
        let mut click = |tm: &mut TaskManager, text: &str| {
            for _ in 0..8 {
                frame(tm, vec![]);
            }
            let texts = frame(tm, vec![]);
            let pos = texts.iter().rev().find(|t| t.0.trim() == text).expect(text).1;
            frame(tm, vec![egui::Event::PointerMoved(pos)]);
            for pressed in [true, false] {
                let (button, modifiers) = (egui::PointerButton::Primary, egui::Modifiers::NONE);
                frame(tm, vec![egui::Event::PointerButton { pos, button, pressed, modifiers }]);
            }
            let texts = frame(tm, vec![]);
            texts.into_iter().map(|t| t.0).collect::<Vec<_>>()
        };

        click(&mut tm, "📈  성능");
        let texts = click(&mut tm, "메모리");
        assert!(tm.metric == "메모리" && texts.iter().any(|t| t == "커밋됨"));
        let disk = tm.now.as_ref().unwrap().metrics.iter().find(|m| m.title.starts_with("디스크"));
        let disk = disk.unwrap().title.clone();
        let texts = click(&mut tm, &disk);
        assert!(tm.metric == disk && texts.iter().any(|t| t == "읽기 속도"));

        click(&mut tm, "📋  세부 정보");
        tm.filter = child.id().to_string();
        click(&mut tm, "PING.EXE");
        assert!(matches!(tm.selected, Some(Target::Process(pid, _)) if pid == child.id()));
        click(&mut tm, "⊘ 작업 끝내기");
        click(&mut tm, "취소");
        assert!(tm.confirm.is_none() && child.try_wait().unwrap().is_none());
        click(&mut tm, "⊘ 작업 끝내기");
        click(&mut tm, "끝내기");
        assert_eq!(child.wait().unwrap().code(), Some(1));
    }
}
