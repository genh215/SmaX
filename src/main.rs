#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod analysis;
mod color;
mod model;
mod render;

use std::collections::HashSet;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui;
use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher};
use resvg::usvg::fontdb;

use analysis::{apply_transform, compute_fit, FitModelKind, FitResult};
use color::{edit_color, parse_hex_rgb};
use model::{
    load_xy_data_with_header, ArrowAnnotation, AspectRatioBasis, AxisKind, AxisScale, AxisSpec,
    DataPoint, ErrorDirection, LineConnect, LineStyle, LogTickMode, MarkerStyle, PlotKind,
    ProjectSpec, SeriesSpec, TextAnnotation, TickDirection, TickLabelFormat, XAxisTarget,
    YAxisTarget,
};
use render::{
    axis_title_rect_mm, effective_margins_mm, estimate_rich_text_width_mm, legend_rect_mm,
    rasterize_svg_rgb8, rasterize_svg_rgba8_premultiplied, render_axis_title_only_svg,
    render_legend_only_svg, render_svg, render_svg_with_options, rich_text_spans,
    save_png_with_dpi, save_tiff_lzw_with_dpi, RenderOptions,
};

struct MultiFileWatcher {
    _watcher: RecommendedWatcher,
    rx: Receiver<()>,
}

impl MultiFileWatcher {
    fn start(files: &[PathBuf], ctx: egui::Context) -> notify::Result<Self> {
        let mut dirs = HashSet::new();
        let mut names: HashSet<OsString> = HashSet::new();

        for f in files {
            if let Some(name) = f.file_name() {
                names.insert(name.to_os_string());
            }
            let parent = f
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."))
                .to_path_buf();
            dirs.insert(parent);
        }

        let (tx, rx) = mpsc::channel();
        let mut watcher = notify::recommended_watcher(move |res: notify::Result<Event>| {
            if let Ok(event) = res {
                let matched = event.paths.iter().any(|p| {
                    p.file_name()
                        .is_some_and(|n| names.contains(&n.to_os_string()))
                });
                if matched {
                    let _ = tx.send(());
                    ctx.request_repaint();
                }
            }
        })?;

        for dir in dirs {
            let _ = watcher.watch(&dir, RecursiveMode::NonRecursive);
        }
        Ok(Self { _watcher: watcher, rx })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InspectorTab {
    File,
    Series,
    XAxis,
    YAxis,
    UAxis,
    RAxis,
    Annot,
    Frame,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DragTarget {
    None,
    Legend,
    AxisTitle(AxisKind),
    Text(usize),
    ArrowStart(usize),
    ArrowEnd(usize),
    ArrowBody(usize),
}

struct DragLegendOverlay {
    texture: egui::TextureHandle,
    pad_l_mm: f64,
    pad_t_mm: f64,
    svg_w_mm: f64,
    svg_h_mm: f64,
}

struct DragAxisTitleOverlay {
    texture: egui::TextureHandle,
    origin_x_mm: f64,
    origin_y_mm: f64,
    svg_w_mm: f64,
    svg_h_mm: f64,
    start_off_x_mm: f64,
    start_off_y_mm: f64,
}

struct SmaXApp {
    spec: ProjectSpec,
    project_path: Option<PathBuf>,
    raw_data: Vec<Result<Vec<DataPoint>, String>>,
    series_data: Vec<Vec<DataPoint>>,
    fit_results: Vec<Option<FitResult>>,
    series_errors: Vec<(usize, String)>,
    selected_series: Option<usize>,
    selected_text: Option<usize>,
    selected_arrow: Option<usize>,
    active_tab: InspectorTab,
    drag_target: DragTarget,
    drag_legend_overlay: Option<DragLegendOverlay>,
    drag_axis_title_overlay: Option<DragAxisTitleOverlay>,
    watcher: Option<MultiFileWatcher>,
    reload_at: Option<Instant>,
    fontdb: Arc<fontdb::Database>,
    preview_texture: Option<egui::TextureHandle>,
    initial_auto_scaled: bool,
    show_markup_cheatsheet: bool,
    confirm_reset: bool,
    dirty: bool,
    export_dpi: u32,
    status_message: String,
    hover_readout: String,
}

impl SmaXApp {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        setup_windows_japanese_font(&cc.egui_ctx);
        cc.egui_ctx.set_visuals(egui::Visuals::light());

        let mut db = fontdb::Database::new();
        db.load_system_fonts();

        Self {
            spec: ProjectSpec::load_default_or_builtin(),
            project_path: None,
            raw_data: Vec::new(),
            series_data: Vec::new(),
            fit_results: Vec::new(),
            series_errors: Vec::new(),
            selected_series: None,
            selected_text: None,
            selected_arrow: None,
            active_tab: InspectorTab::Series,
            drag_target: DragTarget::None,
            drag_legend_overlay: None,
            drag_axis_title_overlay: None,
            watcher: None,
            reload_at: None,
            fontdb: Arc::new(db),
            preview_texture: None,
            initial_auto_scaled: false,
            show_markup_cheatsheet: false,
            confirm_reset: false,
            dirty: true,
            export_dpi: 600,
            status_message: "CSV/TSV または .toml をドロップして開始".to_string(),
            hover_readout: "凡例・軸ラベル・注釈はドラッグで移動 / 軸や枠はダブルクリックで設定へ".to_string(),
        }
    }

    fn project_dir(&self) -> Option<&Path> {
        self.project_path.as_deref().and_then(|p| p.parent())
    }

    fn add_csv_files(&mut self, paths: Vec<PathBuf>, ctx: &egui::Context) {
        for path in paths {
            let idx = self.spec.series.len();
            self.spec.series.push(SeriesSpec::new_for_file(&path, idx));
            self.selected_series = Some(idx);
        }
        self.active_tab = InspectorTab::Series;
        self.reload_all_series(ctx);
    }

    fn update_window_title(&self, ctx: &egui::Context) {
        let ver = env!("CARGO_PKG_VERSION");
        let title = match self
            .project_path
            .as_deref()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy())
        {
            Some(name) => format!("SmaX v{ver} — {name}"),
            None => format!("SmaX v{ver}"),
        };
        ctx.send_viewport_cmd(egui::ViewportCommand::Title(title));
    }

    fn request_reset(&mut self, ctx: &egui::Context) {
        let is_empty = self.spec.series.is_empty()
            && self.spec.text_annotations.is_empty()
            && self.spec.arrow_annotations.is_empty()
            && self.project_path.is_none();
        if is_empty {
            self.reset_new_project(ctx);
        } else {
            self.confirm_reset = true;
        }
    }

    fn reset_new_project(&mut self, ctx: &egui::Context) {
        self.spec = ProjectSpec::load_default_or_builtin();
        self.project_path = None;
        self.raw_data.clear();
        self.series_data.clear();
        self.fit_results.clear();
        self.series_errors.clear();
        self.selected_series = None;
        self.selected_text = None;
        self.selected_arrow = None;
        self.active_tab = InspectorTab::Series;
        self.drag_target = DragTarget::None;
        self.drag_legend_overlay = None;
        self.drag_axis_title_overlay = None;
        self.watcher = None;
        self.reload_at = None;
        self.initial_auto_scaled = false;
        self.confirm_reset = false;
        self.dirty = true;
        self.status_message = "新規リセットしました。CSV/TSV または .toml をドロップして開始".to_string();
        self.update_window_title(ctx);
    }

    fn open_project_toml(&mut self, path: PathBuf, ctx: &egui::Context) {
        match ProjectSpec::load_toml(&path) {
            Ok(spec) => {
                self.spec = spec;
                self.project_path = Some(path.clone());
                self.update_window_title(ctx);
                self.selected_series = if self.spec.series.is_empty() { None } else { Some(0) };
                // 保存済みプロジェクトの軸範囲を維持するため初回自動調整済みとみなす
                self.initial_auto_scaled = true;
                self.reload_all_series_inner(ctx, false);
                if self.series_errors.is_empty() {
                    self.status_message = format!("プロジェクト読込: {}", path.display());
                }
            }
            Err(e) => self.status_message = format!("TOML読込エラー: {e}"),
        }
    }

    fn save_project_toml(&mut self, save_as: bool, ctx: &egui::Context) {
        let target = if !save_as { self.project_path.clone() } else { None }.or_else(|| {
            rfd::FileDialog::new()
                .add_filter("SmaX Project (TOML)", &["toml"])
                .set_file_name("graph_project.toml")
                .save_file()
        });

        if let Some(path) = target {
            let prev_dir = self.project_dir().map(|p| p.to_path_buf());
            match self.spec.save_toml(&path, prev_dir.as_deref()) {
                Ok(_) => {
                    self.project_path = Some(path.clone());
                    self.update_window_title(ctx);
                    self.status_message = format!("プロジェクト保存完了: {}", path.display());
                }
                Err(e) => self.status_message = format!("TOML保存エラー: {e}"),
            }
        }
    }

    fn reload_all_series(&mut self, ctx: &egui::Context) {
        self.reload_all_series_inner(ctx, true);
    }

    fn reload_all_series_inner(&mut self, ctx: &egui::Context, allow_auto_scale: bool) {
        let base_dir = self.project_dir().map(|p| p.to_path_buf());
        let mut raw_loaded = Vec::with_capacity(self.spec.series.len());
        let mut watch_paths = Vec::new();
        let mut first_header: Option<(Option<String>, Option<String>)> = None;

        for s in &self.spec.series {
            let resolved = ProjectSpec::resolve_data_path(base_dir.as_deref(), &s.data_path);
            watch_paths.push(resolved.clone());
            match load_xy_data_with_header(&resolved, s) {
                Ok(loaded) => {
                    if first_header.is_none() && (loaded.x_header.is_some() || loaded.y_header.is_some()) {
                        first_header = Some((loaded.x_header, loaded.y_header));
                    }
                    raw_loaded.push(Ok(loaded.points));
                }
                Err(e) => raw_loaded.push(Err(format!("データ読込エラー: {e}"))),
            }
        }

        self.raw_data = raw_loaded;
        self.recompute_transforms_and_fits();

        let has_points = self.series_data.iter().any(|v| !v.is_empty());
        if allow_auto_scale && has_points && !self.initial_auto_scaled {
            if let Some((xh, yh)) = first_header {
                if let Some(t) = xh {
                    self.spec.x_axis.title = t;
                }
                if let Some(t) = yh {
                    self.spec.y_axis.title = t;
                }
            }
            self.fit_axis_to_all_visible();
            self.initial_auto_scaled = true;
        }
        self.watcher = if watch_paths.is_empty() {
            None
        } else {
            MultiFileWatcher::start(&watch_paths, ctx.clone()).ok()
        };
        self.dirty = true;

        if self.series_errors.is_empty() {
            let total_pts: usize = self.series_data.iter().map(|v| v.len()).sum();
            self.status_message = format!(
                "読込完了: {} 系列 / 計 {} 点（監視中）",
                self.spec.series.len(),
                total_pts
            );
        }
    }

    fn recompute_transforms_and_fits(&mut self) {
        self.series_data.clear();
        self.fit_results.clear();
        self.series_errors.clear();

        for (idx, (s, raw)) in self.spec.series.iter().zip(&self.raw_data).enumerate() {
            let result = match raw {
                Ok(points) => apply_transform(points, &s.transform).map_err(|e| format!("数式エラー: {e}")),
                Err(e) => Err(e.clone()),
            };
            let transformed = match result {
                Ok(pts) => pts,
                Err(e) => {
                    // 系列の添字を保ち、失敗した系列の生データや以前のフィットを使わない。
                    self.series_errors.push((idx, e));
                    self.series_data.push(Vec::new());
                    self.fit_results.push(None);
                    continue;
                }
            };
            let fit = match compute_fit(&transformed, &s.fit) {
                Ok(res) => res,
                Err(e) => {
                    self.status_message = format!("フィットエラー ({}): {e}", s.name);
                    None
                }
            };
            self.series_data.push(transformed);
            self.fit_results.push(fit);
        }
        if !self.series_errors.is_empty() {
            self.status_message.clear();
        }
        self.dirty = true;
    }

    fn can_export_plot(&self) -> bool {
        !self
            .series_errors
            .iter()
            .any(|&(idx, _)| self.spec.series.get(idx).is_some_and(|s| s.visible))
    }

    fn fit_axis_to_all_visible(&mut self) {
        fit_axis_pair(&mut self.spec.x_axis, XAxisTarget::BottomX, &self.spec.series, &self.series_data);
        fit_axis_pair(&mut self.spec.y_axis, YAxisTarget::LeftY, &self.spec.series, &self.series_data);
        if !self.spec.sync_u_with_x {
            fit_axis_pair(&mut self.spec.u_axis, XAxisTarget::TopU, &self.spec.series, &self.series_data);
        }
        if !self.spec.sync_r_with_y {
            fit_axis_pair(&mut self.spec.r_axis, YAxisTarget::RightR, &self.spec.series, &self.series_data);
        }
    }

    fn poll_watcher(&mut self, ctx: &egui::Context) {
        if let Some(watcher) = &self.watcher {
            let mut got = false;
            while watcher.rx.try_recv().is_ok() {
                got = true;
            }
            if got {
                self.reload_at = Some(Instant::now() + Duration::from_millis(150));
            }
        }
        if let Some(deadline) = self.reload_at {
            let now = Instant::now();
            if now >= deadline {
                self.reload_at = None;
                self.reload_all_series(ctx);
            } else {
                ctx.request_repaint_after(deadline - now);
            }
        }
    }

    fn refresh_preview_with_options(&mut self, ctx: &egui::Context, opts: RenderOptions) {
        let svg = render_svg_with_options(&self.spec, &self.series_data, &self.fit_results, opts);
        match rasterize_svg_rgb8(&svg, 150.0, Arc::clone(&self.fontdb)) {
            Ok((w, h, rgb)) => {
                let image = egui::ColorImage::from_rgb([w as usize, h as usize], &rgb);
                self.preview_texture = Some(ctx.load_texture("graph_preview", image, egui::TextureOptions::LINEAR));
                self.dirty = false;
            }
            Err(e) => {
                self.status_message = format!("プレビュー生成エラー: {e}");
                // 失敗が続く限り毎フレーム再ラスタライズされないよう、dirtyを落として
                // 次に何かが変わったときだけ再試行する
                self.dirty = false;
            }
        }
    }

    fn refresh_preview(&mut self, ctx: &egui::Context) {
        self.refresh_preview_with_options(ctx, RenderOptions::default());
    }

    fn axis_ref(&self, kind: AxisKind) -> &AxisSpec {
        match kind {
            AxisKind::X => &self.spec.x_axis,
            AxisKind::Y => &self.spec.y_axis,
            AxisKind::U => &self.spec.u_axis,
            AxisKind::R => &self.spec.r_axis,
        }
    }

    fn axis_mut(&mut self, kind: AxisKind) -> &mut AxisSpec {
        match kind {
            AxisKind::X => &mut self.spec.x_axis,
            AxisKind::Y => &mut self.spec.y_axis,
            AxisKind::U => &mut self.spec.u_axis,
            AxisKind::R => &mut self.spec.r_axis,
        }
    }

    fn begin_drag_layer(&mut self, ctx: &egui::Context) {
        self.drag_legend_overlay = None;
        self.drag_axis_title_overlay = None;
        match self.drag_target {
            DragTarget::Legend => {
                // 凡例を除いた背景グラフを1回だけ描画し、凡例自体は透過テクスチャとしてキャッシュする
                self.refresh_preview_with_options(
                    ctx,
                    RenderOptions {
                        hide_legend: true,
                        ..Default::default()
                    },
                );
                self.drag_legend_overlay = render_legend_only_svg(&self.spec).and_then(
                    |(svg, pad_l_mm, pad_t_mm, svg_w_mm, svg_h_mm)| {
                        let (w, h, rgba) =
                            rasterize_svg_rgba8_premultiplied(&svg, 150.0, Arc::clone(&self.fontdb))
                                .ok()?;
                        let image = egui::ColorImage::from_rgba_premultiplied(
                            [w as usize, h as usize],
                            &rgba,
                        );
                        let texture = ctx.load_texture(
                            "drag_legend_overlay",
                            image,
                            egui::TextureOptions::LINEAR,
                        );
                        Some(DragLegendOverlay {
                            texture,
                            pad_l_mm,
                            pad_t_mm,
                            svg_w_mm,
                            svg_h_mm,
                        })
                    },
                );
            }
            DragTarget::AxisTitle(kind) => {
                self.refresh_preview_with_options(
                    ctx,
                    RenderOptions {
                        hide_axis_title: Some(kind),
                        ..Default::default()
                    },
                );
                let (start_off_x_mm, start_off_y_mm) = {
                    let ax = self.axis_ref(kind);
                    (ax.title_offset_x_mm, ax.title_offset_y_mm)
                };
                self.drag_axis_title_overlay = render_axis_title_only_svg(&self.spec, kind).and_then(
                    |(svg, origin_x_mm, origin_y_mm, svg_w_mm, svg_h_mm)| {
                        let (w, h, rgba) =
                            rasterize_svg_rgba8_premultiplied(&svg, 150.0, Arc::clone(&self.fontdb))
                                .ok()?;
                        let image = egui::ColorImage::from_rgba_premultiplied(
                            [w as usize, h as usize],
                            &rgba,
                        );
                        let texture = ctx.load_texture(
                            "drag_axis_title_overlay",
                            image,
                            egui::TextureOptions::LINEAR,
                        );
                        Some(DragAxisTitleOverlay {
                            texture,
                            origin_x_mm,
                            origin_y_mm,
                            svg_w_mm,
                            svg_h_mm,
                            start_off_x_mm,
                            start_off_y_mm,
                        })
                    },
                );
            }
            DragTarget::Text(i) => {
                self.refresh_preview_with_options(
                    ctx,
                    RenderOptions {
                        hide_text: Some(i),
                        ..Default::default()
                    },
                );
            }
            DragTarget::ArrowStart(i) | DragTarget::ArrowEnd(i) | DragTarget::ArrowBody(i) => {
                self.refresh_preview_with_options(
                    ctx,
                    RenderOptions {
                        hide_arrow: Some(i),
                        ..Default::default()
                    },
                );
            }
            DragTarget::None => {}
        }
        ctx.request_repaint();
    }

    fn end_drag_layer(&mut self, ctx: &egui::Context) {
        if self.drag_target != DragTarget::None {
            self.drag_target = DragTarget::None;
            self.drag_legend_overlay = None;
            self.drag_axis_title_overlay = None;
            self.refresh_preview(ctx);
            ctx.request_repaint();
        }
    }

    fn export_svg(&mut self) {
        if let Some(path) = rfd::FileDialog::new()
            .add_filter("SVG Vector Image", &["svg"])
            .set_file_name("graph.svg")
            .save_file()
        {
            let svg = render_svg(&self.spec, &self.series_data, &self.fit_results);
            match fs::write(&path, svg) {
                Ok(_) => self.status_message = format!("SVG保存完了: {}", path.display()),
                Err(e) => self.status_message = format!("SVG保存エラー: {e}"),
            }
        }
    }

    fn export_raster(&mut self, is_tiff: bool) {
        let dpi = self.export_dpi;
        let (filter_name, ext, default_name) = if is_tiff {
            ("TIFF Image (LZW)", "tif", format!("graph_{dpi}dpi.tif"))
        } else {
            ("PNG Image", "png", format!("graph_{dpi}dpi.png"))
        };

        if let Some(path) = rfd::FileDialog::new()
            .add_filter(filter_name, &[ext])
            .set_file_name(&default_name)
            .save_file()
        {
            let svg = render_svg(&self.spec, &self.series_data, &self.fit_results);
            let res = rasterize_svg_rgb8(&svg, dpi as f32, Arc::clone(&self.fontdb)).and_then(|(w, h, rgb)| {
                if is_tiff {
                    save_tiff_lzw_with_dpi(&path, w, h, &rgb, dpi)?;
                } else {
                    save_png_with_dpi(&path, w, h, &rgb, dpi as f64)?;
                }
                Ok((w, h))
            });
            match res {
                Ok((w, h)) => {
                    self.status_message = format!("保存完了 ({w}x{h} px @ {dpi} DPI): {}", path.display());
                }
                Err(e) => self.status_message = format!("書き出しエラー: {e}"),
            }
        }
    }
}

fn fit_axis_pair(
    axis: &mut AxisSpec,
    target: impl Into<AxisTargetWrap>,
    series: &[SeriesSpec],
    data: &[Vec<DataPoint>],
) {
    let target = target.into();
    let (mut vmin, mut vmax) = (f64::INFINITY, f64::NEG_INFINITY);
    let mut found = false;

    for (s, pts) in series.iter().zip(data.iter()) {
        if !s.visible {
            continue;
        }
        let matched = match target {
            AxisTargetWrap::X(xt) => s.x_target == xt,
            AxisTargetWrap::Y(yt) => s.y_target == yt,
        };
        if !matched {
            continue;
        }
        for pt in pts {
            match target {
                AxisTargetWrap::X(_) => {
                    if axis.scale == AxisScale::Log10 && pt.x <= 0.0 { continue; }
                    vmin = vmin.min(pt.x);
                    vmax = vmax.max(pt.x);
                    found = true;
                }
                AxisTargetWrap::Y(_) => {
                    let err = pt.y_err.unwrap_or(0.0);
                    let lo = pt.y - err;
                    let hi = pt.y + err;
                    if axis.scale == AxisScale::Log10 {
                        if pt.y > 0.0 {
                            vmin = vmin.min(if lo > 0.0 { lo } else { pt.y });
                            vmax = vmax.max(hi);
                            found = true;
                        }
                    } else {
                        vmin = vmin.min(lo);
                        vmax = vmax.max(hi);
                        found = true;
                    }
                }
            }
        }
    }
    if !found {
        return;
    }
    match axis.scale {
        AxisScale::Linear => {
            let pad = if (vmax - vmin).abs() < 1e-12 { 1.0 } else { (vmax - vmin) * 0.05 };
            axis.min = vmin - pad;
            axis.max = vmax + pad;
        }
        AxisScale::Log10 => {
            axis.min = vmin * 0.8;
            axis.max = vmax * 1.25;
        }
    }
}

#[derive(Clone, Copy)]
enum AxisTargetWrap {
    X(XAxisTarget),
    Y(YAxisTarget),
}
impl From<XAxisTarget> for AxisTargetWrap {
    fn from(v: XAxisTarget) -> Self { Self::X(v) }
}
impl From<YAxisTarget> for AxisTargetWrap {
    fn from(v: YAxisTarget) -> Self { Self::Y(v) }
}

impl eframe::App for SmaXApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw.dropped_files.iter().filter_map(|f| f.path.clone()).collect()
        });
        if !dropped.is_empty() {
            if let Some(toml_path) = dropped.iter().find(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("toml"))) {
                self.open_project_toml(toml_path.clone(), ctx);
            } else {
                self.add_csv_files(dropped, ctx);
            }
        }

        self.poll_watcher(ctx);
        if self.dirty && self.drag_target == DragTarget::None {
            self.refresh_preview(ctx);
        }

        egui::SidePanel::left("controls")
            .default_width(390.0)
            .min_width(370.0)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    ui.selectable_value(&mut self.active_tab, InspectorTab::File, "ファイル");
                    ui.selectable_value(&mut self.active_tab, InspectorTab::Series, "系列");
                    ui.selectable_value(&mut self.active_tab, InspectorTab::XAxis, "X軸");
                    ui.selectable_value(&mut self.active_tab, InspectorTab::YAxis, "Y軸");
                    ui.selectable_value(&mut self.active_tab, InspectorTab::UAxis, "U軸");
                    ui.selectable_value(&mut self.active_tab, InspectorTab::RAxis, "R軸");
                    ui.selectable_value(&mut self.active_tab, InspectorTab::Annot, "注釈");
                    ui.selectable_value(&mut self.active_tab, InspectorTab::Frame, "枠");
                });
                ui.separator();

                let mut visual_changed = false;
                let mut reload_needed = false;
                let mut recalc_needed = false;

                egui::TopBottomPanel::bottom("controls_footer")
                    .frame(egui::Frame::NONE.inner_margin(egui::Margin::symmetric(0, 4)))
                    .show_inside(ui, |ui| {
                        ui.separator();
                        for (idx, error) in &self.series_errors {
                            if let Some(s) = self.spec.series.get(*idx) {
                                ui.colored_label(ui.visuals().error_fg_color, format!("{} — {error}", s.name));
                            }
                        }
                        ui.horizontal_wrapped(|ui| {
                            if ui
                                .small_button("? 記号・書式")
                                .on_hover_text("特殊文字・斜体・上付/下付チートシートを表示")
                                .clicked()
                            {
                                self.show_markup_cheatsheet = !self.show_markup_cheatsheet;
                            }
                            ui.small(&self.status_message);
                        });
                    });

                egui::ScrollArea::vertical().show(ui, |ui| {
                    match self.active_tab {
                        InspectorTab::Series => {
                            ui.horizontal(|ui| {
                                ui.heading("データ系列");
                                if ui.button("＋ CSVを追加").clicked() {
                                    if let Some(paths) = rfd::FileDialog::new()
                                        .add_filter("Data Files", &["csv", "tsv", "txt", "dat"])
                                        .pick_files()
                                    {
                                        self.add_csv_files(paths, ctx);
                                    }
                                }
                            });

                            let series_len = self.spec.series.len();
                            let mut remove_idx = None;
                            let mut swap_pair: Option<(usize, usize)> = None;
                            for idx in 0..series_len {
                                let is_selected = self.selected_series == Some(idx);
                                ui.horizontal(|ui| {
                                    visual_changed |= ui.checkbox(&mut self.spec.series[idx].visible, "").changed();
                                    let label = format!(
                                        "{} ({}点)",
                                        self.spec.series[idx].name,
                                        self.series_data.get(idx).map_or(0, |v| v.len())
                                    );
                                    if ui.selectable_label(is_selected, label).clicked() {
                                        self.selected_series = Some(idx);
                                    }
                                    if ui.add_enabled(idx > 0, egui::Button::new("↑").small()).on_hover_text("上へ移動").clicked() {
                                        swap_pair = Some((idx - 1, idx));
                                    }
                                    if ui.add_enabled(idx + 1 < series_len, egui::Button::new("↓").small()).on_hover_text("下へ移動").clicked() {
                                        swap_pair = Some((idx, idx + 1));
                                    }
                                    if ui.small_button("×").on_hover_text("系列を削除").clicked() {
                                        remove_idx = Some(idx);
                                    }
                                });
                            }

                            if let Some((a, b)) = swap_pair {
                                self.spec.series.swap(a, b);
                                if a < self.raw_data.len() && b < self.raw_data.len() {
                                    self.raw_data.swap(a, b);
                                }
                                if a < self.series_data.len() && b < self.series_data.len() {
                                    self.series_data.swap(a, b);
                                }
                                if a < self.fit_results.len() && b < self.fit_results.len() {
                                    self.fit_results.swap(a, b);
                                }
                                for (err_idx, _) in &mut self.series_errors {
                                    if *err_idx == a {
                                        *err_idx = b;
                                    } else if *err_idx == b {
                                        *err_idx = a;
                                    }
                                }
                                if self.selected_series == Some(a) {
                                    self.selected_series = Some(b);
                                } else if self.selected_series == Some(b) {
                                    self.selected_series = Some(a);
                                }
                                visual_changed = true;
                            }

                            if let Some(idx) = remove_idx {
                                self.spec.series.remove(idx);
                                if idx < self.raw_data.len() { let _ = self.raw_data.remove(idx); }
                                if idx < self.series_data.len() { self.series_data.remove(idx); }
                                if idx < self.fit_results.len() { self.fit_results.remove(idx); }
                                self.series_errors.clear();
                                self.selected_series = if self.spec.series.is_empty() {
                                    None
                                } else {
                                    Some(idx.min(self.spec.series.len() - 1))
                                };
                                reload_needed = true;
                            }

                            if !self.spec.series.is_empty() {
                                visual_changed |= edit_legend_font_size(ui, &mut self.spec.legend_font_size_mm);
                            }

                            let mut assigned_top_u = false;
                            let mut assigned_right_r = false;
                            if let Some(idx) = self.selected_series {
                                if let Some(s) = self.spec.series.get_mut(idx) {
                                    ui.add_space(6.0);
                                    ui.group(|ui| {
                                        ui.horizontal(|ui| {
                                            ui.label("凡例名:");
                                            visual_changed |= ui.text_edit_singleline(&mut s.name).changed();
                                        });
                                        ui.horizontal(|ui| {
                                            ui.label("割当軸:");
                                            visual_changed |= ui.selectable_value(&mut s.x_target, XAxisTarget::BottomX, "下(X)").changed();
                                            if ui.selectable_value(&mut s.x_target, XAxisTarget::TopU, "上(U)").changed() {
                                                assigned_top_u = true;
                                                visual_changed = true;
                                            }
                                            ui.separator();
                                            visual_changed |= ui.selectable_value(&mut s.y_target, YAxisTarget::LeftY, "左(Y)").changed();
                                            if ui.selectable_value(&mut s.y_target, YAxisTarget::RightR, "右(R)").changed() {
                                                assigned_right_r = true;
                                                visual_changed = true;
                                            }
                                        });
                                        ui.horizontal(|ui| {
                                            ui.label("X列:");
                                            reload_needed |= ui.add(egui::DragValue::new(&mut s.x_col).range(1..=64)).changed();
                                            ui.label("Y列:");
                                            reload_needed |= ui.add(egui::DragValue::new(&mut s.y_col).range(1..=64)).changed();
                                            ui.label("誤差列:");
                                            reload_needed |= ui.add(egui::DragValue::new(&mut s.y_err_col).range(0..=64)).changed();
                                        });
                                        ui.horizontal(|ui| {
                                            ui.label("スキップ:");
                                            reload_needed |= ui.add(egui::DragValue::new(&mut s.skip_lines).range(0..=10000)).changed();
                                            ui.label("ステップ:");
                                            reload_needed |= ui.add(egui::DragValue::new(&mut s.step).range(1..=1000)).changed();
                                        });

                                        ui.horizontal(|ui| {
                                            ui.label("形式:");
                                            visual_changed |= ui.selectable_value(&mut s.plot_kind, PlotKind::ScatterLine, PlotKind::ScatterLine.label()).changed();
                                            visual_changed |= ui.selectable_value(&mut s.plot_kind, PlotKind::Bar, PlotKind::Bar.label()).changed();
                                        });

                                        ui.horizontal(|ui| {
                                            ui.label("色:");
                                            visual_changed |= edit_color(ui, &mut s.color_hex, &mut self.status_message);
                                        });

                                        match s.plot_kind {
                                            PlotKind::ScatterLine => {
                                                ui.horizontal(|ui| {
                                                    ui.label("線種:");
                                                    egui::ComboBox::from_id_salt("line_style")
                                                        .selected_text(s.line_style.label())
                                                        .show_ui(ui, |ui| {
                                                            for st in [LineStyle::Solid, LineStyle::Dashed, LineStyle::Dotted, LineStyle::DashDot, LineStyle::None] {
                                                                visual_changed |= ui.selectable_value(&mut s.line_style, st, st.label()).changed();
                                                            }
                                                        });
                                                    egui::ComboBox::from_id_salt("line_conn")
                                                        .selected_text(s.line_connect.label())
                                                        .show_ui(ui, |ui| {
                                                            for c in [LineConnect::Straight, LineConnect::StepMid, LineConnect::StepPost] {
                                                                visual_changed |= ui.selectable_value(&mut s.line_connect, c, c.label()).changed();
                                                            }
                                                        });
                                                });
                                                ui.horizontal(|ui| {
                                                    ui.label("線幅(mm):");
                                                    visual_changed |= ui.add(egui::DragValue::new(&mut s.line_width_mm).speed(0.05).range(0.1..=3.0)).changed();
                                                    ui.label("記号:");
                                                    egui::ComboBox::from_id_salt("marker_style")
                                                        .selected_text(s.marker.label())
                                                        .show_ui(ui, |ui| {
                                                            for mk in MarkerStyle::ALL {
                                                                visual_changed |= ui.selectable_value(&mut s.marker, mk, mk.label()).changed();
                                                            }
                                                        });
                                                });
                                                ui.horizontal(|ui| {
                                                    ui.label("記号半径(mm):");
                                                    visual_changed |= ui.add(egui::DragValue::new(&mut s.marker_size_mm).speed(0.05).range(0.3..=5.0)).changed();
                                                    ui.label("太さ:");
                                                    visual_changed |= ui.add(egui::DragValue::new(&mut s.marker_stroke_mm).speed(0.05).range(0.1..=2.0)).changed();
                                                });
                                            }
                                            PlotKind::Bar => {
                                                ui.horizontal(|ui| {
                                                    ui.label("棒幅(mm):");
                                                    visual_changed |= ui.add(egui::DragValue::new(&mut s.bar.width_mm).speed(0.2).range(0.5..=30.0)).changed();
                                                    ui.label("オフセット:");
                                                    visual_changed |= ui.add(egui::DragValue::new(&mut s.bar.offset_mm).speed(0.2).range(-30.0..=30.0)).changed();
                                                });
                                                ui.horizontal(|ui| {
                                                    ui.label("基準Y:");
                                                    visual_changed |= ui.add(egui::DragValue::new(&mut s.bar.baseline_y).speed(0.5)).changed();
                                                    ui.label("不透明度:");
                                                    visual_changed |= ui.add(egui::DragValue::new(&mut s.bar.fill_opacity).speed(0.05).range(0.0..=1.0)).changed();
                                                });
                                                ui.horizontal(|ui| {
                                                    ui.label("枠線幅(mm):");
                                                    visual_changed |= ui.add(egui::DragValue::new(&mut s.bar.stroke_width_mm).speed(0.05).range(0.0..=2.0)).changed();
                                                    ui.small("(0で枠なし)");
                                                });
                                            }
                                        }

                                        if s.y_err_col > 0 {
                                            ui.horizontal(|ui| {
                                                ui.label("誤差キャップ:");
                                                visual_changed |= ui.add(egui::DragValue::new(&mut s.error_bar.cap_width_mm).speed(0.1).range(0.0..=10.0)).changed();
                                                egui::ComboBox::from_id_salt("err_dir")
                                                    .selected_text(s.error_bar.direction.label())
                                                    .show_ui(ui, |ui| {
                                                        for d in [ErrorDirection::Both, ErrorDirection::PlusOnly, ErrorDirection::MinusOnly] {
                                                            visual_changed |= ui.selectable_value(&mut s.error_bar.direction, d, d.label()).changed();
                                                        }
                                                    });
                                            });
                                        }

                                        ui.collapsing("数式変換", |ui| {
                                            ui.horizontal(|ui| {
                                                ui.label("X倍率:");
                                                recalc_needed |= ui.add(egui::DragValue::new(&mut s.transform.x_scale).speed(0.1)).changed();
                                                ui.label("+");
                                                recalc_needed |= ui.add(egui::DragValue::new(&mut s.transform.x_offset).speed(0.1)).changed();
                                            });
                                            ui.horizontal(|ui| {
                                                ui.label("Y倍率:");
                                                recalc_needed |= ui.add(egui::DragValue::new(&mut s.transform.y_scale).speed(0.1)).changed();
                                                ui.label("+");
                                                recalc_needed |= ui.add(egui::DragValue::new(&mut s.transform.y_offset).speed(0.1)).changed();
                                            });
                                            ui.label("X式 (変数 x, y):");
                                            recalc_needed |= ui.text_edit_singleline(&mut s.transform.x_expr).changed();
                                            ui.label("Y式 (変数 x, y):");
                                            recalc_needed |= ui.text_edit_singleline(&mut s.transform.y_expr).changed();
                                        });

                                        ui.collapsing("最小二乗フィット", |ui| {
                                            egui::ComboBox::from_id_salt("fit_model")
                                                .selected_text(s.fit.model.label())
                                                .show_ui(ui, |ui| {
                                                    for m in [
                                                        FitModelKind::None,
                                                        FitModelKind::Polynomial { degree: 1 },
                                                        FitModelKind::Polynomial { degree: 2 },
                                                        FitModelKind::Polynomial { degree: 3 },
                                                        FitModelKind::ExponentialDecay,
                                                        FitModelKind::Gaussian,
                                                        FitModelKind::Lorentzian,
                                                    ] {
                                                        recalc_needed |= ui.selectable_value(&mut s.fit.model, m, m.label()).changed();
                                                    }
                                                });
                                            ui.horizontal(|ui| {
                                                ui.label("色:");
                                                visual_changed |= edit_color(ui, &mut s.fit.color_hex, &mut self.status_message);
                                                ui.label("太さ(mm):");
                                                visual_changed |= ui.add(egui::DragValue::new(&mut s.fit.line_width_mm).speed(0.05).range(0.1..=3.0)).changed();
                                            });
                                            if ui.checkbox(&mut s.fit.use_range, "範囲を指定 (トリミング)").changed() {
                                                if s.fit.use_range {
                                                    if let Some(pts) = self.series_data.get(idx) {
                                                        if !pts.is_empty() {
                                                            let in_range = pts
                                                                .iter()
                                                                .filter(|p| p.x >= s.fit.range_min && p.x <= s.fit.range_max)
                                                                .count();
                                                            if in_range < 3 || s.fit.range_min >= s.fit.range_max {
                                                                s.fit.range_min = pts.iter().map(|p| p.x).fold(f64::INFINITY, f64::min);
                                                                s.fit.range_max = pts.iter().map(|p| p.x).fold(f64::NEG_INFINITY, f64::max);
                                                            }
                                                        }
                                                    }
                                                }
                                                recalc_needed = true;
                                            }
                                            if s.fit.use_range {
                                                let fit_speed = ((s.fit.range_max - s.fit.range_min).abs() * 0.01).clamp(1e-9, 100.0);
                                                ui.horizontal(|ui| {
                                                    recalc_needed |= ui.add(egui::DragValue::new(&mut s.fit.range_min).speed(fit_speed).max_decimals(6)).changed();
                                                    ui.label("〜");
                                                    recalc_needed |= ui.add(egui::DragValue::new(&mut s.fit.range_max).speed(fit_speed).max_decimals(6)).changed();
                                                });
                                            }
                                            if let Some(Some(res)) = self.fit_results.get(idx) {
                                                ui.small(&res.summary);
                                            }
                                        });
                                    });
                                }
                            }
                            if assigned_top_u {
                                self.spec.u_axis.visible = true;
                                if self.spec.sync_u_with_x {
                                    self.spec.sync_u_with_x = false;
                                    self.spec.u_axis.show_labels = true;
                                    fit_axis_pair(&mut self.spec.u_axis, XAxisTarget::TopU, &self.spec.series, &self.series_data);
                                }
                            }
                            if assigned_right_r {
                                self.spec.r_axis.visible = true;
                                if self.spec.sync_r_with_y {
                                    self.spec.sync_r_with_y = false;
                                    self.spec.r_axis.show_labels = true;
                                    fit_axis_pair(&mut self.spec.r_axis, YAxisTarget::RightR, &self.spec.series, &self.series_data);
                                }
                            }
                        }
                        InspectorTab::XAxis => {
                            ui.heading("X軸 (下辺)");
                            visual_changed |= edit_axis_ui(
                                ui,
                                "x_axis",
                                &mut self.spec.x_axis,
                                XAxisTarget::BottomX,
                                (&self.spec.series, &self.series_data),
                                true,
                            );
                        }
                        InspectorTab::YAxis => {
                            ui.heading("Y軸 (左辺)");
                            visual_changed |= edit_axis_ui(
                                ui,
                                "y_axis",
                                &mut self.spec.y_axis,
                                YAxisTarget::LeftY,
                                (&self.spec.series, &self.series_data),
                                true,
                            );
                        }
                        InspectorTab::UAxis => {
                            ui.heading("U軸 (上辺)");
                            visual_changed |= ui.checkbox(&mut self.spec.u_axis.visible, "この軸を表示する").changed();
                            visual_changed |= ui.checkbox(&mut self.spec.sync_u_with_x, "X軸と同じ設定を使う").changed();
                            if !self.spec.sync_u_with_x {
                                visual_changed |= edit_axis_ui(
                                    ui,
                                    "u_axis",
                                    &mut self.spec.u_axis,
                                    XAxisTarget::TopU,
                                    (&self.spec.series, &self.series_data),
                                    false,
                                );
                            }
                        }
                        InspectorTab::RAxis => {
                            ui.heading("R軸 (右辺)");
                            visual_changed |= ui.checkbox(&mut self.spec.r_axis.visible, "この軸を表示する").changed();
                            visual_changed |= ui.checkbox(&mut self.spec.sync_r_with_y, "Y軸と同じ設定を使う").changed();
                            if !self.spec.sync_r_with_y {
                                visual_changed |= edit_axis_ui(
                                    ui,
                                    "r_axis",
                                    &mut self.spec.r_axis,
                                    YAxisTarget::RightR,
                                    (&self.spec.series, &self.series_data),
                                    false,
                                );
                            }
                        }
                        InspectorTab::Annot => {
                            ui.heading("自由テキスト・矢印（ドラッグ移動可）");

                            ui.horizontal(|ui| {
                                if ui.button("＋ テキスト追加").clicked() {
                                    self.spec.text_annotations.push(TextAnnotation::default());
                                    self.selected_text = Some(self.spec.text_annotations.len() - 1);
                                    visual_changed = true;
                                }
                                if ui.button("＋ 矢印追加").clicked() {
                                    self.spec.arrow_annotations.push(ArrowAnnotation::default());
                                    self.selected_arrow = Some(self.spec.arrow_annotations.len() - 1);
                                    visual_changed = true;
                                }
                            });

                            ui.separator();
                            ui.label("テキスト一覧");
                            let mut rm_txt = None;
                            for i in 0..self.spec.text_annotations.len() {
                                let sel = self.selected_text == Some(i);
                                ui.horizontal(|ui| {
                                    if ui.selectable_label(sel, format!("#{} {}", i + 1, self.spec.text_annotations[i].text)).clicked() {
                                        self.selected_text = Some(i);
                                    }
                                    if ui.small_button("×").clicked() {
                                        rm_txt = Some(i);
                                    }
                                });
                            }
                            if let Some(i) = rm_txt {
                                self.spec.text_annotations.remove(i);
                                self.selected_text = None;
                                visual_changed = true;
                            }
                            if let Some(i) = self.selected_text {
                                if let Some(t) = self.spec.text_annotations.get_mut(i) {
                                    ui.group(|ui| {
                                        ui.label("内容 (^{}, _{}, \\alpha 等可):");
                                        visual_changed |= ui.text_edit_singleline(&mut t.text).changed();
                                        ui.horizontal(|ui| {
                                            ui.label("文字サイズ(mm):");
                                            visual_changed |= ui.add(egui::DragValue::new(&mut t.font_size_mm).speed(0.1).range(1.5..=15.0)).changed();
                                            visual_changed |= edit_color(ui, &mut t.color_hex, &mut self.status_message);
                                        });
                                        ui.horizontal(|ui| {
                                            ui.label("X(mm):");
                                            visual_changed |= ui.add(egui::DragValue::new(&mut t.x_mm).speed(0.2)).changed();
                                            ui.label("Y:");
                                            visual_changed |= ui.add(egui::DragValue::new(&mut t.y_mm).speed(0.2)).changed();
                                        });
                                    });
                                }
                            }

                            ui.separator();
                            ui.label("矢印一覧");
                            let mut rm_arr = None;
                            for i in 0..self.spec.arrow_annotations.len() {
                                let sel = self.selected_arrow == Some(i);
                                ui.horizontal(|ui| {
                                    if ui.selectable_label(sel, format!("矢印 #{}", i + 1)).clicked() {
                                        self.selected_arrow = Some(i);
                                    }
                                    if ui.small_button("×").clicked() {
                                        rm_arr = Some(i);
                                    }
                                });
                            }
                            if let Some(i) = rm_arr {
                                self.spec.arrow_annotations.remove(i);
                                self.selected_arrow = None;
                                visual_changed = true;
                            }
                            if let Some(i) = self.selected_arrow {
                                if let Some(a) = self.spec.arrow_annotations.get_mut(i) {
                                    ui.group(|ui| {
                                        ui.horizontal(|ui| {
                                            visual_changed |= ui.checkbox(&mut a.head_at_start, "始点矢尻").changed();
                                            visual_changed |= ui.checkbox(&mut a.head_at_end, "終点矢尻").changed();
                                        });
                                        ui.horizontal(|ui| {
                                            ui.label("太さ(mm):");
                                            visual_changed |= ui.add(egui::DragValue::new(&mut a.width_mm).speed(0.05).range(0.1..=3.0)).changed();
                                            ui.label("矢尻:");
                                            visual_changed |= ui.add(egui::DragValue::new(&mut a.head_len_mm).speed(0.1).range(0.5..=8.0)).changed();
                                            visual_changed |= edit_color(ui, &mut a.color_hex, &mut self.status_message);
                                        });
                                    });
                                }
                            }
                        }
                        InspectorTab::Frame => {
                            ui.heading("フレーム・共通設定");
                            ui.label("フォント固定: 英字 Arial / 日本語 BIZ UDPGothic");

                            ui.group(|ui| {
                                let (pw, ph) = self.spec.plot_size_mm();
                                ui.strong("アスペクト比");
                                ui.small(format!(
                                    "全体: {:.1} × {:.1} mm / プロット枠: {pw:.1} × {ph:.1} mm",
                                    self.spec.width_mm, self.spec.height_mm
                                ));
                                ui.horizontal(|ui| {
                                    ui.label("基準:");
                                    ui.selectable_value(&mut self.spec.aspect_ratio_basis, AspectRatioBasis::PlotArea, "プロット枠");
                                    ui.selectable_value(&mut self.spec.aspect_ratio_basis, AspectRatioBasis::Canvas, "画像全体");
                                });
                                ui.horizontal(|ui| {
                                    ui.label("横/縦:");
                                    let mut ratio = self.spec.current_aspect_ratio();
                                    if ui
                                        .add(
                                            egui::DragValue::new(&mut ratio)
                                                .speed(0.02)
                                                .range(0.4..=2.5)
                                                .fixed_decimals(2),
                                        )
                                        .changed()
                                    {
                                        self.spec.apply_aspect_ratio(ratio);
                                        visual_changed = true;
                                    }
                                });
                                ui.horizontal_wrapped(|ui| {
                                    for (label, r) in [
                                        ("1:1", 1.0),
                                        ("4:3", 4.0 / 3.0),
                                        ("3:2", 1.5),
                                        ("16:9", 16.0 / 9.0),
                                        ("3:4", 0.75),
                                    ] {
                                        if ui.small_button(label).clicked() {
                                            self.spec.apply_aspect_ratio(r);
                                            visual_changed = true;
                                        }
                                    }
                                });
                            });

                            ui.label("余白 (mm): 左 / 右 / 上 / 下");
                            ui.horizontal(|ui| {
                                visual_changed |= ui.add(egui::DragValue::new(&mut self.spec.margin_left_mm).range(2.0..=60.0)).changed();
                                visual_changed |= ui.add(egui::DragValue::new(&mut self.spec.margin_right_mm).range(2.0..=60.0)).changed();
                                visual_changed |= ui.add(egui::DragValue::new(&mut self.spec.margin_top_mm).range(2.0..=60.0)).changed();
                                visual_changed |= ui.add(egui::DragValue::new(&mut self.spec.margin_bottom_mm).range(2.0..=60.0)).changed();
                            });
                            ui.horizontal(|ui| {
                                visual_changed |= ui.checkbox(&mut self.spec.show_legend, "凡例を表示").changed();
                                visual_changed |= ui.checkbox(&mut self.spec.show_legend_frame, "凡例枠を表示").changed();
                            });
                            visual_changed |= edit_legend_font_size(ui, &mut self.spec.legend_font_size_mm);
                            if ui.button("凡例位置リセット").clicked() {
                                self.spec.legend_pos_mm = None;
                                visual_changed = true;
                            }
                            ui.separator();
                            if ui.button("現在の見た目をデフォルト保存 (Save as Default)").clicked() {
                                match self.spec.save_as_default() {
                                    Ok(p) => self.status_message = format!("共通設定を保存: {}", p.display()),
                                    Err(e) => self.status_message = format!("保存エラー: {e}"),
                                }
                            }
                            if ui.button("デフォルト設定で見た目を初期化").clicked() {
                                let keep_series = self.spec.series.clone();
                                let keep_txt = self.spec.text_annotations.clone();
                                let keep_arr = self.spec.arrow_annotations.clone();
                                self.spec = ProjectSpec::load_default_or_builtin();
                                self.spec.series = keep_series;
                                self.spec.text_annotations = keep_txt;
                                self.spec.arrow_annotations = keep_arr;
                                visual_changed = true;
                            }
                        }
                        InspectorTab::File => {
                            ui.heading("プロジェクト (TOML)");
                            ui.horizontal(|ui| {
                                if ui.button("開く").clicked() {
                                    if let Some(p) = rfd::FileDialog::new().add_filter("SmaX Project (TOML)", &["toml"]).pick_file() {
                                        self.open_project_toml(p, ctx);
                                    }
                                }
                                if ui.button("上書き保存").clicked() {
                                    self.save_project_toml(false, ctx);
                                }
                                if ui.button("別名保存").clicked() {
                                    self.save_project_toml(true, ctx);
                                }
                            });
                            ui.separator();
                            ui.heading("画像・ベクター直接出力");
                            ui.horizontal(|ui| {
                                ui.label("出力DPI:");
                                egui::ComboBox::from_id_salt("dpi_select")
                                    .selected_text(format!("{} DPI", self.export_dpi))
                                    .show_ui(ui, |ui| {
                                        ui.selectable_value(&mut self.export_dpi, 300, "300 DPI");
                                        ui.selectable_value(&mut self.export_dpi, 600, "600 DPI");
                                        ui.selectable_value(&mut self.export_dpi, 1200, "1200 DPI");
                                    });
                            });
                            ui.add_space(6.0);
                            let can_export = self.can_export_plot();
                            if !can_export {
                                ui.label("出力するには、エラーのある系列を修正するか非表示にしてください。");
                            }
                            ui.add_enabled_ui(can_export, |ui| {
                                if ui.button("SVGとして保存 (.svg)").clicked() { self.export_svg(); }
                                if ui.button("PNGとして保存 (.png)").clicked() { self.export_raster(false); }
                                if ui.button("TIFFとして保存 (LZW, .tif)").clicked() { self.export_raster(true); }
                            });

                            ui.add_space(12.0);
                            ui.separator();
                            ui.add_space(6.0);
                            let red = if ui.visuals().dark_mode {
                                egui::Color32::from_rgb(255, 105, 105)
                            } else {
                                egui::Color32::from_rgb(185, 20, 20)
                            };
                            if ui.button(egui::RichText::new("リセット").color(red))
                                .on_hover_text("現在のグラフを初期化して新規開始")
                                .clicked()
                            {
                                self.request_reset(ctx);
                            }
                        }
                    }

                    ui.add_space(6.0);
                });

                if reload_needed {
                    self.reload_all_series(ctx);
                } else if recalc_needed {
                    self.recompute_transforms_and_fits();
                } else if visual_changed {
                    self.dirty = true;
                }
            });

        egui::CentralPanel::default().show(ctx, |ui| {
            ui.vertical_centered(|ui| {
                if let Some(tex) = self.preview_texture.clone() {
                    let resp = ui.add(
                        egui::Image::new(&tex)
                            .shrink_to_fit()
                            .sense(egui::Sense::click_and_drag()),
                    );

                    // 1. ドラッグ開始時：凡例 / テキスト / 矢印のどれを掴んだか判定し、軽量ドラッグモードへ切替
                    if resp.drag_started() {
                        if let Some(pos) = resp.interact_pointer_pos() {
                            let (x_mm, y_mm) = screen_to_mm(pos, resp.rect, &self.spec);
                            self.drag_target = pick_drag_target(x_mm, y_mm, &self.spec);
                            match self.drag_target {
                                DragTarget::AxisTitle(kind) => {
                                    self.active_tab = match kind {
                                        AxisKind::X => InspectorTab::XAxis,
                                        AxisKind::Y => InspectorTab::YAxis,
                                        AxisKind::U => InspectorTab::UAxis,
                                        AxisKind::R => InspectorTab::RAxis,
                                    };
                                }
                                DragTarget::Text(i) => {
                                    self.selected_text = Some(i);
                                    self.active_tab = InspectorTab::Annot;
                                }
                                DragTarget::ArrowStart(i) | DragTarget::ArrowEnd(i) | DragTarget::ArrowBody(i) => {
                                    self.selected_arrow = Some(i);
                                    self.active_tab = InspectorTab::Annot;
                                }
                                _ => {}
                            }
                            if self.drag_target != DragTarget::None {
                                self.begin_drag_layer(ctx);
                            }
                        }
                    }

                    // 2. ドラッグ中：SVGを再ラスタライズせず、mm座標のみ更新して高速オーバーレイ描画
                    if resp.dragged() && self.drag_target != DragTarget::None {
                        ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
                        let delta = resp.drag_delta();
                        let dx_mm = (delta.x / resp.rect.width().max(1.0)) as f64 * self.spec.width_mm;
                        let dy_mm = (delta.y / resp.rect.height().max(1.0)) as f64 * self.spec.height_mm;
                        if dx_mm.abs() > 1e-4 || dy_mm.abs() > 1e-4 {
                            match self.drag_target {
                                DragTarget::Legend => {
                                    let (m_left, _, m_top, _) = effective_margins_mm(&self.spec);
                                    let scale = (self.spec.legend_font_size_mm / 3.2).max(0.4);
                                    let (lx, ly) = self.spec.legend_pos_mm.unwrap_or((
                                        m_left + 3.0 * scale,
                                        m_top + 3.0 * scale,
                                    ));
                                    self.spec.legend_pos_mm = Some((
                                        (lx + dx_mm).clamp(0.0, self.spec.width_mm - 5.0),
                                        (ly + dy_mm).clamp(0.0, self.spec.height_mm - 5.0),
                                    ));
                                }
                                DragTarget::AxisTitle(kind) => {
                                    let ax = self.axis_mut(kind);
                                    ax.title_offset_x_mm += dx_mm;
                                    ax.title_offset_y_mm += dy_mm;
                                }
                                DragTarget::Text(i) => {
                                    if let Some(t) = self.spec.text_annotations.get_mut(i) {
                                        t.x_mm += dx_mm;
                                        t.y_mm += dy_mm;
                                    }
                                }
                                DragTarget::ArrowStart(i) => {
                                    if let Some(a) = self.spec.arrow_annotations.get_mut(i) {
                                        a.x1_mm += dx_mm;
                                        a.y1_mm += dy_mm;
                                    }
                                }
                                DragTarget::ArrowEnd(i) => {
                                    if let Some(a) = self.spec.arrow_annotations.get_mut(i) {
                                        a.x2_mm += dx_mm;
                                        a.y2_mm += dy_mm;
                                    }
                                }
                                DragTarget::ArrowBody(i) => {
                                    if let Some(a) = self.spec.arrow_annotations.get_mut(i) {
                                        a.x1_mm += dx_mm;
                                        a.y1_mm += dy_mm;
                                        a.x2_mm += dx_mm;
                                        a.y2_mm += dy_mm;
                                    }
                                }
                                DragTarget::None => {}
                            }
                        }
                    }

                    // ドラッグ中の軽量オーバーレイ描画（GPU描画のみで60fps+動作）
                    if self.drag_target != DragTarget::None {
                        let painter = ui.painter().with_clip_rect(resp.rect);
                        match self.drag_target {
                            DragTarget::Legend => {
                                if let Some((lx, ly, bw, bh)) = legend_rect_mm(&self.spec) {
                                    if let Some(ov) = &self.drag_legend_overlay {
                                        let p_min = mm_to_screen(lx - ov.pad_l_mm, ly - ov.pad_t_mm, resp.rect, &self.spec);
                                        let p_max = mm_to_screen(
                                            lx - ov.pad_l_mm + ov.svg_w_mm,
                                            ly - ov.pad_t_mm + ov.svg_h_mm,
                                            resp.rect,
                                            &self.spec,
                                        );
                                        painter.image(
                                            ov.texture.id(),
                                            egui::Rect::from_min_max(p_min, p_max),
                                            egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                                            egui::Color32::WHITE,
                                        );
                                    }
                                    let b_min = mm_to_screen(lx, ly, resp.rect, &self.spec);
                                    let b_max = mm_to_screen(lx + bw, ly + bh, resp.rect, &self.spec);
                                    painter.rect_stroke(
                                        egui::Rect::from_min_max(b_min, b_max),
                                        0.0,
                                        egui::Stroke::new(1.0_f32, egui::Color32::from_rgba_unmultiplied(31, 90, 166, 120)),
                                        egui::StrokeKind::Outside,
                                    );
                                }
                            }
                            DragTarget::AxisTitle(kind) => {
                                if let Some(ov) = &self.drag_axis_title_overlay {
                                    let ax = self.axis_ref(kind);
                                    let shift_x = ax.title_offset_x_mm - ov.start_off_x_mm;
                                    let shift_y = ax.title_offset_y_mm - ov.start_off_y_mm;
                                    let p_min = mm_to_screen(
                                        ov.origin_x_mm + shift_x,
                                        ov.origin_y_mm + shift_y,
                                        resp.rect,
                                        &self.spec,
                                    );
                                    let p_max = mm_to_screen(
                                        ov.origin_x_mm + shift_x + ov.svg_w_mm,
                                        ov.origin_y_mm + shift_y + ov.svg_h_mm,
                                        resp.rect,
                                        &self.spec,
                                    );
                                    painter.image(
                                        ov.texture.id(),
                                        egui::Rect::from_min_max(p_min, p_max),
                                        egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                                        egui::Color32::WHITE,
                                    );
                                }
                                if let Some((bx, by, bw, bh)) = axis_title_rect_mm(&self.spec, kind) {
                                    let b_min = mm_to_screen(bx, by, resp.rect, &self.spec);
                                    let b_max = mm_to_screen(bx + bw, by + bh, resp.rect, &self.spec);
                                    painter.rect_stroke(
                                        egui::Rect::from_min_max(b_min, b_max),
                                        0.0,
                                        egui::Stroke::new(1.0_f32, egui::Color32::from_rgba_unmultiplied(31, 90, 166, 120)),
                                        egui::StrokeKind::Outside,
                                    );
                                }
                            }
                            DragTarget::Text(i) => {
                                if let Some(t) = self.spec.text_annotations.get(i) {
                                    let pos = mm_to_screen(t.x_mm, t.y_mm, resp.rect, &self.spec);
                                    let px_per_mm = resp.rect.height() / self.spec.height_mm.max(1.0) as f32;
                                    let [r, g, b] = parse_hex_rgb(&t.color_hex);
                                    draw_rich_text_overlay(
                                        &painter,
                                        pos,
                                        &t.text,
                                        t.font_size_mm,
                                        px_per_mm,
                                        egui::Color32::from_rgb(r, g, b),
                                    );
                                }
                            }
                            DragTarget::ArrowStart(i) | DragTarget::ArrowEnd(i) | DragTarget::ArrowBody(i) => {
                                if let Some(a) = self.spec.arrow_annotations.get(i) {
                                    let to_screen = |(x, y)| mm_to_screen(x, y, resp.rect, &self.spec);
                                    let p1 = to_screen((a.x1_mm, a.y1_mm));
                                    let p2 = to_screen((a.x2_mm, a.y2_mm));
                                    let px_per_mm = resp.rect.height() / self.spec.height_mm.max(1.0) as f32;
                                    let [r, g, b] = parse_hex_rgb(&a.color_hex);
                                    let col = egui::Color32::from_rgb(r, g, b);
                                    let arrow = render::arrow_geometry_mm(a);
                                    if let Some(shaft) = arrow.shaft {
                                        painter.line_segment(shaft.map(to_screen), egui::Stroke::new(a.width_mm as f32 * px_per_mm, col));
                                    }
                                    for head in arrow.heads.into_iter().flatten() {
                                        painter.add(egui::Shape::convex_polygon(head.map(to_screen).to_vec(), col, egui::Stroke::NONE));
                                    }
                                    painter.circle_filled(p1, 3.5, egui::Color32::from_rgba_unmultiplied(31, 90, 166, 160));
                                    painter.circle_filled(p2, 3.5, egui::Color32::from_rgba_unmultiplied(31, 90, 166, 160));
                                }
                            }
                            DragTarget::None => {}
                        }
                    }

                    if resp.drag_stopped() || (self.drag_target != DragTarget::None && !resp.dragged() && !resp.drag_started()) {
                        self.end_drag_layer(ctx);
                    }

                    // 3. ダブルクリックで該当軸・枠タブへ移動
                    if resp.double_clicked() {
                        if let Some(pos) = resp.interact_pointer_pos() {
                            let (_, _, target_tab) = hit_test_preview(pos, resp.rect, &self.spec);
                            self.active_tab = target_tab;
                        }
                    }

                    if let Some(pos) = resp.hover_pos() {
                        if resp.rect.contains(pos) {
                            let (x_mm, y_mm) = screen_to_mm(pos, resp.rect, &self.spec);
                            self.hover_readout = format_readout(x_mm, y_mm, &self.spec);
                            if self.drag_target == DragTarget::None && pick_drag_target(x_mm, y_mm, &self.spec) != DragTarget::None {
                                ctx.set_cursor_icon(egui::CursorIcon::Grab);
                            }
                        }
                    }
                }
            });
            ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
                ui.small(&self.hover_readout);
            });
        });

        if self.show_markup_cheatsheet {
            let mut open = self.show_markup_cheatsheet;
            let mut copied: Option<&'static str> = None;
            egui::Window::new("記号・書式チートシート")
                .open(&mut open)
                .default_width(520.0)
                .min_width(480.0)
                .resizable(true)
                .show(ctx, |ui| {
                    ui.small("各ボタンをクリックするとクリップボードにコピーされます（軸タイトル・凡例名・自由テキスト共通）。");
                    ui.separator();

                    ui.strong("上付き・下付き・斜体");
                        egui::Grid::new("cheat_style_grid")
                            .num_columns(3)
                            .spacing([8.0, 4.0])
                            .show(ui, |ui| {
                                for (desc, snippet, preview) in [
                                    ("上付き (1文字)", "^2", "cm²"),
                                    ("上付き (複数文字)", "^{-3}", "10⁻³"),
                                    ("下付き (1文字)", "_0", "T₀"),
                                    ("下付き (複数文字)", "_{max}", "Tₘₐₓ"),
                                    ("斜体 (イタリック)", "\\it{x}", "x (斜体)"),
                                    ("斜体＋ギリシャ文字", "\\it{\\lambda}", "λ (斜体)"),
                                ] {
                                    ui.label(desc);
                                    if ui.small_button(snippet).clicked() {
                                        copied = Some(snippet);
                                    }
                                    ui.small(preview);
                                    ui.end_row();
                                }
                            });
                        ui.small("※ コマンド直後の半角スペース1つは区切りとして消費されます（例: \\mu m → μm、\\lambda  (nm) → λ (nm)）。");

                        ui.add_space(6.0);
                        ui.separator();
                        ui.strong("よく使う記号");
                        ui.horizontal_wrapped(|ui| {
                            for (sym, cmd) in [
                                ("·", "\\cdot"),
                                ("×", "\\times"),
                                ("±", "\\pm"),
                                ("°", "\\deg"),
                                ("Å", "\\AA"),
                                ("∞", "\\infty"),
                                ("≈", "\\approx"),
                                ("≤", "\\le"),
                                ("≥", "\\ge"),
                                ("≠", "\\neq"),
                                ("∇", "\\nabla"),
                                ("∂", "\\partial"),
                                ("∝", "\\propto"),
                                ("→", "\\to"),
                            ] {
                                if ui.small_button(format!("{sym}  {cmd}")).clicked() {
                                    copied = Some(cmd);
                                }
                            }
                        });

                        ui.add_space(6.0);
                        ui.separator();
                        ui.strong("ギリシャ文字（小文字）");
                        ui.horizontal_wrapped(|ui| {
                            for (sym, cmd) in [
                                ("α", "\\alpha"),
                                ("β", "\\beta"),
                                ("γ", "\\gamma"),
                                ("δ", "\\delta"),
                                ("ε", "\\epsilon"),
                                ("ζ", "\\zeta"),
                                ("η", "\\eta"),
                                ("θ", "\\theta"),
                                ("ι", "\\iota"),
                                ("κ", "\\kappa"),
                                ("λ", "\\lambda"),
                                ("μ", "\\mu"),
                                ("ν", "\\nu"),
                                ("ξ", "\\xi"),
                                ("π", "\\pi"),
                                ("ρ", "\\rho"),
                                ("σ", "\\sigma"),
                                ("τ", "\\tau"),
                                ("φ", "\\phi"),
                                ("χ", "\\chi"),
                                ("ψ", "\\psi"),
                                ("ω", "\\omega"),
                            ] {
                                if ui.small_button(format!("{sym} {cmd}")).clicked() {
                                    copied = Some(cmd);
                                }
                            }
                        });

                        ui.add_space(6.0);
                        ui.separator();
                        ui.strong("ギリシャ文字（大文字）");
                        ui.horizontal_wrapped(|ui| {
                            for (sym, cmd) in [
                                ("Γ", "\\Gamma"),
                                ("Δ", "\\Delta"),
                                ("Θ", "\\Theta"),
                                ("Λ", "\\Lambda"),
                                ("Ξ", "\\Xi"),
                                ("Π", "\\Pi"),
                                ("Σ", "\\Sigma"),
                                ("Φ", "\\Phi"),
                                ("Ψ", "\\Psi"),
                                ("Ω", "\\Omega"),
                            ] {
                            if ui.small_button(format!("{sym} {cmd}")).clicked() {
                                copied = Some(cmd);
                            }
                        }
                    });
                });
            self.show_markup_cheatsheet = open;
            if let Some(snippet) = copied {
                ctx.copy_text(snippet.to_string());
                self.status_message = format!("コピーしました: {snippet}");
            }
        }

        if self.confirm_reset {
            let mut open = self.confirm_reset;
            let mut do_reset = false;
            let mut cancel = false;
            egui::Window::new("新規リセット")
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .show(ctx, |ui| {
                    ui.label("現在のデータ・注釈・軸設定をクリアして新規で開始しますか？");
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui.button("リセットする").clicked() {
                            do_reset = true;
                        }
                        if ui.button("キャンセル").clicked() {
                            cancel = true;
                        }
                    });
                });
            self.confirm_reset = open && !cancel;
            if do_reset {
                self.reset_new_project(ctx);
            }
        }

        if ctx.input(|i| !i.raw.hovered_files.is_empty()) {
            let rect = ctx.screen_rect();
            let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::new("drop_overlay")));
            painter.rect_filled(rect, 0.0, egui::Color32::from_black_alpha(150));
            painter.text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                "CSV/TSV（複数可）または .toml プロジェクトをドロップ",
                egui::FontId::proportional(20.0),
                egui::Color32::WHITE,
            );
        }
    }
}

fn screen_to_mm(pos: egui::Pos2, rect: egui::Rect, spec: &ProjectSpec) -> (f64, f64) {
    let u = ((pos.x - rect.min.x) / rect.width().max(1.0)) as f64;
    let v = ((pos.y - rect.min.y) / rect.height().max(1.0)) as f64;
    (u * spec.width_mm, v * spec.height_mm)
}

fn mm_to_screen(x_mm: f64, y_mm: f64, rect: egui::Rect, spec: &ProjectSpec) -> egui::Pos2 {
    let u = (x_mm / spec.width_mm.max(1e-6)) as f32;
    let v = (y_mm / spec.height_mm.max(1e-6)) as f32;
    egui::pos2(rect.min.x + u * rect.width(), rect.min.y + v * rect.height())
}

/// テキスト注釈ドラッグ中のオーバーレイ描画: SVG 側と同じ上付き/下付き・記号展開を再現する。
/// 斜体は egui 標準フォントにイタリック体がないため通常体で代用する。
fn draw_rich_text_overlay(
    painter: &egui::Painter,
    pos: egui::Pos2,
    text: &str,
    font_size_mm: f64,
    px_per_mm: f32,
    color: egui::Color32,
) {
    let base_px = (font_size_mm as f32 * px_per_mm).max(8.0);
    let mut cursor_x = pos.x;
    for span in rich_text_spans(text) {
        let (size_px, dy) = if span.superscript {
            (base_px * 0.70, -0.36 * base_px)
        } else if span.subscript {
            (base_px * 0.70, 0.22 * base_px)
        } else {
            (base_px, 0.0)
        };
        let rect = painter.text(
            egui::pos2(cursor_x, pos.y + dy),
            egui::Align2::LEFT_BOTTOM,
            &span.text,
            egui::FontId::proportional(size_px),
            color,
        );
        cursor_x = rect.right();
    }
}

fn pick_drag_target(x_mm: f64, y_mm: f64, spec: &ProjectSpec) -> DragTarget {
    // 1. 矢印の端点（始点・終点）
    for (i, a) in spec.arrow_annotations.iter().enumerate().rev() {
        // 短い矢印では両端の判定範囲が重なるため、近い端点を優先する。
        let start = (x_mm - a.x1_mm).hypot(y_mm - a.y1_mm);
        let end = (x_mm - a.x2_mm).hypot(y_mm - a.y2_mm);
        if start.min(end) <= 3.5 {
            return if start < end { DragTarget::ArrowStart(i) } else { DragTarget::ArrowEnd(i) };
        }
    }

    // 2. テキスト注釈
    for (i, t) in spec.text_annotations.iter().enumerate().rev() {
        let est_w = estimate_rich_text_width_mm(&t.text, t.font_size_mm);
        if x_mm >= t.x_mm - 2.0
            && x_mm <= t.x_mm + est_w + 2.0
            && y_mm >= t.y_mm - t.font_size_mm - 1.5
            && y_mm <= t.y_mm + 2.0
        {
            return DragTarget::Text(i);
        }
    }

    // 3. 凡例ボックス
    if let Some((lx, ly, lw, lh)) = legend_rect_mm(spec) {
        if x_mm >= lx && x_mm <= lx + lw && y_mm >= ly && y_mm <= ly + lh {
            return DragTarget::Legend;
        }
    }

    // 4. 軸タイトル（X / Y / U / R）
    for kind in [AxisKind::X, AxisKind::Y, AxisKind::U, AxisKind::R] {
        if let Some((bx, by, bw, bh)) = axis_title_rect_mm(spec, kind) {
            if x_mm >= bx && x_mm <= bx + bw && y_mm >= by && y_mm <= by + bh {
                return DragTarget::AxisTitle(kind);
            }
        }
    }

    // 5. 矢印の線分本体（平行移動）
    for (i, a) in spec.arrow_annotations.iter().enumerate().rev() {
        if dist_point_to_segment(x_mm, y_mm, a.x1_mm, a.y1_mm, a.x2_mm, a.y2_mm) <= 3.0 {
            return DragTarget::ArrowBody(i);
        }
    }

    DragTarget::None
}

fn dist_point_to_segment(px: f64, py: f64, x1: f64, y1: f64, x2: f64, y2: f64) -> f64 {
    let dx = x2 - x1;
    let dy = y2 - y1;
    let len2 = dx * dx + dy * dy;
    if len2 < 1e-9 {
        return ((px - x1).powi(2) + (py - y1).powi(2)).sqrt();
    }
    let t = (((px - x1) * dx + (py - y1) * dy) / len2).clamp(0.0, 1.0);
    let proj_x = x1 + t * dx;
    let proj_y = y1 + t * dy;
    ((px - proj_x).powi(2) + (py - proj_y).powi(2)).sqrt()
}

fn edit_legend_font_size(ui: &mut egui::Ui, size_mm: &mut f64) -> bool {
    ui.horizontal(|ui| {
        ui.label("凡例の文字サイズ");
        ui.add(
            egui::DragValue::new(size_mm)
                .speed(0.1)
                .range(1.5..=12.0)
                .clamp_existing_to_range(false)
                .suffix(" mm"),
        )
        .changed()
    })
    .inner
}

fn edit_axis_ui(
    ui: &mut egui::Ui,
    id_prefix: &str,
    axis: &mut AxisSpec,
    target: impl Into<AxisTargetWrap>,
    (series, series_data): (&[SeriesSpec], &[Vec<DataPoint>]),
    show_visible_toggle: bool,
) -> bool {
    let target = target.into();
    let mut changed = false;
    if show_visible_toggle {
        changed |= ui.checkbox(&mut axis.visible, "この軸を表示する").changed();
    }
    ui.horizontal(|ui| {
        ui.label("範囲 (From 〜 To)");
        if ui.small_button("データ範囲に合わせる").clicked() {
            fit_axis_pair(axis, target, series, series_data);
            changed = true;
        }
    });
    let range_speed = ((axis.max - axis.min).abs() * 0.01).clamp(1e-9, 100.0);
    ui.horizontal(|ui| {
        changed |= ui
            .add(egui::DragValue::new(&mut axis.min).speed(range_speed).max_decimals(8))
            .changed();
        ui.label("〜");
        changed |= ui
            .add(egui::DragValue::new(&mut axis.max).speed(range_speed).max_decimals(8))
            .changed();
    });
    let prev_scale = axis.scale;
    ui.horizontal(|ui| {
        ui.label("スケール:");
        egui::ComboBox::from_id_salt(format!("{id_prefix}_scale"))
            .selected_text(axis.scale.label())
            .show_ui(ui, |ui| {
                changed |= ui.selectable_value(&mut axis.scale, AxisScale::Linear, AxisScale::Linear.label()).changed();
                changed |= ui.selectable_value(&mut axis.scale, AxisScale::Log10, AxisScale::Log10.label()).changed();
            });
    });
    if prev_scale != AxisScale::Log10 && axis.scale == AxisScale::Log10 && (axis.min <= 0.0 || axis.max <= 0.0) {
        fit_axis_pair(axis, target, series, series_data);
        if axis.min <= 0.0 || axis.max <= 0.0 {
            axis.min = 0.1;
            axis.max = 10.0;
        }
    }
    ui.label("軸タイトル:");
    changed |= ui.text_edit_singleline(&mut axis.title).changed();
    ui.horizontal(|ui| {
        ui.label("文字サイズ(mm):");
        changed |= ui.add(egui::DragValue::new(&mut axis.title_font_size_mm).speed(0.1).range(1.5..=12.0)).changed();
        if ui.small_button("位置リセット").clicked() {
            axis.title_offset_x_mm = 0.0;
            axis.title_offset_y_mm = 0.0;
            changed = true;
        }
    });
    ui.horizontal(|ui| {
        ui.label("タイトル位置 X:");
        changed |= ui.add(egui::DragValue::new(&mut axis.title_offset_x_mm).speed(0.2)).changed();
        ui.label("Y:");
        changed |= ui.add(egui::DragValue::new(&mut axis.title_offset_y_mm).speed(0.2)).changed();
    });
    ui.separator();

    ui.horizontal(|ui| {
        ui.label("目盛り向き:");
        egui::ComboBox::from_id_salt(format!("{id_prefix}_dir"))
            .selected_text(axis.tick_dir.label())
            .show_ui(ui, |ui| {
                for d in [TickDirection::Outward, TickDirection::Inward, TickDirection::Both, TickDirection::None] {
                    changed |= ui.selectable_value(&mut axis.tick_dir, d, d.label()).changed();
                }
            });
    });
    let step_speed = (axis.major_step.abs() * 0.05).clamp(1e-9, 100.0);
    if axis.scale == AxisScale::Linear {
        changed |= ui.checkbox(&mut axis.auto_ticks, "目盛り間隔を自動計算").changed();
        if !axis.auto_ticks {
            ui.horizontal(|ui| {
                ui.label("主間隔:");
                changed |= ui
                    .add(egui::DragValue::new(&mut axis.major_step).speed(step_speed).range(1e-9..=1e12).max_decimals(8))
                    .changed();
                ui.label("分割:");
                changed |= ui.add(egui::DragValue::new(&mut axis.minor_divisions).range(1..=10)).changed();
            });
        }
    } else {
        ui.horizontal(|ui| {
            ui.label("対数目盛り:");
            egui::ComboBox::from_id_salt(format!("{id_prefix}_log_mode"))
                .selected_text(axis.log_tick_mode.label())
                .show_ui(ui, |ui| {
                    for mode in LogTickMode::ALL {
                        changed |= ui
                            .selectable_value(&mut axis.log_tick_mode, mode, mode.label())
                            .changed();
                    }
                });
        });
        if axis.log_tick_mode == LogTickMode::LinearStep {
            ui.horizontal(|ui| {
                ui.label("主間隔:");
                changed |= ui
                    .add(egui::DragValue::new(&mut axis.major_step).speed(step_speed).range(1e-9..=1e12).max_decimals(8))
                    .changed();
                ui.label("分割:");
                changed |= ui.add(egui::DragValue::new(&mut axis.minor_divisions).range(1..=10)).changed();
            });
        } else {
            changed |= ui.checkbox(&mut axis.log_show_minor, "副目盛り (2〜9) を表示").changed();
        }
    }
    ui.horizontal(|ui| {
        ui.label("主長(mm):");
        changed |= ui.add(egui::DragValue::new(&mut axis.major_len_mm).speed(0.1).range(0.0..=10.0)).changed();
        ui.label("副長:");
        changed |= ui.add(egui::DragValue::new(&mut axis.minor_len_mm).speed(0.1).range(0.0..=10.0)).changed();
    });
    ui.separator();

    changed |= ui.checkbox(&mut axis.show_labels, "目盛り数値を表示").changed();
    if axis.show_labels {
        ui.horizontal(|ui| {
            ui.label("文字サイズ(mm):");
            changed |= ui.add(egui::DragValue::new(&mut axis.label_font_size_mm).speed(0.1).range(1.5..=10.0)).changed();
            let current_fixed = match axis.label_format {
                TickLabelFormat::Fixed(d) => d,
                _ => 0,
            };
            egui::ComboBox::from_id_salt(format!("{id_prefix}_fmt"))
                .selected_text(match axis.label_format {
                    TickLabelFormat::Auto => "自動",
                    TickLabelFormat::Plain => "通常数値",
                    TickLabelFormat::Fixed(_) => "桁数指定",
                    TickLabelFormat::Scientific => "指数 10^n",
                })
                .show_ui(ui, |ui| {
                    changed |= ui.selectable_value(&mut axis.label_format, TickLabelFormat::Auto, "自動").changed();
                    changed |= ui.selectable_value(&mut axis.label_format, TickLabelFormat::Plain, "通常数値 (1, 5, 10...)").changed();
                    if ui
                        .selectable_label(matches!(axis.label_format, TickLabelFormat::Fixed(_)), "桁数指定 (整数/小数)")
                        .clicked()
                        && !matches!(axis.label_format, TickLabelFormat::Fixed(_))
                    {
                        axis.label_format = TickLabelFormat::Fixed(current_fixed);
                        changed = true;
                    }
                    changed |= ui.selectable_value(&mut axis.label_format, TickLabelFormat::Scientific, "指数 10^n").changed();
                });
        });
        match &mut axis.label_format {
            TickLabelFormat::Fixed(dec) => {
                ui.horizontal(|ui| {
                    ui.label("整数桁:");
                    changed |= ui
                        .add(egui::DragValue::new(&mut axis.label_int_digits).range(0..=8))
                        .on_hover_text("0 = 自動、2以上でゼロ埋め（例: 2 → 05）")
                        .changed();
                    ui.label("小数桁:");
                    changed |= ui
                        .add(egui::DragValue::new(dec).range(0..=8))
                        .on_hover_text("0 = 整数表示、1 = 0.0、2 = 0.00")
                        .changed();
                });
            }
            TickLabelFormat::Scientific => {
                ui.horizontal(|ui| {
                    ui.label("仮数の小数桁:");
                    changed |= ui.add(egui::DragValue::new(&mut axis.label_sci_decimals).range(0..=6)).changed();
                });
            }
            TickLabelFormat::Auto | TickLabelFormat::Plain => {}
        }
        ui.horizontal(|ui| {
            ui.label("シフト X:");
            changed |= ui.add(egui::DragValue::new(&mut axis.label_offset_x_mm).speed(0.1)).changed();
            ui.label("Y:");
            changed |= ui.add(egui::DragValue::new(&mut axis.label_offset_y_mm).speed(0.1)).changed();
        });
    }
    changed
}

fn hit_test_preview(pos: egui::Pos2, rect: egui::Rect, spec: &ProjectSpec) -> (f64, f64, InspectorTab) {
    let (x_mm, y_mm) = screen_to_mm(pos, rect, spec);

    let (m_left, m_right, m_top, m_bottom) = effective_margins_mm(spec);
    let plot_x = m_left;
    let plot_y = m_top;
    let plot_r = spec.width_mm - m_right;
    let plot_b = spec.height_mm - m_bottom;
    let tol = 4.0;

    let tab = if x_mm >= plot_x - tol && x_mm <= plot_r + tol && y_mm >= plot_b - tol {
        InspectorTab::XAxis
    } else if x_mm >= plot_x - tol && x_mm <= plot_r + tol && y_mm <= plot_y + tol {
        InspectorTab::UAxis
    } else if x_mm <= plot_x + tol && y_mm >= plot_y - tol && y_mm <= plot_b + tol {
        InspectorTab::YAxis
    } else if x_mm >= plot_r - tol && y_mm >= plot_y - tol && y_mm <= plot_b + tol {
        InspectorTab::RAxis
    } else if x_mm > plot_x + tol && x_mm < plot_r - tol && y_mm > plot_y + tol && y_mm < plot_b - tol {
        InspectorTab::Series
    } else {
        InspectorTab::Frame
    };
    (x_mm, y_mm, tab)
}

fn format_readout(x_mm: f64, y_mm: f64, spec: &ProjectSpec) -> String {
    let (m_left, m_right, m_top, m_bottom) = effective_margins_mm(spec);
    let plot_x = m_left;
    let plot_y = m_top;
    let plot_w = (spec.width_mm - m_left - m_right).max(1.0);
    let plot_h = (spec.height_mm - m_top - m_bottom).max(1.0);

    let nx = (x_mm - plot_x) / plot_w;
    let ny = 1.0 - (y_mm - plot_y) / plot_h;
    if (0.0..=1.0).contains(&nx) && (0.0..=1.0).contains(&ny) {
        let dx = unmap_axis(nx, &spec.x_axis);
        let dy = unmap_axis(ny, &spec.y_axis);
        format!("カーソル: X = {dx:.4e}, Y = {dy:.4e}  ({x_mm:.1} mm, {y_mm:.1} mm)  | 凡例・軸ラベル・注釈はドラッグ移動可")
    } else {
        format!("位置: {x_mm:.1} mm, {y_mm:.1} mm  | 軸・枠をダブルクリックで設定へ")
    }
}

fn unmap_axis(norm: f64, axis: &AxisSpec) -> f64 {
    match axis.scale {
        AxisScale::Linear => axis.min + norm * (axis.max - axis.min),
        AxisScale::Log10 => {
            let lmin = axis.min.max(1e-30).log10();
            let lmax = axis.max.max(1e-30).log10();
            10f64.powf(lmin + norm * (lmax - lmin))
        }
    }
}

/// UI側も BIZ UDPGothic を優先し、無ければメイリオ等へフォールバック
fn setup_windows_japanese_font(ctx: &egui::Context) {
    let candidates = [
        r"C:\Windows\Fonts\BIZ-UDGothicR.ttc",
        r"C:\Windows\Fonts\BIZ-UDPGothicR.ttc",
        r"C:\Windows\Fonts\meiryo.ttc",
        r"C:\Windows\Fonts\YuGothM.ttc",
        r"C:\Windows\Fonts\msgothic.ttc",
    ];
    for path in candidates {
        if let Ok(bytes) = fs::read(path) {
            let mut fonts = egui::FontDefinitions::default();
            fonts.font_data.insert("jp_font".to_owned(), Arc::new(egui::FontData::from_owned(bytes)));
            fonts.families.entry(egui::FontFamily::Proportional).or_default().push("jp_font".to_owned());
            fonts.families.entry(egui::FontFamily::Monospace).or_default().push("jp_font".to_owned());
            ctx.set_fonts(fonts);
            break;
        }
    }
}

fn load_app_icon() -> Option<egui::IconData> {
    const ICON_PNG: &[u8] = include_bytes!("../assets/icon_256.png");
    let mut decoder = png::Decoder::new(ICON_PNG);
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let mut buf = vec![0u8; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).ok()?;
    if info.color_type != png::ColorType::Rgba {
        return None;
    }
    buf.truncate(info.buffer_size());
    Some(egui::IconData {
        rgba: buf,
        width: info.width,
        height: info.height,
    })
}

fn main() -> eframe::Result<()> {
    let title = format!("SmaX v{}", env!("CARGO_PKG_VERSION"));
    let mut viewport = egui::ViewportBuilder::default()
        .with_title(&title)
        .with_inner_size([1160.0, 740.0]);
    if let Some(icon) = load_app_icon() {
        viewport = viewport.with_icon(Arc::new(icon));
    }
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    eframe::run_native(
        "SmaX",
        options,
        Box::new(|cc| Ok(Box::new(SmaXApp::new(cc)))),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_arrow_selects_the_nearest_endpoint() {
        let mut spec = ProjectSpec::default();
        spec.arrow_annotations.push(ArrowAnnotation {
            x1_mm: 10.0,
            y1_mm: 10.0,
            x2_mm: 12.0,
            y2_mm: 10.0,
            ..Default::default()
        });
        assert_eq!(pick_drag_target(10.2, 10.0, &spec), DragTarget::ArrowStart(0));
        assert_eq!(pick_drag_target(11.8, 10.0, &spec), DragTarget::ArrowEnd(0));
    }

    #[test]
    fn invalid_formula_survives_reload_without_plotting_raw_data() {
        let dir = std::env::temp_dir().join(format!("smax-formula-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let csv = dir.join("values.csv");
        let project = dir.join("project.toml");
        fs::write(&csv, "0,1\n1,3\n2,5\n").unwrap();
        let mut spec = ProjectSpec::default();
        let mut s = SeriesSpec::new_for_file(&csv, 0);
        s.fit.model = FitModelKind::Polynomial { degree: 1 };
        let valid = s.clone();
        s.transform.y_scale = 10.0;
        s.transform.y_expr = "y+".into();
        spec.series = vec![s, valid];
        spec.save_toml(&project, None).unwrap();

        let ctx = egui::Context::default();
        let mut app = SmaXApp::new(&eframe::CreationContext::_new_kittest(ctx.clone()));
        app.open_project_toml(project.clone(), &ctx);
        assert!(app.series_errors[0].1.contains("数式エラー"));
        assert!(!app.can_export_plot());
        app.reload_all_series(&ctx);
        assert_eq!(app.series_errors[0].0, 0);
        assert!(app.series_data[0].is_empty() && app.fit_results[0].is_none());
        assert_eq!(app.series_data[1][0].y, 1.0);
        assert!(app.fit_results[1].is_some());

        app.spec.series[0].visible = false;
        assert!(app.can_export_plot());
        app.spec.series[0].visible = true;
        app.spec.series[0].transform.y_expr = "y+1".into();
        app.recompute_transforms_and_fits();
        assert!(app.series_errors.is_empty() && app.can_export_plot());
        assert_eq!(app.series_data[0][0].y, 11.0);
        assert!(app.fit_results[0].is_some());

        drop(app);
        fs::remove_file(csv).unwrap();
        fs::remove_file(project).unwrap();
        fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn parse_hex_rgb_does_not_panic_on_non_ascii_input() {
        // バイト長が6に一致する非ASCII入力でも文字境界パニックしない
        assert_eq!(parse_hex_rgb("あ123"), [31, 90, 166]);
        assert_eq!(parse_hex_rgb("#ああ"), [31, 90, 166]);
        assert_eq!(parse_hex_rgb("無効"), [31, 90, 166]);
        assert_eq!(parse_hex_rgb("#1f5aa6"), [0x1f, 0x5a, 0xa6]);
        assert_eq!(parse_hex_rgb("1f5aa6"), [0x1f, 0x5a, 0xa6]);
    }

    #[test]
    fn reset_new_project_restores_initial_state() {
        let ctx = egui::Context::default();
        let mut app = SmaXApp::new(&eframe::CreationContext::_new_kittest(ctx.clone()));
        app.project_path = Some(PathBuf::from("dummy.toml"));
        app.spec.series.push(SeriesSpec::new_for_file(Path::new("a.csv"), 0));
        app.spec.text_annotations.push(TextAnnotation::default());
        app.spec.x_axis.title = "Custom X".to_string();
        app.series_errors.push((0, "dummy error".to_string()));
        app.initial_auto_scaled = true;

        app.request_reset(&ctx);
        assert!(app.confirm_reset);

        app.reset_new_project(&ctx);
        assert!(!app.confirm_reset);
        assert!(app.project_path.is_none());
        assert!(app.spec.series.is_empty());
        assert!(app.spec.text_annotations.is_empty());
        assert!(app.series_errors.is_empty());
        assert!(!app.initial_auto_scaled);
        assert!(app.dirty);
    }

    #[test]
    fn app_icon_decodes_as_256x256_rgba() {
        let icon = load_app_icon().expect("embedded app icon should decode");
        assert_eq!(icon.width, 256);
        assert_eq!(icon.height, 256);
        assert_eq!(icon.rgba.len(), 256 * 256 * 4);
        assert!(icon.rgba.chunks_exact(4).any(|px| px[3] == 255));
    }
}
