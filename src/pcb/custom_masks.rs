//! Solder paste and mask openings of pads that have a shape of their own (`CustomMaskShapes`).

use std::collections::HashMap;

use ecad_model::board::PadCopper;
use ecad_model::geometry::{Point, Size};
use ecad_model::layer::{Layer, Side};

use super::{pad_shape, units};
use crate::props::{Props, records};

/// What the pad record has in place of an expansion when the opening has a shape of its own.
pub(super) const NO_EXPANSION: i32 = -999_989_999;

/// The opening of a pad on one mask or paste layer.
pub(super) struct Opening {
    pub(super) layer: Layer,
    /// Its shape around the centre of the copper, or `None` for one that is not known.
    pub(super) face: Option<PadCopper>,
}

/// The openings by the index of their pad in `Pads6`.
pub(super) fn read(data: &[u8]) -> HashMap<usize, Vec<Opening>> {
    let mut out: HashMap<usize, Vec<Opening>> = HashMap::new();
    for p in records(data) {
        let index = p
            .int("PRIMITIVEINDEX")
            .and_then(|i| usize::try_from(i).ok());
        let Some(index) = index else { continue };
        let openings = out.entry(index).or_default();
        for i in 0.. {
            let prefix = format!("SPM{i}.");
            let layer = match p.get(&format!("{prefix}LAYER")) {
                None => break,
                Some(name) => match name.trim().to_ascii_uppercase().as_str() {
                    "TOPPASTE" => Layer::SolderPaste(Side::Top),
                    "BOTTOMPASTE" => Layer::SolderPaste(Side::Bottom),
                    "TOPSOLDER" => Layer::SolderMask(Side::Top),
                    "BOTTOMSOLDER" => Layer::SolderMask(Side::Bottom),
                    _ => continue,
                },
            };
            openings.push(Opening {
                layer,
                face: face(&p, &prefix),
            });
        }
    }
    out
}

fn face(p: &Props, prefix: &str) -> Option<PadCopper> {
    // Another key can change the shape.
    let known = ["LAYER", "SHAPE", "XSIZE", "YSIZE", "CRPCT"];
    let mut own = p.iter().filter_map(|(key, _)| key.strip_prefix(prefix));
    if own.any(|key| !known.contains(&key)) {
        return None;
    }
    let int = |key: &str| p.int(&format!("{prefix}{key}"));
    let length = |key: &str| int(key).map(units).filter(|&length| length > 0);
    let size = Size::new(length("XSIZE")?, length("YSIZE")?);
    let shape = p.str(&format!("{prefix}SHAPE")).trim().to_ascii_uppercase();
    let (code, alternate) = match shape.as_str() {
        "ROUND" => (1, 0),
        "RECTANGLE" | "RECTANGULAR" => (2, 0),
        "OCTAGON" | "OCTAGONAL" => (3, 0),
        "ROUNDEDRECTANGLE" => (1, 9),
        _ => return None,
    };
    let percent = u8::try_from(int("CRPCT").unwrap_or(0).clamp(0, 100)).ok()?;
    Some(PadCopper {
        shape: pad_shape(code, alternate, percent, size),
        size,
        offset: Point::ZERO,
    })
}
