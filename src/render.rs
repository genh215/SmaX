use std::error::Error;
use std::fmt::Write as _;
use std::fs::File;
use std::io::BufWriter;
use std::path::Path;
use std::sync::Arc;

use resvg::tiny_skia::{Color, FillRule, Paint, Pixmap, PixmapMut, Transform};
use resvg::usvg::{
    fontdb, FallbackSelectionFn, FontResolver, FontStyle, Group, Node, Options,
    Paint as UsvgPaint, Path as UsvgPath, Text as UsvgText, Tree,
};
use tiff::encoder::colortype::RGB8;
use tiff::encoder::compression::Lzw;
use tiff::encoder::{Rational, TiffEncoder};
use tiff::tags::ResolutionUnit;

use crate::analysis::FitResult;
use crate::model::{
    ArrowAnnotation, AxisKind, AxisScale, AxisSpec, DataPoint, ErrorDirection, LineConnect,
    LineStyle, LogTickMode, MarkerStyle, PlotKind, ProjectSpec, SeriesSpec, TickDirection,
    TickLabelFormat, XAxisTarget, YAxisTarget,
};

/// 英字は Arial、日本語は BIZ UDPGothic に固定したフォントフォールバック列
const GRAPH_FONT_FAMILY: &str = "Arial, 'BIZ UDPGothic', sans-serif";
/// 英数字・ASCII記号・ギリシャ文字など Arial 側で描画するフォント指定
const LATIN_FONT_FAMILY: &str = "Arial, sans-serif";
/// 日本語・全角記号・Arial非収録記号を BIZ UDPGothic 側で描画するフォント指定
const JP_FONT_FAMILY: &str = "'BIZ UDPGothic', 'Meiryo', 'Yu Gothic', sans-serif";

/// Windows 標準の Arial（Regular / Italic）で確実に描画できる文字かどうかを判定する。
/// 日本語（仮名・漢字・全角記号）や Arial 非収録記号（∇, ∝, ℃ など）は false を返し、
/// BIZ UDPGothic 側の <tspan> へ振り分ける。
fn is_arial_char(c: char) -> bool {
    matches!(
        c,
        '\u{0020}'..='\u{007E}'
            | '\u{00A0}'..='\u{00FF}'
            | '\u{0391}'..='\u{03A1}'
            | '\u{03A3}'..='\u{03A9}'
            | '\u{03B1}'..='\u{03C9}'
            | '–'
            | '—'
            | '‘'
            | '’'
            | '“'
            | '”'
            | '•'
            | '…'
            | '‰'
            | '′'
            | '″'
            | '←'
            | '↑'
            | '→'
            | '↓'
            | '↔'
            | '↕'
            | '∂'
            | '∆'
            | '∏'
            | '∑'
            | '−'
            | '√'
            | '∞'
            | '∫'
            | '≈'
            | '≠'
            | '≤'
            | '≥'
    )
}

fn split_font_runs(text: &str) -> Vec<(bool, String)> {
    let mut runs: Vec<(bool, String)> = Vec::new();
    for ch in text.chars() {
        let arial = is_arial_char(ch);
        if let Some((last_arial, last_buf)) = runs.last_mut() {
            if *last_arial == arial {
                last_buf.push(ch);
                continue;
            }
        }
        let mut s = String::new();
        s.push(ch);
        runs.push((arial, s));
    }
    runs
}

pub fn map_axis_norm(val: f64, min: f64, max: f64, scale: AxisScale) -> Option<f64> {
    match scale {
        AxisScale::Linear => {
            let span = max - min;
            if span.abs() < 1e-15 {
                return None;
            }
            Some((val - min) / span)
        }
        AxisScale::Log10 => {
            if val <= 0.0 {
                return None;
            }
            let pmin = min.max(1e-30);
            let pmax = max.max(1e-30);
            let lmin = pmin.log10();
            let lmax = pmax.log10();
            let span = lmax - lmin;
            if span.abs() < 1e-12 {
                return None;
            }
            Some((val.log10() - lmin) / span)
        }
    }
}

/// リッチテキスト（TeX記号・上付き/下付き・斜体）の描画幅を全角・半角を考慮して mm 単位で推定する
pub fn estimate_rich_text_width_mm(input: &str, font_size_mm: f64) -> f64 {
    let mut width = 0.0;
    for sp in parse_rich_spans(input) {
        let size = match sp.script {
            ScriptKind::Normal => font_size_mm,
            ScriptKind::Super | ScriptKind::Sub => font_size_mm * 0.70,
        };
        for ch in sp.text.chars() {
            let factor = if ch.is_ascii() { 0.60 } else { 1.02 };
            width += size * factor;
        }
    }
    width.max(font_size_mm * 1.2)
}

fn axis_outward_pad_mm(axis: &AxisSpec) -> f64 {
    match axis.tick_dir {
        TickDirection::Outward => axis.major_len_mm,
        TickDirection::Both => axis.major_len_mm * 0.5,
        _ => 0.0,
    }
}

fn max_tick_label_width_mm(axis: &AxisSpec) -> f64 {
    if !axis.show_labels {
        return 0.0;
    }
    generate_ticks(axis)
        .into_iter()
        .filter_map(|t| t.label)
        .map(|lbl| estimate_rich_text_width_mm(&lbl, axis.label_font_size_mm))
        .fold(0.0_f64, f64::max)
}

/// U軸・R軸の目盛り数値や軸タイトルが重なったり見切れたりしない実効余白 (left, right, top, bottom) を mm 単位で返す
pub fn effective_margins_mm(spec: &ProjectSpec) -> (f64, f64, f64, f64) {
    let left = spec.margin_left_mm;
    let bottom = spec.margin_bottom_mm;

    let eff_u = effective_u_axis(spec);
    let min_top = if eff_u.visible {
        let out_pad = axis_outward_pad_mm(&eff_u);
        let has_labels = eff_u.show_labels;
        let has_title = !eff_u.title.trim().is_empty();
        let label_shift = (-eff_u.label_offset_y_mm).max(0.0);
        match (has_labels, has_title) {
            (true, true) => {
                out_pad + 1.2 + eff_u.label_font_size_mm + label_shift + 3.0 + eff_u.title_font_size_mm + 1.6
            }
            (true, false) => out_pad + 1.2 + eff_u.label_font_size_mm + label_shift + 1.8,
            (false, true) => out_pad + 2.4 + eff_u.title_font_size_mm + 1.6,
            (false, false) => 0.0,
        }
    } else {
        0.0
    };
    let max_top = (spec.height_mm - bottom - 15.0).max(spec.margin_top_mm);
    let top = spec.margin_top_mm.max(min_top).min(max_top);

    let eff_r = effective_r_axis(spec);
    let min_right = if eff_r.visible {
        let out_pad = axis_outward_pad_mm(&eff_r);
        let max_w = max_tick_label_width_mm(&eff_r);
        let has_labels = eff_r.show_labels && max_w > 0.0;
        let has_title = !eff_r.title.trim().is_empty();
        let label_shift = eff_r.label_offset_x_mm.max(0.0);
        match (has_labels, has_title) {
            (true, true) => {
                out_pad + 1.4 + max_w + label_shift + 3.0 + eff_r.title_font_size_mm + 1.6
            }
            (true, false) => out_pad + 1.4 + max_w + label_shift + 2.0,
            (false, true) => out_pad + 2.4 + eff_r.title_font_size_mm + 1.6,
            (false, false) => 0.0,
        }
    } else {
        0.0
    };
    let max_right = (spec.width_mm - left - 15.0).max(spec.margin_right_mm);
    let right = spec.margin_right_mm.max(min_right).min(max_right);

    (left, right, top, bottom)
}

/// 凡例ボックスの (x, y, width, height) をmm単位で返す（描画とドラッグ判定で共用）
pub fn legend_rect_mm(spec: &ProjectSpec) -> Option<(f64, f64, f64, f64)> {
    let visible_series: Vec<_> = spec.series.iter().filter(|s| s.visible).collect();
    if !spec.show_legend || visible_series.is_empty() {
        return None;
    }
    let (m_left, m_right, m_top, _) = effective_margins_mm(spec);
    let plot_w = (spec.width_mm - m_left - m_right).max(1.0);
    let fs = spec.legend_font_size_mm;
    let scale = (fs / 3.2).max(0.4);
    let (lx, ly) = spec
        .legend_pos_mm
        .unwrap_or((m_left + 3.0 * scale, m_top + 3.0 * scale));
    let row_h = 4.8 * scale;
    let box_h = row_h * visible_series.len() as f64 + 2.4 * scale;
    let max_label_w = visible_series
        .iter()
        .map(|s| estimate_rich_text_width_mm(&s.name, fs))
        .fold(0.0_f64, f64::max);
    let box_w = (13.0 * scale + max_label_w).min(plot_w * 0.85);
    Some((lx, ly, box_w, box_h))
}

struct TickMark {
    value: f64,
    is_major: bool,
    label: Option<String>,
}

fn generate_ticks(axis: &AxisSpec) -> Vec<TickMark> {
    let mut ticks = Vec::new();
    match axis.scale {
        AxisScale::Linear => {
            let span = (axis.max - axis.min).abs();
            if span < 1e-15 {
                return ticks;
            }
            let major_step = if axis.auto_ticks {
                let raw = span / 5.0;
                let mag = 10f64.powf(raw.log10().floor());
                let norm = raw / mag;
                if norm < 1.5 { 1.0 * mag }
                else if norm < 3.5 { 2.0 * mag }
                else if norm < 7.5 { 5.0 * mag }
                else { 10.0 * mag }
            } else {
                axis.major_step.abs().max(span / 200.0)
            };

            let div = axis.minor_divisions.clamp(1, 20);
            let minor_step = major_step / div as f64;
            let lo = axis.min.min(axis.max);
            let hi = axis.min.max(axis.max);
            let start_f = (lo / minor_step).ceil();
            let end_f = (hi / minor_step).floor();
            if !start_f.is_finite() || !end_f.is_finite() || (end_f - start_f) > 1000.0 {
                return ticks;
            }
            let start = start_f as i64;
            let end = end_f as i64;

            for i in start..=end {
                let v = i as f64 * minor_step;
                let v_clean = if v.abs() < major_step * 1e-9 { 0.0 } else { v };
                let is_major = i.rem_euclid(div as i64) == 0;
                ticks.push(TickMark {
                    value: v_clean,
                    is_major,
                    label: if is_major && axis.show_labels {
                        Some(format_tick_value(v_clean, major_step, axis))
                    } else {
                        None
                    },
                });
            }
        }
        AxisScale::Log10 => {
            let pmin = axis.min.max(1e-30);
            let pmax = axis.max.max(1e-30);
            let smin = pmin.min(pmax);
            let smax = pmin.max(pmax);
            if smax <= smin * (1.0 + 1e-12) {
                return ticks;
            }
            match axis.log_tick_mode {
                LogTickMode::Decades | LogTickMode::OneFive | LogTickMode::OneTwoFive => {
                    let k_min = smin.log10().floor() as i32;
                    let k_max = smax.log10().ceil() as i32;
                    let decades = (k_max - k_min).max(1);
                    let decade_step = if decades > 12 { (decades / 8).max(1) } else { 1 };
                    let show_minor = axis.log_show_minor && decades <= 12;
                    let mut k = k_min;
                    while k <= k_max {
                        let base = 10f64.powi(k);
                        for m in 1..=9 {
                            let is_major = match axis.log_tick_mode {
                                LogTickMode::Decades => m == 1,
                                LogTickMode::OneFive => matches!(m, 1 | 5),
                                LogTickMode::OneTwoFive => matches!(m, 1 | 2 | 5),
                                LogTickMode::LinearStep => unreachable!(),
                            };
                            if !is_major && !show_minor {
                                continue;
                            }
                            if decade_step > 1 && m > 1 {
                                continue;
                            }
                            let v = m as f64 * base;
                            if v < smin * (1.0 - 1e-9) || v > smax * (1.0 + 1e-9) {
                                continue;
                            }
                            let label = if is_major && axis.show_labels {
                                Some(format_log_decade_tick(v, k, axis))
                            } else {
                                None
                            };
                            ticks.push(TickMark {
                                value: v,
                                is_major,
                                label,
                            });
                        }
                        k += decade_step;
                    }
                }
                LogTickMode::LinearStep => {
                    let span = (smax - smin).abs();
                    if span < 1e-15 {
                        return ticks;
                    }
                    let major_step = axis.major_step.abs().max(span / 200.0);
                    let div = axis.minor_divisions.clamp(1, 20);
                    let minor_step = major_step / div as f64;
                    let start_f = (smin / minor_step).ceil();
                    let end_f = (smax / minor_step).floor();
                    if !start_f.is_finite() || !end_f.is_finite() || (end_f - start_f) > 1000.0 {
                        return ticks;
                    }
                    let start = (start_f as i64).max(1);
                    let end = end_f as i64;
                    for i in start..=end {
                        let v = i as f64 * minor_step;
                        if v <= 0.0 || v < smin * (1.0 - 1e-9) || v > smax * (1.0 + 1e-9) {
                            continue;
                        }
                        let is_major = i.rem_euclid(div as i64) == 0;
                        ticks.push(TickMark {
                            value: v,
                            is_major,
                            label: if is_major && axis.show_labels {
                                Some(format_tick_value(v, major_step, axis))
                            } else {
                                None
                            },
                        });
                    }
                }
            }
        }
    }
    ticks
}

fn format_linear_tick(v: f64, step: f64) -> String {
    if v == 0.0 {
        return "0".to_string();
    }
    // 0.25 や 2.5 など、間隔そのものを表せる小数桁数を求める。
    let decimals = (0..=16)
        .find(|&d| {
            let scaled = step * 10f64.powi(d);
            (scaled - scaled.round()).abs() <= 8.0 * f64::EPSILON * scaled.abs()
        })
        .unwrap_or(16);
    if decimals <= 6 {
        let digits = decimals as usize;
        return format!("{v:.digits$}");
    }
    // 指数表記でも、隣り合う目盛りの差を表せるだけの仮数桁を残す。
    let exp = v.abs().log10().floor() as i32;
    format_scientific_tick(v, (decimals + exp).clamp(0, 16) as usize)
}

fn format_fixed_with_digits(v: f64, int_digits: usize, dec_digits: usize) -> String {
    let dec = dec_digits.min(10);
    let rounded_zero_thresh = 0.5 * 10f64.powi(-(dec as i32));
    let clean = if v.abs() < rounded_zero_thresh { 0.0 } else { v };
    let neg = clean.is_sign_negative() && clean != 0.0;
    let abs_str = format!("{:.dec$}", clean.abs());

    let body = if int_digits > 0 {
        if let Some((int_part, frac_part)) = abs_str.split_once('.') {
            if int_part.len() < int_digits {
                format!("{}{int_part}.{frac_part}", "0".repeat(int_digits - int_part.len()))
            } else {
                abs_str
            }
        } else if abs_str.len() < int_digits {
            format!("{}{abs_str}", "0".repeat(int_digits - abs_str.len()))
        } else {
            abs_str
        }
    } else {
        abs_str
    };

    if neg {
        format!("-{body}")
    } else {
        body
    }
}

fn format_scientific_tick(v: f64, d: usize) -> String {
    if v == 0.0 {
        return "0".to_string();
    }
    let mut exp = v.abs().log10().floor() as i32;
    let mut mant = v / 10f64.powi(exp);
    // 丸めで仮数が 10.0 以上になった場合は指数を繰り上げる
    let scale = 10f64.powi(d as i32);
    if (mant.abs() * scale).round() / scale >= 10.0 {
        mant /= 10.0;
        exp += 1;
    }
    format!("{mant:.d$}\\times 10^{{{exp}}}")
}

fn format_plain_tick(v: f64) -> String {
    if v == 0.0 {
        return "0".to_string();
    }
    let abs = v.abs();
    if !(1e-6..1e9).contains(&abs) {
        let exp = abs.log10().floor() as i32;
        let mant = v / 10f64.powi(exp);
        if (mant - 1.0).abs() < 1e-9 {
            return format!("10^{{{exp}}}");
        }
        if (mant + 1.0).abs() < 1e-9 {
            return format!("-10^{{{exp}}}");
        }
        let d = (0..=6)
            .find(|&d| {
                let scaled = mant * 10f64.powi(d);
                (scaled - scaled.round()).abs() <= 1e-6 * scaled.abs().max(1.0)
            })
            .unwrap_or(2) as usize;
        return format_scientific_tick(v, d);
    }
    let decimals = (0..=6)
        .find(|&d| {
            let scaled = v * 10f64.powi(d);
            (scaled - scaled.round()).abs() <= 1e-6 * scaled.abs().max(1.0)
        })
        .unwrap_or(6) as usize;
    let s = format!("{v:.decimals$}");
    let trimmed = if s.contains('.') {
        s.trim_end_matches('0').trim_end_matches('.')
    } else {
        s.as_str()
    };
    if trimmed == "-0" {
        "0".to_string()
    } else {
        trimmed.to_string()
    }
}

fn format_log_decade_tick(v: f64, k: i32, axis: &AxisSpec) -> String {
    match axis.label_format {
        TickLabelFormat::Auto => match axis.log_tick_mode {
            LogTickMode::Decades => format!("10^{{{k}}}"),
            LogTickMode::OneFive | LogTickMode::OneTwoFive | LogTickMode::LinearStep => {
                format_plain_tick(v)
            }
        },
        TickLabelFormat::Plain => format_plain_tick(v),
        TickLabelFormat::Fixed(d) => format_fixed_with_digits(v, axis.label_int_digits, d),
        TickLabelFormat::Scientific => format_scientific_tick(v, axis.label_sci_decimals.min(6)),
    }
}

fn format_tick_value(v: f64, step: f64, axis: &AxisSpec) -> String {
    match axis.label_format {
        TickLabelFormat::Auto => format_linear_tick(v, step),
        TickLabelFormat::Plain => format_plain_tick(v),
        TickLabelFormat::Fixed(d) => format_fixed_with_digits(v, axis.label_int_digits, d),
        TickLabelFormat::Scientific => format_scientific_tick(v, axis.label_sci_decimals.min(6)),
    }
}

fn tick_endpoints(base: f64, outward_sign: f64, len: f64, dir: TickDirection) -> Option<(f64, f64)> {
    match dir {
        TickDirection::Outward => Some((base, base + outward_sign * len)),
        TickDirection::Inward => Some((base, base - outward_sign * len)),
        TickDirection::Both => Some((base - outward_sign * len * 0.5, base + outward_sign * len * 0.5)),
        TickDirection::None => None,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ScriptKind {
    Normal,
    Super,
    Sub,
}

struct RichSpan {
    text: String,
    script: ScriptKind,
    italic: bool,
}

fn replace_greek_command(cmd: &str) -> Option<&'static str> {
    match cmd {
        "alpha" => Some("α"),
        "beta" => Some("β"),
        "gamma" => Some("γ"),
        "delta" => Some("δ"),
        "epsilon" => Some("ε"),
        "zeta" => Some("ζ"),
        "eta" => Some("η"),
        "theta" => Some("θ"),
        "iota" => Some("ι"),
        "kappa" => Some("κ"),
        "lambda" => Some("λ"),
        "mu" => Some("μ"),
        "nu" => Some("ν"),
        "xi" => Some("ξ"),
        "pi" => Some("π"),
        "rho" => Some("ρ"),
        "sigma" => Some("σ"),
        "tau" => Some("τ"),
        "phi" => Some("φ"),
        "chi" => Some("χ"),
        "psi" => Some("ψ"),
        "omega" => Some("ω"),
        "Gamma" => Some("Γ"),
        "Delta" => Some("Δ"),
        "Theta" => Some("Θ"),
        "Lambda" => Some("Λ"),
        "Xi" => Some("Ξ"),
        "Pi" => Some("Π"),
        "Sigma" => Some("Σ"),
        "Phi" => Some("Φ"),
        "Psi" => Some("Ψ"),
        "Omega" => Some("Ω"),
        "cdot" => Some("·"),
        "times" => Some("×"),
        "pm" => Some("±"),
        "deg" => Some("°"),
        "circ" => Some("°"),
        "AA" => Some("Å"),
        "infty" => Some("∞"),
        "approx" => Some("≈"),
        "le" => Some("≤"),
        "ge" => Some("≥"),
        "neq" => Some("≠"),
        "nabla" => Some("∇"),
        "partial" => Some("∂"),
        "propto" => Some("∝"),
        "to" => Some("→"),
        _ => None,
    }
}

pub fn expand_commands(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '\\' {
            let start = i + 1;
            let mut end = start;
            while end < chars.len() && chars[end].is_ascii_alphabetic() {
                end += 1;
            }
            if end > start {
                let cmd: String = chars[start..end].iter().collect();
                if let Some(sym) = replace_greek_command(&cmd) {
                    out.push_str(sym);
                    i = end;
                    if i < chars.len() && chars[i] == ' ' {
                        i += 1;
                    }
                    continue;
                }
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

fn parse_rich_spans(input: &str) -> Vec<RichSpan> {
    let mut spans = Vec::new();
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0;
    let mut buf = String::new();

    let flush_normal = |buf: &mut String, spans: &mut Vec<RichSpan>| {
        if !buf.is_empty() {
            spans.push(RichSpan {
                text: expand_commands(buf),
                script: ScriptKind::Normal,
                italic: false,
            });
            buf.clear();
        }
    };

    while i < chars.len() {
        if chars[i..].starts_with(&['\\', 'i', 't', '{']) {
            flush_normal(&mut buf, &mut spans);
            i += 4;
            let start = i;
            while i < chars.len() && chars[i] != '}' {
                i += 1;
            }
            let inner: String = chars[start..i].iter().collect();
            if i < chars.len() && chars[i] == '}' {
                i += 1;
            }
            spans.push(RichSpan {
                text: expand_commands(&inner),
                script: ScriptKind::Normal,
                italic: true,
            });
            continue;
        }

        if chars[i] == '^' || chars[i] == '_' {
            let kind = if chars[i] == '^' { ScriptKind::Super } else { ScriptKind::Sub };
            flush_normal(&mut buf, &mut spans);
            i += 1;
            if i >= chars.len() {
                break;
            }
            let inner = if chars[i] == '{' {
                i += 1;
                let start = i;
                while i < chars.len() && chars[i] != '}' {
                    i += 1;
                }
                let s: String = chars[start..i].iter().collect();
                if i < chars.len() && chars[i] == '}' {
                    i += 1;
                }
                s
            } else {
                let s = chars[i].to_string();
                i += 1;
                s
            };
            spans.push(RichSpan {
                text: expand_commands(&inner),
                script: kind,
                italic: false,
            });
            continue;
        }

        buf.push(chars[i]);
        i += 1;
    }

    flush_normal(&mut buf, &mut spans);
    spans
}

/// UIオーバーレイ描画用に、リッチテキストをspan（上付き/下付き区分）単位に分解した結果。
/// 斜体 (\it{...}) 情報は egui 標準フォントにイタリック体がないため含めない（通常体で描く）。
pub struct RichTextSpan {
    pub text: String,
    pub superscript: bool,
    pub subscript: bool,
}

pub fn rich_text_spans(input: &str) -> Vec<RichTextSpan> {
    parse_rich_spans(input)
        .into_iter()
        .map(|sp| RichTextSpan {
            superscript: sp.script == ScriptKind::Super,
            subscript: sp.script == ScriptKind::Sub,
            text: sp.text,
        })
        .collect()
}

fn rich_text_to_tspans(input: &str, base_size_mm: f64) -> String {
    let spans = parse_rich_spans(input);
    let mut out = String::new();
    let mut prev_offset_mm = 0.0f64;

    for sp in spans {
        let (target_offset, size_mm) = match sp.script {
            ScriptKind::Normal => (0.0, base_size_mm),
            ScriptKind::Super => (-0.36 * base_size_mm, 0.70 * base_size_mm),
            ScriptKind::Sub => (0.22 * base_size_mm, 0.70 * base_size_mm),
        };
        let dy = target_offset - prev_offset_mm;
        prev_offset_mm = target_offset;

        for (run_idx, (arial, run_text)) in split_font_runs(&sp.text).into_iter().enumerate() {
            out.push_str("<tspan");
            if run_idx == 0 && dy.abs() > 1e-4 {
                write!(out, r#" dy="{dy:.3}""#).unwrap();
            }
            let family = if arial { LATIN_FONT_FAMILY } else { JP_FONT_FAMILY };
            write!(out, r#" font-family="{family}" font-size="{size_mm:.3}""#).unwrap();
            if sp.italic {
                out.push_str(r#" font-style="italic""#);
            }
            write!(out, ">{}</tspan>", escape_xml(&run_text)).unwrap();
        }
    }
    out
}

pub fn effective_u_axis(spec: &ProjectSpec) -> AxisSpec {
    if spec.sync_u_with_x {
        let mut u = spec.x_axis.clone();
        u.visible = spec.u_axis.visible;
        u.show_labels = false;
        u.title.clear();
        u
    } else {
        spec.u_axis.clone()
    }
}

pub fn effective_r_axis(spec: &ProjectSpec) -> AxisSpec {
    if spec.sync_r_with_y {
        let mut r = spec.y_axis.clone();
        r.visible = spec.r_axis.visible;
        r.show_labels = false;
        r.title.clear();
        r
    } else {
        spec.r_axis.clone()
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct RenderOptions {
    pub hide_legend: bool,
    pub hide_text: Option<usize>,
    pub hide_arrow: Option<usize>,
    pub hide_axis_title: Option<AxisKind>,
}

pub fn render_svg(
    spec: &ProjectSpec,
    series_data: &[Vec<DataPoint>],
    fit_results: &[Option<FitResult>],
) -> String {
    render_svg_with_options(spec, series_data, fit_results, RenderOptions::default())
}

pub fn render_svg_with_options(
    spec: &ProjectSpec,
    series_data: &[Vec<DataPoint>],
    fit_results: &[Option<FitResult>],
    opts: RenderOptions,
) -> String {
    let (m_left, m_right, m_top, m_bottom) = effective_margins_mm(spec);
    let plot_x = m_left;
    let plot_y = m_top;
    let plot_w = (spec.width_mm - m_left - m_right).max(1.0);
    let plot_h = (spec.height_mm - m_top - m_bottom).max(1.0);

    let eff_u = effective_u_axis(spec);
    let eff_r = effective_r_axis(spec);

    let to_mm_for = |x: f64, y: f64, xt: XAxisTarget, yt: YAxisTarget| -> Option<(f64, f64)> {
        let ax = match xt {
            XAxisTarget::BottomX => &spec.x_axis,
            XAxisTarget::TopU => &eff_u,
        };
        let ay = match yt {
            YAxisTarget::LeftY => &spec.y_axis,
            YAxisTarget::RightR => &eff_r,
        };
        let nx = map_axis_norm(x, ax.min, ax.max, ax.scale)?;
        let ny = map_axis_norm(y, ay.min, ay.max, ay.scale)?;
        Some((plot_x + nx * plot_w, plot_y + (1.0 - ny) * plot_h))
    };

    let mut svg = String::new();
    writeln!(
        svg,
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{w}mm" height="{h}mm" viewBox="0 0 {w} {h}">"#,
        w = spec.width_mm,
        h = spec.height_mm
    )
    .unwrap();

    writeln!(
        svg,
        r#"  <defs><clipPath id="plot-clip"><rect x="{plot_x:.3}" y="{plot_y:.3}" width="{plot_w:.3}" height="{plot_h:.3}"/></clipPath></defs>"#
    )
    .unwrap();

    writeln!(
        svg,
        r##"  <rect x="0" y="0" width="{}" height="{}" fill="#ffffff"/>"##,
        spec.width_mm, spec.height_mm
    )
    .unwrap();

    // 1. データ系列とフィット曲線
    svg.push_str(r#"  <g clip-path="url(#plot-clip)">"#);
    svg.push('\n');

    for (idx, (s, points)) in spec.series.iter().zip(series_data.iter()).enumerate() {
        if !s.visible || points.is_empty() {
            continue;
        }
        let ay = match s.y_target {
            YAxisTarget::LeftY => &spec.y_axis,
            YAxisTarget::RightR => &eff_r,
        };

        match s.plot_kind {
            PlotKind::Bar => {
                let base_val = match ay.scale {
                    AxisScale::Linear => s.bar.baseline_y,
                    AxisScale::Log10 => ay.min.min(ay.max).max(1e-30),
                };
                if let Some(ny_base) = map_axis_norm(base_val, ay.min, ay.max, ay.scale) {
                    let y_base_mm = plot_y + (1.0 - ny_base) * plot_h;
                    let half_w = s.bar.width_mm * 0.5;
                    for pt in points {
                        let Some((px, py)) = to_mm_for(pt.x, pt.y, s.x_target, s.y_target) else {
                            continue;
                        };
                        let bx = px + s.bar.offset_mm - half_w;
                        let top = py.min(y_base_mm);
                        let h = (py - y_base_mm).abs();
                        let stroke_attr = if s.bar.stroke_width_mm > 0.0 {
                            format!(r##"stroke="#000000" stroke-width="{:.3}""##, s.bar.stroke_width_mm)
                        } else {
                            r#"stroke="none""#.to_string()
                        };
                        writeln!(
                            svg,
                            r#"    <rect x="{bx:.3}" y="{top:.3}" width="{w:.3}" height="{h:.3}" fill="{col}" fill-opacity="{op:.2}" {stroke_attr}/>"#,
                            w = s.bar.width_mm,
                            col = s.color_hex,
                            op = s.bar.fill_opacity
                        )
                        .unwrap();

                        if let Some(err) = pt.y_err {
                            write_y_error_bar(&mut svg, px + s.bar.offset_mm, pt.y, err, ay, s, (plot_y, plot_h));
                        }
                    }
                }
            }
            PlotKind::ScatterLine => {
                if s.line_style != LineStyle::None {
                    let dash = match s.line_style {
                        LineStyle::Solid | LineStyle::None => "",
                        LineStyle::Dashed => r#" stroke-dasharray="2.4,1.2""#,
                        LineStyle::Dotted => r#" stroke-dasharray="0.5,0.9""#,
                        LineStyle::DashDot => r#" stroke-dasharray="2.8,0.9,0.5,0.9""#,
                    };
                    let mm_pts: Vec<Option<(f64, f64)>> = points
                        .iter()
                        .map(|pt| to_mm_for(pt.x, pt.y, s.x_target, s.y_target))
                        .collect();
                    for seg in expand_line_points(&mm_pts, s.line_connect) {
                        if seg.len() >= 2 {
                            let poly: String = seg
                                .iter()
                                .map(|&(px, py)| format!("{px:.3},{py:.3}"))
                                .collect::<Vec<_>>()
                                .join(" ");
                            writeln!(
                                svg,
                                r#"    <polyline points="{poly}" fill="none" stroke="{}" stroke-width="{:.3}" stroke-linejoin="round"{dash}/>"#,
                                s.color_hex, s.line_width_mm
                            )
                            .unwrap();
                        }
                    }
                }

                for pt in points {
                    if let Some(err) = pt.y_err {
                        if let Some((px, _)) = to_mm_for(pt.x, pt.y, s.x_target, s.y_target) {
                            write_y_error_bar(&mut svg, px, pt.y, err, ay, s, (plot_y, plot_h));
                        }
                    }
                }

                if s.marker != MarkerStyle::None {
                    for pt in points {
                        if let Some((px, py)) = to_mm_for(pt.x, pt.y, s.x_target, s.y_target) {
                            write_marker(&mut svg, s.marker, px, py, s.marker_size_mm, s.marker_stroke_mm, &s.color_hex);
                        }
                    }
                }
            }
        }

        if let Some(Some(fit)) = fit_results.get(idx) {
            // 対数軸で描けない点や非有限値を区切りとして残し、両側を結ばない。
            let mm_pts: Vec<_> = fit
                .curve_points
                .iter()
                .map(|&(x, y)| {
                    to_mm_for(x, y, s.x_target, s.y_target)
                        .filter(|(px, py)| px.is_finite() && py.is_finite())
                })
                .collect();
            for segment in expand_line_points(&mm_pts, LineConnect::Straight) {
                if segment.len() < 2 {
                    continue;
                }
                let pts: Vec<_> = segment.iter().map(|(px, py)| format!("{px:.3},{py:.3}")).collect();
                writeln!(
                    svg,
                    r#"    <polyline points="{}" fill="none" stroke="{}" stroke-width="{:.3}"/>"#,
                    pts.join(" "),
                    s.fit.color_hex,
                    s.fit.line_width_mm
                )
                .unwrap();
            }
        }
    }
    svg.push_str("  </g>\n");

    // 2. 4軸個別ライン + 目盛り + ラベル + タイトル
    let fw = spec.frame_line_width_mm;
    if spec.x_axis.visible {
        writeln!(
            svg,
            r##"  <line x1="{plot_x:.3}" y1="{b:.3}" x2="{r:.3}" y2="{b:.3}" stroke="#000000" stroke-width="{fw:.3}"/>"##,
            b = plot_y + plot_h,
            r = plot_x + plot_w
        )
        .unwrap();
        let (_, base_y) = axis_title_base_mm(spec, &spec.x_axis, AxisKind::X);
        draw_horizontal_axis(
            &mut svg,
            &spec.x_axis,
            (plot_x, plot_y + plot_h, plot_w),
            1.0,
            base_y,
            opts.hide_axis_title == Some(AxisKind::X),
        );
    }

    if eff_u.visible {
        writeln!(
            svg,
            r##"  <line x1="{plot_x:.3}" y1="{plot_y:.3}" x2="{r:.3}" y2="{plot_y:.3}" stroke="#000000" stroke-width="{fw:.3}"/>"##,
            r = plot_x + plot_w
        )
        .unwrap();
        let (_, base_y) = axis_title_base_mm(spec, &eff_u, AxisKind::U);
        draw_horizontal_axis(
            &mut svg,
            &eff_u,
            (plot_x, plot_y, plot_w),
            -1.0,
            base_y,
            opts.hide_axis_title == Some(AxisKind::U),
        );
    }

    if spec.y_axis.visible {
        writeln!(
            svg,
            r##"  <line x1="{plot_x:.3}" y1="{plot_y:.3}" x2="{plot_x:.3}" y2="{b:.3}" stroke="#000000" stroke-width="{fw:.3}"/>"##,
            b = plot_y + plot_h
        )
        .unwrap();
        let (base_x, _) = axis_title_base_mm(spec, &spec.y_axis, AxisKind::Y);
        draw_vertical_axis(
            &mut svg,
            &spec.y_axis,
            (plot_x, plot_y, plot_h),
            -1.0,
            base_x,
            opts.hide_axis_title == Some(AxisKind::Y),
        );
    }

    if eff_r.visible {
        writeln!(
            svg,
            r##"  <line x1="{r:.3}" y1="{plot_y:.3}" x2="{r:.3}" y2="{b:.3}" stroke="#000000" stroke-width="{fw:.3}"/>"##,
            r = plot_x + plot_w,
            b = plot_y + plot_h
        )
        .unwrap();
        let (base_x, _) = axis_title_base_mm(spec, &eff_r, AxisKind::R);
        draw_vertical_axis(
            &mut svg,
            &eff_r,
            (plot_x + plot_w, plot_y, plot_h),
            1.0,
            base_x,
            opts.hide_axis_title == Some(AxisKind::R),
        );
    }

    // 3. 凡例（ドラッグで移動した座標に対応）
    if !opts.hide_legend {
        if let Some((lx, ly, box_w, box_h)) = legend_rect_mm(spec) {
            write_legend_svg(&mut svg, spec, lx, ly, box_w, box_h);
        }
    }

    // 4. 自由配置の矢印・自由テキスト注釈
    for (i, arrow) in spec.arrow_annotations.iter().enumerate() {
        if opts.hide_arrow == Some(i) {
            continue;
        }
        draw_arrow_annotation(&mut svg, arrow);
    }

    for (i, txt) in spec.text_annotations.iter().enumerate() {
        if opts.hide_text == Some(i) {
            continue;
        }
        let tspans = rich_text_to_tspans(&txt.text, txt.font_size_mm);
        writeln!(
            svg,
            r#"  <text x="{x:.3}" y="{y:.3}" font-family="{GRAPH_FONT_FAMILY}" font-size="{fs:.3}" fill="{col}">{tspans}</text>"#,
            x = txt.x_mm,
            y = txt.y_mm,
            fs = txt.font_size_mm,
            col = txt.color_hex
        )
        .unwrap();
    }

    svg.push_str("</svg>\n");
    svg
}

fn write_legend_svg(svg: &mut String, spec: &ProjectSpec, lx: f64, ly: f64, box_w: f64, box_h: f64) {
    let visible_series: Vec<_> = spec.series.iter().filter(|s| s.visible).collect();
    let fs = spec.legend_font_size_mm;
    let scale = (fs / 3.2).max(0.4);
    let row_h = 4.8 * scale;
    if spec.show_legend_frame {
        writeln!(
            svg,
            r##"  <rect x="{lx:.3}" y="{ly:.3}" width="{box_w:.3}" height="{box_h:.3}" fill="#ffffff" fill-opacity="0.88" stroke="#000000" stroke-width="{:.3}"/>"##,
            0.25 * scale
        )
        .unwrap();
    }

    for (i, s) in visible_series.iter().enumerate() {
        let cy = ly + 3.6 * scale + i as f64 * row_h;
        if s.plot_kind == PlotKind::Bar {
            let stroke_attr = if s.bar.stroke_width_mm > 0.0 {
                format!(
                    r##"stroke="#000000" stroke-width="{:.3}""##,
                    s.bar.stroke_width_mm.min(0.4 * scale)
                )
            } else {
                r#"stroke="none""#.to_string()
            };
            writeln!(
                svg,
                r#"  <rect x="{:.3}" y="{:.3}" width="{:.3}" height="{:.3}" fill="{}" fill-opacity="{:.2}" {stroke_attr}/>"#,
                lx + 2.2 * scale,
                cy - 1.3 * scale,
                6.5 * scale,
                2.6 * scale,
                s.color_hex,
                s.bar.fill_opacity
            )
            .unwrap();
        } else {
            if s.line_style != LineStyle::None {
                let dash = match s.line_style {
                    LineStyle::Solid | LineStyle::None => "",
                    LineStyle::Dashed => r#" stroke-dasharray="2.0,1.0""#,
                    LineStyle::Dotted => r#" stroke-dasharray="0.5,0.8""#,
                    LineStyle::DashDot => r#" stroke-dasharray="2.2,0.7,0.4,0.7""#,
                };
                writeln!(
                    svg,
                    r#"  <line x1="{:.3}" y1="{cy:.3}" x2="{:.3}" y2="{cy:.3}" stroke="{}" stroke-width="{:.3}"{dash}/>"#,
                    lx + 2.0 * scale,
                    lx + 9.0 * scale,
                    s.color_hex,
                    s.line_width_mm
                )
                .unwrap();
            }
            if s.marker != MarkerStyle::None {
                write_marker(svg, s.marker, lx + 5.5 * scale, cy, s.marker_size_mm * 0.9, s.marker_stroke_mm, &s.color_hex);
            }
        }
        let name_tspans = rich_text_to_tspans(&s.name, fs);
        writeln!(
            svg,
            r##"  <text x="{:.3}" y="{:.3}" font-family="{GRAPH_FONT_FAMILY}" font-size="{fs:.3}" fill="#000000">{name_tspans}</text>"##,
            lx + 11.0 * scale,
            cy + 1.1 * scale,
        )
        .unwrap();
    }
}

/// ドラッグ中の高速オーバーレイ用に、凡例だけを描画した透過SVGとパディング・サイズ(mm)を返す
pub fn render_legend_only_svg(spec: &ProjectSpec) -> Option<(String, f64, f64, f64, f64)> {
    let (_, _, box_w, box_h) = legend_rect_mm(spec)?;
    let pad_l = 2.0;
    let pad_t = 2.0;
    let pad_r = 24.0;
    let pad_b = 2.0;
    let svg_w = box_w + pad_l + pad_r;
    let svg_h = box_h + pad_t + pad_b;

    let mut svg = String::new();
    writeln!(
        svg,
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{svg_w:.3}mm" height="{svg_h:.3}mm" viewBox="0 0 {svg_w:.3} {svg_h:.3}">"#
    )
    .unwrap();
    write_legend_svg(&mut svg, spec, pad_l, pad_t, box_w, box_h);
    svg.push_str("</svg>\n");
    Some((svg, pad_l, pad_t, svg_w, svg_h))
}

#[derive(Default)]
pub(crate) struct ArrowGeometry {
    pub shaft: Option<[(f64, f64); 2]>,
    pub heads: [Option<[(f64, f64); 3]>; 2],
}

/// SVG とドラッグ中のプレビューで同じ寸法の矢尻を使う。
pub(crate) fn arrow_geometry_mm(a: &ArrowAnnotation) -> ArrowGeometry {
    let dx = a.x2_mm - a.x1_mm;
    let dy = a.y2_mm - a.y1_mm;
    let len = dx.hypot(dy);
    if len < 1e-4 {
        return ArrowGeometry::default();
    }
    let (ux, uy) = (dx / len, dy / len);
    let head = a.head_len_mm;
    let triangle = |x: f64, y: f64, direction: f64| {
        let hx = direction * ux * head;
        let hy = direction * uy * head;
        let (bx, by) = (x - hx, y - hy);
        let (px, py) = (-hy * 0.38, hx * 0.38);
        [(x, y), (bx + px, by + py), (bx - px, by - py)]
    };

    // 矢尻の寸法は固定し、矢尻だけで全長を覆うときは線を引かない。
    let start = if a.head_at_start { head } else { 0.0 };
    let end = if a.head_at_end { head } else { 0.0 };
    ArrowGeometry {
        shaft: (len > start + end).then(|| {
            [
                (a.x1_mm + ux * start * 0.7, a.y1_mm + uy * start * 0.7),
                (a.x2_mm - ux * end * 0.7, a.y2_mm - uy * end * 0.7),
            ]
        }),
        heads: [
            a.head_at_end.then(|| triangle(a.x2_mm, a.y2_mm, 1.0)),
            a.head_at_start.then(|| triangle(a.x1_mm, a.y1_mm, -1.0)),
        ],
    }
}

fn draw_arrow_annotation(svg: &mut String, a: &ArrowAnnotation) {
    let arrow = arrow_geometry_mm(a);
    if let Some([(sx, sy), (ex, ey)]) = arrow.shaft {
        writeln!(
            svg,
            r#"  <line x1="{sx:.3}" y1="{sy:.3}" x2="{ex:.3}" y2="{ey:.3}" stroke="{col}" stroke-width="{w:.3}" stroke-linecap="round"/>"#,
            col = a.color_hex,
            w = a.width_mm
        )
        .unwrap();
    }
    for [(x, y), (x1, y1), (x2, y2)] in arrow.heads.into_iter().flatten() {
        writeln!(
            svg,
            r#"  <polygon points="{x:.3},{y:.3} {x1:.3},{y1:.3} {x2:.3},{y2:.3}" fill="{col}"/>"#,
            col = a.color_hex
        )
        .unwrap();
    }
}

fn axis_title_base_mm(spec: &ProjectSpec, axis: &AxisSpec, kind: AxisKind) -> (f64, f64) {
    let (m_left, m_right, m_top, m_bottom) = effective_margins_mm(spec);
    let plot_x = m_left;
    let plot_y = m_top;
    let plot_w = (spec.width_mm - m_left - m_right).max(1.0);
    let plot_h = (spec.height_mm - m_top - m_bottom).max(1.0);
    let fs = axis.title_font_size_mm;

    match kind {
        AxisKind::X => (plot_x + plot_w * 0.5, spec.height_mm - (fs * 0.76).max(3.2)),
        AxisKind::Y => ((fs + 1.0).max(5.2), plot_y + plot_h * 0.5),
        AxisKind::U => {
            let out_pad = axis_outward_pad_mm(axis);
            let label_shift = (-axis.label_offset_y_mm).max(0.0);
            let ty = if axis.show_labels {
                (plot_y - out_pad - 1.2 - axis.label_font_size_mm - label_shift - 3.0).max(fs + 1.2)
            } else {
                (plot_y - out_pad - 2.4).max(fs + 1.2)
            };
            (plot_x + plot_w * 0.5, ty)
        }
        AxisKind::R => {
            let out_pad = axis_outward_pad_mm(axis);
            let max_w = max_tick_label_width_mm(axis);
            let label_shift = axis.label_offset_x_mm.max(0.0);
            let plot_r = plot_x + plot_w;
            let tx = if axis.show_labels && max_w > 0.0 {
                (plot_r + out_pad + 1.4 + max_w + label_shift + 3.0).min(spec.width_mm - fs - 1.0)
            } else {
                (plot_r + out_pad + 2.4).min(spec.width_mm - fs - 1.0)
            };
            (tx, plot_y + plot_h * 0.5)
        }
    }
}

/// 指定軸のタイトル描画位置とバウンディングボックス (x, y, w, h) を mm 単位で返す
pub fn axis_title_rect_mm(spec: &ProjectSpec, kind: AxisKind) -> Option<(f64, f64, f64, f64)> {
    let eff_u = effective_u_axis(spec);
    let eff_r = effective_r_axis(spec);
    let axis = match kind {
        AxisKind::X => &spec.x_axis,
        AxisKind::Y => &spec.y_axis,
        AxisKind::U => &eff_u,
        AxisKind::R => &eff_r,
    };
    if !axis.visible || axis.title.trim().is_empty() {
        return None;
    }

    let (base_x, base_y) = axis_title_base_mm(spec, axis, kind);
    let tx = base_x + axis.title_offset_x_mm;
    let ty = base_y + axis.title_offset_y_mm;
    let fs = axis.title_font_size_mm;
    let est_w = estimate_rich_text_width_mm(&axis.title, fs);

    match kind {
        AxisKind::X | AxisKind::U => {
            Some((tx - est_w * 0.5 - 1.5, ty - fs - 0.8, est_w + 3.0, fs * 1.35 + 1.6))
        }
        AxisKind::Y => Some((tx - fs - 0.8, ty - est_w * 0.5 - 1.5, fs * 1.35 + 1.6, est_w + 3.0)),
        AxisKind::R => Some((tx - fs * 0.35 - 0.8, ty - est_w * 0.5 - 1.5, fs * 1.35 + 1.6, est_w + 3.0)),
    }
}

/// ドラッグ中の高速オーバーレイ用に、軸タイトルのみを描画した透過SVGと原点・サイズ(mm)を返す
pub fn render_axis_title_only_svg(spec: &ProjectSpec, kind: AxisKind) -> Option<(String, f64, f64, f64, f64)> {
    let (bx, by, bw, bh) = axis_title_rect_mm(spec, kind)?;
    let eff_u = effective_u_axis(spec);
    let eff_r = effective_r_axis(spec);
    let axis = match kind {
        AxisKind::X => &spec.x_axis,
        AxisKind::Y => &spec.y_axis,
        AxisKind::U => &eff_u,
        AxisKind::R => &eff_r,
    };

    let (base_x, base_y) = axis_title_base_mm(spec, axis, kind);
    let pad = 10.0;
    let origin_x = bx - pad;
    let origin_y = by - pad;
    let svg_w = bw + pad * 2.0;
    let svg_h = bh + pad * 2.0;
    let fs = axis.title_font_size_mm;
    let tspans = rich_text_to_tspans(&axis.title, fs);
    let tx = base_x + axis.title_offset_x_mm - origin_x;
    let ty = base_y + axis.title_offset_y_mm - origin_y;

    let mut svg = String::new();
    writeln!(
        svg,
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{svg_w:.3}mm" height="{svg_h:.3}mm" viewBox="0 0 {svg_w:.3} {svg_h:.3}">"#
    )
    .unwrap();

    match kind {
        AxisKind::X | AxisKind::U => {
            writeln!(
                svg,
                r##"  <text x="{tx:.3}" y="{ty:.3}" font-family="{GRAPH_FONT_FAMILY}" font-size="{fs:.3}" text-anchor="middle" fill="#000000">{tspans}</text>"##
            )
            .unwrap();
        }
        AxisKind::Y => {
            writeln!(
                svg,
                r##"  <text x="{tx:.3}" y="{ty:.3}" font-family="{GRAPH_FONT_FAMILY}" font-size="{fs:.3}" text-anchor="middle" transform="rotate(-90 {tx:.3} {ty:.3})" fill="#000000">{tspans}</text>"##
            )
            .unwrap();
        }
        AxisKind::R => {
            writeln!(
                svg,
                r##"  <text x="{tx:.3}" y="{ty:.3}" font-family="{GRAPH_FONT_FAMILY}" font-size="{fs:.3}" text-anchor="middle" transform="rotate(90 {tx:.3} {ty:.3})" fill="#000000">{tspans}</text>"##
            )
            .unwrap();
        }
    }

    svg.push_str("</svg>\n");
    Some((svg, origin_x, origin_y, svg_w, svg_h))
}

fn draw_horizontal_axis(
    svg: &mut String,
    axis: &AxisSpec,
    (plot_x, axis_y, plot_w): (f64, f64, f64),
    outward_sign: f64,
    title_y: f64,
    hide_title: bool,
) {
    let out_pad = match axis.tick_dir {
        TickDirection::Outward => axis.major_len_mm,
        TickDirection::Both => axis.major_len_mm * 0.5,
        _ => 0.0,
    };

    for tick in generate_ticks(axis) {
        let Some(nx) = map_axis_norm(tick.value, axis.min, axis.max, axis.scale) else {
            continue;
        };
        if !(-1e-6..=1.0 + 1e-6).contains(&nx) {
            continue;
        }
        let tx = plot_x + nx * plot_w;
        let len = if tick.is_major { axis.major_len_mm } else { axis.minor_len_mm };
        let sw = if tick.is_major { axis.tick_width_mm } else { axis.tick_width_mm * 0.75 };

        if let Some((y1, y2)) = tick_endpoints(axis_y, outward_sign, len, axis.tick_dir) {
            writeln!(svg, r##"  <line x1="{tx:.3}" y1="{y1:.3}" x2="{tx:.3}" y2="{y2:.3}" stroke="#000000" stroke-width="{sw:.3}"/>"##).unwrap();
        }

        if let Some(label) = tick.label {
            let lx = tx + axis.label_offset_x_mm;
            let ly = if outward_sign > 0.0 {
                axis_y + out_pad + axis.label_font_size_mm + 0.8 + axis.label_offset_y_mm
            } else {
                axis_y - out_pad - 1.2 + axis.label_offset_y_mm
            };
            let tspans = rich_text_to_tspans(&label, axis.label_font_size_mm);
            writeln!(
                svg,
                r##"  <text x="{lx:.3}" y="{ly:.3}" font-family="{GRAPH_FONT_FAMILY}" font-size="{:.3}" text-anchor="middle" fill="#000000">{tspans}</text>"##,
                axis.label_font_size_mm
            )
            .unwrap();
        }
    }

    if !hide_title && !axis.title.trim().is_empty() {
        let fs = axis.title_font_size_mm;
        let tspans = rich_text_to_tspans(&axis.title, fs);
        let tx = plot_x + plot_w * 0.5 + axis.title_offset_x_mm;
        let ty = title_y + axis.title_offset_y_mm;
        writeln!(
            svg,
            r##"  <text x="{tx:.3}" y="{ty:.3}" font-family="{GRAPH_FONT_FAMILY}" font-size="{fs:.3}" text-anchor="middle" fill="#000000">{tspans}</text>"##
        )
        .unwrap();
    }
}

fn draw_vertical_axis(
    svg: &mut String,
    axis: &AxisSpec,
    (axis_x, plot_y, plot_h): (f64, f64, f64),
    outward_sign: f64,
    title_x: f64,
    hide_title: bool,
) {
    let out_pad = match axis.tick_dir {
        TickDirection::Outward => axis.major_len_mm,
        TickDirection::Both => axis.major_len_mm * 0.5,
        _ => 0.0,
    };

    for tick in generate_ticks(axis) {
        let Some(ny) = map_axis_norm(tick.value, axis.min, axis.max, axis.scale) else {
            continue;
        };
        if !(-1e-6..=1.0 + 1e-6).contains(&ny) {
            continue;
        }
        let ty = plot_y + (1.0 - ny) * plot_h;
        let len = if tick.is_major { axis.major_len_mm } else { axis.minor_len_mm };
        let sw = if tick.is_major { axis.tick_width_mm } else { axis.tick_width_mm * 0.75 };

        if let Some((x1, x2)) = tick_endpoints(axis_x, outward_sign, len, axis.tick_dir) {
            writeln!(svg, r##"  <line x1="{x1:.3}" y1="{ty:.3}" x2="{x2:.3}" y2="{ty:.3}" stroke="#000000" stroke-width="{sw:.3}"/>"##).unwrap();
        }

        if let Some(label) = tick.label {
            let (lx, anchor) = if outward_sign < 0.0 {
                (axis_x - out_pad - 1.4 + axis.label_offset_x_mm, "end")
            } else {
                (axis_x + out_pad + 1.4 + axis.label_offset_x_mm, "start")
            };
            let ly = ty + axis.label_font_size_mm * 0.35 + axis.label_offset_y_mm;
            let tspans = rich_text_to_tspans(&label, axis.label_font_size_mm);
            writeln!(
                svg,
                r##"  <text x="{lx:.3}" y="{ly:.3}" font-family="{GRAPH_FONT_FAMILY}" font-size="{:.3}" text-anchor="{anchor}" fill="#000000">{tspans}</text>"##,
                axis.label_font_size_mm
            )
            .unwrap();
        }
    }

    if !hide_title && !axis.title.trim().is_empty() {
        let fs = axis.title_font_size_mm;
        let tspans = rich_text_to_tspans(&axis.title, fs);
        let tx = title_x + axis.title_offset_x_mm;
        let ty = plot_y + plot_h * 0.5 + axis.title_offset_y_mm;
        let rot = if outward_sign < 0.0 { -90 } else { 90 };
        writeln!(
            svg,
            r##"  <text x="{tx:.3}" y="{ty:.3}" font-family="{GRAPH_FONT_FAMILY}" font-size="{fs:.3}" text-anchor="middle" transform="rotate({rot} {tx:.3} {ty:.3})" fill="#000000">{tspans}</text>"##
        )
        .unwrap();
    }
}

fn expand_line_points(mm_pts: &[Option<(f64, f64)>], connect: LineConnect) -> Vec<Vec<(f64, f64)>> {
    let mut segments = Vec::new();
    let mut cur: Vec<(f64, f64)> = Vec::new();

    for opt in mm_pts {
        let Some(&(x, y)) = opt.as_ref() else {
            if !cur.is_empty() {
                segments.push(std::mem::take(&mut cur));
            }
            continue;
        };
        if let Some(&(px, py)) = cur.last() {
            match connect {
                LineConnect::Straight => {}
                LineConnect::StepPost => cur.push((x, py)),
                LineConnect::StepMid => {
                    let mx = (px + x) * 0.5;
                    cur.push((mx, py));
                    cur.push((mx, y));
                }
            }
        }
        cur.push((x, y));
    }
    if !cur.is_empty() {
        segments.push(cur);
    }
    segments
}

fn write_y_error_bar(
    svg: &mut String,
    x_mm: f64,
    y_val: f64,
    err: f64,
    axis: &AxisSpec,
    series: &SeriesSpec,
    (plot_y, plot_h): (f64, f64),
) {
    let eb = &series.error_bar;
    let half_cap = eb.cap_width_mm * 0.5;
    let col = if series.plot_kind == PlotKind::Bar { "#000000" } else { series.color_hex.as_str() };

    let to_y_mm = |v: f64| -> Option<f64> {
        map_axis_norm(v, axis.min, axis.max, axis.scale).map(|ny| plot_y + (1.0 - ny) * plot_h)
    };

    let Some(y_center_mm) = to_y_mm(y_val) else {
        return;
    };

    let mut y_top_mm = y_center_mm;
    let mut draw_top_cap = false;
    if matches!(eb.direction, ErrorDirection::Both | ErrorDirection::PlusOnly) {
        if let Some(yt) = to_y_mm(y_val + err) {
            y_top_mm = yt;
            draw_top_cap = eb.cap_width_mm > 0.0;
        }
    }

    let mut y_bot_mm = y_center_mm;
    let mut draw_bot_cap = false;
    if matches!(eb.direction, ErrorDirection::Both | ErrorDirection::MinusOnly) {
        let lower_val = y_val - err;
        if axis.scale == AxisScale::Log10 && lower_val <= 0.0 {
            y_bot_mm = if axis.min <= axis.max { plot_y + plot_h } else { plot_y };
            draw_bot_cap = false;
        } else if let Some(yb) = to_y_mm(lower_val) {
            y_bot_mm = yb;
            draw_bot_cap = eb.cap_width_mm > 0.0;
        }
    }

    writeln!(
        svg,
        r#"    <line x1="{x_mm:.3}" y1="{y_top_mm:.3}" x2="{x_mm:.3}" y2="{y_bot_mm:.3}" stroke="{col}" stroke-width="{:.3}"/>"#,
        eb.stroke_width_mm
    )
    .unwrap();

    if draw_top_cap {
        writeln!(
            svg,
            r#"    <line x1="{:.3}" y1="{y_top_mm:.3}" x2="{:.3}" y2="{y_top_mm:.3}" stroke="{col}" stroke-width="{:.3}"/>"#,
            x_mm - half_cap,
            x_mm + half_cap,
            eb.stroke_width_mm
        )
        .unwrap();
    }
    if draw_bot_cap {
        writeln!(
            svg,
            r#"    <line x1="{:.3}" y1="{y_bot_mm:.3}" x2="{:.3}" y2="{y_bot_mm:.3}" stroke="{col}" stroke-width="{:.3}"/>"#,
            x_mm - half_cap,
            x_mm + half_cap,
            eb.stroke_width_mm
        )
        .unwrap();
    }
}

fn write_marker(svg: &mut String, style: MarkerStyle, x: f64, y: f64, r: f64, sw: f64, color: &str) {
    match style {
        MarkerStyle::Circle => writeln!(
            svg,
            r##"    <circle cx="{x:.3}" cy="{y:.3}" r="{r:.3}" fill="#ffffff" stroke="{color}" stroke-width="{sw:.3}"/>"##
        ),
        MarkerStyle::FilledCircle => writeln!(
            svg,
            r#"    <circle cx="{x:.3}" cy="{y:.3}" r="{r:.3}" fill="{color}" stroke="{color}" stroke-width="{sw:.3}"/>"#
        ),
        MarkerStyle::Square | MarkerStyle::FilledSquare => {
            let s = r * 1.8;
            let fill = if style == MarkerStyle::FilledSquare { color } else { "#ffffff" };
            writeln!(
                svg,
                r#"    <rect x="{:.3}" y="{:.3}" width="{s:.3}" height="{s:.3}" fill="{fill}" stroke="{color}" stroke-width="{sw:.3}"/>"#,
                x - s * 0.5,
                y - s * 0.5
            )
        }
        MarkerStyle::Triangle | MarkerStyle::FilledTriangle => {
            let h = r * 1.3;
            let fill = if style == MarkerStyle::FilledTriangle { color } else { "#ffffff" };
            writeln!(
                svg,
                r#"    <polygon points="{x:.3},{:.3} {:.3},{:.3} {:.3},{:.3}" fill="{fill}" stroke="{color}" stroke-width="{sw:.3}"/>"#,
                y - h,
                x - h * 0.95,
                y + h * 0.75,
                x + h * 0.95,
                y + h * 0.75
            )
        }
        MarkerStyle::Diamond | MarkerStyle::FilledDiamond => {
            let d = r * 1.3;
            let fill = if style == MarkerStyle::FilledDiamond { color } else { "#ffffff" };
            writeln!(
                svg,
                r#"    <polygon points="{x:.3},{:.3} {:.3},{y:.3} {x:.3},{:.3} {:.3},{y:.3}" fill="{fill}" stroke="{color}" stroke-width="{sw:.3}"/>"#,
                y - d,
                x + d,
                y + d,
                x - d
            )
        }
        MarkerStyle::Plus => writeln!(
            svg,
            r#"    <path d="M {:.3} {y:.3} H {:.3} M {x:.3} {:.3} V {:.3}" fill="none" stroke="{color}" stroke-width="{sw:.3}"/>"#,
            x - r,
            x + r,
            y - r,
            y + r
        ),
        MarkerStyle::Cross => {
            let d = r * 0.85;
            writeln!(
                svg,
                r#"    <path d="M {x1:.3} {y1:.3} L {x2:.3} {y2:.3} M {x1:.3} {y2:.3} L {x2:.3} {y1:.3}" fill="none" stroke="{color}" stroke-width="{sw:.3}"/>"#,
                x1 = x - d,
                x2 = x + d,
                y1 = y - d,
                y2 = y + d
            )
        }
        MarkerStyle::None => Ok(()),
    }
    .unwrap();
}

fn escape_xml(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn build_usvg_options(dpi: f32, fontdb: Arc<fontdb::Database>) -> Options<'static> {
    let default_fallback = FontResolver::default_fallback_selector();
    let select_fallback: FallbackSelectionFn<'static> = Box::new(move |c, exclude_fonts, db| {
        // usvg は <text> チャンク全体を各 <tspan> のフォントでシェイプするため、
        // Arial の <tspan> を処理する際に日本語などの別 <tspan> 文字で日本語フォントへ
        // フォールバックすると、全文字一致 (all_matched) により英字まで日本語フォントで
        // 上書きされてしまう。Arial がベースかつ非 Arial 文字のときはフォールバックを抑止し、
        // 日本語 <tspan> 側のシェイプ結果に任せる。
        if let Some(&base_id) = exclude_fonts.first() {
            if let Some(base_face) = db.face(base_id) {
                let is_arial_base = base_face
                    .families
                    .iter()
                    .any(|(name, _)| name.eq_ignore_ascii_case("Arial"));
                if is_arial_base && !is_arial_char(c) {
                    return None;
                }
            }
        }
        default_fallback(c, exclude_fonts, db)
    });

    Options {
        dpi,
        font_family: "Arial".to_string(),
        font_resolver: FontResolver {
            select_font: FontResolver::default_font_selector(),
            select_fallback,
        },
        fontdb,
        ..Default::default()
    }
}

/// Italic フェイスを持たない日本語フォント向けの合成斜体（オブリーク）傾き係数（約 13°）
const FAUX_ITALIC_SKEW_X: f32 = -0.23;

fn collect_span_faux_italic_baselines(text: &UsvgText, db: &fontdb::Database) -> Vec<Option<f32>> {
    // chunks の各 TextSpan を順に並べる
    let mut chunk_spans: Vec<(&str, &resvg::usvg::TextSpan)> = Vec::new();
    for chunk in text.chunks() {
        let full = chunk.text();
        for ts in chunk.spans() {
            if let Some(slice) = full.get(ts.start()..ts.end()) {
                chunk_spans.push((slice, ts));
            }
        }
    }

    let mut result = Vec::new();
    let mut cursor = 0usize;

    for layout_span in text.layouted() {
        let span_text: String = layout_span
            .positioned_glyphs
            .iter()
            .map(|g| g.text.as_str())
            .collect();

        let matched_ts = if let Some(rel) = chunk_spans[cursor..]
            .iter()
            .position(|(slice, _)| *slice == span_text)
        {
            let idx = cursor + rel;
            cursor = idx + 1;
            Some(chunk_spans[idx].1)
        } else {
            None
        };

        // usvg::flatten は非空白グリフを持つ span ごとに 1 つの Node::Path を生成する
        let has_visible_glyph = layout_span
            .positioned_glyphs
            .iter()
            .any(|g| g.text.chars().any(|c| !c.is_whitespace()));
        if !has_visible_glyph {
            continue;
        }

        let needs_faux_italic = matched_ts.is_some_and(|ts| {
            matches!(ts.font().style(), FontStyle::Italic | FontStyle::Oblique)
                && layout_span.positioned_glyphs.iter().any(|g| {
                    db.face(g.font)
                        .is_some_and(|face| face.style == fontdb::Style::Normal)
                })
        });

        let baseline_y = if needs_faux_italic {
            layout_span.positioned_glyphs.first().map(|g| g.transform().ty)
        } else {
            None
        };
        result.push(baseline_y);
    }

    result
}

fn text_needs_faux_italic(text: &UsvgText, db: &fontdb::Database) -> bool {
    collect_span_faux_italic_baselines(text, db)
        .into_iter()
        .any(|b| b.is_some())
}

fn group_needs_faux_italic(group: &Group, db: &fontdb::Database) -> bool {
    group.children().iter().any(|n| node_needs_faux_italic(n, db))
}

fn node_needs_faux_italic(node: &Node, db: &fontdb::Database) -> bool {
    match node {
        Node::Group(g) => group_needs_faux_italic(g, db),
        Node::Text(t) => text_needs_faux_italic(t, db),
        _ => false,
    }
}

fn fill_usvg_path(path: &UsvgPath, transform: Transform, pixmap: &mut PixmapMut) {
    if !path.is_visible() {
        return;
    }
    let Some(fill) = path.fill() else {
        return;
    };
    let UsvgPaint::Color(c) = fill.paint() else {
        return;
    };
    let mut paint = Paint::default();
    let alpha = (fill.opacity().get() * 255.0).round().clamp(0.0, 255.0) as u8;
    paint.set_color_rgba8(c.red, c.green, c.blue, alpha);
    paint.anti_alias = true;
    let rule = match fill.rule() {
        resvg::usvg::FillRule::NonZero => FillRule::Winding,
        resvg::usvg::FillRule::EvenOdd => FillRule::EvenOdd,
    };
    pixmap.fill_path(path.data(), &paint, rule, transform, None);
}

fn render_faux_italic_spans_in_text(
    text: &UsvgText,
    parent_ts: Transform,
    pixmap: &mut PixmapMut,
    db: &fontdb::Database,
) {
    let text_ts = parent_ts.pre_concat(text.flattened().transform());
    let baselines = collect_span_faux_italic_baselines(text, db);
    let children = text.flattened().children();

    if baselines.len() != children.len() {
        return;
    }

    for (child, skew_y) in children.iter().zip(baselines) {
        let Some(y0) = skew_y else {
            continue;
        };
        if let Node::Path(p) = child {
            let ts = text_ts
                .pre_concat(Transform::from_translate(0.0, y0))
                .pre_concat(Transform::from_skew(FAUX_ITALIC_SKEW_X, 0.0))
                .pre_concat(Transform::from_translate(0.0, -y0));
            fill_usvg_path(p, ts, pixmap);
        }
    }
}

fn render_faux_italic_overlays(
    group: &Group,
    parent_ts: Transform,
    pixmap: &mut PixmapMut,
    db: &fontdb::Database,
) {
    let cur_ts = parent_ts.pre_concat(group.transform());
    for child in group.children() {
        match child {
            Node::Group(g) if group_needs_faux_italic(g, db) => {
                render_faux_italic_overlays(g, cur_ts, pixmap, db);
            }
            Node::Text(t) if text_needs_faux_italic(t, db) => {
                render_faux_italic_spans_in_text(t, cur_ts, pixmap, db);
            }
            _ => {}
        }
    }
}

/// 合成斜体で上描きする日本語イタリック <tspan> のみをベース描画側で透明化する。
/// fill-opacity="0" はレイアウト（文字幅・センタリング・カーニング）を一切変えない。
fn hide_jp_italic_tspans(svg_str: &str) -> String {
    let mut out = String::with_capacity(svg_str.len() + 128);
    let mut rest = svg_str;
    while let Some(pos) = rest.find("<tspan") {
        out.push_str(&rest[..pos]);
        let after = &rest[pos..];
        if let Some(gt) = after.find('>') {
            let tag = &after[..gt];
            out.push_str(tag);
            if tag.contains(JP_FONT_FAMILY) && tag.contains(r#"font-style="italic""#) {
                out.push_str(r#" fill-opacity="0""#);
            }
            out.push('>');
            rest = &after[gt + 1..];
        } else {
            out.push_str(after);
            rest = "";
            break;
        }
    }
    out.push_str(rest);
    out
}

fn render_tree_with_faux_italic(
    svg_str: &str,
    dpi: f32,
    fontdb: Arc<fontdb::Database>,
    tree: &Tree,
    pixmap: &mut PixmapMut,
) -> Result<(), Box<dyn Error>> {
    let db = tree.fontdb();
    if !group_needs_faux_italic(tree.root(), db) {
        resvg::render(tree, Transform::identity(), pixmap);
        return Ok(());
    }

    let hidden_svg = hide_jp_italic_tspans(svg_str);
    let opt = build_usvg_options(dpi, fontdb);
    let base_tree = Tree::from_str(&hidden_svg, &opt)?;
    resvg::render(&base_tree, Transform::identity(), pixmap);
    render_faux_italic_overlays(tree.root(), Transform::identity(), pixmap, db);
    Ok(())
}

pub fn rasterize_svg_rgba8_premultiplied(
    svg_str: &str,
    dpi: f32,
    fontdb: Arc<fontdb::Database>,
) -> Result<(u32, u32, Vec<u8>), Box<dyn Error>> {
    let opt = build_usvg_options(dpi, Arc::clone(&fontdb));

    let tree = Tree::from_str(svg_str, &opt)?;
    let size = tree.size().to_int_size();
    let (width, height) = (size.width(), size.height());

    let mut pixmap = Pixmap::new(width, height).ok_or("Pixmapの作成に失敗しました")?;
    render_tree_with_faux_italic(svg_str, dpi, fontdb, &tree, &mut pixmap.as_mut())?;
    Ok((width, height, pixmap.take()))
}

pub fn rasterize_svg_rgb8(
    svg_str: &str,
    dpi: f32,
    fontdb: Arc<fontdb::Database>,
) -> Result<(u32, u32, Vec<u8>), Box<dyn Error>> {
    let opt = build_usvg_options(dpi, Arc::clone(&fontdb));

    let tree = Tree::from_str(svg_str, &opt)?;
    let size = tree.size().to_int_size();
    let (width, height) = (size.width(), size.height());

    let mut pixmap = Pixmap::new(width, height).ok_or("Pixmapの作成に失敗しました")?;
    pixmap.fill(Color::WHITE);
    render_tree_with_faux_italic(svg_str, dpi, fontdb, &tree, &mut pixmap.as_mut())?;

    let mut rgb = Vec::with_capacity((width * height * 3) as usize);
    for rgba in pixmap.data().as_chunks::<4>().0 {
        rgb.extend_from_slice(&rgba[..3]);
    }
    Ok((width, height, rgb))
}

pub fn save_png_with_dpi(
    path: impl AsRef<Path>,
    width: u32,
    height: u32,
    rgb: &[u8],
    dpi: f64,
) -> Result<(), Box<dyn Error>> {
    let file = File::create(path)?;
    let mut encoder = png::Encoder::new(BufWriter::new(file), width, height);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);

    let ppm = (dpi / 0.0254).round() as u32;
    encoder.set_pixel_dims(Some(png::PixelDimensions {
        xppu: ppm,
        yppu: ppm,
        unit: png::Unit::Meter,
    }));

    let mut writer = encoder.write_header()?;
    writer.write_image_data(rgb)?;
    Ok(())
}

pub fn save_tiff_lzw_with_dpi(
    path: impl AsRef<Path>,
    width: u32,
    height: u32,
    rgb: &[u8],
    dpi: u32,
) -> Result<(), Box<dyn Error>> {
    let file = File::create(path)?;
    let mut tiff = TiffEncoder::new(BufWriter::new(file))?;
    let mut image = tiff.new_image_with_compression::<RGB8, _>(width, height, Lzw)?;

    image.resolution_unit(ResolutionUnit::Inch);
    image.x_resolution(Rational { n: dpi, d: 1 });
    image.y_resolution(Rational { n: dpi, d: 1 });
    image.write_data(rgb)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_arrows_keep_their_configured_head_size() {
        let mut arrow = ArrowAnnotation {
            x1_mm: 0.0,
            y1_mm: 5.0,
            x2_mm: 3.0,
            y2_mm: 5.0,
            head_len_mm: 2.0,
            ..Default::default()
        };
        let svg = |a: &ArrowAnnotation| {
            let mut out = String::new();
            draw_arrow_annotation(&mut out, a);
            out
        };
        let end = "3.000,5.000 1.000,5.760 1.000,4.240";
        let single = svg(&arrow);
        assert!(single.contains(end) && single.contains("<line "));

        arrow.head_at_start = true;
        let double = svg(&arrow);
        assert!(double.contains(end));
        assert!(double.contains("0.000,5.000 2.000,4.240 2.000,5.760"));
        assert!(!double.contains("<line "));

        arrow.head_at_start = false;
        arrow.x1_mm = 2.5;
        let short = svg(&arrow);
        assert!(short.contains(end) && !short.contains("<line "));
        arrow.head_at_end = false;
        assert!(svg(&arrow).contains("<line "));
        arrow.x1_mm = arrow.x2_mm;
        arrow.head_at_end = true;
        assert!(svg(&arrow).is_empty());
    }

    #[test]
    fn log_fit_does_not_bridge_nonpositive_values() {
        let mut spec = ProjectSpec::default();
        spec.x_axis.min = -2.2;
        spec.x_axis.max = 2.2;
        spec.y_axis.min = 0.01;
        spec.y_axis.max = 10.0;
        spec.y_axis.scale = AxisScale::Log10;
        let mut series = SeriesSpec::new_for_file(Path::new("parabola.csv"), 0);
        series.line_style = LineStyle::None;
        series.fit.model = crate::analysis::FitModelKind::Polynomial { degree: 2 };
        let points: Vec<_> = [-2.0, -1.5, 0.0, 1.5, 2.0].into_iter()
            .map(|x| DataPoint { x, y: x * x - 1.0201, y_err: None })
            .collect();
        let fits = [crate::analysis::compute_fit(&points, &series.fit).unwrap()];
        let data = [points];
        spec.series.push(series);
        let svg = render_svg(&spec, &data, &fits);
        assert_eq!(svg.matches("<polyline ").count(), 2);

        spec.y_axis.scale = AxisScale::Linear;
        let svg = render_svg(&spec, &data, &fits);
        assert_eq!(svg.matches("<polyline ").count(), 1);
    }

    #[test]
    fn auto_tick_labels_preserve_fractional_steps_and_small_values() {
        let labels = |axis: &AxisSpec| {
            generate_ticks(axis).into_iter().filter_map(|tick| tick.label).collect::<Vec<_>>()
        };
        let mut axis = AxisSpec::default_x();
        axis.max = 1.0;
        axis.auto_ticks = false;
        axis.major_step = 0.25;
        assert_eq!(labels(&axis), ["0", "0.25", "0.50", "0.75", "1.00"]);
        assert_eq!(format_linear_tick(-2.5, 2.5), "-2.5");
        assert_eq!(format_linear_tick(0.3, 0.1 + 0.2), "0.3");

        axis.auto_ticks = true;
        axis.max = 1e-9;
        let small = labels(&axis);
        assert_eq!(small.len(), 6);
        assert_eq!(small[0], "0");
        assert_eq!(small[1], r"2\times 10^{-10}");
        assert!(small[1..].iter().all(|s| s.contains(r"\times")));
        assert!(small.windows(2).all(|pair| pair[0] != pair[1]));
    }

    #[test]
    fn test_format_fixed_with_digits() {
        assert_eq!(format_fixed_with_digits(5.0, 0, 0), "5");
        assert_eq!(format_fixed_with_digits(5.0, 2, 0), "05");
        assert_eq!(format_fixed_with_digits(-5.0, 2, 0), "-05");
        assert_eq!(format_fixed_with_digits(5.234, 0, 1), "5.2");
        assert_eq!(format_fixed_with_digits(5.234, 2, 2), "05.23");
        assert_eq!(format_fixed_with_digits(-0.0001, 0, 2), "0.00");
        assert_eq!(format_fixed_with_digits(123.4, 2, 1), "123.4");
    }

    #[test]
    fn test_format_tick_value_scientific() {
        let mut ax = AxisSpec::default_x();
        ax.label_format = TickLabelFormat::Scientific;
        ax.label_sci_decimals = 1;
        assert_eq!(format_tick_value(1500.0, 500.0, &ax), r"1.5\times 10^{3}");
        assert_eq!(format_tick_value(999.9, 500.0, &ax), r"1.0\times 10^{3}");
        ax.label_sci_decimals = 0;
        assert_eq!(format_tick_value(2000.0, 500.0, &ax), r"2\times 10^{3}");
    }

    #[test]
    fn test_aspect_ratio_plot_and_canvas() {
        let mut spec = ProjectSpec {
            aspect_ratio_basis: crate::model::AspectRatioBasis::PlotArea,
            ..Default::default()
        };
        spec.apply_aspect_ratio(1.0);
        let (pw, ph) = spec.plot_size_mm();
        assert!((pw - ph).abs() < 1e-6);

        spec.apply_aspect_ratio(16.0 / 9.0);
        assert!((spec.current_aspect_ratio() - 16.0 / 9.0).abs() < 1e-6);

        spec.aspect_ratio_basis = crate::model::AspectRatioBasis::Canvas;
        spec.apply_aspect_ratio(4.0 / 3.0);
        assert!((spec.width_mm / spec.height_mm - 4.0 / 3.0).abs() < 1e-6);
    }

    #[test]
    fn test_reversed_linear_axis_and_cjk_width() {
        let mut ax = AxisSpec::default_x();
        ax.min = 4000.0;
        ax.max = 400.0;
        assert_eq!(map_axis_norm(4000.0, ax.min, ax.max, ax.scale), Some(0.0));
        assert_eq!(map_axis_norm(400.0, ax.min, ax.max, ax.scale), Some(1.0));
        assert_eq!(map_axis_norm(2200.0, ax.min, ax.max, ax.scale), Some(0.5));
        let ticks = generate_ticks(&ax);
        assert!(!ticks.is_empty());

        let w_ascii = estimate_rich_text_width_mm("Sample", 3.2);
        let w_jp = estimate_rich_text_width_mm("サンプル表示", 3.2);
        assert!(w_jp > w_ascii);
    }

    #[test]
    fn rich_text_spans_split_superscript_subscript_and_italic() {
        let spans = rich_text_spans("cm^2");
        assert_eq!(spans.len(), 2);
        assert_eq!(spans[0].text, "cm");
        assert!(!spans[0].superscript && !spans[0].subscript);
        assert_eq!(spans[1].text, "2");
        assert!(spans[1].superscript && !spans[1].subscript);

        let spans = rich_text_spans("T_{max}");
        assert_eq!(spans.len(), 2);
        assert_eq!(spans[1].text, "max");
        assert!(spans[1].subscript && !spans[1].superscript);

        // 斜体 + ギリシャ文字: \it{\lambda} → 1span の "λ"（斜体情報は保持しない）
        let spans = rich_text_spans(r"\it{\lambda}");
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].text, "λ");

        // 記号コマンドは展開される
        let spans = rich_text_spans(r"10^{-3} \pm 2");
        assert_eq!(spans[1].text, "-3");
        assert!(spans[2].text.contains('±'));
    }

    #[test]
    fn log_axis_supports_plain_numbers_1_5_and_linear_step() {
        let labels = |axis: &AxisSpec| {
            generate_ticks(axis)
                .into_iter()
                .filter_map(|t| t.label)
                .collect::<Vec<_>>()
        };

        let mut axis = AxisSpec::default_x();
        axis.scale = AxisScale::Log10;
        axis.min = 1.0;
        axis.max = 100.0;

        // 既定: 10^n ごと + 自動 → 10^0, 10^1, 10^2
        assert_eq!(labels(&axis), ["10^{0}", "10^{1}", "10^{2}"]);

        // 10^n ごと + 通常数値 → 1, 10, 100
        axis.label_format = TickLabelFormat::Plain;
        assert_eq!(labels(&axis), ["1", "10", "100"]);

        // 1・5 刻み + 自動 → 1, 5, 10, 50, 100
        axis.label_format = TickLabelFormat::Auto;
        axis.log_tick_mode = LogTickMode::OneFive;
        assert_eq!(labels(&axis), ["1", "5", "10", "50", "100"]);

        // 1・2・5 刻み（小数範囲含む）
        axis.min = 0.1;
        axis.max = 2.0;
        axis.log_tick_mode = LogTickMode::OneTwoFive;
        assert_eq!(labels(&axis), ["0.1", "0.2", "0.5", "1", "2"]);

        // 等間隔刻み（例: 5刻み → 5, 10, 15, 20, 25）
        axis.min = 1.0;
        axis.max = 25.0;
        axis.log_tick_mode = LogTickMode::LinearStep;
        axis.major_step = 5.0;
        axis.minor_divisions = 1;
        axis.label_format = TickLabelFormat::Auto;
        assert_eq!(labels(&axis), ["5", "10", "15", "20", "25"]);

        // 等間隔刻み + 桁数指定（小数1桁）
        axis.label_format = TickLabelFormat::Fixed(1);
        assert_eq!(labels(&axis), ["5.0", "10.0", "15.0", "20.0", "25.0"]);

        // 逆順の対数軸（100 -> 1）
        let mut rev = AxisSpec::default_x();
        rev.scale = AxisScale::Log10;
        rev.min = 100.0;
        rev.max = 1.0;
        assert_eq!(map_axis_norm(100.0, rev.min, rev.max, rev.scale), Some(0.0));
        assert_eq!(map_axis_norm(10.0, rev.min, rev.max, rev.scale), Some(0.5));
        assert_eq!(map_axis_norm(1.0, rev.min, rev.max, rev.scale), Some(1.0));
        assert_eq!(labels(&rev), ["10^{0}", "10^{1}", "10^{2}"]);
    }

    #[test]
    fn u_and_r_axis_titles_do_not_overlap_tick_labels() {
        let mut spec = ProjectSpec {
            sync_u_with_x: false,
            sync_r_with_y: false,
            ..Default::default()
        };
        spec.u_axis.visible = true;
        spec.u_axis.show_labels = true;
        spec.u_axis.title = "Energy (eV)".to_string();

        spec.r_axis.visible = true;
        spec.r_axis.show_labels = true;
        spec.r_axis.title = "Transmittance (%)".to_string();

        let (m_left, m_right, m_top, _) = effective_margins_mm(&spec);
        assert!(m_top > 14.0, "expected expanded top margin, got {m_top}");
        assert!(m_right > 16.0, "expected expanded right margin, got {m_right}");

        // U軸: タイトル下端が目盛り数値の上端より上（小さいy）にあり、キャンバス内に収まる
        let u_out_pad = axis_outward_pad_mm(&spec.u_axis);
        let u_tick_top = m_top - u_out_pad - 1.2 - spec.u_axis.label_font_size_mm;
        let (_, u_title_y) = axis_title_base_mm(&spec, &spec.u_axis, AxisKind::U);
        assert!(u_title_y > spec.u_axis.title_font_size_mm);
        assert!(u_title_y + 1.0 < u_tick_top, "u_title_y={u_title_y}, u_tick_top={u_tick_top}");

        // R軸: タイトル基線が最大目盛り数値の右端より右にあり、タイトル上端がキャンバス内に収まる
        let r_out_pad = axis_outward_pad_mm(&spec.r_axis);
        let plot_r = spec.width_mm - m_right;
        let r_tick_right = plot_r + r_out_pad + 1.4 + max_tick_label_width_mm(&spec.r_axis);
        let (r_title_x, _) = axis_title_base_mm(&spec, &spec.r_axis, AxisKind::R);
        assert!(r_title_x > r_tick_right + 1.5, "r_title_x={r_title_x}, r_tick_right={r_tick_right}");
        assert!(r_title_x + spec.r_axis.title_font_size_mm < spec.width_mm);
        assert!(m_left + m_right < spec.width_mm - 20.0);
    }

    #[test]
    fn mixed_jp_and_latin_text_splits_font_families_and_renders_latin_with_arial() {
        let tspans = rich_text_to_tspans(r"温度 \it{T} (K) / 10^{-3} ℃", 4.0);
        assert!(tspans.contains(&format!(r#"font-family="{JP_FONT_FAMILY}""#)));
        assert!(tspans.contains(&format!(r#"font-family="{LATIN_FONT_FAMILY}""#)));
        assert!(tspans.contains(">温度</tspan>"));
        assert!(tspans.contains("> (K) / 10</tspan>"));
        assert!(tspans.contains(r#"font-style="italic">T</tspan>"#));
        assert!(tspans.contains(">℃</tspan>"));

        // 同一上付きスパン内に日本語と英字が混在しても dy は先頭ランのみに付く
        let sup_mixed = rich_text_to_tspans("値^{熱A}", 4.0);
        assert_eq!(sup_mixed.matches(" dy=").count(), 1);

        // Windows に Arial と BIZ UDPGothic の両方がある場合、混在文字列の英字が
        // BIZ UDPGothic 統一ではなく Arial でレンダリングされることをピクセル差分で検証
        let mut db = fontdb::Database::new();
        db.load_system_fonts();
        let has_arial = db
            .query(&fontdb::Query {
                families: &[fontdb::Family::Name("Arial")],
                ..Default::default()
            })
            .is_some();
        let has_biz = db
            .query(&fontdb::Query {
                families: &[fontdb::Family::Name("BIZ UDPGothic")],
                ..Default::default()
            })
            .is_some();
        if has_arial && has_biz {
            let db = Arc::new(db);
            let mixed_svg = format!(
                r##"<svg xmlns="http://www.w3.org/2000/svg" width="80mm" height="14mm" viewBox="0 0 80 14"><text x="2" y="10" font-family="{GRAPH_FONT_FAMILY}" font-size="6" fill="#000000">{}</text></svg>"##,
                rich_text_to_tspans("温度 AgRt123 (K)", 6.0)
            );
            let all_biz_svg = format!(
                r##"<svg xmlns="http://www.w3.org/2000/svg" width="80mm" height="14mm" viewBox="0 0 80 14"><text x="2" y="10" font-family="{JP_FONT_FAMILY}" font-size="6" fill="#000000">温度 AgRt123 (K)</text></svg>"##
            );
            let (w1, h1, rgb_mixed) = rasterize_svg_rgb8(&mixed_svg, 150.0, Arc::clone(&db)).unwrap();
            let (w2, h2, rgb_biz) = rasterize_svg_rgb8(&all_biz_svg, 150.0, Arc::clone(&db)).unwrap();
            assert_eq!((w1, h1), (w2, h2));
            assert_ne!(
                rgb_mixed, rgb_biz,
                "mixed text should render Latin characters in Arial rather than falling back entirely to BIZ UDPGothic"
            );
        }
    }

    #[test]
    fn japanese_italic_renders_with_faux_oblique_transform() {
        let mut db = fontdb::Database::new();
        db.load_system_fonts();
        let has_biz = db
            .query(&fontdb::Query {
                families: &[fontdb::Family::Name("BIZ UDPGothic")],
                ..Default::default()
            })
            .is_some();
        if !has_biz {
            return;
        }
        let db = Arc::new(db);

        let upright_svg = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="80mm" height="14mm" viewBox="0 0 80 14"><text x="4" y="10" font-family="{GRAPH_FONT_FAMILY}" font-size="6" fill="#000000">{}</text></svg>"##,
            rich_text_to_tspans("温度サンプル", 6.0)
        );
        let italic_svg = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="80mm" height="14mm" viewBox="0 0 80 14"><text x="4" y="10" font-family="{GRAPH_FONT_FAMILY}" font-size="6" fill="#000000">{}</text></svg>"##,
            rich_text_to_tspans(r"\it{温度サンプル}", 6.0)
        );
        let (_, _, rgb_up) = rasterize_svg_rgb8(&upright_svg, 150.0, Arc::clone(&db)).unwrap();
        let (_, _, rgb_it) = rasterize_svg_rgb8(&italic_svg, 150.0, Arc::clone(&db)).unwrap();
        assert_ne!(
            rgb_up, rgb_it,
            "Japanese italic text should be rendered slanted via faux italic"
        );

        // グラフ全体（水平X軸・-90度回転Y軸の混在斜体）でも軸線・枠線が消えず描画されること
        let mut spec_it = ProjectSpec::default();
        spec_it.x_axis.title = r"波長 \it{サンプル\lambda} (nm)".to_string();
        spec_it.y_axis.title = r"\it{放射強度} I (W/m^2)".to_string();
        let mut spec_up = ProjectSpec::default();
        spec_up.x_axis.title = r"波長 サンプル\lambda (nm)".to_string();
        spec_up.y_axis.title = r"放射強度 I (W/m^2)".to_string();

        let (w1, h1, rgb_g_it) =
            rasterize_svg_rgb8(&render_svg(&spec_it, &[], &[]), 150.0, Arc::clone(&db)).unwrap();
        let (w2, h2, rgb_g_up) =
            rasterize_svg_rgb8(&render_svg(&spec_up, &[], &[]), 150.0, Arc::clone(&db)).unwrap();
        assert_eq!((w1, h1), (w2, h2));
        assert_ne!(rgb_g_it, rgb_g_up);
        let dark_it = rgb_g_it.chunks_exact(3).filter(|p| p[0] < 200).count();
        let dark_up = rgb_g_up.chunks_exact(3).filter(|p| p[0] < 200).count();
        assert!(
            dark_it > dark_up * 8 / 10,
            "axis lines and plot elements must remain rendered with faux italic (dark_it={dark_it}, dark_up={dark_up})"
        );
    }
}
