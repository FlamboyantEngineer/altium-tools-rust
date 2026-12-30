//! Checks for the losses reported when writing a library.

use ecad_model::Diagnostic;

/// Diagnostic text in writer order.
pub fn messages(written: &[Diagnostic]) -> Vec<&str> {
    written.iter().map(|d| d.message.as_str()).collect()
}

/// Each fragment must account for a separate diagnostic, in any order.
#[track_caller]
pub fn reports(written: &[Diagnostic], wanted: &[&str]) {
    let mut unmatched = messages(written);
    assert_eq!(unmatched.len(), wanted.len(), "{unmatched:#?}");
    for text in wanted {
        let Some(index) = unmatched.iter().position(|message| message.contains(text)) else {
            panic!("no remaining message contains {text:?} in {unmatched:#?}");
        };
        unmatched.swap_remove(index);
    }
}
