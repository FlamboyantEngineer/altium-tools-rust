//! Reading and changing the stack-up of a board file (AT-PCB-3, AT-ED-7).
#![cfg(feature = "edit")]

mod fixture;
mod streams;

use std::collections::BTreeMap;

use altium_tools::edit::{
    BoardBytes, BoardFile, EditError, STACKUP, StackupChanged, change_stackup, read_board,
    stackup_support,
};
use ecad_model::Board;
use ecad_model::board::Track;
use ecad_model::geometry::Color;
use ecad_model::layer::{Layer, Side, StackEntry, StackMaterial};
use ecad_model::stackup::{
    DielectricKind, DielectricModel, MaterialProperties, StackLayer, Stackup, SurfaceFinish,
    ViaKind,
};

const NAME: &str = "simple.PcbDoc";
const TOP: usize = 3;
const CORE: usize = 4;

/// A document of the Layer Stack Manager for the sample, with things that this crate does not know.
const DOCUMENT: &str = r#"?<StackupDocument Version="2.1.0.0" xmlns="http://altium.com/ns/LayerStackManager">
  <Stackup Type="Standard" ViaPlatingThickness="0.018mm">
    <Stacks>
      <Stack Id="77b92037-7516-4977-a58b-9c054e2534ed" Name="Board Layer Stack" IsSymmetric="True">
        <Layers>
          <Layer Id="449d52eb-9f2f-49bc-afdb-7f327dd8a7ee" TypeId="7b384237-13d8-4318-8bcb-accd8d9a51e7" Name="Top Solder">
            <Properties />
          </Layer>
          <Layer Id="b5102bb3-15b3-46aa-9cac-cf98cac63061" TypeId="b0827674-798c-4cf8-807c-8e6c2a11c145" Name="Top Surface Finish">
            <Properties>
              <Property Name="Process" Type="EntityReference">acc50a7a-1951-4d1a-9846-b4efa797050e:HASL</Property>
              <Property Name="Thickness" Type="LengthValue">0.02mm</Property>
            </Properties>
          </Layer>
          <Layer Id="2f727eb5-ef70-4f52-8f49-475d5080e54a" TypeId="f4eccd87-2cfb-4f37-be50-4f3a272b4d01" Name="Top Layer">
            <Properties>
              <Property Name="Thickness" Type="LengthValue">1.4mil</Property>
              <Property Name="Weight" Type="String">1oz</Property>
              <Property Name="Process" Type="String">ED</Property>
              <Property Name="Future" Type="Int32">7</Property>
            </Properties>
          </Layer>
          <Layer Id="3a228261-92b2-4f97-838c-5212935422c8" TypeId="136c62ef-1fa6-4897-ae71-7e797b632b92" Name="Dielectric 1">
            <Properties>
              <Property Name="Thickness" Type="LengthValue">12.6mil</Property>
              <Property Name="Material" Type="EntityReference">fa438399-a2d4-4266-9bdb-11edbd12ed02:FR-4</Property>
              <Property Name="DielectricConstant" Type="DimensionlessValue">4.8</Property>
              <Property Name="Material.GlassTransTemp" Type="TemperatureValue">356F</Property>
              <Property Name="Material.Manufacturer" Type="String">Smith &amp; Sons</Property>
            </Properties>
          </Layer>
          <Layer Id="e383a728-586d-4068-a957-577adf045252" TypeId="f4eccd87-2cfb-4f37-be50-4f3a272b4d01" Name="Bottom Layer" />
        </Layers>
        <ViaSpans>
          <ViaSpan Id="9cdc04c0-98d7-4139-a0d1-d85194fb5e05" AutoName="Thru 1:2" Type="ThruVia" StartLayerId="2f727eb5-ef70-4f52-8f49-475d5080e54a" StopLayerId="e383a728-586d-4068-a957-577adf045252" />
        </ViaSpans>
      </Stack>
    </Stacks>
  </Stackup>
</StackupDocument>"#;

fn sample() -> Vec<u8> {
    std::fs::read("tests/samples/simple.PcbDoc").unwrap()
}

const DATA: &str = "/Board6/Data";

/// The text of the board's own record.
fn record(bytes: &[u8]) -> String {
    let data = streams::stream(bytes, DATA);
    let end = 4 + u32::from_le_bytes(data[..4].try_into().unwrap()) as usize;
    let text = data[4..end].split(|b| *b == 0).next().unwrap();
    text.iter().map(|b| char::from(*b)).collect()
}

/// The sample with another text of the board's own record.
fn with_record(change: impl Fn(String) -> String) -> Vec<u8> {
    let bytes = sample();
    let text: Vec<u8> = change(record(&bytes))
        .chars()
        .map(|c| u8::try_from(c).unwrap())
        .collect();
    let mut data = u32::try_from(text.len() + 1)
        .unwrap()
        .to_le_bytes()
        .to_vec();
    data.extend(text);
    data.push(0);
    streams::with_stream(&bytes, DATA, &data)
}

const DIGITS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn with_document(document: &str) -> Vec<u8> {
    let packed = miniz_oxide::deflate::compress_to_vec_zlib(document.as_bytes(), 6);
    let mut text = String::new();
    for group in packed.chunks(3) {
        let byte = |i: usize| u32::from(group.get(i).copied().unwrap_or(0));
        let bits = byte(0) << 16 | byte(1) << 8 | byte(2);
        for i in 0..4 {
            let digit = DIGITS[(bits >> (18 - 6 * i) & 63) as usize];
            text.push(if i > group.len() {
                '='
            } else {
                char::from(digit)
            });
        }
    }
    with_record(|record| format!("{record}|V9_STACKCUSTOMDATA={text}"))
}

fn document(bytes: &[u8]) -> String {
    let record = record(bytes);
    let text = record.split("|V9_STACKCUSTOMDATA=").nth(1).unwrap();
    let (mut bits, mut count, mut packed) = (0_u32, 0, Vec::new());
    for b in text
        .split('|')
        .next()
        .unwrap()
        .trim_end_matches('=')
        .bytes()
    {
        let digit = DIGITS.iter().position(|d| *d == b).unwrap();
        bits = bits << 6 | u32::try_from(digit).unwrap();
        count += 6;
        if count >= 8 {
            count -= 8;
            packed.push((bits >> count & 0xFF) as u8);
        }
    }
    let text = miniz_oxide::inflate::decompress_to_vec_zlib(&packed).unwrap();
    String::from_utf8(text).unwrap()
}

fn board(bytes: &[u8]) -> Board {
    read_board(NAME, bytes).unwrap().board
}

fn change(bytes: &[u8], edit: impl FnOnce(&mut Stackup)) -> StackupChanged {
    let mut stack = board(bytes).stack();
    edit(&mut stack);
    change_stackup(NAME, bytes, &stack).unwrap()
}

fn messages(changed: &StackupChanged) -> Vec<&str> {
    let all = changed.diagnostics.iter();
    all.map(|d| d.message.as_str()).collect()
}

fn refused(bytes: &[u8], edit: impl FnOnce(&mut Stackup)) -> String {
    let mut stack = board(bytes).stack();
    edit(&mut stack);
    match change_stackup(NAME, bytes, &stack) {
        Err(EditError::Unsupported(why)) => why,
        other => panic!("not refused: {:?}", other.map(|c| c.diagnostics)),
    }
}

fn layer(name: &str, material: StackMaterial, thickness: i64) -> StackLayer {
    let mut entry = StackEntry {
        name: name.to_owned(),
        material,
        thickness,
        ..StackEntry::default()
    };
    if material == StackMaterial::Dielectric {
        entry.kind = Some(DielectricKind::Prepreg);
        entry.substance = "PP-006".to_owned();
        entry.dielectric_constant = Some(4.1);
    }
    StackLayer { was: None, entry }
}

/// Two more copper layers under the top one.
fn four_layers(stack: &mut Stackup) {
    let new = [
        layer("Prepreg A", StackMaterial::Dielectric, 100_000),
        layer("Ground", StackMaterial::Copper, 17_500),
        layer("Prepreg B", StackMaterial::Dielectric, 200_000),
        layer("Power", StackMaterial::Copper, 17_500),
    ];
    stack.layers.splice(CORE..CORE, new);
}

/// AT-ED-7.1: a stack without changes gives the same bytes.
#[test]
fn the_same_stack_changes_nothing() {
    for bytes in [sample(), with_document(DOCUMENT)] {
        let changed = change(&bytes, |_| {});
        assert!(changed.bytes == bytes);
        assert_eq!(messages(&changed), [""; 0]);
    }
}

/// AT-ED-7.1, AT-ED-7.2: values change in every form that the file has, and nothing else does.
#[test]
fn values_change_in_all_forms_of_the_stack() {
    let bytes = sample();
    let changed = change(&bytes, |stack| {
        stack.layers[TOP].entry.thickness = 70_000;
        let core = &mut stack.layers[CORE].entry;
        core.name = "Kern µ".to_owned();
        core.thickness = 1_000_000;
        core.dielectric_constant = Some(3.66);
        core.loss_tangent = Some(0.0037);
        core.substance = "RO4350B Ω".to_owned();
    });
    let (before, after) = (record(&bytes), record(&changed.bytes));
    for text in [
        "|V9_STACK_LAYER3_COPTHICK=2.7559mil|",
        "|LAYER_V8_3COPTHICK=2.7559mil|",
        "|LAYER1COPTHICK=2.7559mil|",
        "|V9_STACK_LAYER4_DIELHEIGHT=39.3701mil|",
        "|V9_STACK_LAYER4_DIELCONST=3.660|",
        "|V9_STACK_LAYER4_DIELLOSSTANGENT=0.0037|",
        "|LAYER_V8_4DIELHEIGHT=39.3701mil|",
        "|LAYER1DIELHEIGHT=39.3701mil|",
        "|LAYER1DIELCONST=3.660|",
    ] {
        assert!(!before.contains(text), "{text}");
        assert!(after.contains(text), "{text}");
    }
    let stack = board(&changed.bytes).stack();
    let core = &stack.layers[CORE].entry;
    assert_eq!(
        (core.name.as_str(), core.substance.as_str()),
        ("Kern µ", "RO4350B Ω")
    );
    assert_eq!(
        (core.dielectric_constant, core.loss_tangent),
        (Some(3.66), Some(0.0037))
    );

    let kept = |text: &str| -> Vec<String> {
        let stack = |f: &&str| {
            let f = f.trim_start_matches("%UTF8%");
            !["V9_STACK_LAYER", "V9_CACHE_LAYER", "LAYER_V8_", "LAYER1"]
                .iter()
                .any(|s| f.starts_with(s))
        };
        text.split('|').filter(stack).map(str::to_owned).collect()
    };
    assert_eq!(kept(&before), kept(&after));
    let untouched = |bytes: &[u8]| {
        streams::all(bytes)
            .into_iter()
            .filter(|(path, _)| path != DATA)
            .collect::<BTreeMap<_, _>>()
    };
    assert_eq!(untouched(&bytes), untouched(&changed.bytes));
}

/// AT-ED-7.2
#[test]
fn a_board_row_keeps_the_unit_that_the_reader_recognised() {
    let key = "V9_STACK_LAYER3_COPTHICK=";
    let bytes = with_record(|text| {
        let (head, rest) = text.split_once(key).unwrap();
        let (_, tail) = rest.split_once('|').unwrap();
        format!("{head}{key}3.5E-2 MM|{tail}")
    });
    let changed = change(&bytes, |stack| stack.layers[TOP].entry.thickness = 70_000);
    assert!(record(&changed.bytes).contains("|V9_STACK_LAYER3_COPTHICK=0.07MM|"));
    assert_eq!(changed.stack.layers[TOP].entry.thickness, 70_000);
}

/// AT-ED-7.1, AT-ED-7.2: a repeated field is edited where the reader gets its value.
#[test]
fn repeated_keys_and_decimal_layer_ids_still_identify_the_active_row() {
    let bytes = with_record(|text| {
        text.replace(
            "V9_STACK_LAYER3_LAYERID=16777217|",
            "V9_STACK_LAYER3_LAYERID=16777217.0|",
        )
        .replace(
            "V9_STACK_LAYER3_COPTHICK=1.4mil|",
            "V9_STACK_LAYER3_COPTHICK=1.4mil|v9_stack_layer3_copthick=0.04mm| v9_stack_layer3_copthick=0.07mm|",
        )
    });
    assert_eq!(board(&bytes).stack().layers[TOP].entry.thickness, 40_000);
    let changed = change(&bytes, |stack| stack.layers[TOP].entry.thickness = 70_000);
    let after = record(&changed.bytes);
    assert!(after.contains("|V9_STACK_LAYER3_LAYERID=16777217.0|"));
    assert!(after.contains("|V9_STACK_LAYER3_COPTHICK=1.4mil|V9_STACK_LAYER3_COPTHICK=0.07mm|"));
    assert!(after.contains("| v9_stack_layer3_copthick=0.07mm|"));
    assert_eq!(changed.stack.layers[TOP].entry.thickness, 70_000);
}

/// AT-ED-7.2, AT-ED-7.4: a numbered Unicode name follows its layer and cannot shadow an edit.
#[test]
fn unicode_twins_move_with_their_rows_and_retire_on_rename() {
    let bytes = with_record(|text| format!("{text}|UNICODE__V9_STACK_LAYER4_NAME=937,49|"));
    assert_eq!(board(&bytes).stack().layers[CORE].entry.name, "Ω1");
    let added = change(&bytes, four_layers);
    assert!(record(&added.bytes).contains("|UNICODE__V9_STACK_LAYER8_NAME=937,49|"));
    let renamed = change(&added.bytes, |stack| {
        stack.layers[CORE + 4].entry.name = "Ω2".into();
    });
    assert_eq!(renamed.stack.layers[CORE + 4].entry.name, "Ω2");
    assert!(!record(&renamed.bytes).contains("UNICODE__V9_STACK_LAYER8_NAME="));
}

/// AT-ED-7.5: the next cache row cannot wrap back to zero.
#[test]
fn adding_rows_to_an_exhausted_layer_cache_is_refused() {
    let bytes = with_record(|text| {
        let text = text.replace("V9_CACHE_LAYER", "OLD_CACHE_LAYER");
        format!("{text}|V9_CACHE_LAYER{}_LAYERID=16777217|", usize::MAX)
    });
    assert!(refused(&bytes, four_layers).contains("layer cache"));
}

/// AT-PCB-3.13, AT-PCB-3.14: the document of the Layer Stack Manager adds what the rows do not have.
#[test]
fn the_document_gives_materials_finish_and_via_spans() {
    let stack = board(&with_document(DOCUMENT)).stack();
    let core = &stack.layers[CORE].entry;
    assert_eq!(core.kind, Some(DielectricKind::Core));
    assert_eq!(core.substance, "FR-4");
    assert_eq!(core.properties.glass_transition_c, Some(180.0));
    assert_eq!(
        core.properties.manufacturer.as_deref(),
        Some("Smith & Sons")
    );
    assert_eq!(
        stack.layers[TOP].entry.properties.process.as_deref(),
        Some("ED")
    );
    let finish = stack.finish[0].as_ref().unwrap();
    assert_eq!(
        (finish.name.as_str(), finish.thickness),
        ("HASL", Some(20_000))
    );
    assert_eq!(stack.finish[1], None);
    assert_eq!(stack.plating.hole_wall, Some(18_000));
    assert_eq!(stack.via_spans.len(), 1);
    assert_eq!(stack.via_spans[0].kind, ViaKind::Through);
}

/// AT-PCB-3.14
#[test]
fn a_bad_finish_thickness_leaves_the_rest_of_the_stack_readable() {
    let text = DOCUMENT
        .replace("0.02mm", "-10000000000m")
        .replace("0.018mm", "1.8e-5m");
    let stack = board(&with_document(&text)).stack();
    let finish = stack.finish[0].as_ref().unwrap();
    assert_eq!(finish.name, "HASL");
    assert_eq!(finish.thickness, None);
    assert_eq!(stack.plating.hole_wall, Some(18_000));
}

/// AT-ED-7.2, AT-ED-7.3
#[test]
fn edited_stack_lengths_keep_their_units_after_an_exponent() {
    let text = DOCUMENT
        .replace("0.018mm", "1.8e-5m")
        .replace("0.02mm", "2e1 μm")
        .replace("1.4mil", "3.556E4nm");
    let changed = change(&with_document(&text), |stack| {
        stack.layers[TOP].entry.thickness = 70_000;
        stack.finish[0].as_mut().unwrap().thickness = Some(5_000);
        stack.plating.hole_wall = Some(25_000);
    });
    let text = document(&changed.bytes);
    assert!(text.contains(r#"ViaPlatingThickness="0.000025m""#));
    assert!(text.contains(">5μm<"));
    assert!(text.contains(">70000nm<"));
    assert_eq!(
        changed.stack.finish[0].as_ref().unwrap().thickness,
        Some(5_000)
    );
    assert_eq!(changed.stack.plating.hole_wall, Some(25_000));
}

/// AT-ED-7.3: values, finishes and plating change in the document, in the units that it has.
#[test]
fn values_change_in_the_document() {
    let bytes = with_document(DOCUMENT);
    let gold = SurfaceFinish {
        name: "ENIG".to_owned(),
        material: "Gold <Ni>".to_owned(),
        thickness: Some(5_000),
        color: Some(Color {
            r: 255,
            g: 215,
            b: 0,
            a: 255,
        }),
    };
    let changed = change(&bytes, |stack| {
        stack.layers[TOP].entry.thickness = 70_000;
        let core = &mut stack.layers[CORE].entry;
        core.kind = Some(DielectricKind::Prepreg);
        core.substance = "370HR".to_owned();
        core.loss_tangent = Some(0.021);
        core.properties.glass_transition_c = Some(100.0);
        core.properties.manufacturer = None;
        core.properties.resin_percent = Some(45.0);
        stack.finish = [None, Some(gold.clone())];
        stack.plating.hole_wall = Some(25_000);
    });
    assert_eq!(messages(&changed), [""; 0]);
    let text = document(&changed.bytes);
    for there in [
        r#"Type="LengthValue">2.7559mil<"#,
        r#"Type="String">2oz<"#,
        r#"<Property Name="Material" Type="String">370HR</Property>"#,
        r#"Type="TemperatureValue">212F<"#,
        ">45%<",
        r#"ViaPlatingThickness="0.025mm""#,
        r#"<Property Name="Future" Type="Int32">7</Property>"#,
        "Gold &lt;Ni&gt;",
    ] {
        assert!(text.contains(there), "{there} in {text}");
    }
    for gone in ["Smith", "HASL", "Top Surface Finish", "136c62ef"] {
        assert!(!text.contains(gone), "{gone} in {text}");
    }
    let stack = board(&changed.bytes).stack();
    assert_eq!(stack.finish, [None, Some(gold)]);
    assert_eq!(stack.plating.hole_wall, Some(25_000));
    let core = &stack.layers[CORE].entry;
    assert_eq!(core.kind, Some(DielectricKind::Prepreg));
    assert_eq!(core.properties.resin_percent, Some(45.0));
    assert_eq!(core.properties.manufacturer, None);
}

/// AT-ED-7.1, AT-ED-7.3. A layer name also lives in the XML, but only the board row supplies it on read.
#[test]
fn a_rename_survives_adding_the_first_properties_to_a_layer() {
    let name = "Fab's & back";
    for attribute in ["Name='Bottom Layer'", ""] {
        let text = DOCUMENT.replace(r#"Name="Bottom Layer""#, attribute);
        let changed = change(&with_document(&text), |stack| {
            let bottom = &mut stack.layers[CORE + 1].entry;
            bottom.name = name.into();
            bottom.properties.process = Some("Foil".into());
        });
        let text = document(&changed.bytes);
        let quote = if attribute.is_empty() { '"' } else { '\'' };
        assert!(text.contains(&format!("Name={quote}Fab&apos;s &amp; back{quote}")));
        let bottom = &changed.stack.layers[CORE + 1].entry;
        assert_eq!(bottom.name, name);
        assert_eq!(bottom.properties.process.as_deref(), Some("Foil"));
    }
}

/// AT-ED-7.3. Only the type attribute describes the kind of insulation.
#[test]
fn changing_the_kind_preserves_other_attributes_with_the_same_id() {
    let core = "136c62ef-1fa6-4897-ae71-7e797b632b92";
    let other = format!(r#"OriginalType="{core}""#);
    let text = DOCUMENT.replace(
        &format!(r#"TypeId="{core}""#),
        &format!(r#"{other} TypeId="{core}""#),
    );
    let changed = change(&with_document(&text), |stack| {
        stack.layers[CORE].entry.kind = Some(DielectricKind::Prepreg);
    });
    let text = document(&changed.bytes);
    assert!(text.contains(&other));
    assert!(text.contains(r#"TypeId="1a79611a-039d-4d40-a204-53c26c50f8b5""#));
}

/// AT-ED-7.3. An extra finish above the first copper is still on top.
#[test]
fn editing_the_bottom_finish_leaves_both_top_entries_alone() {
    let extra = r#"<Layer TypeId="b0827674-798c-4cf8-807c-8e6c2a11c145" Name="Other top" />"#;
    let text = DOCUMENT
        .replace("<Layers>", &format!("<Layers>{extra}"))
        .replace(
            "</Layers>",
            &format!("{}</Layers>", extra.replace("Other top", "Bottom")),
        );
    let bottom = SurfaceFinish {
        name: "ENIG".into(),
        ..SurfaceFinish::default()
    };
    let changed = change(&with_document(&text), |stack| {
        stack.finish[1] = Some(bottom.clone());
    });
    let text = document(&changed.bytes);
    assert!(text.contains(extra));
    assert!(text.contains(":HASL</Property>"));
    assert_eq!(changed.stack.finish[1].as_ref(), Some(&bottom));
}

/// AT-ED-7.4: new copper gets a free signal layer, what is on the board stays, and the way back gives the old stack.
#[test]
fn copper_layers_are_added_and_removed_again() {
    let bytes = with_document(DOCUMENT);
    let changed = change(&bytes, four_layers);
    let after = board(&changed.bytes);
    let stack = after.stack();
    assert_eq!(after.copper_layers().len(), 4);
    let copper = stack.copper();
    let names: Vec<&str> = copper
        .iter()
        .map(|&i| stack.layers[i].entry.name.as_str())
        .collect();
    assert_eq!(names, ["Top Layer", "Ground", "Power", "Bottom Layer"]);
    let on = |b: &Board, layer| {
        b.tracks
            .iter()
            .filter(|t: &&Track| t.layer == layer)
            .count()
    };
    let before = board(&bytes);
    for layer in [Layer::TOP_COPPER, Layer::BOTTOM_COPPER] {
        assert_eq!(on(&before, layer), on(&after, layer));
    }
    let text = document(&changed.bytes);
    assert!(text.contains(r#"AutoName="Thru 1:4""#), "{text}");
    assert!(text.contains(r#"IsSymmetric="False""#), "{text}");
    // The chain of the oldest files goes through the new layers: top, 2, 3, bottom.
    let record = record(&changed.bytes);
    for link in [
        "|LAYER1NEXT=2|",
        "|LAYER2PREV=1|",
        "|LAYER2NEXT=3|",
        "|LAYER3NEXT=32|",
        "|LAYER32PREV=3|",
    ] {
        assert!(record.contains(link), "{link}");
    }
    assert!(record.contains("|LAYER2DIELHEIGHT=7.874mil|"));

    let back = change(&changed.bytes, |stack| {
        let new = ["Prepreg A", "Ground", "Prepreg B", "Power"];
        stack
            .layers
            .retain(|l| !new.contains(&l.entry.name.as_str()));
    });
    assert_eq!(board(&back.bytes).stack(), before.stack());
}

/// AT-ED-7.5: what is in use or cannot be written is refused with a reason.
#[test]
fn what_cannot_be_written_is_refused() {
    let bytes = with_document(DOCUMENT);
    let why = refused(&bytes, |stack| {
        stack
            .layers
            .insert(CORE, layer("Glue", StackMaterial::Adhesive, 25_000));
    });
    assert!(why.contains("Glue cannot be added"), "{why}");
    let why = refused(&bytes, |stack| {
        stack.layers.remove(2);
    });
    assert!(why.contains("Top Solder cannot be removed"), "{why}");

    // The profile of a trace on the new layer names it.
    let four = change(&bytes, four_layers).bytes;
    let text = document(&four);
    let ground = text.split(r#"Name="Ground""#).next().unwrap();
    let id = ground.rsplit(r#"<Layer Id=""#).next().unwrap();
    let id = id.split('"').next().unwrap();
    let used = text.replace(
        "</Stackup>",
        &format!(r#"<ImpedanceProfile LayerId="{id}" /></Stackup>"#),
    );
    let used = with_document_of(&four, &used);
    let why = refused(&used, |stack| {
        let gone = ["Prepreg A", "Ground"];
        stack
            .layers
            .retain(|l| !gone.contains(&l.entry.name.as_str()));
    });
    assert!(why.contains("Ground") || why.contains("even"), "{why}");
    let why = refused(&used, |stack| {
        let gone = ["Prepreg A", "Ground", "Prepreg B", "Power"];
        stack
            .layers
            .retain(|l| !gone.contains(&l.entry.name.as_str()));
    });
    assert!(
        why.contains("impedance profile") && why.contains("Ground"),
        "{why}"
    );
}

/// AT-ED-7.5: a separator in a text would give the row other fields.
#[test]
fn texts_with_separators_are_refused() {
    let bytes = with_document(DOCUMENT);
    for text in ["FR-4|LAYER1COPTHICK=9mil", "FR-4\r", "FR\n4", "FR\u{0}4"] {
        let why = refused(&bytes, |s| s.layers[CORE].entry.substance = text.to_owned());
        assert!(why.contains("the material"), "{why}");
        let why = refused(&bytes, |s| s.layers[TOP].entry.name = text.to_owned());
        assert!(why.contains("the name"), "{why}");
    }
    let maker = change(&bytes, |s| {
        s.layers[CORE].entry.properties.manufacturer = Some("Smith | Sons".to_owned());
    });
    let stack = board(&maker.bytes).stack();
    let maker = stack.layers[CORE].entry.properties.manufacturer.as_deref();
    assert_eq!(maker, Some("Smith | Sons"));
}

/// How each line of the board's record begins, with the name of its first own field.
fn line_starts(bytes: &[u8]) -> Vec<String> {
    let record = record(bytes);
    let start = |line: &str| {
        let fields = line.split('|').take(3);
        let keys = fields.map(|f| f.split('=').next().unwrap_or_default());
        keys.collect::<Vec<_>>().join("|")
    };
    record.split('\r').map(start).collect()
}

/// AT-ED-7.2: the chain's fifth layer is the last one of a line.
#[test]
fn the_lines_of_the_record_stay() {
    // Six copper layers, so that the chain gets to the fifth.
    let six = change(&sample(), |stack| {
        four_layers(stack);
        let new = [
            layer("Prepreg C", StackMaterial::Dielectric, 100_000),
            layer("Signal", StackMaterial::Copper, 17_500),
            layer("Prepreg D", StackMaterial::Dielectric, 100_000),
            layer("Ground 2", StackMaterial::Copper, 17_500),
        ];
        stack.layers.splice(CORE..CORE, new);
    })
    .bytes;
    let starts = line_starts(&six);
    assert_eq!(starts, line_starts(&sample()));
    assert!(starts.contains(&"|RECORD|LAYER6NAME".to_owned()));
    // Every gap changes, which reaches the ends of the lines.
    for substance in ["TU-883", "", "Ω-4"] {
        let new = change(&six, |stack| {
            for l in &mut stack.layers {
                if l.entry.material == StackMaterial::Dielectric {
                    l.entry.substance = substance.to_owned();
                    l.entry.loss_tangent = Some(0.004);
                }
            }
        });
        assert_eq!(line_starts(&new.bytes), starts);
        let record = record(&new.bytes);
        let fifth = record.split('\r').find(|l| l.contains("|LAYER5NAME="));
        let fifth = fifth.unwrap();
        assert!(fifth.contains("|LAYER5DIELLOSSTANGENT=0.004"), "{fifth}");
    }
}

/// AT-ED-7.4: row 6 of version 8 is not rows 60 to 69.
#[test]
fn the_rows_of_other_layers_stay() {
    let used =
        "|LAYER_V8_60LAYERID=16973900|LAYER_V8_60NAME=Mechanical 60|LAYER_V8_60USEDBYPRIMS=TRUE";
    let bytes = with_record(|r| format!("{r}{used}"));
    let four = record(&change(&bytes, four_layers).bytes);
    let row = four.split("NAME=Mechanical 60|").nth(1).unwrap();
    let row = row.split('|').next().unwrap();
    assert!(row.ends_with("USEDBYPRIMS=TRUE"), "{row}");
}

/// Puts another document into a file that has one.
fn with_document_of(bytes: &[u8], text: &str) -> Vec<u8> {
    let new = record(&with_document(text));
    let new = new.split("|V9_STACKCUSTOMDATA=").nth(1).unwrap().to_owned();
    let old = record(bytes);
    let (head, tail) = old.split_once("|V9_STACKCUSTOMDATA=").unwrap();
    let rest = tail
        .split_once('|')
        .map_or(String::new(), |(_, r)| format!("|{r}"));
    let new = new.split('|').next().unwrap();
    let whole = format!("{head}|V9_STACKCUSTOMDATA={new}{rest}");
    with_record(|_| whole.clone())
}

/// AT-ED-7.6: what the file has no place for is in the notes.
#[test]
fn notes_name_what_is_not_written() {
    let plain = change(&sample(), |stack| {
        stack.layers[CORE].entry.properties.manufacturer = Some("Smith".to_owned());
        stack.plating.hole_wall = Some(20_000);
    });
    assert!(
        messages(&plain)[0].contains("the plating of holes, the further properties"),
        "{:?}",
        plain.diagnostics
    );
    let bytes = with_document(DOCUMENT);
    let changed = change(&bytes, |stack| {
        stack.layers[CORE].entry.properties.modulus_gpa = Some(24.0);
        stack.layers[CORE].entry.thickness_locked = true;
        stack.build.impedance_controlled = true;
    });
    let notes = messages(&changed);
    assert!(
        notes[0].contains("locked thickness of Dielectric 1"),
        "{notes:?}"
    );
    assert!(notes[1].contains("impedance control"), "{notes:?}");
    let changed = change(&bytes, |stack| {
        stack.layers[TOP].entry.name = "Front".to_owned();
    });
    let notes = messages(&changed);
    assert!(notes[0].contains("Design rules"), "{notes:?}");
}

/// AT-ED-7.6. Inserting layers does not hide warnings about edits on the original layers.
#[test]
fn structural_edits_still_report_material_losses_and_renames() {
    let changed = change(&sample(), |stack| {
        stack.layers[TOP].entry.name = "Front".into();
        stack.layers[TOP].entry.substance = "Foil".into();
        stack.layers[CORE].entry.properties.manufacturer = Some("Smith".into());
        four_layers(stack);
    });
    let notes = messages(&changed).join("\n");
    assert!(notes.contains("further properties of materials"), "{notes}");
    assert!(notes.contains("material of copper"), "{notes}");
    assert!(notes.contains("Design rules"), "{notes}");
    assert_eq!(changed.stack.layers[TOP].entry.name, "Front");
    assert_eq!(changed.lost[0].layer, CORE + 4);
}

/// AT-ED-7.6: what reads back as it was is in the notes too.
#[test]
fn notes_name_what_the_file_keeps() {
    let bytes = with_document(DOCUMENT);
    let changed = change(&bytes, |stack| {
        assert!(stack.layers[CORE].entry.kind.is_some());
        stack.layers[CORE].entry.kind = None;
        assert!(stack.plating.hole_wall.is_some());
        stack.plating.hole_wall = None;
    });
    let notes = messages(&changed).join("\n");
    assert!(notes.contains("core or prepreg of Dielectric 1"), "{notes}");
    assert!(notes.contains("plating of holes"), "{notes}");
    let kept = board(&changed.bytes).stack();
    assert_eq!(kept.plating.hole_wall, Some(18_000));
    // The rows alone can be without.
    let plain = change(&sample(), |s| s.layers[CORE].entry.kind = None);
    assert_eq!(messages(&plain), [""; 0]);
    assert_eq!(board(&plain.bytes).stack().layers[CORE].entry.kind, None);
}

/// AT-ED-7.7: on disk the old file stays as a backup, and a stack that changed meanwhile is not overwritten.
#[test]
fn a_file_changes_with_a_backup() {
    let dir = fixture::Fixture::new();
    let path = dir.join("board.PcbDoc");
    let original = sample();
    std::fs::write(&path, &original).unwrap();
    let old = board(&original).stack();
    let mut new = old.clone();
    new.layers[CORE].entry.thickness = 1_000_000;
    let mut file = BoardFile::new(&path);
    file.change_stackup(&old, &new).unwrap();
    assert_eq!(
        std::fs::read(dir.join("board.PcbDoc.bak")).unwrap(),
        original
    );
    let now = std::fs::read(&path).unwrap();
    assert_eq!(board(&now).stack().layers[CORE].entry.thickness, 1_000_000);
    let late = file.change_stackup(&old, &new).unwrap_err();
    assert!(
        matches!(&late, EditError::Changed(p) if *p == path),
        "{late}"
    );
    assert!(late.to_string().contains("changed meanwhile"), "{late}");
    assert_eq!(std::fs::read(&path).unwrap(), now);
}

/// AT-ED-7.1, 7.2, 7.4: every board in the folder `ALTIUM_BOARDS`.
#[test]
#[ignore = "needs a folder with boards"]
fn boards() {
    let folder = std::env::var_os("ALTIUM_BOARDS").expect("ALTIUM_BOARDS names a folder");
    let files = std::fs::read_dir(folder).unwrap();
    let boards = files.map(|e| e.unwrap().path()).filter(|p| {
        p.extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("PcbDoc"))
    });
    // Each in a thread of its own, so that one failure does not hide the others.
    std::thread::scope(|scope| {
        for path in boards {
            scope.spawn(move || {
                let name = path.file_name().unwrap().to_string_lossy();
                let bytes = std::fs::read(&path).unwrap();
                let old = read_board(&name, &bytes).unwrap().board.stack();
                let starts = line_starts(&bytes);
                assert!(change_stackup(&name, &bytes, &old).unwrap().bytes == bytes);

                let mut new = old.clone();
                for l in &mut new.layers {
                    if l.entry.material == StackMaterial::Dielectric {
                        l.entry.thickness += 25_400;
                        l.entry.substance = "TU-883".to_owned();
                        l.entry.dielectric_constant = Some(3.7);
                        l.entry.loss_tangent = Some(0.004);
                    }
                }
                let changed = change_stackup(&name, &bytes, &new).unwrap();
                assert_eq!(line_starts(&changed.bytes), starts, "{name}");
                let got = read_board(&name, &changed.bytes).unwrap().board.stack();
                for (a, b) in got.layers.iter().zip(&new.layers) {
                    assert_eq!(a.entry.substance, b.entry.substance, "{name}");
                    assert_eq!(a.entry.loss_tangent, b.entry.loss_tangent, "{name}");
                    let off = (a.entry.thickness - b.entry.thickness).abs();
                    assert!(off <= 3, "{name}: {off} nm");
                }
                assert_eq!(
                    messages(&changed).iter().find(|n| n.starts_with("Not")),
                    None
                );

                // Two more copper layers, below the top one.
                let mut more = old.clone();
                let top = more.copper()[0];
                let added = [
                    layer("Extra prepreg 1", StackMaterial::Dielectric, 100_000),
                    layer("Extra 1", StackMaterial::Copper, 17_500),
                    layer("Extra prepreg 2", StackMaterial::Dielectric, 100_000),
                    layer("Extra 2", StackMaterial::Copper, 17_500),
                ];
                more.layers.splice(top + 1..=top, added);
                let more = match change_stackup(&name, &bytes, &more) {
                    Ok(more) => {
                        assert_eq!(line_starts(&more.bytes), starts, "{name}");
                        let got = read_board(&name, &more.bytes).unwrap().board;
                        assert_eq!(got.stack().copper().len(), old.copper().len() + 2);
                        "layers added".to_owned()
                    }
                    Err(EditError::Unsupported(why)) => why,
                    Err(e) => panic!("{name}: {e}"),
                };
                println!("{name}: {} copper layers, {more}", old.copper().len());
            });
        }
    });
}

/// The layer with a value in every field.
fn everything(entry: &StackEntry) -> StackEntry {
    let text = |t: &str| Some(t.to_owned());
    StackEntry {
        layer: entry.layer,
        material: entry.material,
        name: format!("New {}", entry.name),
        thickness: 76_200,
        thickness_locked: true,
        color: Some(Color {
            r: 1,
            g: 2,
            b: 3,
            a: 255,
        }),
        kind: (entry.material == StackMaterial::Dielectric).then_some(DielectricKind::Prepreg),
        substance: "Stuff".to_owned(),
        dielectric_constant: Some(3.3),
        loss_tangent: Some(0.012),
        properties: MaterialProperties {
            manufacturer: text("Maker"),
            description: text("Words"),
            construction: text("1080"),
            process: text("Pressed"),
            flammability: text("V-0"),
            resin_percent: Some(55.0),
            frequency_hz: Some(1e9),
            dielectric_model: Some(DielectricModel::DjordjevicSarkar),
            resistivity_ohm_m: Some(1e12),
            strength_kv_mm: Some(50.0),
            glass_transition_c: Some(150.0),
            decomposition_c: Some(340.0),
            conductivity_w_mk: Some(0.4),
            expansion_xy_ppm: Some(14.0),
            expansion_z_ppm: Some(45.0),
            density_g_cm3: Some(1.9),
            modulus_gpa: Some(24.0),
            poisson: Some(0.15),
            tensile_mpa: Some(300.0),
            moisture_percent: Some(0.1),
            other: BTreeMap::from([("Batch".to_owned(), "7".to_owned())]),
        },
    }
}

/// AT-ED-7.9: a file reads back with what its support says, and without the rest.
#[test]
fn a_file_stores_what_its_support_says() {
    for (bytes, described) in [(with_document(DOCUMENT), true), (sample(), false)] {
        let support = stackup_support(&bytes).unwrap();
        assert_eq!(support == STACKUP, described);
        let old = board(&bytes).stack();
        for at in 0..old.layers.len() {
            // The document of the sample has no bottom solder mask.
            if described && old.layers[at].entry.layer == Some(Layer::SolderMask(Side::Bottom)) {
                continue;
            }
            let mut new = old.clone();
            new.layers[at].entry = everything(&old.layers[at].entry);
            let changed = change_stackup(NAME, &bytes, &new).unwrap();
            assert_eq!(changed.stack, board(&changed.bytes).stack());
            let mut expected = support.trimmed_layer(&new.layers[at].entry);
            // What the file cannot change is as it was.
            expected.color = old.layers[at].entry.color;
            expected.properties.other = old.layers[at].entry.properties.other.clone();
            assert_eq!(changed.stack.layers[at].entry, expected);
        }
        let mut new = old;
        let finish = SurfaceFinish {
            name: "ENIG".to_owned(),
            ..SurfaceFinish::default()
        };
        new.finish = [Some(finish.clone()), Some(finish)];
        new.plating.hole_wall = Some(25_400);
        new.plating.cap = Some(10_160);
        new.build.impedance_controlled = true;
        let got = change_stackup(NAME, &bytes, &new).unwrap().stack;
        let expected = support.trimmed(&new);
        assert_eq!(got.finish, expected.finish);
        assert_eq!(got.plating, expected.plating);
        assert_eq!(got.build, expected.build);
    }
}

/// AT-ED-7.6: the figures that a file did not keep are given for each layer.
#[test]
fn lost_figures_are_data() {
    let bytes = with_document(DOCUMENT);
    let changed = change(&bytes, |stack| {
        let core = &mut stack.layers[CORE].entry.properties;
        core.glass_transition_c = Some(150.0);
        core.density_g_cm3 = Some(1.9);
    });
    let [lost] = &changed.lost[..] else {
        panic!("{:?}", changed.lost)
    };
    assert_eq!(lost.layer, CORE);
    let density = MaterialProperties {
        density_g_cm3: Some(1.9),
        ..MaterialProperties::default()
    };
    assert_eq!(lost.properties, density);
    assert_eq!(
        changed.diagnostics[0].code,
        "altium.pcb.stackup-not-written"
    );
    let fits = change(&bytes, |stack| {
        stack.layers[CORE].entry.properties.glass_transition_c = Some(150.0);
    });
    assert_eq!(fits.lost, []);
    // The document of the sample does not list this layer.
    let mut unlisted = 0;
    let changed = change(&bytes, |stack| {
        unlisted = stack.layers.len() - 3;
        stack.layers[unlisted].entry.properties.manufacturer = Some("Smith".to_owned());
    });
    assert_eq!(changed.lost[0].layer, unlisted);
    let notes = messages(&changed);
    assert!(notes[0].contains("Bottom Solder"), "{notes:?}");
}

/// AT-ED-7.5: a stack with more copper than Altium has layers for is refused.
#[test]
fn more_than_32_copper_layers_are_refused() {
    let with = |copper: usize| {
        let mut stack = board(&sample()).stack();
        let new = (2..copper).flat_map(|i| {
            [
                layer(&format!("Prepreg {i}"), StackMaterial::Dielectric, 25_400),
                layer(&format!("Inner {i}"), StackMaterial::Copper, 12_700),
            ]
        });
        stack.layers.splice(CORE..CORE, new);
        change_stackup(NAME, &sample(), &stack)
    };
    let most = with(32).unwrap();
    assert_eq!(board(&most.bytes).copper_layers().len(), 32);
    let why = with(34).unwrap_err().to_string();
    assert!(why.contains("32"), "{why}");
}

/// AT-ED-7.7: a board in memory changes its stack as one on disk does.
#[test]
fn a_board_in_memory_gets_another_stack() {
    let mut file = BoardBytes::new(NAME, sample()).unwrap();
    let old = board(&sample()).stack();
    let mut new = old.clone();
    new.layers[CORE].entry.thickness = 1_000_000;
    let changed = file.change_stackup(&old, &new).unwrap();
    assert!(changed.bytes == file.bytes());
    let late = file.change_stackup(&old, &new);
    assert!(matches!(late, Err(EditError::Changed(_))));
    assert!(changed.bytes == file.into_bytes());
}
