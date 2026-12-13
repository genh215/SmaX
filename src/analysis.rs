use std::error::Error;
use nalgebra::{DMatrix, DVector};
use serde::{Deserialize, Serialize};

use crate::model::DataPoint;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransformSpec {
    pub x_scale: f64,
    pub x_offset: f64,
    pub y_scale: f64,
    pub y_offset: f64,
    pub x_expr: String,
    pub y_expr: String,
}

impl Default for TransformSpec {
    fn default() -> Self {
        Self {
            x_scale: 1.0,
            x_offset: 0.0,
            y_scale: 1.0,
            y_offset: 0.0,
            x_expr: String::new(),
            y_expr: String::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum FitModelKind {
    #[default]
    None,
    Polynomial { degree: usize },
    ExponentialDecay,
    Gaussian,
    Lorentzian,
}

impl FitModelKind {
    pub fn label(self) -> String {
        match self {
            Self::None => "なし".to_string(),
            Self::Polynomial { degree: 1 } => "線形 (1次)".to_string(),
            Self::Polynomial { degree } => format!("多項式 ({degree}次)"),
            Self::ExponentialDecay => "指数減衰 a·exp(-bx)+c".to_string(),
            Self::Gaussian => "ガウス関数".to_string(),
            Self::Lorentzian => "ローレンツ関数".to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FitSpec {
    pub model: FitModelKind,
    pub use_range: bool,
    pub range_min: f64,
    pub range_max: f64,
    pub color_hex: String,
    pub line_width_mm: f64,
}

impl Default for FitSpec {
    fn default() -> Self {
        Self {
            model: FitModelKind::None,
            use_range: false,
            range_min: 0.0,
            range_max: 10.0,
            color_hex: "#d62728".to_string(),
            line_width_mm: 0.5,
        }
    }
}

#[derive(Debug, Clone)]
pub struct FitResult {
    pub curve_points: Vec<(f64, f64)>,
    pub summary: String,
}

pub fn apply_transform(
    raw: &[DataPoint],
    tr: &TransformSpec,
) -> Result<Vec<DataPoint>, Box<dyn Error>> {
    let x_fn = if tr.x_expr.trim().is_empty() {
        None
    } else {
        Some(tr.x_expr.trim().parse::<meval::Expr>()?.bind2("x", "y")?)
    };
    let y_fn = if tr.y_expr.trim().is_empty() {
        None
    } else {
        Some(tr.y_expr.trim().parse::<meval::Expr>()?.bind2("x", "y")?)
    };

    let mut out = Vec::with_capacity(raw.len());
    for pt in raw {
        let sx = pt.x * tr.x_scale + tr.x_offset;
        let sy = pt.y * tr.y_scale + tr.y_offset;
        let nx = x_fn.as_ref().map_or(sx, |f| f(sx, sy));
        let ny = y_fn.as_ref().map_or(sy, |f| f(sx, sy));

        if nx.is_finite() && ny.is_finite() {
            let n_err = pt.y_err.and_then(|e| {
                let se = e * tr.y_scale.abs();
                let propagated = match &y_fn {
                    None => se,
                    Some(f) => ((f(sx, sy + se) - f(sx, sy - se)) * 0.5).abs(),
                };
                propagated.is_finite().then_some(propagated)
            });
            out.push(DataPoint {
                x: nx,
                y: ny,
                y_err: n_err,
            });
        }
    }
    Ok(out)
}

pub fn compute_fit(points: &[DataPoint], spec: &FitSpec) -> Result<Option<FitResult>, String> {
    if spec.model == FitModelKind::None {
        return Ok(None);
    }

    let sub: Vec<(f64, f64)> = points
        .iter()
        .filter(|p| !spec.use_range || (p.x >= spec.range_min && p.x <= spec.range_max))
        .map(|p| (p.x, p.y))
        .collect();

    if sub.len() < 3 {
        return Err("フィット対象のデータ点が不足しています（3点以上必要）".into());
    }

    let xmin = sub.iter().map(|p| p.0).fold(f64::INFINITY, f64::min);
    let xmax = sub.iter().map(|p| p.0).fold(f64::NEG_INFINITY, f64::max);
    if (xmax - xmin).abs() < 1e-15 {
        return Err("X値の範囲がゼロのためフィットできません".into());
    }

    let eval_curve = |f: &dyn Fn(f64) -> f64| -> Vec<(f64, f64)> {
        let n = 200;
        (0..=n)
            .map(|i| {
                let x = xmin + (xmax - xmin) * (i as f64 / n as f64);
                (x, f(x))
            })
            .collect()
    };

    match spec.model {
        FitModelKind::None => Ok(None),
        FitModelKind::Polynomial { degree } => {
            let deg = degree.clamp(1, 8);
            if sub.len() <= deg {
                return Err(format!("{deg}次フィットには{}点以上必要です", deg + 1));
            }
            let (coeffs_norm, x_mean, x_std) = fit_poly_svd(&sub, deg)?;
            let eval = |x: f64| -> f64 {
                let u = (x - x_mean) / x_std;
                coeffs_norm.iter().enumerate().map(|(k, &c)| c * u.powi(k as i32)).sum()
            };
            let r2 = format_r_squared(&sub, &eval);
            let summary = if deg == 1 {
                let slope = coeffs_norm[1] / x_std;
                let intercept = coeffs_norm[0] - slope * x_mean;
                format!("y = {slope:.4e} x + {intercept:.4e} (R² = {r2})")
            } else {
                format!("{deg}次多項式 (R² = {r2})")
            };
            Ok(Some(FitResult {
                curve_points: eval_curve(&eval),
                summary,
            }))
        }
        FitModelKind::ExponentialDecay => {
            let (ymin, ymax) = min_max_y(&sub);
            let init = [ymax - ymin, 1.0 / (xmax - xmin).max(1e-6), ymin];
            let p = levenberg_marquardt(&sub, &init, |x, p| {
                p[0] * (-p[1] * x).clamp(-700.0, 700.0).exp() + p[2]
            })?;
            let eval = |x: f64| p[0] * (-p[1] * x).clamp(-700.0, 700.0).exp() + p[2];
            let r2 = format_r_squared(&sub, &eval);
            Ok(Some(FitResult {
                curve_points: eval_curve(&eval),
                summary: format!("a={:.3e}, b={:.3e}, c={:.3e} (R²={r2})", p[0], p[1], p[2]),
            }))
        }
        FitModelKind::Gaussian => {
            let (ymin, ymax) = min_max_y(&sub);
            let x_peak = sub
                .iter()
                .max_by(|a, b| a.1.total_cmp(&b.1))
                .map_or((xmin + xmax) * 0.5, |p| p.0);
            let init = [ymax - ymin, x_peak, (xmax - xmin) * 0.15, ymin];
            let p = levenberg_marquardt(&sub, &init, |x, p| {
                let c = p[2].abs().max(1e-9);
                p[0] * (-0.5 * ((x - p[1]) / c).powi(2)).exp() + p[3]
            })?;
            let eval = |x: f64| {
                let c = p[2].abs().max(1e-9);
                p[0] * (-0.5 * ((x - p[1]) / c).powi(2)).exp() + p[3]
            };
            let r2 = format_r_squared(&sub, &eval);
            Ok(Some(FitResult {
                curve_points: eval_curve(&eval),
                summary: format!("a={:.3e}, x0={:.4}, σ={:.4}, y0={:.3e} (R²={r2})", p[0], p[1], p[2].abs(), p[3]),
            }))
        }
        FitModelKind::Lorentzian => {
            let (ymin, ymax) = min_max_y(&sub);
            let x_peak = sub
                .iter()
                .max_by(|a, b| a.1.total_cmp(&b.1))
                .map_or((xmin + xmax) * 0.5, |p| p.0);
            let init = [ymax - ymin, x_peak, (xmax - xmin) * 0.15, ymin];
            let p = levenberg_marquardt(&sub, &init, |x, p| {
                let c = p[2].abs().max(1e-9);
                p[0] / (1.0 + ((x - p[1]) / c).powi(2)) + p[3]
            })?;
            let eval = |x: f64| {
                let c = p[2].abs().max(1e-9);
                p[0] / (1.0 + ((x - p[1]) / c).powi(2)) + p[3]
            };
            let r2 = format_r_squared(&sub, &eval);
            Ok(Some(FitResult {
                curve_points: eval_curve(&eval),
                summary: format!("a={:.3e}, x0={:.4}, γ={:.4}, y0={:.3e} (R²={r2})", p[0], p[1], p[2].abs(), p[3]),
            }))
        }
    }
}

fn fit_poly_svd(pts: &[(f64, f64)], deg: usize) -> Result<(Vec<f64>, f64, f64), String> {
    let n = pts.len();
    let x_mean = pts.iter().map(|p| p.0).sum::<f64>() / n as f64;
    let x_var = pts.iter().map(|p| (p.0 - x_mean).powi(2)).sum::<f64>() / n as f64;
    let x_std = x_var.sqrt().max(1e-12);

    let cols = deg + 1;
    let a = DMatrix::from_fn(n, cols, |r, c| {
        let u = (pts[r].0 - x_mean) / x_std;
        u.powi(c as i32)
    });
    let y = DVector::from_iterator(n, pts.iter().map(|p| p.1));

    let svd = a.svd(true, true);
    let sol = svd.solve(&y, 1e-12).map_err(|e| format!("SVD解法エラー: {e}"))?;
    Ok((sol.as_slice().to_vec(), x_mean, x_std))
}

fn levenberg_marquardt<F>(pts: &[(f64, f64)], init: &[f64], model: F) -> Result<Vec<f64>, String>
where
    F: Fn(f64, &[f64]) -> f64,
{
    let m = pts.len();
    let k = init.len();
    let mut p = init.to_vec();
    let mut lambda = 1e-3;

    let residuals = |params: &[f64]| -> DVector<f64> {
        DVector::from_iterator(m, pts.iter().map(|&(x, y)| y - model(x, params)))
    };

    let mut r = residuals(&p);
    let mut cost = r.norm_squared();

    for _ in 0..100 {
        let mut j = DMatrix::<f64>::zeros(m, k);
        for col in 0..k {
            let eps = 1e-6 * p[col].abs().max(1.0);
            let mut p_plus = p.clone();
            p_plus[col] += eps;
            for row in 0..m {
                let df = (model(pts[row].0, &p_plus) - model(pts[row].0, &p)) / eps;
                j[(row, col)] = -df;
            }
        }

        let jt = j.transpose();
        let mut a = &jt * &j;
        let b = -&jt * &r;

        for d in 0..k {
            a[(d, d)] += lambda * a[(d, d)].max(1e-6);
        }

        let Some(delta) = a.lu().solve(&b) else {
            lambda *= 10.0;
            continue;
        };

        if delta.norm() < 1e-9 {
            break;
        }

        let candidate: Vec<f64> = p.iter().zip(delta.iter()).map(|(a, d)| a + d).collect();
        let r_cand = residuals(&candidate);
        let cost_cand = r_cand.norm_squared();

        if cost_cand.is_finite() && cost_cand < cost {
            let rel_improve = (cost - cost_cand) / cost.max(1e-12);
            p = candidate;
            r = r_cand;
            cost = cost_cand;
            lambda = (lambda * 0.3).max(1e-9);
            if rel_improve < 1e-10 {
                break;
            }
        } else {
            lambda *= 5.0;
            if lambda > 1e12 {
                break;
            }
        }
    }

    Ok(p)
}

fn min_max_y(pts: &[(f64, f64)]) -> (f64, f64) {
    let ymin = pts.iter().map(|p| p.1).fold(f64::INFINITY, f64::min);
    let ymax = pts.iter().map(|p| p.1).fold(f64::NEG_INFINITY, f64::max);
    (ymin, ymax)
}

fn format_r_squared<F: Fn(f64) -> f64>(pts: &[(f64, f64)], f: &F) -> String {
    let (min, max) = min_max_y(pts);
    if min == max {
        return "定義なし".into();
    }
    // 単位を変えても結果が変わらないよう、両方の平方和を同じ尺度で計算する。
    let center = min * 0.5 + max * 0.5;
    let scale = (max - center).max(center - min);
    let normalized = |y: f64| (y - center) / scale;
    let mean = pts.iter().map(|&(_, y)| normalized(y)).sum::<f64>() / pts.len() as f64;
    let ss_tot: f64 = pts.iter().map(|&(_, y)| (normalized(y) - mean).powi(2)).sum();
    let ss_res: f64 = pts.iter().map(|&(x, y)| ((y - f(x)) / scale).powi(2)).sum();
    let r2 = 1.0 - ss_res / ss_tot;
    if !r2.is_finite() {
        "定義なし".into()
    } else if r2.abs() < 0.000005 {
        "0.00000".into()
    } else {
        format!("{r2:.5}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linear_r_squared_is_independent_of_units() {
        let spec = FitSpec {
            model: FitModelKind::Polynomial { degree: 1 },
            ..Default::default()
        };
        for scale in [1.0, 1e-9] {
            for (ys, expected) in [
                ([0.0, 1.0, 0.0], "0.00000"),
                ([0.0, 0.0, 1.0], "0.75000"),
                ([0.0, 1.0, 2.0], "1.00000"),
                ([1.0, 1.0, 1.0], "定義なし"),
            ] {
                let points: Vec<_> = ys.iter().enumerate().map(|(i, y)| DataPoint {
                    x: i as f64, y: y * scale, y_err: None,
                }).collect();
                let fit = compute_fit(&points, &spec).unwrap().unwrap();
                assert!(fit.summary.ends_with(&format!("R² = {expected})")), "{}", fit.summary);
            }
        }
    }
}
