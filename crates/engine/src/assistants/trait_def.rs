use super::helpers::check_mcp_in_config;
use super::{AssistantPart, AssistantStatus};
use crate::assistants::health::{AdapterCheck, AdapterResolveReport, CheckStatus};
use std::path::PathBuf;

/// Result of configuring an Assistant. `plugin` is true when `claude plugin install` succeeded.
pub struct AssistantConfigureOk {
    pub plugin: bool,
    pub warnings: Vec<String>,
}

/// Each Assistant implements detect, configure, and remove.
pub trait Assistant {
    fn id(&self) -> &str;
    fn mcp_key(&self) -> &str;
    fn config_path(&self) -> PathBuf;
    fn detect(&self) -> bool;
    fn configure(&self, mcp_cmd: &str) -> Result<AssistantConfigureOk, String>;
    fn remove(&self) -> bool;

    /// Refresh this assistant's sensei integration after a sensei binary
    /// upgrade. Returns the same result shape as `configure()`.
    ///
    /// Default = a no-op that reports success with an explanatory note. The
    /// file-based MCP assistants (Cursor, Zed, VS Code, …) wire sensei through
    /// their own config file and re-read it whenever they restart, so a fresh
    /// sensei binary needs no per-assistant action here. Only
    /// [`ClaudeCodeAssistant`](super::claude_code) overrides this — its plugin
    /// is a copied-out install that must be advanced with
    /// `claude plugin update sensei`, otherwise a new sensei binary leaves the
    /// old plugin/MCP behind.
    fn upgrade(&self) -> Result<AssistantConfigureOk, String> {
        Ok(AssistantConfigureOk {
            plugin: false,
            warnings: vec![format!(
                "no upgrade action for {} — its sensei MCP config is re-read when the assistant restarts",
                self.id()
            )],
        })
    }

    /// Pure, filesystem-only health probes for this adapter. Default = one
    /// check derived from `is_configured()`. Override for richer adapters.
    fn config_health(&self) -> Vec<AdapterCheck> {
        let status = if self.is_configured() { CheckStatus::Ok } else { CheckStatus::Fail };
        let detail = (status == CheckStatus::Fail)
            .then(|| "sensei not configured in this assistant".to_string());
        vec![AdapterCheck::new("configured", "configured", status, detail)]
    }

    /// Auto-resolve: default = re-run `configure()` (the install/reinstall flow)
    /// and map its result. `mcp_cmd` is resolved by the caller.
    fn resolve(&self, mcp_cmd: &str) -> AdapterResolveReport {
        match self.configure(mcp_cmd) {
            Ok(ok) => AdapterResolveReport {
                adapter_id: self.id().to_string(),
                ok: true,
                actions: {
                    let mut a = vec![format!("configured {}", self.id())];
                    a.extend(ok.warnings);
                    a
                },
                errors: vec![],
                warnings: vec![],
            },
            Err(e) => AdapterResolveReport {
                adapter_id: self.id().to_string(),
                ok: false,
                actions: vec![],
                errors: vec![e],
                warnings: vec![],
            },
        }
    }

    /// Keep this assistant's integration alive against external janitorial
    /// processes. Default = no-op. Claude Code overrides it to refresh its
    /// plugin in-use marker so the editor's periodic sweep doesn't prune a
    /// plugin the daemon installed out-of-band.
    fn keep_alive(&self) {}

    /// Family ID for UI grouping. Assistants in the same family show as one card.
    /// Default: same as id (each Assistant is its own family).
    fn family(&self) -> &str {
        self.id()
    }

    /// Capability parts this Assistant configures. Drives the per-part chips
    /// shown on each AssistantCard in the setup wizard. Default = one `mcp`
    /// part, which matches every MCP-file integration. Claude Code overrides
    /// to expose the four sub-capabilities its plugin install lands.
    fn parts(&self) -> Vec<AssistantPart> {
        vec![AssistantPart { id: "mcp".into(), label: "mcp server".into() }]
    }

    /// Provider API-key environment variables this assistant's CLI reads.
    /// Empty (the default) declares no credential surface: file-based
    /// assistants inherit their host app's login, which sensei neither
    /// knows nor reports. Claude Code declares `ANTHROPIC_API_KEY`.
    fn provider_env_vars(&self) -> &[&str] {
        &[]
    }

    /// Whether this assistant's subscription login state is present on
    /// disk (filesystem-only, like [`Self::config_health`]; no network,
    /// no secret values). Default: no probe.
    fn subscription_login_present(&self) -> bool {
        false
    }

    /// Auth-mode health: does the configured mode match reality?
    /// Pure over (mode, env presence, on-disk login probe) so every
    /// branch is testable without a daemon. An assistant that declares
    /// no credential surface reports one `Unknown` check. A subscription
    /// login shadowed by a provider API-key variable FAILS naming the
    /// variable — the CLI would bill pay-as-you-go over the subscription
    /// while looking signed in.
    fn auth_health(
        &self,
        mode: crate::auth_mode::AuthMode,
        env_present: &dyn Fn(&str) -> bool,
    ) -> Vec<AdapterCheck> {
        use crate::auth_mode::AuthMode;

        let vars = self.provider_env_vars();
        if vars.is_empty() {
            return vec![AdapterCheck::new(
                "auth.mode",
                "auth mode",
                CheckStatus::Unknown,
                Some(format!("{} does not declare a credential surface", self.id())),
            )];
        }
        match mode {
            AuthMode::Subscription => {
                let login = self.subscription_login_present();
                let mut checks = vec![AdapterCheck::new(
                    "auth.subscription-login",
                    "subscription login detected",
                    if login { CheckStatus::Ok } else { CheckStatus::Fail },
                    if login {
                        None
                    } else {
                        Some(format!(
                            "no subscription login detected for {} — sign in with its CLI first",
                            self.id()
                        ))
                    },
                )];
                if let Some(var) = vars.iter().find(|v| env_present(v)) {
                    checks.push(AdapterCheck::new(
                        "auth.shadow",
                        "subscription not shadowed by api key",
                        CheckStatus::Fail,
                        Some(format!(
                            "{var} is set in the daemon environment and shadows the \
                             subscription login — unset it or switch {} to api_key",
                            self.id()
                        )),
                    ));
                }
                checks
            }
            AuthMode::ApiKey => match vars.iter().find(|v| env_present(v)) {
                Some(var) => vec![AdapterCheck::new(
                    "auth.credential",
                    "api key credential present",
                    CheckStatus::Ok,
                    Some(format!("via {var} environment variable")),
                )],
                None => vec![AdapterCheck::new(
                    "auth.credential",
                    "api key credential present",
                    CheckStatus::Fail,
                    Some(format!(
                        "no provider credential environment variable is set ({}) — \
                         export one or switch {} to subscription",
                        vars.join(", "),
                        self.id()
                    )),
                )],
            },
        }
    }

    /// Default integration check — looks for the sensei MCP entry in the
    /// assistant's config file. Override for assistants that integrate via
    /// a different mechanism (Claude Code uses `claude plugin install` and
    /// records membership in `~/.claude/plugins/installed_plugins.json`).
    fn is_configured(&self) -> bool {
        check_mcp_in_config(&self.config_path(), self.mcp_key())
    }

    fn status(&self) -> AssistantStatus {
        AssistantStatus {
            id: self.id().to_string(),
            family: self.family().to_string(),
            installed: self.detect(),
            configured: self.is_configured(),
            config_path: self.config_path().to_string_lossy().into_owned(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct StubAssistant {
        configured: bool,
        configure_fails: bool,
    }
    impl Assistant for StubAssistant {
        fn id(&self) -> &str {
            "stub"
        }
        fn mcp_key(&self) -> &str {
            "mcpServers"
        }
        fn config_path(&self) -> PathBuf {
            PathBuf::from("/dev/null")
        }
        fn detect(&self) -> bool {
            true
        }
        fn configure(&self, _mcp_cmd: &str) -> Result<AssistantConfigureOk, String> {
            if self.configure_fails {
                Err("configure boom".to_string())
            } else {
                Ok(AssistantConfigureOk { plugin: false, warnings: vec![] })
            }
        }
        fn remove(&self) -> bool {
            true
        }
        fn is_configured(&self) -> bool {
            self.configured
        }
    }

    #[test]
    fn default_config_health_reflects_is_configured() {
        assert_eq!(
            StubAssistant { configured: true, ..Default::default() }.config_health()[0].status,
            CheckStatus::Ok
        );
        assert_eq!(
            StubAssistant { configured: false, ..Default::default() }.config_health()[0].status,
            CheckStatus::Fail
        );
    }

    #[test]
    fn default_upgrade_is_noop_ok_with_note() {
        // A non-Claude assistant (StubAssistant doesn't override upgrade) gets
        // the trait default: Ok, no plugin action, and a note explaining why.
        // This is the shape the fan-out surfaces for every file-based MCP
        // assistant after a sensei upgrade.
        let ok = StubAssistant::default().upgrade().expect("default upgrade is Ok");
        assert!(!ok.plugin, "default upgrade must not claim a plugin action");
        assert!(
            ok.warnings.iter().any(|w| w.contains("no upgrade action") && w.contains("stub")),
            "default upgrade note should name the assistant; got {:?}",
            ok.warnings
        );
    }

    #[test]
    fn default_resolve_maps_configure_success() {
        let r = StubAssistant { configured: false, ..Default::default() }.resolve("sensei-mcp");
        assert!(r.ok);
        assert_eq!(r.adapter_id, "stub");
        assert!(r.errors.is_empty());
    }

    #[test]
    fn default_resolve_maps_configure_error() {
        // The ok=false / errors mapping is load-bearing: Task 6's watchdog reads
        // `ok` to decide whether auto-repair succeeded.
        let r = StubAssistant { configured: false, configure_fails: true }.resolve("sensei-mcp");
        assert!(!r.ok);
        assert_eq!(r.adapter_id, "stub");
        assert_eq!(r.errors, vec!["configure boom".to_string()]);
        assert!(r.actions.is_empty());
    }

    /// An assistant that declares a credential surface (provider env vars +
    /// a subscription-login probe) gets the real auth-health checks.
    #[derive(Default)]
    struct AuthStubAssistant {
        login: bool,
    }

    impl Assistant for AuthStubAssistant {
        fn id(&self) -> &str {
            "auth-stub"
        }
        fn mcp_key(&self) -> &str {
            "mcpServers"
        }
        fn config_path(&self) -> PathBuf {
            PathBuf::from("/dev/null")
        }
        fn detect(&self) -> bool {
            true
        }
        fn configure(&self, _mcp_cmd: &str) -> Result<AssistantConfigureOk, String> {
            Ok(AssistantConfigureOk { plugin: false, warnings: vec![] })
        }
        fn remove(&self) -> bool {
            true
        }
        fn provider_env_vars(&self) -> &[&str] {
            &["AUTH_STUB_API_KEY"]
        }
        fn subscription_login_present(&self) -> bool {
            self.login
        }
    }

    fn check<'a>(checks: &'a [AdapterCheck], id: &str) -> &'a AdapterCheck {
        checks.iter().find(|c| c.id == id).unwrap_or_else(|| panic!("no check {id}"))
    }

    #[test]
    fn subscription_login_shadowed_by_env_key_fails_naming_the_variable() {
        use crate::auth_mode::AuthMode;

        let a = AuthStubAssistant { login: true };
        let checks = a.auth_health(AuthMode::Subscription, &|v| v == "AUTH_STUB_API_KEY");
        assert_eq!(check(&checks, "auth.subscription-login").status, CheckStatus::Ok);
        let shadow = check(&checks, "auth.shadow");
        assert_eq!(shadow.status, CheckStatus::Fail);
        assert!(
            shadow.detail.as_deref().unwrap_or("").contains("AUTH_STUB_API_KEY"),
            "names the shadowing variable: {:?}",
            shadow.detail
        );
    }

    #[test]
    fn subscription_login_with_clean_env_is_healthy() {
        use crate::auth_mode::AuthMode;

        let a = AuthStubAssistant { login: true };
        let checks = a.auth_health(AuthMode::Subscription, &|_| false);
        assert!(checks.iter().all(|c| c.status == CheckStatus::Ok), "all checks pass: {checks:?}");
    }

    #[test]
    fn subscription_without_login_fails() {
        use crate::auth_mode::AuthMode;

        let a = AuthStubAssistant { login: false };
        let checks = a.auth_health(AuthMode::Subscription, &|_| false);
        assert_eq!(check(&checks, "auth.subscription-login").status, CheckStatus::Fail);
    }

    #[test]
    fn api_key_mode_checks_env_credential_presence() {
        use crate::auth_mode::AuthMode;

        let a = AuthStubAssistant { login: false };
        let present = a.auth_health(AuthMode::ApiKey, &|v| v == "AUTH_STUB_API_KEY");
        assert_eq!(check(&present, "auth.credential").status, CheckStatus::Ok);

        let absent = a.auth_health(AuthMode::ApiKey, &|_| false);
        let cred = check(&absent, "auth.credential");
        assert_eq!(cred.status, CheckStatus::Fail);
        assert!(
            cred.detail.as_deref().unwrap_or("").contains("AUTH_STUB_API_KEY"),
            "names the missing variable: {:?}",
            cred.detail
        );
    }

    #[test]
    fn assistant_without_a_credential_surface_reports_unknown() {
        use crate::auth_mode::AuthMode;

        let checks = StubAssistant::default().auth_health(AuthMode::Subscription, &|_| false);
        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0].status, CheckStatus::Unknown);
    }
}
