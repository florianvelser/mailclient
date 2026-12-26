//! Passwörter im Secret Service (GNOME Keyring, KWallet, …).

use std::collections::HashMap;

use tokio::sync::OnceCell;

use crate::error::{Error, Result};
use crate::models::Account;

/// Unabhängig von der App-ID, damit deren Änderung keine Passwörter verwaist.
const KEYRING_ID: &str = "org.example.Mailclient";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Service {
    Imap,
    Smtp,
}

impl Service {
    fn name(self) -> &'static str {
        match self {
            Self::Imap => "imap",
            Self::Smtp => "smtp",
        }
    }
}

/// Womit sich ein Konto anmeldet.
#[derive(Clone)]
pub enum Credential {
    Password(String),
    /// Zugriffstoken für SASL XOAUTH2
    OAuth2(String),
}

#[derive(Default)]
pub struct Secrets {
    keyring: OnceCell<oo7::Keyring>,
}

impl Secrets {
    async fn keyring(&self) -> Result<&oo7::Keyring> {
        let keyring = self.keyring.get_or_try_init(oo7::Keyring::new).await?;
        // Zeigt bei gesperrtem Schlüsselbund den Entsperrdialog des Systems.
        keyring.unlock().await?;
        Ok(keyring)
    }

    fn attributes(key: &str, service: Service) -> HashMap<&'static str, String> {
        HashMap::from([
            ("application", KEYRING_ID.to_owned()),
            ("account", key.to_owned()),
            ("service", service.name().to_owned()),
        ])
    }

    pub async fn store(
        &self,
        key: &str,
        service: Service,
        email: &str,
        password: &str,
    ) -> Result<()> {
        let label = format!("Mailclient: {email} ({})", service.name().to_uppercase());
        self.keyring()
            .await?
            .create_item(&label, &Self::attributes(key, service), password, true)
            .await?;
        Ok(())
    }

    pub async fn find(&self, key: &str, service: Service) -> Result<Option<String>> {
        let items = self
            .keyring()
            .await?
            .search_items(&Self::attributes(key, service))
            .await?;
        let Some(item) = items.first() else {
            return Ok(None);
        };
        let secret = item.secret().await?;
        String::from_utf8(secret.as_bytes().to_vec())
            .map(Some)
            .map_err(|_| Error::MissingPassword)
    }

    /// Das SMTP-Passwort ist optional; ohne eigenes gilt das IMAP-Passwort.
    pub async fn load(&self, key: &str, service: Service) -> Result<String> {
        if let Some(password) = self.find(key, service).await? {
            return Ok(password);
        }
        if service == Service::Smtp
            && let Some(password) = self.find(key, Service::Imap).await?
        {
            return Ok(password);
        }
        Err(Error::MissingPassword)
    }

    /// Anmeldedaten eines Kontos, je nach Einrichtung aus dem Schlüsselbund
    /// oder den GNOME-Online-Konten.
    pub async fn credential(&self, account: &Account, service: Service) -> Result<Credential> {
        match &account.goa_id {
            Some(id) => super::goa::credential(id, service == Service::Smtp).await,
            None => self
                .load(&account.secret_key, service)
                .await
                .map(Credential::Password),
        }
    }

    pub async fn delete(&self, key: &str, service: Service) -> Result<()> {
        self.keyring()
            .await?
            .delete(&Self::attributes(key, service))
            .await?;
        Ok(())
    }
}
