//! Footprints with one component, in nanometres.

use ecad_model::board::{Board, Component, Graphic, Pad};
use ecad_model::geometry::{Shape, Size, Stroke};
use ecad_model::layer::{Layer, LayerSpan};

/// One millimetre in model coordinates.
pub const MM: i64 = 1_000_000;

/// A library board whose pads and artwork refer to component zero.
#[allow(dead_code, reason = "some tests need only individual primitives")]
pub fn footprint(name: &str, pads: Vec<Pad>) -> Board {
    Board {
        components: vec![Component {
            footprint: name.into(),
            ..Component::default()
        }],
        pads,
        ..Board::default()
    }
}

/// A round top copper pad without mask or paste openings.
#[allow(dead_code, reason = "some footprints have drawings only")]
pub fn copper_pad(number: &str) -> Pad {
    Pad {
        component: Some(0),
        number: number.into(),
        size: Size::new(MM, MM),
        copper: Some(LayerSpan {
            from: Layer::TOP_COPPER,
            to: Layer::TOP_COPPER,
        }),
        ..Pad::default()
    }
}

/// A surface pad with a two-mil mask expansion.
#[allow(dead_code, reason = "some tests need bare copper only")]
pub fn smd(number: &str) -> Pad {
    Pad {
        mask: [true, false],
        paste: [true, false],
        mask_margin: Some(50_800),
        paste_margin: Some(0),
        ..copper_pad(number)
    }
}

/// Unfilled footprint artwork with a 0.1 mm stroke.
pub fn drawing(layer: Layer, shape: Shape) -> Graphic {
    let stroke = Stroke {
        width: MM / 10,
        ..Stroke::default()
    };
    Graphic {
        component: Some(0),
        ..Graphic::new(layer, shape, stroke)
    }
}
