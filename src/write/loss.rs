//! What a library cannot hold of an item: one [`Loss`] for each kind, with a code that a program can compare.

use std::collections::BTreeMap;

use ecad_model::Diagnostic;

/// One kind of thing that a library does not hold. Its code ends in `-not-written` when that is left out, and in
/// `-approximated` when something near it is there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Loss {
    what: &'static str,
    code: &'static str,
}

/// How often each kind was lost, for one item of a library.
#[derive(Debug, Clone, Default)]
pub(crate) struct Losses(BTreeMap<Loss, usize>);

impl Losses {
    pub(crate) fn add(&mut self, loss: Loss, n: usize) {
        if n > 0 {
            *self.0.entry(loss).or_default() += n;
        }
    }

    pub(crate) fn has(&self, any: &[Loss]) -> bool {
        any.iter().any(|loss| self.0.contains_key(loss))
    }

    pub(crate) fn count(&self, loss: Loss) -> usize {
        self.0.get(&loss).copied().unwrap_or(0)
    }

    /// One warning for each kind.
    pub(crate) fn diagnostics<'a>(
        &'a self,
        item: &'a str,
    ) -> impl Iterator<Item = Diagnostic> + 'a {
        self.0.iter().map(move |(loss, n)| {
            let message = format!("{item}: {n} {} not written", loss.what);
            Diagnostic::warning(loss.code, message)
                .about(item)
                .times(u32::try_from(*n).unwrap_or(u32::MAX))
        })
    }
}

pub(super) const TOO_FAR: Loss = Loss {
    what: "item(s) more than 5.4 m from the origin, where Altium's coordinates end,",
    code: "altium.lib.out-of-range-not-written",
};
pub(super) const NO_ANGLE: Loss = Loss {
    what: "angle(s) that are not numbers",
    code: "altium.lib.angle-not-written",
};
pub(super) const LAYER_SHARED: Loss = Loss {
    what: "own layer(s) of drawings on a mechanical layer that holds the assembly or courtyard here (joined with it)",
    code: "altium.lib.layer-approximated",
};
pub(super) const LAYER_ROLE: Loss = Loss {
    what: "assembly or courtyard role(s) of drawings (on a mechanical layer without one)",
    code: "altium.lib.layer-role-not-written",
};
pub(super) const LAYER_USED: Loss = Loss {
    what: "layer name(s) and kind(s), of mechanical layers that are something else in this library, were",
    code: "altium.lib.layer-approximated",
};
pub(super) const REGION_LAYER: Loss = Loss {
    what: "region(s) on layers Altium libraries have no slot for",
    code: "altium.lib.layer-not-written",
};
pub(super) const REGION_HOLES: Loss = Loss {
    what: "region(s) with more than 65535 holes",
    code: "altium.lib.region-not-written",
};
pub(super) const KEEPOUT_PARTS: Loss = Loss {
    what: "restriction(s) of footprints in keep-outs",
    code: "altium.lib.keepout-rule-not-written",
};
pub(super) const KEEPOUT_EMPTY: Loss = Loss {
    what: "keep-out(s) that restrict nothing",
    code: "altium.lib.keepout-not-written",
};
pub(super) const CLEARING: Loss = Loss {
    what: "graphic(s) that clear what is under them",
    code: "altium.lib.drawing-not-written",
};
pub(super) const GRAPHIC_LAYER: Loss = Loss {
    what: "graphic(s) on layers Altium libraries have no slot for",
    code: "altium.lib.layer-not-written",
};
pub(super) const DASH: Loss = Loss {
    what: "dash style(s) (drawn as solid lines)",
    code: "altium.lib.dash-approximated",
};
pub(super) const ELLIPSE: Loss = Loss {
    what: "ellipse(s)",
    code: "altium.lib.drawing-not-written",
};
pub(super) const PAD_ANGLE: Loss = Loss {
    what: "angle(s) of pads that are not numbers (0 is)",
    code: "altium.lib.angle-approximated",
};
pub(super) const PAD_HOLE: Loss = Loss {
    what: "hole(s) of pads without copper or on one side",
    code: "altium.lib.hole-not-written",
};
pub(super) const NET_TIES: Loss = Loss {
    what: "group(s) of pads in a net tie (it joins all pads)",
    code: "altium.lib.net-tie-approximated",
};
pub(super) const PAD_INNER: Loss = Loss {
    what: "pad(s) on inner layers that are planes or no layers in this library",
    code: "altium.lib.pad-not-written",
};
pub(super) const JUMPER: Loss = Loss {
    what: "jumper group(s) without distinct available pads or a free number",
    code: "altium.lib.jumper-not-written",
};
pub(super) const PAD_SPAN: Loss = Loss {
    what: "through pad(s) with copper on some layers only (written on all)",
    code: "altium.lib.pad-layers-approximated",
};
pub(super) const PAD_FACES: Loss = Loss {
    what: "pad(s) with a different shape per layer (top shape written)",
    code: "altium.lib.pad-layers-approximated",
};
pub(super) const PAD_NARROW: Loss = Loss {
    what: "pad(s) of a shape too narrow to hold one of Altium's",
    code: "altium.lib.pad-not-written",
};
pub(super) const PASTE_MARGINS: Loss = Loss {
    what: "different paste margin(s) for width and height (one used for both)",
    code: "altium.lib.paste-margin-approximated",
};
pub(super) const BODY_PLACED: Loss = Loss {
    what: "extruded 3D body(ies) with a placement of their own",
    code: "altium.lib.model-not-written",
};
pub(super) const BODY_EMPTY: Loss = Loss {
    what: "extruded 3D body(ies) without an area",
    code: "altium.lib.model-not-written",
};
pub(super) const MODEL_HIDDEN: Loss = Loss {
    what: "hidden state(s) of 3D models (written as shown)",
    code: "altium.lib.model-hidden-not-written",
};
pub(super) const MODEL_KIND: Loss = Loss {
    what: "3D model(s) that are neither embedded STEP files nor extruded outlines",
    code: "altium.lib.model-not-written",
};
pub(super) const MODEL_SCALE: Loss = Loss {
    what: "3D model scale(s) (written at full size)",
    code: "altium.lib.model-scale-not-written",
};
pub(super) const MODEL_ANGLE: Loss = Loss {
    what: "angle(s) or opacities of 3D models that are not numbers",
    code: "altium.lib.angle-approximated",
};
pub(super) const PART_PLACED: Loss = Loss {
    what: "component placement(s) other than the origin (items stay where they are)",
    code: "altium.lib.placement-not-written",
};
pub(super) const DESCRIPTION: Loss = Loss {
    what: "character(s) that end a field, in the description, (spaces are)",
    code: "altium.lib.separator-approximated",
};
pub(super) const HOLES: Loss = Loss {
    what: "hole(s) outside pads that are plated or end inside the board",
    code: "altium.lib.hole-not-written",
};
pub(super) const NETS: Loss = Loss {
    what: "net name(s) of items",
    code: "altium.lib.net-not-written",
};
pub(super) const COMPONENTS: Loss = Loss {
    what: "component(s) after the first (their names and models)",
    code: "altium.lib.component-not-written",
};
pub(super) const OUTLINES: Loss = Loss {
    what: "board outline(s)",
    code: "altium.lib.outline-not-written",
};
pub(super) const SEPARATORS: Loss = Loss {
    what: "bar(s), line breaks and such in values, which would end them (spaces are)",
    code: "altium.lib.separator-approximated",
};
pub(super) const UNPOPULATED: Loss = Loss {
    what: "\"do not populate\" mark(s)",
    code: "altium.lib.do-not-populate-not-written",
};
pub(super) const CUSTOM_PROPERTIES: Loss = Loss {
    what: "custom properties of symbols and pins",
    code: "altium.lib.custom-property-not-written",
};
pub(super) const IMAGES: Loss = Loss {
    what: "image(s)",
    code: "altium.lib.image-not-written",
};
pub(super) const TEXT_BOXES: Loss = Loss {
    what: "text box(es)",
    code: "altium.lib.text-box-not-written",
};
pub(super) const SYMBOL_PLACED: Loss = Loss {
    what: "placement(s) other than the origin (items stay where they are)",
    code: "altium.lib.placement-not-written",
};
pub(super) const LINE_BREAKS: Loss = Loss {
    what: "line break(s) in texts",
    code: "altium.lib.line-break-approximated",
};
pub(super) const MAP_ALONE: Loss = Loss {
    what: "pin to pad map(s) without a footprint",
    code: "altium.lib.pad-map-not-written",
};
pub(super) const MAP_SHARED: Loss = Loss {
    what: "pad map(s) of pins that share a number",
    code: "altium.lib.pad-map-not-written",
};
pub(super) const FIELD_REPEATED: Loss = Loss {
    what: "field(s) with the name of another one",
    code: "altium.lib.field-not-written",
};
pub(super) const FIELD_RESERVED: Loss = Loss {
    what: "field(s) with a name Altium reserves (Designator, Comment)",
    code: "altium.lib.field-not-written",
};
pub(super) const TURNED: Loss = Loss {
    what: "angle(s) between quarter turns (the nearest one is)",
    code: "altium.lib.angle-approximated",
};
pub(super) const POLYGON_HOLES: Loss = Loss {
    what: "polygon hole(s)",
    code: "altium.lib.polygon-hole-not-written",
};
pub(super) const ARC_ANGLE: Loss = Loss {
    what: "arc(s) with an angle that is not a number",
    code: "altium.lib.drawing-not-written",
};
pub(super) const OPEN_FILL: Loss = Loss {
    what: "fill(s) of open shapes",
    code: "altium.lib.fill-not-written",
};
pub(super) const CURVE_DASH: Loss = Loss {
    what: "dash style(s) of curves and polygons",
    code: "altium.lib.dash-approximated",
};
pub(super) const LINE_ENDINGS: Loss = Loss {
    what: "line ending(s)",
    code: "altium.lib.line-ending-not-written",
};
pub(super) const OPACITY: Loss = Loss {
    what: "fill opacity value(s) other than none, half and full (the nearest is)",
    code: "altium.lib.opacity-approximated",
};
pub(super) const PIN_TYPE: Loss = Loss {
    what: "pin type(s) Altium does not have (passive is)",
    code: "altium.lib.pin-type-approximated",
};
pub(super) const FIELD_LOOK: Loss = Loss {
    what: "change(s) to the place or look of a field",
    code: "altium.lib.field-look-not-written",
};
pub(super) const PIN_LOOK: Loss = Loss {
    what: "change(s) to a pin's text size, name place or decoration width",
    code: "altium.lib.pin-look-not-written",
};
pub(super) const INVISIBLE: Loss = Loss {
    what: "drawing(s) without an outline or a fill",
    code: "altium.lib.drawing-not-written",
};
pub(super) const FIELD_ALONE: Loss = Loss {
    what: "field text(s) that changed without their property",
    code: "altium.lib.field-not-written",
};
pub(super) const SYMBOL_MOVED: Loss = Loss {
    what: "placement(s) other than the origin",
    code: "altium.lib.placement-not-written",
};
pub(super) const OTHER_FOOTPRINTS: Loss = Loss {
    what: "removal(s) of the symbol's other footprints (the next one is current)",
    code: "altium.lib.footprint-removal-not-written",
};
pub(super) const FOOTPRINTS_ALONE: Loss = Loss {
    what: "other footprint(s) of a symbol that has none of its own",
    code: "altium.lib.alternate-footprint-not-written",
};
pub(super) const ATTRIBUTES: Loss = Loss {
    what: "component change(s) other than name, description, height and models",
    code: "altium.lib.attribute-not-written",
};
pub(super) const PAD_NO_PLACE: Loss = Loss {
    what: "pad change(s) Altium has no place for",
    code: "altium.lib.pad-change-not-written",
};
pub(super) const DRAWINGS_GONE: Loss = Loss {
    what: "drawing(s) that do not read back",
    code: "altium.lib.drawing-not-written",
};
pub(super) const PADS_DIFFER: Loss = Loss {
    what: "pad change(s) that read back differently",
    code: "altium.lib.change-approximated",
};
pub(super) const HEIGHT_DIFFERS: Loss = Loss {
    what: "height change(s) that read back differently",
    code: "altium.lib.change-approximated",
};
pub(super) const MODELS_DIFFER: Loss = Loss {
    what: "3D model change(s) that read back differently",
    code: "altium.lib.change-approximated",
};
pub(super) const PINS_DIFFER: Loss = Loss {
    what: "pin change(s) that read back differently",
    code: "altium.lib.change-approximated",
};
pub(super) const RECTANGLES_DIFFER: Loss = Loss {
    what: "rectangle change(s) that read back differently",
    code: "altium.lib.change-approximated",
};
pub(super) const DESIGNATOR_DIFFERS: Loss = Loss {
    what: "designator change(s) that read back differently",
    code: "altium.lib.change-approximated",
};
pub(super) const VALUE_DIFFERS: Loss = Loss {
    what: "value change(s) that read back differently",
    code: "altium.lib.change-approximated",
};
pub(super) const PROPERTIES_DIFFER: Loss = Loss {
    what: "property change(s) that read back differently",
    code: "altium.lib.change-approximated",
};
pub(super) const FOOTPRINT_DIFFERS: Loss = Loss {
    what: "footprint change(s) that read back differently",
    code: "altium.lib.change-approximated",
};
pub(super) const FLAGS_DIFFER: Loss = Loss {
    what: "change(s) of the BOM and board flags that read back differently",
    code: "altium.lib.change-approximated",
};
pub(super) const OPENINGS: Loss = Loss {
    what: "mask or paste opening(s) that Altium's pads cannot have",
    code: "altium.lib.opening-not-written",
};
pub(super) const VIA_BLIND: Loss = Loss {
    what: "blind or buried via(s)",
    code: "altium.lib.via-not-written",
};
pub(super) const VIA_PROTECTION: Loss = Loss {
    what: "protection(s) of vias (fill, cap, plug or cover)",
    code: "altium.lib.via-protection-not-written",
};
pub(super) const TEXT_LAYER: Loss = Loss {
    what: "text(s) on layers Altium libraries have no slot for",
    code: "altium.lib.text-not-written",
};
pub(super) const TEXT_HIDDEN: Loss = Loss {
    what: "hidden text(s)",
    code: "altium.lib.text-not-written",
};
pub(super) const TEXT_KNOCKOUT: Loss = Loss {
    what: "knockout(s) of texts in the stroke font (written plain)",
    code: "altium.lib.text-approximated",
};
pub(super) const TEXT_PLACE: Loss = Loss {
    what: "exact place(s) of texts that are not anchored at the lower left (the size of their letters is estimated)",
    code: "altium.lib.text-approximated",
};
