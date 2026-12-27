//! What one file may add up to where small records name large shared data: each limit is for the
//! whole file, so that a small file cannot ask for output that grows with a product of counts.

use ecad_model::Diagnostic;

use crate::ReadOptions;

/// Bytes of one board text. As long as the longest resolved text.
pub(super) const MAX_TEXT: usize = 65_536;
/// Bytes of all texts, a text on several layers counted for each. Many can name one long string.
const MAX_TEXTS: usize = 16 << 20;
/// Bars of all barcodes: every bar is a polygon.
const MAX_BARS: usize = 262_144;
/// Substacks of a rigid-flex board.
pub(super) const MAX_SUBSTACKS: usize = 256;
/// Bytes of the stack rows copied into substacks and board regions.
const MAX_STACK_COPIES: usize = 32 << 20;
/// Entries of nets, xSignals and class names resolved for rules, pairs and signals.
pub(super) const MAX_NAMED: usize = 4_000_000;
/// Bytes of the layer stack document of a board, which is text.
pub(super) const MAX_STACK_DOCUMENT: usize = 16 << 20;
/// Largest inflated size accepted for one embedded file (256 MiB).
pub(super) const MAX_INFLATED: usize = 256 << 20;

/// A number of bytes in words, exactly.
fn size(bytes: usize) -> String {
    for (shift, unit) in [(30, "GiB"), (20, "MiB"), (10, "KiB")] {
        if bytes > 0 && bytes.trailing_zeros() >= shift {
            return format!("{} {unit}", bytes >> shift);
        }
    }
    format!("{bytes} bytes")
}

/// What is left of one limit.
#[derive(Debug, Clone)]
pub(super) struct Quota {
    pub(super) left: usize,
    /// How often something did not fit.
    pub(super) refused: usize,
}

impl Quota {
    pub(super) fn new(left: usize) -> Self {
        Self { left, refused: 0 }
    }

    /// Takes `n`. What does not fit closes the quota, so that a hostile file is not weighed again
    /// and again.
    pub(super) fn take(&mut self, n: usize) -> bool {
        if let Some(left) = self.left.checked_sub(n) {
            self.left = left;
            return true;
        }
        self.left = 0;
        self.refused += 1;
        false
    }
}

/// The limits of one file, shared by all footprints of a library.
#[derive(Debug)]
pub(super) struct Limits {
    pub(super) texts: Quota,
    /// The same total again for texts after their special strings are replaced.
    pub(super) resolved: Quota,
    pub(super) bars: Quota,
    pub(super) stacks: Quota,
    pub(super) named: Quota,
    pub(super) models: Quota,
    /// The total that `models` began with.
    max_models: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self::new(&ReadOptions::default())
    }
}

impl Limits {
    pub(super) fn new(options: &ReadOptions) -> Self {
        Self {
            texts: Quota::new(MAX_TEXTS),
            resolved: Quota::new(MAX_TEXTS),
            bars: Quota::new(MAX_BARS),
            stacks: Quota::new(MAX_STACK_COPIES),
            named: Quota::new(MAX_NAMED),
            models: Quota::new(options.max_embedded),
            max_models: options.max_embedded,
        }
    }

    /// Reports once per limit what it kept out.
    pub(super) fn report(&mut self, diagnostics: &mut Vec<Diagnostic>) {
        let models = format!(
            "3D model(s) not read: over 256 MiB, or over {} for the whole file",
            size(self.max_models)
        );
        for (quota, what) in [
            (
                &mut self.texts,
                "text(s) or model(s) skipped: the text is over 64 KiB or all texts over 16 MiB",
            ),
            (
                &mut self.resolved,
                "group(s) of texts left as written: resolved texts are over 16 MiB",
            ),
            (
                &mut self.bars,
                "barcode text(s) skipped: over 262144 bars in the file",
            ),
            (
                &mut self.stacks,
                "substack(s) or board region(s) skipped: over 256 substacks or 32 MiB of layers",
            ),
            (
                &mut self.named,
                "rule scope(s) or class list(s) left unresolved: over 4000000 entries",
            ),
            (&mut self.models, &models),
        ] {
            let count = std::mem::take(&mut quota.refused);
            if count > 0 {
                diagnostics.push(
                    Diagnostic::warning("altium.pcb.size-limit", format!("{count} {what}"))
                        .times(crate::count(count)),
                );
            }
        }
    }
}
