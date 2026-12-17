//! Verify that a failed comparison cannot damage the Altium sample.

use std::fs;
use std::hash::{DefaultHasher, Hasher};

use altium_tools::{read_any, read_pcbdoc};

fn checksum(bytes: &[u8]) -> u64 {
    let mut hash = DefaultHasher::new();
    hash.write(bytes);
    hash.finish()
}

#[test]
fn sample_survives_a_failed_comparison() {
    const SAMPLE: &str = "tests/samples/simple.PcbDoc";
    let original = fs::read(SAMPLE).unwrap();
    let before = checksum(&original);
    let reference = read_pcbdoc(SAMPLE, &original).unwrap();
    assert_eq!(reference.board.as_ref().unwrap().pads.len(), 4);

    // A model mismatch and an unreadable candidate are distinct failures.
    // Neither writes a replacement baseline or sample to disk.
    let compare = |bytes: &[u8], expected: &ecad_model::Design| {
        read_any(SAMPLE, bytes).map(|design| &design == expected)
    };
    let mut mismatched = reference.clone();
    mismatched.board.as_mut().unwrap().pads.clear();
    assert!(!compare(&original, &mismatched).unwrap());
    assert!(compare(&original[..8], &reference).is_err());

    let after = fs::read(SAMPLE).unwrap();
    assert_eq!(checksum(&after), before);
    assert_eq!(after, original);
    assert!(compare(&after, &reference).unwrap());
}
