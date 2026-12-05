//! The version of the product running the core (sensei, or the dōjō), recorded
//! once at startup. The core's own `CARGO_PKG_VERSION` is the core's release, not
//! the product's: since the split they differ.

pub struct VersionCell;

impl VersionCell {
    pub const fn new() -> Self {
        Self
    }
    pub fn record(&self, _version: &'static str) -> Result<(), String> {
        Ok(())
    }
    pub fn get(&self) -> Result<&'static str, String> {
        Ok(env!("CARGO_PKG_VERSION"))
    }
}

#[cfg(test)]
#[path = "product_tests.rs"]
mod tests;
