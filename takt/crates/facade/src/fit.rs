//! How a thing fits a slot (RFC-2), in meters, Y up. A slot's box is centred on its origin and
//! rises from it; a thing's footprint is its box, its origin the base centre. A slot without a
//! seat tolerance takes what fits inside its box; with one, what seats in it.

use serde_json::Value;

const SLACK: f64 = 1e-9;

/// `[x, y, z]` from a JSON list of three numbers.
pub fn box3(value: Option<&Value>) -> Option<[f64; 3]> {
    let list = value?.as_array()?;
    match list.as_slice() {
        [x, y, z] => Some([x.as_f64()?, y.as_f64()?, z.as_f64()?]),
        _ => None,
    }
}

/// A box as a person reads it: `127.8 × 14.4 × 85.5 mm`, width, height, depth.
pub fn millimeters([x, y, z]: [f64; 3]) -> String {
    format!("{:.1} × {:.1} × {:.1} mm", x * 1e3, y * 1e3, z * 1e3)
}

/// Why `footprint` does not fit a slot of `extent` (None: a point, unchecked) and
/// `seat_tolerance`, or None when it does.
pub fn misfit(
    footprint: [f64; 3],
    extent: Option<[f64; 3]>,
    seat_tolerance: Option<f64>,
) -> Option<&'static str> {
    let extent = extent?;
    match seat_tolerance {
        None => footprint
            .iter()
            .zip(extent)
            .any(|(f, e)| *f > e + SLACK)
            .then_some("too big"),
        Some(tolerance) => {
            if (footprint[0] - extent[0]).abs() > tolerance + SLACK
                || (footprint[2] - extent[2]).abs() > tolerance + SLACK
            {
                Some("does not seat")
            } else {
                (footprint[1] > extent[1] + SLACK).then_some("too tall")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::misfit;

    const SEAT: [f64; 3] = [0.12776, 0.05, 0.08548];

    #[test]
    fn within_takes_what_fits_inside() {
        assert_eq!(misfit([0.1, 0.01, 0.05], Some(SEAT), None), None);
        assert_eq!(misfit([0.2, 0.01, 0.05], Some(SEAT), None), Some("too big"));
        assert_eq!(misfit([9.0, 9.0, 9.0], None, None), None);
    }

    #[test]
    fn a_seat_takes_its_footprint_within_tolerance() {
        let plate = [0.1279, 0.01435, 0.0853];
        assert_eq!(misfit(plate, Some(SEAT), Some(0.0005)), None);
        assert_eq!(
            misfit([0.1, 0.01, 0.0855], Some(SEAT), Some(0.0005)),
            Some("does not seat")
        );
        assert_eq!(
            misfit([0.1278, 0.06, 0.0855], Some(SEAT), Some(0.0005)),
            Some("too tall")
        );
    }
}
