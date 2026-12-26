//! Übersetzt rohe RFC-5322-Nachrichten in das Datenmodell.

use std::borrow::Cow;
use std::collections::HashSet;

use mail_parser::{Message, MessageParser, MessagePart, PartKind};

use crate::models::{
    Address, Attachment, Flags, OutgoingAttachment, OutgoingMessage, ParsedMessage,
    format_addresses,
};
use crate::render;

const DAY: i64 = 24 * 60 * 60;

/// Rohdaten einer Nachricht, wie sie der IMAP-Client liefert.
#[derive(Debug)]
pub struct RawMessage {
    pub uid: u32,
    pub flags: Flags,
    pub internal_date: Option<i64>,
    pub truncated: bool,
    pub body: Vec<u8>,
}

pub fn parse(raw: &RawMessage) -> ParsedMessage {
    let fallback_date = raw
        .internal_date
        .unwrap_or_else(|| chrono::Utc::now().timestamp());
    let mut parsed = ParsedMessage {
        uid: raw.uid,
        flags: raw.flags,
        date: fallback_date,
        truncated: raw.truncated,
        ..Default::default()
    };
    let Some(message) = MessageParser::default().parse(&raw.body) else {
        return parsed;
    };

    parsed.message_id = message.message_id().map(str::to_owned);
    for list in [message.references(), message.in_reply_to()]
        .into_iter()
        .flatten()
    {
        for id in list.iter() {
            if !id.is_empty() && !parsed.references.iter().any(|known| known == id) {
                parsed.references.push(id.to_owned());
            }
        }
    }
    parsed.subject = message
        .subject()
        .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
        .unwrap_or_default();
    parsed.from = addresses(message.from())
        .into_iter()
        .next()
        .unwrap_or_default();
    parsed.reply_to = addresses(message.reply_to());
    parsed.to = addresses(message.to());
    parsed.cc = addresses(message.cc());

    // Datumsangaben aus der Zukunft würden sonst dauerhaft oben stehen.
    if let Some(date) = message.date().map(|d| d.to_timestamp())
        && date > 0
        && date <= fallback_date + DAY
    {
        parsed.date = date;
    }

    parsed.html = html_text(&message);
    let plain: Vec<String> = message
        .text_body()
        .filter(|part| !part.is_content_type("text", "html"))
        .filter_map(|part| part.text().map(|text| text.into_owned()))
        .collect();
    let plain = plain.join("\n");
    parsed.text = match &parsed.html {
        Some(html) if plain.trim().is_empty() => render::html_to_text(html),
        _ => plain,
    };

    parsed.attachments = attachment_parts(&message, parsed.html.as_deref())
        .iter()
        .map(describe)
        .collect();
    parsed
}

/// Alle Teile, die als Anhang erscheinen sollen.
///
/// Bilder ohne Content-Disposition zählt der Parser zum Textkörper; sie gehören
/// trotzdem in die Liste. Im HTML über ihre Content-ID eingebettete Bilder sind
/// dagegen Gestaltung.
fn attachment_parts<'a>(message: &'a Message<'_>, html: Option<&str>) -> Vec<MessagePart<'a>> {
    let mut listed = HashSet::new();
    message
        .html_body()
        .filter(|part| !part.is_text())
        .chain(message.attachments())
        .filter(|part| {
            let embedded = part.content_id().zip(html).is_some_and(|(id, html)| {
                html.contains(&format!("cid:{}", id.trim_matches(['<', '>'])))
            });
            !embedded && listed.insert(part.offset_header())
        })
        .collect()
}

fn describe(part: &MessagePart<'_>) -> Attachment {
    let name = match (part.attachment_name(), part.kind()) {
        (Some(name), _) => name.to_owned(),
        (None, PartKind::Message(_)) => "Weitergeleitete Nachricht.eml".to_owned(),
        (None, _) => "Unbenannter Anhang".to_owned(),
    };
    Attachment {
        name,
        mime: mime_type(part),
        size: content(part).len() as u64,
    }
}

fn mime_type(part: &MessagePart<'_>) -> String {
    match (part.kind(), part.content_type()) {
        (PartKind::Message(_), _) => "message/rfc822".to_owned(),
        (_, Some(kind)) => {
            format!("{}/{}", kind.ctype(), kind.subtype().unwrap_or("plain")).to_lowercase()
        }
        _ => "application/octet-stream".to_owned(),
    }
}

fn content<'a>(part: &MessagePart<'a>) -> Cow<'a, [u8]> {
    match part.kind() {
        PartKind::Message(_) => Cow::Borrowed(part.raw_body()),
        _ => part.decoded(),
    }
}

/// Alle Anhänge einer vollständig geladenen Nachricht.
pub fn attachments(raw: &[u8]) -> Vec<OutgoingAttachment> {
    let Some(message) = MessageParser::default().parse(raw) else {
        return Vec::new();
    };
    let html = html_text(&message);
    attachment_parts(&message, html.as_deref())
        .iter()
        .map(|part| {
            let Attachment { name, mime, .. } = describe(part);
            OutgoingAttachment {
                name,
                mime,
                data: content(part).into_owned(),
            }
        })
        .collect()
}

/// MIME-Typ und Inhalt eines eingebetteten Bildes.
pub fn embedded(raw: &[u8], content_id: &str) -> Option<(String, Vec<u8>)> {
    let message = MessageParser::default().parse(raw)?;
    let part = message.parts().find(|part| {
        part.content_id()
            .is_some_and(|id| id.trim_matches(['<', '>']) == content_id)
    })?;
    let mime = mime_type(&part);
    // Nur Bilder: über diesen Weg soll kein HTML oder Skript in die Ansicht gelangen.
    mime.starts_with("image/")
        .then(|| (mime, content(&part).into_owned()))
}

/// Stellt einen gespeicherten Entwurf zum Weiterschreiben wieder her.
pub fn draft(raw: &[u8]) -> OutgoingMessage {
    let parsed = parse(&RawMessage {
        uid: 0,
        flags: Flags::default(),
        internal_date: None,
        truncated: false,
        body: raw.to_vec(),
    });
    let bcc = MessageParser::default()
        .parse(raw)
        .map(|message| addresses(message.bcc()))
        .unwrap_or_default();
    OutgoingMessage {
        to: format_addresses(&parsed.to),
        cc: format_addresses(&parsed.cc),
        bcc: format_addresses(&bcc),
        subject: parsed.subject,
        body: parsed.text,
        in_reply_to: parsed.references.last().cloned(),
        references: parsed.references,
        attachments: attachments(raw),
        ..Default::default()
    }
}

fn html_text(message: &Message<'_>) -> Option<String> {
    let html: Vec<String> = message
        .html_body()
        .filter(|part| part.is_content_type("text", "html"))
        .filter_map(|part| part.html_utf8().map(|html| html.into_owned()))
        .collect();
    (!html.is_empty()).then(|| html.join("\n"))
}

fn addresses(list: Option<mail_parser::AddressList<'_>>) -> Vec<Address> {
    let Some(list) = list else {
        return Vec::new();
    };
    list.mailboxes()
        .filter_map(|mailbox| {
            Some(Address {
                name: mailbox.name().unwrap_or_default().trim().to_owned(),
                email: mailbox.address()?.trim().to_owned(),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(body: &str) -> ParsedMessage {
        parse(&RawMessage {
            uid: 1,
            flags: Flags::default(),
            internal_date: Some(1_800_000_000),
            truncated: false,
            body: body.replace('\n', "\r\n").into_bytes(),
        })
    }

    #[test]
    fn headers_threading_and_attachment() {
        let msg = raw("From: =?utf-8?q?J=C3=BCrgen?= <j@example.org>\n\
            To: Eva <eva@example.org>, max@example.org\n\
            Subject: =?utf-8?b?R3LDvMOfZQ==?=\n\
            Message-ID: <3@x>\nIn-Reply-To: <2@x>\nReferences: <1@x> <2@x>\n\
            Date: Mon, 1 Dec 2025 10:00:00 +0100\n\
            MIME-Version: 1.0\nContent-Type: multipart/mixed; boundary=b\n\n\
            --b\nContent-Type: text/plain; charset=iso-8859-1\n\
            Content-Transfer-Encoding: quoted-printable\n\nSch=F6n\n\
            --b\nContent-Type: application/pdf; name=\"a.pdf\"\n\
            Content-Disposition: attachment; filename=\"a.pdf\"\n\nxx\n--b--\n");
        assert_eq!(msg.from.name, "Jürgen");
        assert_eq!(msg.to.len(), 2);
        assert_eq!(msg.subject, "Grüße");
        assert_eq!(msg.message_id.as_deref(), Some("3@x"));
        assert_eq!(msg.references, ["1@x", "2@x"]);
        assert_eq!(msg.date, 1_764_579_600);
        assert_eq!(msg.text.trim(), "Schön");
        assert_eq!(msg.html, None);
        assert_eq!(msg.attachments[0].name, "a.pdf");
        assert_eq!(msg.attachments[0].mime, "application/pdf");
    }

    #[test]
    fn html_only_and_broken_input() {
        let msg =
            raw("Subject: x\nContent-Type: text/html; charset=utf-8\n\n<p>Hallo <b>Welt</b></p>");
        assert_eq!(msg.text, "Hallo Welt");
        assert!(msg.html.is_some());
        assert_eq!(msg.date, 1_800_000_000);
        // Durch die Größenbegrenzung abgeschnittene Nachrichten bleiben lesbar.
        let cut = raw(
            "Subject: y\nContent-Type: multipart/mixed; boundary=b\n\n--b\n\
            Content-Type: text/plain\n\nText\n--b\nContent-Type: image/png; name=b.png\n\
            Content-Transfer-Encoding: base64\n\niVBORw0",
        );
        assert_eq!(cut.text.trim(), "Text");
        assert_eq!(cut.attachments[0].name, "b.png");
        parse(&RawMessage {
            body: vec![],
            uid: 1,
            flags: Flags::default(),
            internal_date: None,
            truncated: false,
        });
    }

    #[test]
    fn embedded_images_are_not_attachments() {
        let raw_mail = "Subject: x\r\nContent-Type: multipart/related; boundary=b\r\n\r\n--b\r\n\
            Content-Type: text/html\r\n\r\n<img src=\"cid:logo@x\">\r\n--b\r\n\
            Content-Type: image/png\r\nContent-ID: <logo@x>\r\n\
            Content-Transfer-Encoding: base64\r\n\r\nAQID\r\n--b\r\n\
            Content-Type: image/jpeg; name=foto.jpg\r\nContent-ID: <foto@x>\r\n\
            Content-Transfer-Encoding: base64\r\n\r\nBAUG\r\n--b--\r\n";
        let names: Vec<_> = attachments(raw_mail.as_bytes());
        // Nicht referenzierte Bilder (Apple Mail) müssen dagegen auftauchen.
        assert_eq!(names.len(), 1);
        assert_eq!(
            (names[0].name.as_str(), &names[0].data[..]),
            ("foto.jpg", &[4, 5, 6][..])
        );
        let (mime, data) = embedded(raw_mail.as_bytes(), "logo@x").unwrap();
        assert_eq!((mime.as_str(), &data[..]), ("image/png", &[1, 2, 3][..]));
        assert!(embedded(raw_mail.as_bytes(), "fehlt").is_none());
    }
}
