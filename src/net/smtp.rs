//! Versand über SMTP mit `lettre`.

use std::time::Duration;

use lettre::address::Envelope;
use lettre::message::{Attachment, Mailbox, MultiPart, SinglePart, header::ContentType};
use lettre::transport::smtp::authentication::{Credentials, Mechanism};
use lettre::transport::smtp::client::{Tls, TlsParameters};
use lettre::{AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor};

use super::secrets::Credential;
use super::transfer_timeout;
use crate::error::{Error, Result};
use crate::models::{Account, Address, OutgoingMessage, Security, ServerConfig, parse_addresses};

const TIMEOUT: Duration = Duration::from_secs(60);

fn transport(
    server: &ServerConfig,
    credential: &Credential,
) -> Result<AsyncSmtpTransport<Tokio1Executor>> {
    let tls = TlsParameters::new(server.host.clone())?;
    let tls = match server.security {
        Security::Tls => Tls::Wrapper(tls),
        // `Required`: niemals unverschlüsselt weitermachen.
        Security::StartTls => Tls::Required(tls),
    };
    let (secret, mechanisms) = match credential {
        Credential::Password(password) => (password, vec![Mechanism::Plain, Mechanism::Login]),
        Credential::OAuth2(token) => (token, vec![Mechanism::Xoauth2]),
    };
    Ok(
        AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(&server.host)
            .port(server.port)
            .tls(tls)
            .credentials(Credentials::new(server.username.clone(), secret.clone()))
            .authentication(mechanisms)
            .timeout(Some(TIMEOUT))
            .build(),
    )
}

fn explain(error: lettre::transport::smtp::Error) -> Error {
    match error.status().map(|code| code.to_string()) {
        // 530/534/535: Authentifizierung nötig oder fehlgeschlagen
        Some(code) if ["530", "534", "535"].contains(&code.as_str()) => {
            Error::Auth(format!("SMTP: {error}"))
        }
        _ if error.is_timeout() => Error::Timeout,
        _ => Error::Smtp(error),
    }
}

/// Prüft Verbindung und Anmeldung, ohne etwas zu senden.
pub async fn verify(server: &ServerConfig, credential: &Credential) -> Result<()> {
    let ok = tokio::time::timeout(TIMEOUT, transport(server, credential)?.test_connection())
        .await
        .map_err(|_| Error::Timeout)?
        .map_err(explain)?;
    if ok {
        Ok(())
    } else {
        Err(Error::ConnectionLost)
    }
}

fn mailbox(address: Address) -> Result<Mailbox> {
    let email = address
        .email
        .parse()
        .map_err(|_| Error::Invalid(format!("Ungültige Adresse: {}", address.email)))?;
    let name = Some(address.name).filter(|name| !name.trim().is_empty());
    Ok(Mailbox::new(name, email))
}

/// Erstellt eine versandfertige Nachricht.
pub fn build(account: &Account, mail: &OutgoingMessage) -> Result<Message> {
    compose(account, mail, false)
}

/// Erstellt einen Entwurf: Empfänger dürfen fehlen, Bcc bleibt erhalten.
pub fn build_draft(account: &Account, mail: &OutgoingMessage) -> Result<Message> {
    compose(account, mail, true)
}

fn compose(account: &Account, mail: &OutgoingMessage, draft: bool) -> Result<Message> {
    let domain = account.email.rsplit('@').next().unwrap_or("localhost");
    let mut builder = Message::builder()
        .from(mailbox(Address {
            name: account.sender_name.clone(),
            email: account.email.clone(),
        })?)
        .subject(
            mail.subject
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" "),
        )
        .date_now()
        // Selbst erzeugt, damit der lokale Rechnername nicht in die Mail gerät.
        .message_id(Some(format!("<{}@{domain}>", uuid::Uuid::new_v4())));

    let parse = |input: &str| parse_addresses(input).map_err(Error::Invalid);
    let (to, cc, bcc) = (parse(&mail.to)?, parse(&mail.cc)?, parse(&mail.bcc)?);
    if draft {
        // `lettre` verlangt einen Umschlag; für die Ablage ist er bedeutungslos.
        let own = mailbox(Address {
            name: String::new(),
            email: account.email.clone(),
        })?
        .email;
        builder = builder
            .keep_bcc()
            .envelope(Envelope::new(Some(own.clone()), vec![own])?);
    } else if to.is_empty() && cc.is_empty() && bcc.is_empty() {
        return Err(Error::Invalid(
            "Bitte mindestens einen Empfänger angeben".into(),
        ));
    }
    for address in to {
        builder = builder.to(mailbox(address)?);
    }
    for address in cc {
        builder = builder.cc(mailbox(address)?);
    }
    for address in bcc {
        builder = builder.bcc(mailbox(address)?);
    }

    if let Some(id) = &mail.in_reply_to {
        builder = builder.in_reply_to(format!("<{id}>"));
    }
    if !mail.references.is_empty() {
        let ids: Vec<_> = mail.references.iter().map(|id| format!("<{id}>")).collect();
        builder = builder.references(ids.join(" "));
    }
    if mail.attachments.is_empty() {
        return Ok(builder
            .header(ContentType::TEXT_PLAIN)
            .body(mail.body.clone())?);
    }
    let mut parts = MultiPart::mixed().singlepart(SinglePart::plain(mail.body.clone()));
    for attachment in &mail.attachments {
        // Mails und Mehrteiliges dürfen laut MIME nicht Base64-kodiert sein.
        let kind = Some(attachment.mime.as_str())
            .filter(|mime| !mime.starts_with("message/") && !mime.starts_with("multipart/"))
            .and_then(|mime| ContentType::parse(mime).ok())
            .map_or_else(|| ContentType::parse("application/octet-stream"), Ok)
            .map_err(|e| Error::Internal(e.to_string()))?;
        parts = parts.singlepart(
            Attachment::new(attachment.name.clone()).body(attachment.data.clone(), kind),
        );
    }
    Ok(builder.multipart(parts)?)
}

pub async fn send(server: &ServerConfig, credential: &Credential, message: Message) -> Result<()> {
    let limit = transfer_timeout(message.formatted().len());
    tokio::time::timeout(limit, transport(server, credential)?.send(message))
        .await
        .map_err(|_| Error::Timeout)?
        .map_err(explain)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::SyncPeriod;

    fn account() -> Account {
        let server = ServerConfig {
            host: "mail.example.org".into(),
            port: 465,
            security: Security::Tls,
            username: "eva".into(),
        };
        Account {
            id: 1,
            secret_key: "k".into(),
            goa_id: None,
            sender_name: "Eva Müller".into(),
            email: "eva@example.org".into(),
            imap: server.clone(),
            smtp: server,
            sync_period: SyncPeriod::Month,
            prune_old: true,
        }
    }

    #[test]
    fn reply_headers_and_hidden_bcc() {
        let message = build(
            &account(),
            &OutgoingMessage {
                to: "\"Groß, Max\" <max@example.org>".into(),
                bcc: "geheim@example.org".into(),
                subject: "Re: Grüße\r\nBcc: boese@example.org".into(),
                body: "Schöne Grüße".into(),
                in_reply_to: Some("2@x".into()),
                references: vec!["1@x".into(), "2@x".into()],
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(message.envelope().to().len(), 2);
        let text = String::from_utf8(message.formatted()).unwrap();
        assert!(!text.contains("geheim"), "{text}");
        assert!(!text.contains("\r\nBcc:"), "{text}");
        assert!(text.contains("In-Reply-To: <2@x>"));
        assert!(text.contains("References: <1@x> <2@x>"));
        assert!(text.contains("@example.org>\r\n"));
    }

    #[test]
    fn needs_valid_recipients() {
        let mut mail = OutgoingMessage::default();
        assert!(build(&account(), &mail).is_err());
        mail.to = "max@example.org, kaputt".into();
        assert!(build(&account(), &mail).is_err());
    }

    #[test]
    fn draft_survives_a_round_trip() {
        let mail = OutgoingMessage {
            bcc: "geheim@example.org".into(),
            subject: "Übergabe".into(),
            body: "Zeile eins\nZeile zwei".into(),
            in_reply_to: Some("2@x".into()),
            references: vec!["1@x".into(), "2@x".into()],
            attachments: vec![crate::models::OutgoingAttachment {
                name: "Prüfbericht.pdf".into(),
                mime: "application/pdf".into(),
                data: vec![0, 1, 2, 255],
            }],
            ..Default::default()
        };
        let raw = build_draft(&account(), &mail).unwrap().formatted();
        let mut restored = crate::net::parse::draft(&raw);
        restored.body = restored.body.replace("\r\n", "\n").trim_end().to_owned();
        assert_eq!(restored, mail);
    }
}
