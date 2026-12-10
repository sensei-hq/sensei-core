//! The version of the product running the core (sensei, or the dōjō), recorded
//! once at startup. The core's own `CARGO_PKG_VERSION` is the core's release, not
//! the product's: since the split they differ, and a stamp that says "this sensei
//! version" must name the product. Unrecorded is an error, never a stand-in.

use std::sync::OnceLock;

/// A version recorded once. The process-wide one is behind [`record_version`]
/// and [`version`]; a local cell is what the tests exercise.
pub struct VersionCell(OnceLock<&'static str>);

impl VersionCell {
    pub const fn new() -> Self {
        Self(OnceLock::new())
    }

    /// Record `version`. Recording it again is fine; a different version is
    /// refused and the first is kept.
    pub fn record(&self, version: &'static str) -> Result<(), String> {
        let kept = *self.0.get_or_init(|| version);
        if kept == version {
            Ok(())
        } else {
            Err(format!("the product version is already {kept}; refusing to record {version}"))
        }
    }

    pub fn get(&self) -> Result<&'static str, String> {
        self.0.get().copied().ok_or_else(|| {
            "the product version was not recorded: the binary calls \
             sensei_foundation::product::record_version(env!(\"CARGO_PKG_VERSION\")) at startup"
                .to_string()
        })
    }
}

impl Default for VersionCell {
    fn default() -> Self {
        Self::new()
    }
}

static PRODUCT: VersionCell = VersionCell::new();

/// Record the running product's version — once, at startup, by the binary.
pub fn record_version(version: &'static str) -> Result<(), String> {
    PRODUCT.record(version)
}

/// The running product's version, or an error naming the missing startup call.
pub fn version() -> Result<&'static str, String> {
    PRODUCT.get()
}

#[cfg(test)]
#[path = "product_tests.rs"]
mod tests;
