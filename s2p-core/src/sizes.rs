//! Standard pipe sizes. The measured diameter always stays as measured; the
//! standard size is only a name next to it.

/// Outside diameters in meters. Steel, cast-iron and most plastic pipe share
/// the NPS sizes; copper tube is 1/8 inch thicker than its name.
const SIZES: [(f64, &str); 22] = [
    (0.053_98, "Copper 2"),
    (0.060_33, "NPS 2"),
    (0.066_68, "Copper 2-1/2"),
    (0.073_03, "NPS 2-1/2"),
    (0.079_38, "Copper 3"),
    (0.088_90, "NPS 3"),
    (0.101_60, "NPS 3-1/2"),
    (0.104_78, "Copper 4"),
    (0.114_30, "NPS 4"),
    (0.130_18, "Copper 5"),
    (0.141_30, "NPS 5"),
    (0.155_58, "Copper 6"),
    (0.168_28, "NPS 6"),
    (0.206_38, "Copper 8"),
    (0.219_08, "NPS 8"),
    (0.273_05, "NPS 10"),
    (0.323_85, "NPS 12"),
    (0.355_60, "NPS 14"),
    (0.406_40, "NPS 16"),
    (0.457_20, "NPS 18"),
    (0.508_00, "NPS 20"),
    (0.609_60, "NPS 24"),
];

/// The standard size with this outside diameter, or `None` if there is none,
/// as for most insulated pipes.
pub fn nominal(od: f64) -> Option<&'static str> {
    /// Usual error of a measured diameter.
    const NEAR_M: f64 = 0.002;
    let off = |s: &(f64, &str)| (s.0 - od).abs();
    let best = SIZES.iter().min_by(|a, b| off(a).total_cmp(&off(b)))?;
    (off(best) <= NEAR_M.max(0.01 * od)).then_some(best.1)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn names_only_sizes_that_fit() {
        assert_eq!(nominal(0.0604), Some("NPS 2"));
        assert_eq!(nominal(0.0541), Some("Copper 2"));
        assert_eq!(nominal(0.1150), Some("NPS 4"));
        assert_eq!(nominal(0.2207), Some("NPS 8"));
        // 4 inch pipe with 1 inch of insulation.
        assert_eq!(nominal(0.1651), None);
        assert_eq!(nominal(0.0483), None);
    }
}
