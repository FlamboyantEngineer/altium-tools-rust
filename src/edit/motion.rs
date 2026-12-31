//! Moving a part: every coordinate its primitives have in the file.

use std::collections::HashMap;

use ecad_model::geometry::{Point, normalize_degrees};

use super::records::{COMPONENT, PLACE, set_property, split};
use crate::props::Props;
use crate::write::{iu, mil};

/// A turn about a point and a shift, in Altium's units of 1/10000 mil.
#[derive(Debug, Clone, Copy)]
pub(super) struct Motion {
    from: [f64; 2],
    to: [f64; 2],
    degrees: f64,
    sin: f64,
    cos: f64,
    /// Whether the part is on the bottom.
    bottom: bool,
}

impl Motion {
    pub(super) fn new(from: Point, to: Point, degrees: f64, bottom: bool) -> Self {
        let degrees = normalize_degrees(degrees);
        let (sin, cos) = degrees.to_radians().sin_cos();
        // Quarter turns are exact.
        let (sin, cos) = if degrees % 90.0 == 0.0 {
            (sin.round(), cos.round())
        } else {
            (sin, cos)
        };
        let place = |p: Point| [iu(p.x), iu(p.y)].map(f64::from);
        Self {
            from: place(from),
            to: place(to),
            degrees,
            sin,
            cos,
            bottom,
        }
    }

    fn point(&self, [x, y]: [f64; 2]) -> [f64; 2] {
        let (dx, dy) = (x - self.from[0], y - self.from[1]);
        [
            self.to[0] + dx * self.cos - dy * self.sin,
            self.to[1] + dx * self.sin + dy * self.cos,
        ]
    }
}

/// A coordinate, when the file can hold it.
fn whole(value: f64) -> Option<i32> {
    (value.abs() <= f64::from(i32::MAX)).then_some(value as i32)
}

/// Fields of a record that are changed where they are. Each gives `None` when the record is too short, or cannot hold
/// the new value.
struct Fields<'a>(&'a mut [u8]);

impl Fields<'_> {
    fn int(&self, at: usize) -> Option<i32> {
        Some(i32::from_le_bytes(*self.0.get(at..)?.first_chunk()?))
    }

    fn float(&self, at: usize) -> Option<f64> {
        Some(f64::from_le_bytes(*self.0.get(at..)?.first_chunk()?))
    }

    fn set(&mut self, at: usize, bytes: &[u8]) -> Option<()> {
        self.0.get_mut(at..at + bytes.len())?.copy_from_slice(bytes);
        Some(())
    }

    /// Two integers.
    fn place(&mut self, at: usize, motion: &Motion) -> Option<()> {
        let old = [self.int(at)?, self.int(at + 4)?].map(f64::from);
        let [x, y] = motion.point(old).map(f64::round);
        self.set(at, &whole(x)?.to_le_bytes())?;
        self.set(at + 4, &whole(y)?.to_le_bytes())
    }

    fn turn(&mut self, at: usize, motion: &Motion) -> Option<()> {
        if motion.degrees == 0.0 {
            return Some(());
        }
        let angle = normalize_degrees(self.float(at)? + motion.degrees);
        self.set(at, &angle.to_le_bytes())
    }

    /// The start and end angles of an arc. A full circle has the same start and end, or 0 and 360.
    fn turn_arc(&mut self, at: usize, motion: &Motion) -> Option<()> {
        let sweep = self.float(at + 8)? - self.float(at)?;
        if normalize_degrees(sweep) == 0.0 {
            return Some(());
        }
        self.turn(at, motion)?;
        self.turn(at + 8, motion)
    }

    /// A count and as many pairs of floating point coordinates. Gives where they end.
    fn floats(&mut self, at: usize, motion: &Motion) -> Option<usize> {
        let count = usize::try_from(self.int(at)?).ok()?;
        let end = count.checked_mul(16)?.checked_add(at + 4)?;
        self.0.get(at + 4..end)?;
        for place in (at + 4..end).step_by(16) {
            let [x, y] = motion.point([self.float(place)?, self.float(place + 8)?]);
            self.set(place, &x.to_le_bytes())?;
            self.set(place + 8, &y.to_le_bytes())?;
        }
        Some(end)
    }

    /// A count, and one more vertices that can be arcs: a flag, the vertex, the center, the radius and two angles.
    fn vertices(&mut self, at: usize, motion: &Motion) -> Option<usize> {
        const SIZE: usize = 37;
        let count = usize::try_from(self.int(at)?).ok()? + 1;
        let end = count.checked_mul(SIZE)?.checked_add(at + 4)?;
        self.0.get(at + 4..end)?;
        for place in (at + 4..end).step_by(SIZE) {
            self.place(place + 1, motion)?;
            if self.0[place] != 0 {
                self.place(place + 9, motion)?;
                self.turn_arc(place + 21, motion)?;
            }
        }
        Some(end)
    }
}

/// Moves the primitives of parts, by the index of the part. `None` when the stream is damaged.
pub(super) fn move_primitives(
    data: &[u8],
    arcs: bool,
    motions: &HashMap<usize, Motion>,
) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(data.len());
    for record in split(data)? {
        let block = &data[record.main.clone()];
        let owner = block.get(COMPONENT..)?.first_chunk::<2>()?;
        let owner = usize::from(u16::from_le_bytes(*owner));
        let Some(motion) = motions.get(&owner) else {
            out.extend_from_slice(&data[record.all]);
            continue;
        };
        let block = moved(record.kind, block, arcs, motion)?;
        out.extend_from_slice(&data[record.all.start..record.main.start - 4]);
        out.extend_from_slice(&(block.len() as u32).to_le_bytes());
        out.extend_from_slice(&block);
        out.extend_from_slice(&data[record.main.end..record.all.end]);
    }
    Some(out)
}

fn moved(kind: u8, block: &[u8], arcs: bool, motion: &Motion) -> Option<Vec<u8>> {
    if matches!(kind, 11 | 12) {
        return area(kind, block, arcs, motion);
    }
    let mut block = block.to_vec();
    let mut fields = Fields(&mut block);
    match kind {
        // An arc: center, radius, angles.
        1 => {
            fields.place(PLACE, motion)?;
            fields.turn_arc(PLACE + 12, motion)?;
        }
        // A pad: place, three sizes, hole, three shapes, angle.
        2 => {
            fields.place(PLACE, motion)?;
            fields.turn(PLACE + 39, motion)?;
        }
        3 => fields.place(PLACE, motion)?,
        4 => {
            fields.place(PLACE, motion)?;
            fields.place(PLACE + 8, motion)?;
        }
        // A text: place, height, font, angle.
        5 => {
            fields.place(PLACE, motion)?;
            fields.turn(PLACE + 14, motion)?;
        }
        // A fill: two corners of a rectangle that is turned about its middle.
        6 => {
            let corner = |f: &Fields<'_>, i: usize| {
                Some([f.int(PLACE + 8 * i)?, f.int(PLACE + 8 * i + 4)?].map(f64::from))
            };
            let (a, b) = (corner(&fields, 0)?, corner(&fields, 1)?);
            let middle = [0, 1].map(|i| f64::midpoint(a[i], b[i]));
            let to = motion.point(middle);
            // Odd dimensions put the centre between grid points. Both corners need the same shift.
            let shift = [0, 1].map(|i| (to[i] - middle[i]).round());
            for (i, corner) in [a, b].iter().enumerate() {
                for axis in 0..2 {
                    let value = whole(corner[axis] + shift[axis])?;
                    fields.set(PLACE + 8 * i + 4 * axis, &value.to_le_bytes())?;
                }
            }
            fields.turn(PLACE + 16, motion)?;
        }
        _ => return None,
    }
    Some(block)
}

/// A region or a 3D body: properties, then the outline and the holes.
fn area(kind: u8, block: &[u8], arcs: bool, motion: &Motion) -> Option<Vec<u8>> {
    const HOLES: usize = PLACE + 1;
    const PROPERTIES: usize = PLACE + 5;
    let holes = u16::from_le_bytes(*block.get(HOLES..)?.first_chunk()?);
    let length = u32::from_le_bytes(*block.get(PROPERTIES..)?.first_chunk()?) as usize;
    let start = PROPERTIES + 4;
    let end = start.checked_add(length)?;
    let mut properties = block.get(start..end)?.to_vec();
    if kind == 12 {
        properties = body_properties(&properties, motion);
    }
    let mut shape = block[end..].to_vec();
    let mut fields = Fields(&mut shape);
    let mut at = if arcs {
        fields.vertices(0, motion)?
    } else {
        fields.floats(0, motion)?
    };
    for _ in 0..holes {
        at = fields.floats(at, motion)?;
    }
    let mut out = block[..PROPERTIES].to_vec();
    out.extend_from_slice(&(properties.len() as u32).to_le_bytes());
    out.extend_from_slice(&properties);
    out.extend_from_slice(&shape);
    Some(out)
}

/// The model of a body has a place on the board and an angle of its own.
fn body_properties(record: &[u8], motion: &Motion) -> Vec<u8> {
    let p = Props::parse(record);
    let mut out = record.to_vec();
    let place = ["MODEL.2D.X", "MODEL.2D.Y"].map(|key| p.length(key).map(|v| f64::from(iu(v))));
    // The reader takes a missing one of a model from the part.
    let place = match place {
        [None, None] => None,
        [Some(x), Some(y)] => Some([x, y]),
        [x, y] if p.int("MODEL.MODELTYPE") == Some(1) => {
            Some([x.unwrap_or(motion.from[0]), y.unwrap_or(motion.from[1])])
        }
        _ => None,
    };
    if let Some(place) = place {
        let [x, y] = motion.point(place).map(f64::round);
        let nm = |v: f64| (v * 2.54).round() as i64;
        out = set_property(&out, "MODEL.2D.X", &mil(nm(x)));
        out = set_property(&out, "MODEL.2D.Y", &mil(nm(y)));
    }
    if motion.degrees == 0.0 {
        return out;
    }
    // The model is turned by ROTZ less 2D.ROTATION as seen from the side it is on.
    // Without the key it is on the side of its part.
    let turn = if p
        .int("BODYPROJECTION")
        .map_or(motion.bottom, |side| side == 1)
    {
        -motion.degrees
    } else {
        motion.degrees
    };
    let set = |key: &str, turn: f64| {
        let angle = normalize_degrees(p.float(key).unwrap_or(0.0) + turn);
        set_property(&out, key, &format!("{angle:.3}"))
    };
    if p.has("MODEL.3D.ROTZ") {
        set("MODEL.3D.ROTZ", turn)
    } else if p.has("MODEL.2D.ROTATION") {
        set("MODEL.2D.ROTATION", -turn)
    } else {
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// AT-ED-3.2
    #[test]
    fn an_odd_fill_turns_about_its_exact_centre() {
        let mut fill = [0; PLACE + 24];
        for (i, v) in [-3_i32, -1, 2, 6].into_iter().enumerate() {
            Fields(&mut fill)
                .set(PLACE + i * 4, &v.to_le_bytes())
                .unwrap();
        }
        let motion = Motion::new(Point::ZERO, Point::new(254, 0), 90.0, false);
        let mut moved = moved(6, &fill, false, &motion).unwrap();
        let fields = Fields(&mut moved);
        let corners = [0, 4, 8, 12].map(|i| fields.int(PLACE + i).unwrap());
        assert_eq!(corners, [95, -4, 100, 3]);
        assert_eq!(fields.float(PLACE + 16), Some(90.0));
    }

    #[test]
    fn turning_an_outline_keeps_fractions_of_an_internal_unit() {
        let mut outline = 1_i32.to_le_bytes().to_vec();
        outline.extend(3.25_f64.to_le_bytes());
        outline.extend(4.5_f64.to_le_bytes());
        let mut fields = Fields(&mut outline);
        let motion = Motion::new(Point::ZERO, Point::ZERO, 90.0, false);
        assert_eq!(fields.floats(0, &motion), Some(20));
        assert_eq!(fields.float(4), Some(-4.5));
        assert_eq!(fields.float(12), Some(3.25));
    }

    /// AT-ED-3.3
    #[test]
    fn a_model_without_all_its_keys_turns_with_its_part() {
        let part = Point::new(254_000, 0);
        let turned = |record: &str, bottom| {
            let motion = Motion::new(part, part, 90.0, bottom);
            let record = body_properties(record.as_bytes(), &motion);
            String::from_utf8(record).unwrap()
        };
        let angle = "MODEL.3D.ROTZ=30.000";
        assert_eq!(turned(angle, false), "MODEL.3D.ROTZ=120.000");
        assert_eq!(turned(angle, true), "MODEL.3D.ROTZ=300.000");
        let top = "BODYPROJECTION=0|MODEL.3D.ROTZ=30.000";
        assert!(turned(top, true).ends_with("ROTZ=120.000"));
        // The part is at 10 mil, and so is the model that does not say its X.
        assert_eq!(
            turned("MODEL.MODELTYPE=1|MODEL.2D.Y=5mil", false),
            "MODEL.MODELTYPE=1|MODEL.2D.Y=0mil|MODEL.2D.X=5mil"
        );
        assert_eq!(turned("MODEL.MODELTYPE=1", false), "MODEL.MODELTYPE=1");
    }
}
