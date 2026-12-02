//! The links a package registry states for a package. Asking the registry
//! is [`crate::libraries::registry`].

/// The URLs a registry response carries about a package (02b S8).
///
/// Every field is `Option` and a miss is `None` — NEVER a URL derived from the
/// package name. `github.com/<name>/<name>` is wrong far more often than it is
/// right, and a fabricated URL is worse than none because something will fetch
/// it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RegistryUrls {
    /// Where the source lives. The input the github docs route needs.
    pub repository: Option<String>,
    pub homepage: Option<String>,
    pub docs: Option<String>,
}
impl RegistryUrls {
    pub fn is_empty(&self) -> bool {
        self.repository.is_none() && self.homepage.is_none() && self.docs.is_none()
    }
}
