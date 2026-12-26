//! Every Silicon address Ting uses, and the one way each of them is chosen.
//!
//! Pages live on `<app>.teamofsilicons.com` and backends on `backend.<app>.teamofsilicons.com`.
//! An address comes from its command-line flag, its environment variable, the saved setting
//! (`ting config set`), then the default here. `ting` and `ting-server` read the same saved
//! settings, so whoever runs both sets an address once. Nothing else in the Rust code spells an
//! address out.
use crate::{Error, Result, real_home};
use serde_json::{Value, json};
use std::{collections::BTreeMap, fs, path::Path};

pub struct Endpoint {
    /// The flag (`--accounts-backend-url`) and the saved setting (`accounts-backend-url`).
    pub name: &'static str,
    pub env: &'static str,
    pub default: &'static str,
}
pub const TING_BACKEND: Endpoint = Endpoint {
    name: "ting-backend-url",
    env: "SILICON_TING_BACKEND_URL",
    default: "https://backend.ting.teamofsilicons.com",
};
pub const TING_PAGES: Endpoint = Endpoint {
    name: "ting-url",
    env: "SILICON_TING_URL",
    default: "https://ting.teamofsilicons.com",
};
pub const ACCOUNTS_BACKEND: Endpoint = Endpoint {
    name: "accounts-backend-url",
    env: "SILICON_ACCOUNTS_BACKEND_URL",
    default: "https://backend.accounts.teamofsilicons.com",
};
pub const APPS_BACKEND: Endpoint = Endpoint {
    name: "apps-backend-url",
    env: "SILICON_APPS_BACKEND_URL",
    default: "https://backend.apps.teamofsilicons.com",
};
pub const APPS_PAGES: Endpoint = Endpoint {
    name: "apps-url",
    env: "SILICON_APPS_URL",
    default: "https://apps.teamofsilicons.com",
};
pub const ALL: [&Endpoint; 5] = [
    &TING_BACKEND,
    &TING_PAGES,
    &ACCOUNTS_BACKEND,
    &APPS_BACKEND,
    &APPS_PAGES,
];

/// Names that chose an address up to 0.4. Reading past one would quietly use another address and
/// send it credentials, so a leftover stops the program instead.
const REMOVED: [(&str, &str); 6] = [
    ("TING_API_URL", "SILICON_TING_BACKEND_URL"),
    ("TING_PUBLIC_ORIGIN", "SILICON_TING_BACKEND_URL"),
    ("TING_FRONTEND_ORIGIN", "SILICON_TING_URL"),
    ("TING_DOCS_URL", "SILICON_TING_URL"),
    ("TING_ACCOUNTS_URL", "SILICON_ACCOUNTS_BACKEND_URL"),
    ("TING_APPS_URL", "SILICON_APPS_BACKEND_URL"),
];
pub fn refuse_removed_names() -> Result<()> {
    for (old, new) in REMOVED {
        if std::env::var_os(old).is_some() {
            return Err(Error::input(format!(
                "{old} is no longer read. Set {new} instead and remove {old}."
            )));
        }
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Address {
    pub url: String,
    pub source: &'static str,
}
impl Endpoint {
    pub fn named(name: &str) -> Option<&'static Endpoint> {
        ALL.into_iter().find(|endpoint| endpoint.name == name)
    }
    /// Flag, then environment, then saved setting, then default.
    pub fn resolve(&self, flag: Option<&str>, saved: &Saved) -> Result<Address> {
        self.choose(flag, std::env::var(self.env).ok().as_deref(), saved)
    }
    fn choose(&self, flag: Option<&str>, env: Option<&str>, saved: &Saved) -> Result<Address> {
        let (raw, source) = [
            (flag, "flag"),
            (env.filter(|value| !value.is_empty()), "environment"),
            (saved.get(self), "saved"),
        ]
        .into_iter()
        .find_map(|(value, source)| value.map(|value| (value, source)))
        .unwrap_or((self.default, "default"));
        Ok(Address {
            url: self.origin(raw)?,
            source,
        })
    }
    pub fn origin(&self, raw: &str) -> Result<String> {
        crate::api_origin(raw).map_err(|_| {
            Error::input(format!(
                "{} must be an HTTPS address such as {} (HTTP only on this computer), with no credentials, path, query or fragment.",
                self.name, self.default
            ))
        })
    }
}

/// The addresses saved with `ting config set`, in the private `.ting` directory.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Saved(BTreeMap<String, String>);
impl Saved {
    pub const FILE: &'static str = "config.json";
    /// Reads without creating anything, so a service with no home directory simply has none.
    pub fn load() -> Result<Self> {
        let base = match std::env::var_os("SILICON_HOME").filter(|path| !path.is_empty()) {
            Some(path) => path.into(),
            None => match real_home() {
                Ok(home) => home,
                Err(_) => return Ok(Self::default()),
            },
        };
        Self::read(&base.join(".ting").join(Self::FILE))
    }
    pub fn read(path: &Path) -> Result<Self> {
        let invalid = || {
            Error::input(format!(
                "Could not read the saved addresses in {}. Fix or remove that file.",
                path.display()
            ))
        };
        match fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map(Self)
                .map_err(|_| invalid()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(_) => Err(invalid()),
        }
    }
    pub fn get(&self, endpoint: &Endpoint) -> Option<&str> {
        self.0.get(endpoint.name).map(String::as_str)
    }
    pub fn set(&mut self, endpoint: &Endpoint, url: &str) -> Result<()> {
        self.0.insert(endpoint.name.into(), endpoint.origin(url)?);
        Ok(())
    }
    pub fn unset(&mut self, endpoint: &Endpoint) {
        self.0.remove(endpoint.name);
    }
    pub fn to_value(&self) -> Value {
        json!(self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flag_beats_environment_beats_saved_beats_default() {
        let mut saved = Saved::default();
        let choose = |flag, env, saved: &Saved| ACCOUNTS_BACKEND.choose(flag, env, saved).unwrap();
        assert_eq!(choose(None, None, &saved).url, ACCOUNTS_BACKEND.default);
        assert_eq!(choose(None, Some(""), &saved).source, "default");
        saved
            .set(&ACCOUNTS_BACKEND, "https://saved.example/")
            .unwrap();
        assert_eq!(choose(None, None, &saved).url, "https://saved.example");
        let env = Some("https://env.example");
        assert_eq!(choose(None, env, &saved).source, "environment");
        let flag = choose(Some("https://flag.example"), env, &saved);
        assert_eq!(
            (flag.url.as_str(), flag.source),
            ("https://flag.example", "flag")
        );
        saved.unset(&ACCOUNTS_BACKEND);
        assert_eq!(choose(None, None, &saved).source, "default");
    }

    #[test]
    fn addresses_need_https_except_on_this_computer() {
        for url in [
            "http://accounts.example",
            "https://accounts.example/path",
            "https://user:pass@accounts.example",
            "accounts.example",
            "",
        ] {
            assert!(ACCOUNTS_BACKEND.origin(url).is_err(), "{url}");
        }
        for url in [
            "https://accounts.example",
            "http://127.0.0.1:9000",
            "http://localhost:9000",
        ] {
            assert_eq!(ACCOUNTS_BACKEND.origin(url).unwrap(), url);
        }
    }

    #[test]
    fn defaults_keep_pages_and_backends_apart() {
        for endpoint in ALL {
            let host = endpoint.default.strip_prefix("https://").unwrap();
            assert_eq!(
                endpoint.name.ends_with("-backend-url"),
                host.starts_with("backend."),
                "{}",
                endpoint.name
            );
            assert_eq!(
                endpoint.env,
                format!("SILICON_{}", endpoint.name.to_uppercase().replace('-', "_"))
            );
            assert_eq!(Endpoint::named(endpoint.name).unwrap().env, endpoint.env);
        }
    }
}
