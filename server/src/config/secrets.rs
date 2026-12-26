//! The secret settings, each read from the file its `_FILE` variable names
//! or from the variable itself. A file keeps the value out of the process's
//! environment, which `/proc`, child processes, and debugging tools expose.

use std::collections::HashMap;
use std::io;
use std::path::Path;

use eyre::{Context, eyre};

/// Every variable that also has a `_FILE` form.
const SECRETS: [&str; 5] = [
    "CRISP_DATABASE_URL",
    "CRISP_PLATFORM_SEED",
    "CRISP_PLATFORM_RETIRED_SEEDS",
    "CRISP_OIDC_CLIENT_SECRET",
    "CRISP_OIDC_CLIENT_KEY",
];

/// Reads, through `read`, the secrets whose `_FILE` variable is set, by the
/// name of the variable each stands in for. One trailing newline is dropped.
///
/// # Errors
///
/// Returns an error if a secret is set in both forms, or if a file cannot be
/// read; it names the variable and the path, never the content.
pub(super) fn from_files(
    set: &impl Fn(&str) -> Option<String>,
    read: impl Fn(&Path) -> io::Result<String>,
) -> eyre::Result<HashMap<&'static str, String>> {
    let mut secrets = HashMap::new();
    for name in SECRETS {
        let variable = format!("{name}_FILE");
        let Some(path) = set(&variable) else {
            continue;
        };
        if set(name).is_some() {
            return Err(eyre!("{variable} and {name} are both set: remove one"));
        }
        let mut value = read(Path::new(&path))
            .wrap_err_with(|| format!("{variable} names {path:?}, which cannot be read"))?;
        if value.ends_with('\n') {
            value.pop();
            if value.ends_with('\r') {
                value.pop();
            }
        }
        tracing::debug!(variable, path, "read a secret from its file");
        secrets.insert(name, value);
    }
    Ok(secrets)
}

/// Reads the required secret `name` through `set`.
///
/// # Errors
///
/// Returns an error if neither form gives it a value.
pub(super) fn required(set: &impl Fn(&str) -> Option<String>, name: &str) -> eyre::Result<String> {
    set(name).ok_or_else(|| {
        eyre!("{name}_FILE (or {name}) is required, and an empty file or value counts as unset")
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Config, RetiredKey};

    const SEED: &str = "2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a";
    const URL: &str = "postgresql://localhost/crisp";

    fn lookup<'a>(vars: &'a [(&str, &str)]) -> impl Fn(&str) -> Option<String> + 'a {
        |key| {
            let found = vars.iter().find(|(name, _)| *name == key);
            found.map(|(_, value)| (*value).to_owned())
        }
    }

    fn load(vars: &[(&str, &str)]) -> eyre::Result<Config> {
        Config::from_lookup(lookup(vars))
    }

    /// What `CRISP_PLATFORM_SEED` is when its file holds `content`.
    fn seed_from(content: &str) -> String {
        let vars = [("CRISP_PLATFORM_SEED_FILE", "/seed")];
        let mut secrets = from_files(&lookup(&vars), |path| {
            assert_eq!(path, Path::new("/seed"));
            Ok(content.to_owned())
        })
        .unwrap();
        assert_eq!(secrets.len(), 1);
        secrets.remove("CRISP_PLATFORM_SEED").unwrap()
    }

    #[test]
    fn one_trailing_newline_is_dropped() {
        assert_eq!(seed_from("a"), "a");
        assert_eq!(seed_from("a\n"), "a");
        assert_eq!(seed_from("a\r\n"), "a");
        assert_eq!(seed_from("a\n\n"), "a\n");
        assert_eq!(seed_from("a\r"), "a\r");
        assert_eq!(seed_from("\n a \n"), "\n a ");
        assert_eq!(seed_from(""), "");
    }

    #[test]
    fn both_forms_together_are_refused() {
        for name in SECRETS {
            let file = format!("{name}_FILE");
            let vars = [(name, "hunter2"), (file.as_str(), "/secret")];
            let error = from_files(&lookup(&vars), |_| Ok(String::new())).unwrap_err();
            let error = format!("{error:?}");
            assert!(error.contains(&format!("{file} and {name}")), "{error}");
            assert!(!error.contains("hunter2"), "{error}");
        }
    }

    #[test]
    fn an_unreadable_file_is_named_with_its_variable() {
        for name in SECRETS {
            let file = format!("{name}_FILE");
            let vars = [(file.as_str(), "/no/such/secret")];
            let error = from_files(&lookup(&vars), |_| Err(io::ErrorKind::NotFound.into()));
            let error = error.unwrap_err().to_string();
            assert!(error.contains(&file), "{error}");
            assert!(error.contains("/no/such/secret"), "{error}");
        }
    }

    #[test]
    fn an_empty_file_counts_as_unset() {
        let empty = "/dev/null";
        let config = load(&[
            ("CRISP_DATABASE_URL", URL),
            ("CRISP_PLATFORM_SEED", SEED),
            ("CRISP_PLATFORM_RETIRED_SEEDS_FILE", empty),
            ("CRISP_OIDC_CLIENT_SECRET_FILE", empty),
            ("CRISP_OIDC_CLIENT_KEY_FILE", empty),
        ])
        .unwrap();
        assert!(config.platform_retired.is_empty());
        assert!(config.oidc.is_none());

        let error = load(&[
            ("CRISP_DATABASE_URL", URL),
            ("CRISP_PLATFORM_SEED_FILE", empty),
        ]);
        let error = error.unwrap_err().to_string();
        assert!(error.contains("CRISP_PLATFORM_SEED_FILE"), "{error}");
    }

    #[test]
    fn missing_required_secrets_are_reported() {
        for (given, missing) in [
            (("CRISP_PLATFORM_SEED", SEED), "CRISP_DATABASE_URL"),
            (("CRISP_DATABASE_URL", URL), "CRISP_PLATFORM_SEED"),
        ] {
            let error = load(&[given]).unwrap_err().to_string();
            assert!(error.contains(missing), "{error}");
        }
    }

    #[test]
    fn malformed_seed_is_rejected() {
        for bad in ["zz", "2a2a"] {
            let vars = [("CRISP_DATABASE_URL", URL), ("CRISP_PLATFORM_SEED", bad)];
            assert!(load(&vars).is_err(), "{bad}");
        }
    }

    #[test]
    fn retired_platform_seeds_are_read_from_the_environment() {
        let with = |retired: &str| {
            load(&[
                ("CRISP_DATABASE_URL", URL),
                ("CRISP_PLATFORM_SEED", SEED),
                ("CRISP_PLATFORM_RETIRED_SEEDS", retired),
            ])
        };
        let config = with(&format!("{}@1700000000", "01".repeat(32))).unwrap();
        assert_eq!(
            config.platform_retired,
            [RetiredKey {
                seed: [1; 32],
                valid_until: 1_700_000_000
            }]
        );
        assert!(with(SEED).is_err());
    }
}
