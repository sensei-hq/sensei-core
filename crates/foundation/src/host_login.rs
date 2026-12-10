//! Host-side Postgres login verification (sensei-hq/sensei#7).
//!
//! On Windows the health checks run Postgres tools inside the `sensei-pg`
//! container, where the image trusts local connections, so they never test
//! the login the daemon actually uses: TCP to the published port with
//! `PGUSER`/`PGPASSWORD` from the environment. This probe connects the way
//! the daemon does and runs `select 1`, so a volume-fixed password that no
//! longer matches `~/.sensei/.env` is reported by name.

/// A failed host login, classified so the password-reset remedy shows only
/// for auth failure. Carries Postgres's error text, never the password value.
#[derive(Debug, Clone, PartialEq)]
pub enum HostLoginError {
    /// Postgres rejected the credentials (`password authentication failed`).
    PasswordAuth(String),
    /// Anything else (unreachable, timeout, other SQL error).
    Other(String),
}

/// Classifies a Postgres error message: only the auth rejection is the
/// password path; everything else is the raw error.
pub fn classify(error: &str) -> HostLoginError {
    if error.contains("password authentication failed") {
        HostLoginError::PasswordAuth(error.to_string())
    } else {
        HostLoginError::Other(error.to_string())
    }
}

/// The URL the probe connects with: the same one the daemon uses, so the
/// probe cannot drift from the daemon's connection path.
pub fn probe_url(db_name: &str) -> Result<String, HostLoginError> {
    crate::config::database_url(db_name).map_err(HostLoginError::Other)
}

/// Verify the daemon's host login: connect over TCP with the environment
/// credentials and run `select 1`. Sync wrapper (checks are sync), so the
/// connect runs on a current-thread runtime as `deploy_with_source` does;
/// both connect and query are bounded by `DEFAULT_CHECKER_TIMEOUT`.
pub fn host_login_probe(db_name: &str) -> Result<(), HostLoginError> {
    let url = probe_url(db_name)?;
    probe_with_url(&url)
}

/// The probe against an explicit URL (probe tests inject a wrong user).
pub(crate) fn probe_with_url(url: &str) -> Result<(), HostLoginError> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| HostLoginError::Other(format!("tokio runtime error: {e}")))?;
    rt.block_on(async move {
        use sqlx_core::connection::Connection;
        use sqlx_core::executor::Executor;
        let timeout = crate::process_util::DEFAULT_CHECKER_TIMEOUT;
        let mut conn = tokio::time::timeout(timeout, sqlx_postgres::PgConnection::connect(url))
            .await
            .map_err(|_| HostLoginError::Other("host login connect timed out".to_string()))?
            .map_err(|e| classify(&e.to_string()))?;
        tokio::time::timeout(timeout, conn.execute("select 1"))
            .await
            .map_err(|_| HostLoginError::Other("host login query timed out".to_string()))?
            .map_err(|e| classify(&e.to_string()))?;
        conn.close().await.map_err(|e| HostLoginError::Other(e.to_string()))?;
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn password_auth_classifies_as_password_path() {
        let err = classify("password authentication failed for user \"sensei\"");
        assert!(matches!(err, HostLoginError::PasswordAuth(_)), "{err:?}");
    }

    #[test]
    fn probe_url_is_the_database_url() {
        let db = "sensei_test";
        assert_eq!(
            probe_url(db).unwrap(),
            crate::config::database_url(db).unwrap(),
            "no second URL builder: the probe must use the daemon's URL"
        );
    }

    #[test]
    fn password_auth_text_carries_no_secret() {
        let err = classify("password authentication failed for user \"sensei\"");
        let text = match &err {
            HostLoginError::PasswordAuth(s) => s.clone(),
            HostLoginError::Other(s) => s.clone(),
        };
        assert!(text.contains("password authentication failed"));
        assert!(!text.contains("hunter2"), "the outcome must not carry the password value");
    }

    /// Live path against a real database (runs only with `--ignored`):
    /// proves the probe succeeds with the environment credentials,
    /// classifies a wrong password as `PasswordAuth`, and classifies an
    /// unreachable target as `Other`.
    #[test]
    #[ignore]
    fn probe_live_against_a_database() {
        let db = match std::env::var("SENSEI_SELFTEST_DB") {
            Ok(db) => db,
            Err(_) => {
                eprintln!("skipped: SENSEI_SELFTEST_DB is not set");
                return;
            }
        };
        assert!(host_login_probe(&db).is_ok(), "the probe must succeed with correct credentials");
        // A wrong user against the same server must classify as PasswordAuth.
        let url = probe_url(&db).unwrap();
        let wrong = url.replacen(
            &format!(
                "{}:",
                crate::credentials::current(crate::credentials::PGUSER)
                    .unwrap()
                    .unwrap_or_default()
            ),
            "nobody_probe:",
            1,
        );
        assert_ne!(wrong, url, "the URL must carry the user for replacement");
        let auth = probe_with_url(&wrong).unwrap_err();
        assert!(matches!(auth, HostLoginError::PasswordAuth(_)), "{auth:?}");
        // An unreachable database name classifies as Other, never PasswordAuth.
        let missing = host_login_probe("definitely_not_a_real_db_xyz").unwrap_err();
        assert!(matches!(missing, HostLoginError::Other(_)), "{missing:?}");
    }

    #[test]
    fn anything_else_classifies_as_other() {
        for msg in
            ["connection refused", "timeout expired", "database \"sensei\" does not exist", ""]
        {
            assert!(matches!(classify(msg), HostLoginError::Other(_)), "{msg:?}");
        }
    }
}
