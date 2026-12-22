//! The Altium 2D layer palette follows native electrical and mechanical IDs.
//! A plane may occupy any position in the physical stack. Its display colour
//! is independent of both that position and the board's 3D coating material.

use ecad_model::geometry::Color;
use std::collections::HashMap;

use super::{Props, appearance::color, layer_rows, legacy};

/// Altium Designer 23 display defaults, in RGB. Only the first four signal
/// mid-layers have dedicated colours. The remaining signal slots cycle.
fn standard(id: u8) -> Option<Color> {
    let rgb: u32 =
        match id {
            legacy::TOP => 0xff_00_00,
            legacy::BOTTOM => 0x00_00_ff,
            2 => 0xbc_8e_00,
            3 => 0x70_db_fa,
            4 => 0x00_cc_66,
            5 => 0x99_66_ff,
            6..=31 => [
                0x00_ff_ff, 0x80_00_80, 0xff_00_ff, 0x80_80_00, 0xff_ff_00, 0x80_80_80, 0xff_ff_ff,
                0x80_00_80, 0x00_80_80, 0xc0_c0_c0, 0x80_00_00, 0x00_80_00, 0x00_ff_00, 0x00_00_80,
            ][usize::from(id - 6) % 14],
            legacy::TOP_OVERLAY => 0xff_ff_00,
            legacy::BOTTOM_OVERLAY => 0x80_80_00,
            legacy::TOP_PASTE => 0x80_80_80,
            legacy::BOTTOM_PASTE | legacy::DRILL_GUIDE => 0x80_00_00,
            legacy::TOP_SOLDER => 0x80_00_80,
            legacy::BOTTOM_SOLDER | legacy::KEEP_OUT => 0xff_00_ff,
            legacy::PLANE1..=legacy::PLANE16 => [0x00_80_00, 0x80_00_00, 0x80_00_80, 0x00_80_80]
                [usize::from(id - legacy::PLANE1) % 4],
            legacy::MECH16 => 0,
            legacy::MECH1..=71 => [0xff_00_ff, 0x80_00_80, 0x00_80_00, 0x80_80_00]
                [usize::from(id - legacy::MECH1) % 4],
            legacy::DRILL_DRAWING => 0xff_00_2a,
            _ => return None,
        };
    Some(Color::rgb((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8))
}

fn config_key(id: u8) -> String {
    match id {
        legacy::TOP => "TOPLAYER",
        legacy::BOTTOM => "BOTTOMLAYER",
        2..=31 => return format!("MIDLAYER{}", id - 1),
        legacy::TOP_OVERLAY => "TOPOVERLAY",
        legacy::BOTTOM_OVERLAY => "BOTTOMOVERLAY",
        legacy::TOP_PASTE => "TOPPASTE",
        legacy::BOTTOM_PASTE => "BOTTOMPASTE",
        legacy::TOP_SOLDER => "TOPSOLDER",
        legacy::BOTTOM_SOLDER => "BOTTOMSOLDER",
        legacy::PLANE1..=legacy::PLANE16 => {
            return format!("INTERNALPLANE{}", id - legacy::PLANE1 + 1);
        }
        legacy::DRILL_GUIDE => "DRILLGUIDE",
        legacy::DRILL_DRAWING => "DRILLDRAWING",
        legacy::KEEP_OUT => "KEEPOUTLAYER",
        legacy::MECH1..=legacy::MECH16 => return format!("MECHANICAL{}", id - legacy::MECH1 + 1),
        _ => return String::new(),
    }
    .to_owned()
}

pub(super) struct Palette<'a> {
    props: &'a Props,
    view: HashMap<String, Color>,
    cache: HashMap<i64, Color>,
}

fn explicit(props: &Props, prefix: &str) -> Option<Color> {
    ["LAYERCOLOR", "DISPLAYCOLOR", "COLOR"]
        .iter()
        .find_map(|key| props.get(&format!("{prefix}{key}")).and_then(color))
}

impl<'a> Palette<'a> {
    pub(super) fn new(props: &'a Props) -> Self {
        // 2D view records can be very large. Keep just the layer colours.
        let mut view = HashMap::new();
        for field in props.str("2DCONFIGURATION").split('`') {
            if let Some((name, value)) = field.split_once('=')
                && let Some(key) = name.to_ascii_uppercase().strip_prefix("CFG2D.LAYERCOLOR.")
                && let Some(rgb) = color(value)
            {
                view.insert(key.to_owned(), rgb);
            }
        }
        let mut cache = HashMap::new();
        // A layer id can occur twice: the last row counts, whatever the order of the map. Files
        // without the cache keep the colours of mechanical layers in their version 8 stack.
        for (family, suffix) in [("V9_CACHE_LAYER", "_"), ("LAYER_V8_", "")] {
            if !cache.is_empty() {
                break;
            }
            for (i, id) in layer_rows(props, family, &format!("{suffix}LAYERID")) {
                if let Some(rgb) = explicit(props, &format!("{family}{i}{suffix}")) {
                    cache.insert(id, rgb);
                }
            }
        }
        Self { props, view, cache }
    }

    pub(super) fn layer(&self, legacy: u8, source: Option<(&str, i64)>) -> Option<Color> {
        let key = config_key(legacy);
        self.view
            .get(&key)
            .copied()
            .or_else(|| {
                self.props
                    .get(&format!("CFG2D.LAYERCOLOR.{key}"))
                    .and_then(color)
            })
            .or_else(|| {
                source.and_then(|(prefix, id)| {
                    explicit(self.props, prefix).or_else(|| self.cache.get(&id).copied())
                })
            })
            .or_else(|| {
                self.props
                    .get(&format!("LAYER{legacy}COLOR"))
                    .and_then(color)
            })
            .or_else(|| standard(legacy))
    }

    pub(super) fn mechanical(&self, number: u8, native: i64) -> Option<Color> {
        self.view
            .get(&format!("MECHANICAL{number}"))
            .copied()
            .or_else(|| self.cache.get(&native).copied())
            .or_else(|| {
                (1..=16)
                    .contains(&number)
                    .then(|| self.layer(legacy::MECH1 + number - 1, None))
                    .flatten()
            })
    }
}
