//! Secrets in the operating system's own store, found by attributes such as
//! `service=splitwise, account=api_token`:
//! - Linux: the desktop keyring (the Secret Service, as GNOME Keyring or KWallet provide it),
//!   reached over D-Bus from here, with no `secret-tool` process. The item other tools store with
//!   those attributes is the one Ledgerly reads and replaces.
//! - Windows: the Credential Manager, as a generic credential named after the service and account.
//! - macOS: the login Keychain, as a password item named the same way.

use anyhow::Result;

pub const SPLITWISE: [(&str, &str); 2] = [("service", "splitwise"), ("account", "api_token")];
/// Dropbox's refresh token for Ledgerly's sync.
pub const DROPBOX: [(&str, &str); 2] = [("service", "ledgerly-dropbox"), ("account", "refresh_token")];

#[cfg(target_os = "linux")]
mod store {
    use anyhow::{Context, Result};
    use secret_service::EncryptionType;
    use secret_service::blocking::SecretService;
    use std::collections::HashMap;

    fn connect() -> Result<SecretService<'static>> {
        SecretService::connect(EncryptionType::Dh).context("cannot reach the desktop keyring (Secret Service)")
    }

    pub fn read(attributes: &[(&str, &str)]) -> Result<Option<String>> {
        let ss = connect()?;
        let found = ss.search_items(attributes.iter().copied().collect::<HashMap<_, _>>())?;
        let item = match (found.unlocked.into_iter().next(), found.locked.into_iter().next()) {
            (Some(item), _) => item,
            (None, Some(item)) => {
                item.unlock().context("the keyring is locked")?;
                item
            }
            (None, None) => return Ok(None),
        };
        let secret = item.get_secret()?;
        Ok(Some(String::from_utf8(secret).context("the stored secret is not text")?.trim().to_string()))
    }

    pub fn store(label: &str, attributes: &[(&str, &str)], secret: &str) -> Result<()> {
        let ss = connect()?;
        let collection = ss.get_default_collection().context("the keyring has no default collection")?;
        if collection.is_locked()? {
            collection.unlock().context("the keyring is locked")?;
        }
        collection.create_item(label, attributes.iter().copied().collect::<HashMap<_, _>>(), secret.trim().as_bytes(), true, "text/plain")?;
        Ok(())
    }
}

#[cfg(any(windows, target_os = "macos"))]
mod store {
    use anyhow::{Result, anyhow};

    /// The credential's target is named after the `service` and `account` attributes.
    fn entry(attributes: &[(&str, &str)]) -> Result<keyring::Entry> {
        let value = |key: &str| attributes.iter().find(|(k, _)| *k == key).map(|(_, v)| *v);
        let service = value("service").ok_or_else(|| anyhow!("a secret needs a service attribute"))?;
        Ok(keyring::Entry::new(service, value("account").unwrap_or("default"))?)
    }

    pub fn read(attributes: &[(&str, &str)]) -> Result<Option<String>> {
        match entry(attributes)?.get_password() {
            Ok(s) => Ok(Some(s.trim().to_string())),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    pub fn store(_label: &str, attributes: &[(&str, &str)], secret: &str) -> Result<()> {
        entry(attributes)?.set_password(secret.trim())?;
        Ok(())
    }
}

#[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
mod store {
    use anyhow::{Result, bail};

    pub fn read(_attributes: &[(&str, &str)]) -> Result<Option<String>> {
        bail!("storing secrets is not supported on this system yet")
    }

    pub fn store(_label: &str, _attributes: &[(&str, &str)], _secret: &str) -> Result<()> {
        bail!("storing secrets is not supported on this system yet")
    }
}

/// The secret with these attributes, if the store has one (unlocking it if needed).
pub fn read(attributes: &[(&str, &str)]) -> Result<Option<String>> {
    store::read(attributes)
}

/// Stores (or replaces) the secret with these attributes.
pub fn store(label: &str, attributes: &[(&str, &str)], secret: &str) -> Result<()> {
    store::store(label, attributes, secret)
}
