use std::collections::HashMap;
use std::sync::Mutex;

use anyhow::{Context, Result};

const SERVICE_NAME: &str = "ferrite-ai-harness";

/// Abstraction over secret storage (Windows Credential Manager in production,
/// in-memory store for deterministic tests).
pub trait SecretStore: Send + Sync {
    fn set_secret(&self, key: &str, value: &str) -> Result<()>;
    fn get_secret(&self, key: &str) -> Result<Option<String>>;
    fn delete_secret(&self, key: &str) -> Result<()>;
}

/// OS-native credential store backed by `keyring` (Windows Credential Manager on Windows).
#[derive(Debug, Default, Clone)]
pub struct OsSecretStore {
    service: String,
}

impl OsSecretStore {
    pub fn new() -> Self {
        Self {
            service: SERVICE_NAME.to_string(),
        }
    }

    pub fn for_service(service: impl Into<String>) -> Self {
        Self {
            service: service.into(),
        }
    }

    /// Standard secret key name for an AI provider's API key.
    pub fn provider_key_name(provider: &str) -> String {
        format!("provider:{}:api_key", provider.trim().to_lowercase())
    }
}

impl SecretStore for OsSecretStore {
    fn set_secret(&self, key: &str, value: &str) -> Result<()> {
        let entry = keyring::Entry::new(&self.service, key)
            .with_context(|| format!("Failed to open OS credential entry '{}'", key))?;
        entry
            .set_password(value)
            .with_context(|| format!("Failed to store secret '{}' in OS credential store", key))?;
        Ok(())
    }

    fn get_secret(&self, key: &str) -> Result<Option<String>> {
        let entry = keyring::Entry::new(&self.service, key)
            .with_context(|| format!("Failed to open OS credential entry '{}'", key))?;
        match entry.get_password() {
            Ok(secret) => Ok(Some(secret)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(err) => Err(anyhow::anyhow!(
                "Failed to read secret '{}' from OS credential store: {}",
                key,
                err
            )),
        }
    }

    fn delete_secret(&self, key: &str) -> Result<()> {
        let entry = keyring::Entry::new(&self.service, key)
            .with_context(|| format!("Failed to open OS credential entry '{}'", key))?;
        match entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(err) => Err(anyhow::anyhow!(
                "Failed to delete secret '{}' from OS credential store: {}",
                key,
                err
            )),
        }
    }
}

/// Thread-safe in-memory secret store for tests.
#[derive(Debug, Default)]
pub struct MemorySecretStore {
    entries: Mutex<HashMap<String, String>>,
}

impl MemorySecretStore {
    pub fn new() -> Self {
        Self::default()
    }
}

impl SecretStore for MemorySecretStore {
    fn set_secret(&self, key: &str, value: &str) -> Result<()> {
        let mut map = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        map.insert(key.to_string(), value.to_string());
        Ok(())
    }

    fn get_secret(&self, key: &str) -> Result<Option<String>> {
        let map = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Ok(map.get(key).cloned())
    }

    fn delete_secret(&self, key: &str) -> Result<()> {
        let mut map = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        map.remove(key);
        Ok(())
    }
}
