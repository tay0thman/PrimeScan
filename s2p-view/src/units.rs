//! Lengths as text. Everything else in the viewer is in meters.

use serde::{Deserialize, Serialize};

/// International foot, the same as the Revit importer uses.
const FOOT_M: f64 = 0.3048;
const SIXTEENTHS_PER_FOOT: i64 = 12 * 16;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Units {
    #[default]
    FeetInches,
    Metric,
}

impl Units {
    /// `9'-6 1/2"` to the nearest 1/16", or `2.908 m` / `60.4 mm`.
    pub fn length(self, meters: f64) -> String {
        if !meters.is_finite() {
            return "-".into();
        }
        match self {
            Units::FeetInches => feet_inches(meters),
            Units::Metric if meters.abs() < 0.9995 => {
                format!("{:.1} mm", no_negative_zero(meters * 1000.0, 0.05))
            }
            Units::Metric => format!("{meters:.3} m"),
        }
    }

    /// Whole square feet, or square meters with one digit.
    pub fn area(self, square_meters: f64) -> String {
        match self {
            Units::FeetInches => format!("{:.0} sq ft", square_meters / (FOOT_M * FOOT_M)),
            Units::Metric => format!("{square_meters:.1} m\u{b2}"),
        }
    }

    /// Reads `9'-6"`, `9' 6 1/2"`, `9.5 ft`, `6"`, `2.9 m`, `290 cm`, `60 mm`.
    /// A bare number is in feet or meters, whichever is shown.
    pub fn parse(self, text: &str) -> Option<f64> {
        let mut t = text
            .trim()
            .to_lowercase()
            .replace(['\u{2019}', '\u{2032}'], "'")
            .replace(['\u{201d}', '\u{2033}'], "\"")
            .replace("''", "\"");
        for (word, mark) in [("feet", "'"), ("ft", "'"), ("inches", "\""), ("in", "\"")] {
            t = t.replace(word, mark);
        }
        let (sign, t) = match t.strip_prefix('-') {
            Some(rest) => (-1.0, rest.trim().to_owned()),
            None => (1.0, t),
        };
        for (unit, scale) in [("mm", 0.001), ("cm", 0.01), ("m", 1.0)] {
            if let Some(n) = t.strip_suffix(unit) {
                return Some(sign * plain(n)? * scale);
            }
        }
        if let Some((feet, inches)) = t.split_once('\'') {
            let inches = inches.trim().trim_start_matches('-').trim();
            let inches = match inches.strip_suffix('"').unwrap_or(inches) {
                "" => 0.0,
                i => fraction(i)?,
            };
            return Some(sign * (plain(feet)? + inches / 12.0) * FOOT_M);
        }
        if let Some(inches) = t.strip_suffix('"') {
            return Some(sign * fraction(inches)? / 12.0 * FOOT_M);
        }
        let scale = match self {
            Units::FeetInches => FOOT_M,
            Units::Metric => 1.0,
        };
        Some(sign * plain(&t)? * scale)
    }
}

fn no_negative_zero(v: f64, below: f64) -> f64 {
    if v.abs() < below {
        0.0
    } else {
        v
    }
}

fn feet_inches(meters: f64) -> String {
    let total = (meters / FOOT_M * SIXTEENTHS_PER_FOOT as f64).round() as i64;
    let sign = if total < 0 { "-" } else { "" };
    let total = total.abs();
    let feet = total / SIXTEENTHS_PER_FOOT;
    let inches = total % SIXTEENTHS_PER_FOOT / 16;
    let (mut top, mut bottom) = (total % 16, 16);
    while top > 0 && top % 2 == 0 {
        top /= 2;
        bottom /= 2;
    }
    let inches = match (inches, top) {
        (i, 0) => format!("{i}\""),
        (0, t) if feet == 0 => format!("{t}/{bottom}\""),
        (i, t) => format!("{i} {t}/{bottom}\""),
    };
    if feet == 0 {
        format!("{sign}{inches}")
    } else {
        format!("{sign}{feet}'-{inches}")
    }
}

/// A non-negative number such as `9.5`.
fn plain(text: &str) -> Option<f64> {
    let t = text.trim();
    let ok = !t.is_empty() && t.chars().all(|c| c.is_ascii_digit() || c == '.');
    ok.then(|| t.parse().ok()).flatten()
}

/// `6`, `6.5`, `1/2` or `6 1/2`.
fn fraction(text: &str) -> Option<f64> {
    let one = |t: &str| match t.split_once('/') {
        Some((top, bottom)) => {
            let bottom = plain(bottom)?;
            (bottom > 0.0).then_some(plain(top)? / bottom)
        }
        None => plain(t),
    };
    // Also accepts the hyphen of 6-1/2.
    let t = text.trim().replace('-', " ");
    let mut parts = t.split_whitespace();
    let first = one(parts.next()?)?;
    let second = match parts.next() {
        Some(p) if p.contains('/') => one(p)?,
        Some(_) => return None,
        None => 0.0,
    };
    parts.next().is_none().then_some(first + second)
}

#[cfg(test)]
mod tests {
    use super::*;
    use Units::{FeetInches, Metric};

    #[test]
    fn shows_feet_and_inches() {
        for (m, text) in [
            (0.0, "0\""),
            (0.0604, "2 3/8\""),
            (0.0127, "1/2\""),
            (0.3048, "1'-0\""),
            (2.9083, "9'-6 1/2\""),
            (3.1, "10'-2 1/16\""),
            (-1.2192, "-4'-0\""),
            // Rounds up through inches into feet instead of showing 12".
            (0.30479, "1'-0\""),
            (-0.0001, "0\""),
        ] {
            assert_eq!(FeetInches.length(m), text, "{m}");
        }
    }

    #[test]
    fn shows_metric() {
        assert_eq!(Metric.length(0.0604), "60.4 mm");
        assert_eq!(Metric.length(2.74), "2.740 m");
        assert_eq!(Metric.length(-0.00001), "0.0 mm");
        assert_eq!(Metric.length(0.9999), "1.000 m");
    }

    #[test]
    fn reads_what_people_type() {
        let foot = |v: f64| v * FOOT_M;
        for (text, m) in [
            ("9'-6\"", foot(9.5)),
            ("9' 6\"", foot(9.5)),
            ("9'6", foot(9.5)),
            ("9.5'", foot(9.5)),
            ("9.5 ft", foot(9.5)),
            ("9 ft 6 in", foot(9.5)),
            ("9.5", foot(9.5)),
            ("-4'-6\"", foot(-4.5)),
            ("9\u{2019}-6 1/2\u{201d}", foot(9.0 + 6.5 / 12.0)),
            ("6-1/2\"", foot(6.5 / 12.0)),
            ("3/8\"", foot(0.375 / 12.0)),
            ("2.9 m", 2.9),
            ("290cm", 2.9),
            ("60 mm", 0.06),
        ] {
            let got = FeetInches.parse(text);
            assert!(got.is_some_and(|g| (g - m).abs() < 1e-9), "{text}: {got:?}");
        }
        assert_eq!(Metric.parse("2.9"), Some(2.9));
        for bad in [
            "", "abc", "9'x", "1/0\"", "9 6", "--3", "1 2 3\"", "1e5", "'",
        ] {
            assert_eq!(FeetInches.parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn shown_text_reads_back() {
        for i in -400..400 {
            let m = f64::from(i) * 0.0137;
            for u in [FeetInches, Metric] {
                let back = u.parse(&u.length(m));
                // Half of 1/16 inch.
                assert!(back.is_some_and(|b| (b - m).abs() < 0.0008), "{m} {u:?}");
            }
        }
    }
}
