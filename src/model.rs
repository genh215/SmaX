use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};

use encoding_rs::{Encoding, EUC_JP, SHIFT_JIS, UTF_16BE, UTF_16LE};
use serde::{Deserialize, Serialize};

use crate::analysis::{FitSpec, TransformSpec};

#[derive(Debug, Clone, Copy)]
pub struct DataPoint {
    pub x: f64,
    pub y: f64,
    pub y_err: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum AxisScale {
    #[default]
    Linear,
    Log10,
}

impl AxisScale {
    pub fn label(self) -> &'static str {
        match self {
            Self::Linear => "線形 (Linear)",
            Self::Log10 => "対数 (Log10)",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum TickDirection {
    #[default]
    Outward,
    Inward,
    Both,
    None,
}

impl TickDirection {
    pub fn label(self) -> &'static str {
        match self {
            Self::Outward => "外側",
            Self::Inward => "内側",
            Self::Both => "両側",
            Self::None => "なし",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum TickLabelFormat {
    #[default]
    Auto,
    Plain,
    Fixed(usize),
    Scientific,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum LogTickMode {
    /// 10^n ごと（10^0, 10^1, 10^2...）
    #[default]
    Decades,
    /// 1・5 系列（1, 5, 10, 50, 100...）
    OneFive,
    /// 1・2・5 系列（1, 2, 5, 10, 20, 50, 100...）
    OneTwoFive,
    /// 等間隔刻み（例: 5刻み → 5, 10, 15, 20...）
    LinearStep,
}

impl LogTickMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Decades => "10^n ごと",
            Self::OneFive => "1・5 刻み (1, 5, 10, 50...)",
            Self::OneTwoFive => "1・2・5 刻み (1, 2, 5, 10...)",
            Self::LinearStep => "等間隔刻み (例: 5刻み)",
        }
    }

    pub const ALL: [Self; 4] = [
        Self::Decades,
        Self::OneFive,
        Self::OneTwoFive,
        Self::LinearStep,
    ];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AxisKind {
    X,
    Y,
    U,
    R,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum AspectRatioBasis {
    #[default]
    PlotArea,
    Canvas,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum XAxisTarget {
    #[default]
    BottomX,
    TopU,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum YAxisTarget {
    #[default]
    LeftY,
    RightR,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AxisSpec {
    #[serde(default = "default_true")]
    pub visible: bool,
    pub min: f64,
    pub max: f64,
    pub scale: AxisScale,
    pub title: String,
    #[serde(default = "default_title_font_size")]
    pub title_font_size_mm: f64,
    #[serde(default)]
    pub title_offset_x_mm: f64,
    #[serde(default)]
    pub title_offset_y_mm: f64,
    pub tick_dir: TickDirection,
    pub auto_ticks: bool,
    pub major_step: f64,
    pub minor_divisions: usize,
    #[serde(default)]
    pub log_tick_mode: LogTickMode,
    #[serde(default = "default_true")]
    pub log_show_minor: bool,
    pub major_len_mm: f64,
    pub minor_len_mm: f64,
    pub tick_width_mm: f64,
    pub show_labels: bool,
    pub label_font_size_mm: f64,
    pub label_format: TickLabelFormat,
    #[serde(default)]
    pub label_int_digits: usize,
    #[serde(default = "default_sci_decimals")]
    pub label_sci_decimals: usize,
    pub label_offset_x_mm: f64,
    pub label_offset_y_mm: f64,
}

fn default_true() -> bool {
    true
}

fn default_sci_decimals() -> usize {
    2
}

fn default_title_font_size() -> f64 {
    4.2
}

fn default_frame_line_width() -> f64 {
    0.35
}

fn default_legend_font_size() -> f64 {
    3.2
}

impl AxisSpec {
    pub fn default_x() -> Self {
        Self {
            visible: true,
            min: 0.0,
            max: 10.0,
            scale: AxisScale::Linear,
            title: "Time (s)".to_string(),
            title_font_size_mm: 4.2,
            title_offset_x_mm: 0.0,
            title_offset_y_mm: 0.0,
            tick_dir: TickDirection::Outward,
            auto_ticks: true,
            major_step: 2.0,
            minor_divisions: 2,
            log_tick_mode: LogTickMode::Decades,
            log_show_minor: true,
            major_len_mm: 1.8,
            minor_len_mm: 1.0,
            tick_width_mm: 0.30,
            show_labels: true,
            label_font_size_mm: 3.4,
            label_format: TickLabelFormat::Auto,
            label_int_digits: 0,
            label_sci_decimals: 2,
            label_offset_x_mm: 0.0,
            label_offset_y_mm: 0.0,
        }
    }

    pub fn default_y() -> Self {
        Self {
            min: 0.0,
            max: 100.0,
            title: "Intensity (a.u.)".to_string(),
            ..Self::default_x()
        }
    }

    pub fn default_u() -> Self {
        Self {
            visible: false,
            show_labels: false,
            title: String::new(),
            ..Self::default_x()
        }
    }

    pub fn default_r() -> Self {
        Self {
            visible: false,
            show_labels: false,
            title: String::new(),
            ..Self::default_y()
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TextAnnotation {
    pub text: String,
    pub x_mm: f64,
    pub y_mm: f64,
    pub font_size_mm: f64,
    pub color_hex: String,
}

impl Default for TextAnnotation {
    fn default() -> Self {
        Self {
            text: "注釈テキスト".to_string(),
            x_mm: 35.0,
            y_mm: 25.0,
            font_size_mm: 3.8,
            color_hex: "#000000".to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArrowAnnotation {
    pub x1_mm: f64,
    pub y1_mm: f64,
    pub x2_mm: f64,
    pub y2_mm: f64,
    pub color_hex: String,
    pub width_mm: f64,
    pub head_len_mm: f64,
    pub head_at_end: bool,
    pub head_at_start: bool,
}

impl Default for ArrowAnnotation {
    fn default() -> Self {
        Self {
            x1_mm: 40.0,
            y1_mm: 28.0,
            x2_mm: 55.0,
            y2_mm: 42.0,
            color_hex: "#000000".to_string(),
            width_mm: 0.4,
            head_len_mm: 2.2,
            head_at_end: true,
            head_at_start: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectSpec {
    pub width_mm: f64,
    pub height_mm: f64,
    #[serde(default)]
    pub aspect_ratio_basis: AspectRatioBasis,
    #[serde(default = "default_frame_line_width")]
    pub frame_line_width_mm: f64,
    #[serde(default = "default_legend_font_size")]
    pub legend_font_size_mm: f64,
    pub margin_left_mm: f64,
    pub margin_right_mm: f64,
    pub margin_top_mm: f64,
    pub margin_bottom_mm: f64,
    pub x_axis: AxisSpec,
    pub y_axis: AxisSpec,
    #[serde(default = "AxisSpec::default_u")]
    pub u_axis: AxisSpec,
    #[serde(default = "AxisSpec::default_r")]
    pub r_axis: AxisSpec,
    #[serde(default = "default_true")]
    pub sync_u_with_x: bool,
    #[serde(default = "default_true")]
    pub sync_r_with_y: bool,
    pub show_legend: bool,
    #[serde(default)]
    pub show_legend_frame: bool,
    /// None の場合はプロット左上、Some((x, y)) の場合はドラッグ配置したmm座標
    #[serde(default)]
    pub legend_pos_mm: Option<(f64, f64)>,
    #[serde(default)]
    pub series: Vec<SeriesSpec>,
    #[serde(default)]
    pub text_annotations: Vec<TextAnnotation>,
    #[serde(default)]
    pub arrow_annotations: Vec<ArrowAnnotation>,
}

impl Default for ProjectSpec {
    fn default() -> Self {
        Self {
            width_mm: 110.0,
            height_mm: 80.0,
            aspect_ratio_basis: AspectRatioBasis::PlotArea,
            frame_line_width_mm: 0.35,
            legend_font_size_mm: 3.2,
            margin_left_mm: 20.0,
            margin_right_mm: 8.0,
            margin_top_mm: 8.0,
            margin_bottom_mm: 17.0,
            x_axis: AxisSpec::default_x(),
            y_axis: AxisSpec::default_y(),
            u_axis: AxisSpec::default_u(),
            r_axis: AxisSpec::default_r(),
            sync_u_with_x: true,
            sync_r_with_y: true,
            show_legend: true,
            show_legend_frame: false,
            legend_pos_mm: None,
            series: Vec::new(),
            text_annotations: Vec::new(),
            arrow_annotations: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum PlotKind {
    #[default]
    ScatterLine,
    Bar,
}

impl PlotKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::ScatterLine => "散布図 / 折れ線",
            Self::Bar => "棒グラフ",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LineStyle {
    Solid,
    Dashed,
    Dotted,
    DashDot,
    None,
}

impl LineStyle {
    pub fn label(self) -> &'static str {
        match self {
            Self::Solid => "実線",
            Self::Dashed => "破線",
            Self::Dotted => "点線",
            Self::DashDot => "一点鎖線",
            Self::None => "なし",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum LineConnect {
    #[default]
    Straight,
    StepMid,
    StepPost,
}

impl LineConnect {
    pub fn label(self) -> &'static str {
        match self {
            Self::Straight => "直線",
            Self::StepMid => "階段 (中点)",
            Self::StepPost => "階段 (後段)",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MarkerStyle {
    Circle,
    FilledCircle,
    Square,
    FilledSquare,
    Triangle,
    FilledTriangle,
    Diamond,
    FilledDiamond,
    Plus,
    Cross,
    None,
}

impl MarkerStyle {
    pub fn label(self) -> &'static str {
        match self {
            Self::Circle => "白丸 ○",
            Self::FilledCircle => "黒丸 ●",
            Self::Square => "白四角 □",
            Self::FilledSquare => "塗四角 ■",
            Self::Triangle => "白三角 △",
            Self::FilledTriangle => "塗三角 ▲",
            Self::Diamond => "白ひし形 ◇",
            Self::FilledDiamond => "塗ひし形 ◆",
            Self::Plus => "プラス ＋",
            Self::Cross => "バツ ×",
            Self::None => "なし",
        }
    }

    pub const ALL: [Self; 11] = [
        Self::Circle,
        Self::FilledCircle,
        Self::Square,
        Self::FilledSquare,
        Self::Triangle,
        Self::FilledTriangle,
        Self::Diamond,
        Self::FilledDiamond,
        Self::Plus,
        Self::Cross,
        Self::None,
    ];
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BarStyle {
    pub width_mm: f64,
    pub offset_mm: f64,
    pub baseline_y: f64,
    pub fill_opacity: f64,
    pub stroke_width_mm: f64,
}

impl Default for BarStyle {
    fn default() -> Self {
        Self {
            width_mm: 4.0,
            offset_mm: 0.0,
            baseline_y: 0.0,
            fill_opacity: 0.75,
            stroke_width_mm: 0.0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ErrorDirection {
    #[default]
    Both,
    PlusOnly,
    MinusOnly,
}

impl ErrorDirection {
    pub fn label(self) -> &'static str {
        match self {
            Self::Both => "上下 (±)",
            Self::PlusOnly => "上のみ (+)",
            Self::MinusOnly => "下のみ (-)",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ErrorBarStyle {
    pub cap_width_mm: f64,
    pub stroke_width_mm: f64,
    pub direction: ErrorDirection,
}

impl Default for ErrorBarStyle {
    fn default() -> Self {
        Self {
            cap_width_mm: 1.8,
            stroke_width_mm: 0.32,
            direction: ErrorDirection::Both,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SeriesSpec {
    pub name: String,
    pub visible: bool,
    pub data_path: String,
    pub skip_lines: usize,
    pub step: usize,
    pub x_col: usize,
    pub y_col: usize,
    #[serde(default)]
    pub y_err_col: usize,
    #[serde(default)]
    pub x_target: XAxisTarget,
    #[serde(default)]
    pub y_target: YAxisTarget,
    #[serde(default)]
    pub plot_kind: PlotKind,
    pub color_hex: String,
    pub line_style: LineStyle,
    #[serde(default)]
    pub line_connect: LineConnect,
    pub line_width_mm: f64,
    pub marker: MarkerStyle,
    pub marker_size_mm: f64,
    #[serde(default = "default_marker_stroke")]
    pub marker_stroke_mm: f64,
    #[serde(default)]
    pub bar: BarStyle,
    #[serde(default)]
    pub error_bar: ErrorBarStyle,
    #[serde(default)]
    pub transform: TransformSpec,
    #[serde(default)]
    pub fit: FitSpec,
}

fn default_marker_stroke() -> f64 {
    0.38
}

const PALETTE: [&str; 6] = [
    "#1f5aa6", "#d62728", "#2ca02c", "#ff7f0e", "#9467bd", "#111111",
];
const MARKERS: [MarkerStyle; 4] = [
    MarkerStyle::Circle,
    MarkerStyle::Square,
    MarkerStyle::Triangle,
    MarkerStyle::FilledCircle,
];

impl SeriesSpec {
    pub fn new_for_file(path: &Path, index: usize) -> Self {
        let name = path
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        Self {
            name,
            visible: true,
            data_path: path.to_string_lossy().to_string(),
            skip_lines: 0,
            step: 1,
            x_col: 1,
            y_col: 2,
            y_err_col: 0,
            x_target: XAxisTarget::BottomX,
            y_target: YAxisTarget::LeftY,
            plot_kind: PlotKind::ScatterLine,
            color_hex: PALETTE[index % PALETTE.len()].to_string(),
            line_style: LineStyle::Solid,
            line_connect: LineConnect::Straight,
            line_width_mm: 0.45,
            marker: MARKERS[index % MARKERS.len()],
            marker_size_mm: 1.1,
            marker_stroke_mm: 0.38,
            bar: BarStyle::default(),
            error_bar: ErrorBarStyle::default(),
            transform: TransformSpec::default(),
            fit: FitSpec::default(),
        }
    }
}

impl ProjectSpec {
    pub fn plot_size_mm(&self) -> (f64, f64) {
        let pw = (self.width_mm - self.margin_left_mm - self.margin_right_mm).max(5.0);
        let ph = (self.height_mm - self.margin_top_mm - self.margin_bottom_mm).max(5.0);
        (pw, ph)
    }

    pub fn current_aspect_ratio(&self) -> f64 {
        match self.aspect_ratio_basis {
            AspectRatioBasis::PlotArea => {
                let (pw, ph) = self.plot_size_mm();
                pw / ph
            }
            AspectRatioBasis::Canvas => self.width_mm / self.height_mm.max(1.0),
        }
    }

    /// 基準面積を保ちつつ指定のアスペクト比（横/縦）に枠サイズを調整する
    pub fn apply_aspect_ratio(&mut self, ratio_w_over_h: f64) {
        let ratio = ratio_w_over_h.clamp(0.4, 2.5);
        let root = ratio.sqrt();
        match self.aspect_ratio_basis {
            AspectRatioBasis::PlotArea => {
                // 標準プロット領域 (82×55mm) と同等の視覚面積 (√(82*55) ≒ 68mm) を維持
                const BASE_PLOT_SCALE_MM: f64 = 68.0;
                let plot_w = BASE_PLOT_SCALE_MM * root;
                let plot_h = BASE_PLOT_SCALE_MM / root;
                self.width_mm = self.margin_left_mm + self.margin_right_mm + plot_w;
                self.height_mm = self.margin_top_mm + self.margin_bottom_mm + plot_h;
            }
            AspectRatioBasis::Canvas => {
                // 標準キャンバス (110×80mm) と同等の視覚面積 (√(110*80) ≒ 94mm) を維持
                const BASE_CANVAS_SCALE_MM: f64 = 94.0;
                self.width_mm = BASE_CANVAS_SCALE_MM * root;
                self.height_mm = BASE_CANVAS_SCALE_MM / root;
            }
        }
    }

    pub fn default_template_path() -> PathBuf {
        let base = std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        base.join("SmaX").join("default_style.toml")
    }

    pub fn save_as_default(&self) -> Result<PathBuf, Box<dyn Error>> {
        let path = Self::default_template_path();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut template = self.clone();
        template.series.clear();
        template.text_annotations.clear();
        template.arrow_annotations.clear();
        let content = toml::to_string_pretty(&template)?;
        fs::write(&path, content)?;
        Ok(path)
    }

    pub fn load_default_or_builtin() -> Self {
        let path = Self::default_template_path();
        if path.exists() {
            if let Ok(mut spec) = Self::load_toml(&path) {
                spec.series.clear();
                return spec;
            }
        }
        Self::default()
    }

    pub fn resolve_data_path(project_dir: Option<&Path>, raw: &str) -> PathBuf {
        let p = Path::new(raw);
        if p.is_absolute() {
            p.to_path_buf()
        } else if let Some(base) = project_dir {
            base.join(p)
        } else {
            p.to_path_buf()
        }
    }

    pub fn save_toml(&mut self, path: &Path, prev_project_dir: Option<&Path>) -> Result<(), Box<dyn Error>> {
        let base_dir = path.parent();
        let mut to_save = self.clone();

        for s in &mut to_save.series {
            let abs = Self::resolve_data_path(prev_project_dir, &s.data_path);
            if let Some(base) = base_dir {
                if let Ok(rel) = abs.strip_prefix(base) {
                    s.data_path = rel.to_string_lossy().replace('\\', "/");
                    continue;
                }
            }
            s.data_path = abs.to_string_lossy().to_string();
        }

        let content = toml::to_string_pretty(&to_save)?;
        fs::write(path, content)?;
        self.series = to_save.series;
        Ok(())
    }

    pub fn load_toml(path: &Path) -> Result<Self, Box<dyn Error>> {
        let bytes = fs::read(path)?;
        let content = decode_text_auto(&bytes);
        let spec: Self = toml::from_str(&content)?;
        Ok(spec)
    }
}

/// バイト列の文字コード（UTF-8 / UTF-8 BOM / UTF-16LE・BE / Shift_JIS(CP932) / EUC-JP）を自動判別してデコードする
pub fn decode_text_auto(bytes: &[u8]) -> String {
    // 1. BOM あり（UTF-8 / UTF-16LE / UTF-16BE）
    if let Some((enc, bom_len)) = Encoding::for_bom(bytes) {
        let (cow, _) = enc.decode_without_bom_handling(&bytes[bom_len..]);
        return cow.into_owned();
    }

    // 2. BOM なし UTF-8 として妥当ならそのまま採用
    if let Ok(s) = std::str::from_utf8(bytes) {
        return s.strip_prefix('\u{feff}').unwrap_or(s).to_string();
    }

    // 3. BOM なし UTF-16（偶数/奇数バイトに NUL が集中するパターン）
    if bytes.len() >= 4 && bytes.len().is_multiple_of(2) {
        let sample_pairs = (bytes.len() / 2).min(128);
        let mut even_nul = 0usize;
        let mut odd_nul = 0usize;
        for i in 0..sample_pairs {
            if bytes[i * 2] == 0 {
                even_nul += 1;
            }
            if bytes[i * 2 + 1] == 0 {
                odd_nul += 1;
            }
        }
        if odd_nul > sample_pairs / 3 && even_nul == 0 {
            let (cow, _) = UTF_16LE.decode_without_bom_handling(bytes);
            return cow.into_owned();
        }
        if even_nul > sample_pairs / 3 && odd_nul == 0 {
            let (cow, _) = UTF_16BE.decode_without_bom_handling(bytes);
            return cow.into_owned();
        }
    }

    // 4. Windows 日本語環境で主流の Shift_JIS (CP932)
    if let Some(cow) = SHIFT_JIS.decode_without_bom_handling_and_without_replacement(bytes) {
        return cow.into_owned();
    }

    // 5. EUC-JP
    if let Some(cow) = EUC_JP.decode_without_bom_handling_and_without_replacement(bytes) {
        return cow.into_owned();
    }

    // 6. 最終フォールバック: Shift_JIS 置換あり（ヘッダの一部に不正バイトがあっても数値行を読めるようにする）
    let (cow, _, _) = SHIFT_JIS.decode(bytes);
    cow.into_owned()
}

pub struct LoadedSeriesData {
    pub points: Vec<DataPoint>,
    pub x_header: Option<String>,
    pub y_header: Option<String>,
}

pub fn load_xy_data_with_header(
    path: &Path,
    series: &SeriesSpec,
) -> Result<LoadedSeriesData, Box<dyn Error>> {
    let bytes = fs::read(path)?;
    let content = decode_text_auto(&bytes);
    let (x_header, y_header) = extract_xy_header(&content, series);
    let points = parse_xy_text(&content, series);
    Ok(LoadedSeriesData {
        points,
        x_header,
        y_header,
    })
}

fn split_fields(line: &str) -> Vec<&str> {
    // 引用符の外にある最初の区切り文字を使う。連続する "" では引用状態が元に戻る。
    let mut quoted = false;
    let delimiter = line.chars().find(|&c| {
        if c == '"' {
            quoted = !quoted;
        }
        !quoted && matches!(c, ',' | '\t')
    });
    let Some(delimiter) = delimiter else {
        return line.split_whitespace().map(|s| s.trim_matches('"')).collect();
    };

    line.split(|c| {
        if c == '"' {
            quoted = !quoted;
        }
        !quoted && c == delimiter
    })
    .map(|field| {
        let s = field.trim();
        s.strip_prefix('"').and_then(|v| v.strip_suffix('"')).unwrap_or(s).trim()
    })
    .collect()
}

/// 1行目（空行を除く先頭行）から X/Y 列のヘッダー文字列を抽出する。
/// 1行目が数値データ行の場合はヘッダーなし (None, None) を返す。
pub fn extract_xy_header(content: &str, series: &SeriesSpec) -> (Option<String>, Option<String>) {
    let normalized = if content.contains('\r') {
        content.replace("\r\n", "\n").replace('\r', "\n")
    } else {
        content.to_string()
    };

    let Some(first_line) = normalized
        .lines()
        .skip(series.skip_lines)
        .map(|l| l.trim_start_matches([' ', '\u{feff}']))
        .find(|l| !l.trim().is_empty())
    else {
        return (None, None);
    };

    if first_line.trim_start().starts_with('#') {
        return (None, None);
    }

    let fields = split_fields(first_line);
    let x_idx = series.x_col.saturating_sub(1);
    let y_idx = series.y_col.saturating_sub(1);

    let x_raw = fields.get(x_idx).map(|s| s.trim()).unwrap_or("");
    let y_raw = fields.get(y_idx).map(|s| s.trim()).unwrap_or("");

    // X・Y いずれかが数値として解釈できる、または先頭列が数値の場合はヘッダーなしと判断する
    let first_is_num = fields
        .first()
        .is_some_and(|s| s.trim().parse::<f64>().is_ok_and(|v| v.is_finite()));
    let x_is_num = x_raw.parse::<f64>().is_ok_and(|v| v.is_finite());
    let y_is_num = y_raw.parse::<f64>().is_ok_and(|v| v.is_finite());
    if first_is_num || (x_is_num && y_is_num) {
        return (None, None);
    }

    let x_hdr = (!x_raw.is_empty() && !x_is_num).then(|| x_raw.replace("\"\"", "\""));
    let y_hdr = (!y_raw.is_empty() && !y_is_num).then(|| y_raw.replace("\"\"", "\""));
    (x_hdr, y_hdr)
}

fn parse_xy_text(content: &str, series: &SeriesSpec) -> Vec<DataPoint> {
    let step = series.step.max(1);
    let x_idx = series.x_col.saturating_sub(1);
    let y_idx = series.y_col.saturating_sub(1);
    let err_idx = (series.y_err_col > 0).then(|| series.y_err_col - 1);

    let normalized = if content.contains('\r') {
        content.replace("\r\n", "\n").replace('\r', "\n")
    } else {
        content.to_string()
    };

    let mut points = Vec::new();
    let mut valid_row_count = 0usize;

    for line in normalized.lines().skip(series.skip_lines) {
        let line = line.trim_start_matches([' ', '\u{feff}']);
        if line.trim().is_empty() || line.trim_start().starts_with('#') {
            continue;
        }
        let cols = split_fields(line);

        if let (Some(&xs), Some(&ys)) = (cols.get(x_idx), cols.get(y_idx)) {
            if let (Ok(x), Ok(y)) = (xs.parse::<f64>(), ys.parse::<f64>()) {
                if x.is_finite() && y.is_finite() {
                    if valid_row_count.is_multiple_of(step) {
                        let y_err = err_idx
                            .and_then(|idx| cols.get(idx))
                            .and_then(|s| s.parse::<f64>().ok())
                            .filter(|e| e.is_finite())
                            .map(|e| e.abs());
                        points.push(DataPoint { x, y, y_err });
                    }
                    valid_row_count += 1;
                }
            }
        }
    }
    points
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_decode_shift_jis_and_parse_xy() {
        // Shift_JIS でエンコードした日本語ヘッダ付き CSV
        let sjis_src = "温度(℃),強度(a.u.)\r\n25.0,100.5\r\n50.0,210.25\r\n";
        let (encoded, _, had_err) = SHIFT_JIS.encode(sjis_src);
        assert!(!had_err);

        let decoded = decode_text_auto(&encoded);
        assert!(decoded.contains("温度"));

        let s = SeriesSpec::new_for_file(Path::new("test.csv"), 0);
        let pts = parse_xy_text(&decoded, &s);
        assert_eq!(pts.len(), 2);
        assert!((pts[0].x - 25.0).abs() < 1e-9);
        assert!((pts[0].y - 100.5).abs() < 1e-9);
        assert!((pts[1].x - 50.0).abs() < 1e-9);
        assert!((pts[1].y - 210.25).abs() < 1e-9);
    }

    #[test]
    fn test_decode_utf8_bom_and_quoted_csv() {
        let mut bytes = vec![0xEF, 0xBB, 0xBF];
        bytes.extend_from_slice(b"\"1.5\",\"2.5\"\r\n3.0,4.0\r\n");
        let decoded = decode_text_auto(&bytes);
        let s = SeriesSpec::new_for_file(Path::new("bom.csv"), 0);
        let pts = parse_xy_text(&decoded, &s);
        assert_eq!(pts.len(), 2);
        assert!((pts[0].x - 1.5).abs() < 1e-9);
        assert!((pts[0].y - 2.5).abs() < 1e-9);
    }

    #[test]
    fn test_decode_utf16le_bom_csv() {
        let mut bytes = vec![0xFF, 0xFE];
        for ch in "時間,値\r\n1,10\r\n2,20\r\n".encode_utf16() {
            bytes.extend_from_slice(&ch.to_le_bytes());
        }
        let decoded = decode_text_auto(&bytes);
        assert!(decoded.contains("時間"));
        let s = SeriesSpec::new_for_file(Path::new("u16.csv"), 0);
        let pts = parse_xy_text(&decoded, &s);
        assert_eq!(pts.len(), 2);
        assert!((pts[1].y - 20.0).abs() < 1e-9);
    }

    #[test]
    fn test_extract_xy_header_csv_tsv_and_numeric() {
        let s = SeriesSpec::new_for_file(Path::new("a.csv"), 0);

        // CSV（単位にスペースあり・クォートあり）
        let (xh, yh) = extract_xy_header("\"Time (s)\",\"Intensity (a.u.)\"\r\n0,10\r\n", &s);
        assert_eq!(xh.as_deref(), Some("Time (s)"));
        assert_eq!(yh.as_deref(), Some("Intensity (a.u.)"));

        // Shift_JIS 由来日本語ヘッダ
        let (xh, yh) = extract_xy_header("温度(℃),熱伝導率(W/mK)\n25,0.015\n", &s);
        assert_eq!(xh.as_deref(), Some("温度(℃)"));
        assert_eq!(yh.as_deref(), Some("熱伝導率(W/mK)"));

        // TSV
        let (xh, yh) = extract_xy_header("Wavelength (nm)\tAbsorbance\n400\t0.12\n", &s);
        assert_eq!(xh.as_deref(), Some("Wavelength (nm)"));
        assert_eq!(yh.as_deref(), Some("Absorbance"));

        // 1行目が数値 → ヘッダーなし
        let (xh, yh) = extract_xy_header("0.0, 12.5\n1.0, 15.0\n", &s);
        assert_eq!(xh, None);
        assert_eq!(yh, None);

        // クォート付き数値1行目 → ヘッダーなし
        let (xh, yh) = extract_xy_header("\"1.5\",\"2.5\"\n3.0,4.0\n", &s);
        assert_eq!(xh, None);
        assert_eq!(yh, None);
    }

    #[test]
    fn quoted_csv_and_leading_empty_tsv_keep_column_indices() {
        let mut s = SeriesSpec::new_for_file(Path::new("test.csv"), 0);
        s.x_col = 2;
        s.y_col = 3;
        s.y_err_col = 4;
        for data in [
            "ID,X,Y,Err\n\"A,1\",2,30,0.5\n\"B\"\",2\",3,50,0.6\n",
            "\tX\tY\tErr\n\t2\t30\t0.5\n\"B,2\"\t3\t50\t0.6\n",
        ] {
            assert_eq!(extract_xy_header(data, &s), (Some("X".into()), Some("Y".into())));
            let points = parse_xy_text(data, &s);
            assert_eq!(points.len(), 2);
            assert_eq!((points[0].x, points[0].y, points[0].y_err), (2.0, 30.0, Some(0.5)));
            assert_eq!((points[1].x, points[1].y, points[1].y_err), (3.0, 50.0, Some(0.6)));
        }
        let header = "ID,\"X, \"\"unit\"\"\",Y,Err";
        assert_eq!(extract_xy_header(header, &s).0.as_deref(), Some("X, \"unit\""));
    }

    #[test]
    fn test_parse_csv_with_timestamp_and_empty_columns() {
        // 1列目にスペースを含むタイムスタンプ、3列目が空欄、2列目=X、4列目=Y
        let csv = "Timestamp,Temp (C),Note,Intensity\n2026-12-11 10:00:00,25.0,,100.5\n2026-12-11 10:01:00,50.0,,210.0\n";
        let mut s = SeriesSpec::new_for_file(Path::new("log.csv"), 0);
        s.x_col = 2;
        s.y_col = 4;

        let (xh, yh) = extract_xy_header(csv, &s);
        assert_eq!(xh.as_deref(), Some("Temp (C)"));
        assert_eq!(yh.as_deref(), Some("Intensity"));

        let pts = parse_xy_text(csv, &s);
        assert_eq!(pts.len(), 2);
        assert!((pts[0].x - 25.0).abs() < 1e-9);
        assert!((pts[0].y - 100.5).abs() < 1e-9);
        assert!((pts[1].x - 50.0).abs() < 1e-9);
        assert!((pts[1].y - 210.0).abs() < 1e-9);
    }
}
