//! GNOME-Online-Konten: Anmeldung per OAuth2 (z. B. Google), ohne dass dieses
//! Programm Zugangsdaten sieht oder eine eigene Client-Registrierung braucht.

use std::collections::HashMap;

use zbus::{Connection, OwnedObjectPath, OwnedVariant};

use super::secrets::Credential;
use crate::error::{Error, Result};
use crate::models::{Account, Security, ServerConfig, SyncPeriod};

const SERVICE: &str = "org.gnome.OnlineAccounts";
const ROOT: &str = "/org/gnome/OnlineAccounts";
const ACCOUNT: &str = "org.gnome.OnlineAccounts.Account";
const MAIL: &str = "org.gnome.OnlineAccounts.Mail";
const OAUTH2: &str = "org.gnome.OnlineAccounts.OAuth2Based";
const PASSWORD: &str = "org.gnome.OnlineAccounts.PasswordBased";

type Properties = HashMap<String, OwnedVariant>;
type Interfaces = HashMap<String, Properties>;

fn text(properties: &Properties, name: &str) -> String {
    properties
        .get(name)
        .and_then(|value| value.downcast_ref::<&str>().ok())
        .unwrap_or_default()
        .to_owned()
}

fn flag(properties: &Properties, name: &str) -> bool {
    properties
        .get(name)
        .and_then(|value| value.downcast_ref::<bool>().ok())
        .unwrap_or_default()
}

async fn objects(bus: &Connection) -> Result<HashMap<OwnedObjectPath, Interfaces>> {
    let reply = bus
        .call_method(
            Some(SERVICE),
            ROOT,
            Some("org.freedesktop.DBus.ObjectManager"),
            "GetManagedObjects",
            &(),
        )
        .await?;
    Ok(reply.body().deserialize()?)
}

/// `host` oder `host:port`
fn server(properties: &Properties, prefix: &str, ports: (u16, u16)) -> Option<ServerConfig> {
    // Unverschlüsselte Verbindungen bietet dieses Programm nicht an.
    let security = if flag(properties, &format!("{prefix}UseSsl")) {
        Security::Tls
    } else if flag(properties, &format!("{prefix}UseTls")) {
        Security::StartTls
    } else {
        return None;
    };
    let address = text(properties, &format!("{prefix}Host"));
    let (host, port) = match address.rsplit_once(':') {
        Some((host, port)) => (host.to_owned(), port.parse().ok()?),
        None => (
            address,
            if security == Security::Tls {
                ports.0
            } else {
                ports.1
            },
        ),
    };
    let mut username = text(properties, &format!("{prefix}UserName"));
    if username.is_empty() {
        username = text(properties, "EmailAddress");
    }
    (!host.is_empty()).then_some(ServerConfig {
        host,
        port,
        security,
        username,
    })
}

fn to_account(interfaces: &Interfaces) -> Option<Account> {
    let (account, mail) = (interfaces.get(ACCOUNT)?, interfaces.get(MAIL)?);
    let usable = !flag(account, "MailDisabled")
        && flag(mail, "ImapSupported")
        && flag(mail, "SmtpSupported")
        && (interfaces.contains_key(OAUTH2) || interfaces.contains_key(PASSWORD));
    if !usable {
        return None;
    }
    let email = text(mail, "EmailAddress");
    let name = text(mail, "Name");
    Some(Account {
        id: 0,
        secret_key: String::new(),
        goa_id: Some(text(account, "Id")),
        sender_name: if name.is_empty() { email.clone() } else { name },
        email,
        imap: server(mail, "Imap", (993, 143))?,
        smtp: server(mail, "Smtp", (465, 587))?,
        sync_period: SyncPeriod::default(),
        prune_old: true,
    })
}

/// Alle in GNOME eingerichteten Konten, die sich als Mailkonto eignen.
pub async fn accounts() -> Result<Vec<Account>> {
    let bus = Connection::session().await?;
    let mut accounts: Vec<_> = objects(&bus)
        .await?
        .values()
        .filter_map(to_account)
        .collect();
    accounts.sort_by(|a, b| a.email.cmp(&b.email));
    Ok(accounts)
}

/// Aktuelles Zugriffstoken; GNOME erneuert es bei Bedarf selbst.
pub async fn credential(goa_id: &str, smtp: bool) -> Result<Credential> {
    let bus = Connection::session().await?;
    let (path, interfaces) = objects(&bus)
        .await?
        .into_iter()
        .find(|(_, interfaces)| {
            interfaces
                .get(ACCOUNT)
                .is_some_and(|a| text(a, "Id") == goa_id)
        })
        .ok_or_else(|| Error::Auth("Das Konto fehlt in den GNOME-Online-Konten".into()))?;
    let call = |interface: &'static str, method: &'static str| {
        let (bus, path) = (bus.clone(), path.clone());
        async move {
            bus.call_method(Some(SERVICE), &path, Some(interface), method, &())
                .await
                .map_err(|error| {
                    Error::Auth(format!(
                        "Bitte in den GNOME-Einstellungen unter „Online-Konten“ neu anmelden ({error})"
                    ))
                })
        }
    };
    call(ACCOUNT, "EnsureCredentials").await?;
    if interfaces.contains_key(OAUTH2) {
        let reply = call(OAUTH2, "GetAccessToken").await?;
        let (token, _expires): (String, i32) = reply.body().deserialize()?;
        return Ok(Credential::OAuth2(token));
    }
    let kind = if smtp {
        "smtp-password"
    } else {
        "imap-password"
    };
    let reply = bus
        .call_method(Some(SERVICE), &path, Some(PASSWORD), "GetPassword", &(kind))
        .await?;
    Ok(Credential::Password(reply.body().deserialize()?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use zbus::Variant;

    fn properties(list: &[(&str, Variant<'_>)]) -> Properties {
        list.iter()
            .map(|(name, value)| ((*name).to_owned(), value.try_to_owned().unwrap()))
            .collect()
    }

    #[test]
    fn google_account_is_recognized() {
        let mut interfaces = Interfaces::from([
            (
                ACCOUNT.to_owned(),
                properties(&[("Id", "account_1".into()), ("MailDisabled", false.into())]),
            ),
            (
                MAIL.to_owned(),
                properties(&[
                    ("EmailAddress", "eva@example.org".into()),
                    ("Name", "Eva".into()),
                    ("ImapSupported", true.into()),
                    ("ImapHost", "imap.gmail.com".into()),
                    ("ImapUserName", "eva@example.org".into()),
                    ("ImapUseSsl", true.into()),
                    ("SmtpSupported", true.into()),
                    ("SmtpHost", "smtp.gmail.com:587".into()),
                    ("SmtpUseTls", true.into()),
                ]),
            ),
            (OAUTH2.to_owned(), Properties::new()),
        ]);
        let account = to_account(&interfaces).unwrap();
        assert_eq!(account.goa_id.as_deref(), Some("account_1"));
        assert_eq!(
            (account.imap.port, account.imap.security),
            (993, Security::Tls)
        );
        assert_eq!(
            (account.smtp.port, account.smtp.security),
            (587, Security::StartTls)
        );
        assert_eq!(account.smtp.host, "smtp.gmail.com");
        assert_eq!(account.smtp.username, "eva@example.org");
        interfaces.remove(OAUTH2);
        assert!(to_account(&interfaces).is_none());
    }
}
