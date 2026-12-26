//! Aufbereitung von Nachrichtentexten: HTML zu Text für Suche und Zitate,
//! reiner Text zu Pango-Markup und Prüfungen für die isolierte HTML-Ansicht.

use html2text::config;
use html2text::render::{RichAnnotation, TaggedLine};

/// GTK bricht den Text selbst um; hier nur eine Obergrenze pro Zeile.
const WIDTH: usize = 10_000;
/// Sehr lange Texte würden das Layout des Labels ausbremsen.
const MAX_CHARS: usize = 100_000;

type RichLine = TaggedLine<Vec<RichAnnotation>>;

fn html_lines(html: &str) -> Option<Vec<RichLine>> {
    // Fremdes HTML darf höchstens die eigene Darstellung verderben.
    let result = std::panic::catch_unwind(|| {
        config::rich()
            .use_doc_css()
            .raw_mode(true)
            .no_table_borders()
            .allow_width_overflow()
            .lines_from_read(html.as_bytes(), WIDTH)
    });
    match result {
        Ok(Ok(lines)) => Some(lines),
        Ok(Err(error)) => {
            tracing::debug!(%error, "HTML nicht darstellbar");
            None
        }
        Err(_) => None,
    }
}

/// Reiner Text für Suche, Vorschau und Zitate.
pub fn html_to_text(html: &str) -> String {
    let Some(lines) = html_lines(html) else {
        return mail_parser::decoders::html::html_to_text(html);
    };
    let mut out = Lines::default();
    for line in &lines {
        let text: String = line.tagged_strings().map(|s| s.s.as_str()).collect();
        let text = clean(&text);
        out.push(text.trim_end(), text.trim_end());
    }
    out.finish()
}

pub fn text_to_markup(text: &str) -> String {
    let mut out = Lines::default();
    for line in text.lines() {
        let line = clean(line);
        let line = line.trim_end();
        if !out.push(&quote_style(line, linkify(line)), line) {
            break;
        }
    }
    out.finish()
}

/// Entfernt Steuerzeichen, die Pango ablehnt oder die das Layout verfälschen.
fn clean(text: &str) -> String {
    text.chars()
        .filter(|c| {
            *c == '\t'
                || !(c.is_control()
                    || matches!(*c,
                        // Unsichtbare Füllzeichen aus Newsletter-Vorschautexten
                        '\u{200B}' | '\u{200C}' | '\u{034F}' | '\u{00AD}' | '\u{FEFF}'
                        | '\u{2060}' | '\u{FFFC}'
                        // Schreibrichtungs-Overrides, mit denen Links getarnt werden
                        | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'))
        })
        .collect()
}

fn quote_style(plain: &str, markup: String) -> String {
    if plain.trim_start().starts_with('>') {
        format!("<span alpha=\"65%\">{markup}</span>")
    } else {
        markup
    }
}

/// Sammelt Zeilen, fasst Leerzeilen zusammen und begrenzt die Gesamtlänge.
#[derive(Default)]
struct Lines {
    out: String,
    chars: usize,
    blank: bool,
}

impl Lines {
    /// `false`, sobald die Obergrenze erreicht ist.
    fn push(&mut self, content: &str, plain: &str) -> bool {
        if plain.is_empty() {
            self.blank = true;
            return true;
        }
        if self.chars > MAX_CHARS {
            self.out.push_str("\n\n[…]");
            return false;
        }
        if !self.out.is_empty() {
            self.out.push_str(if self.blank { "\n\n" } else { "\n" });
        }
        self.blank = false;
        self.chars += plain.chars().count();
        self.out.push_str(content);
        true
    }

    fn finish(self) -> String {
        self.out
    }
}

pub fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

/// Ob eine Mail Bilder aus dem Netz einbindet, die zunächst blockiert sind.
pub fn has_remote_images(html: &str) -> bool {
    let html = html.to_ascii_lowercase();
    ["src=", "srcset=", "background=", "url("]
        .iter()
        .any(|marker| {
            html.match_indices(marker).any(|(at, _)| {
                let value = html[at + marker.len()..]
                    .trim_start()
                    .trim_start_matches(['"', '\'']);
                let value = value.strip_prefix("&quot;").unwrap_or(value).trim_start();
                ["http://", "https://", "//"]
                    .iter()
                    .any(|scheme| value.starts_with(scheme))
            })
        })
}

/// Mails mit eigenen Farben sind fast immer für weißen Hintergrund gestaltet und
/// würden im Dunkelmodus unlesbar.
pub fn has_own_colors(html: &str) -> bool {
    let html = html.to_ascii_lowercase();
    ["color", "background"]
        .iter()
        .any(|word| html.contains(word))
}

/// Ergänzt in `cid:`-Verweisen die Nachricht, aus der das Bild stammt.
pub fn address_embedded(html: &str, message_id: i64) -> String {
    let lower = html.to_ascii_lowercase();
    let mut out = String::with_capacity(html.len() + 64);
    let mut done = 0;
    for (at, marker) in lower.match_indices("cid:") {
        let attribute = lower[..at].ends_with(['"', '\'', '=', '(', ';']);
        if attribute {
            out.push_str(&html[done..at]);
            out.push_str(&format!("cid:{message_id}/"));
            done = at + marker.len();
        }
    }
    out.push_str(&html[done..]);
    out
}

pub fn is_safe_url(url: &str) -> bool {
    let scheme = url.split(':').next().unwrap_or_default();
    ["http", "https", "mailto"]
        .iter()
        .any(|safe| scheme.eq_ignore_ascii_case(safe))
}

/// Das `title`-Attribut zeigt GTK als Tooltip und macht so das Ziel sichtbar.
fn push_link(out: &mut String, url: &str, inner: &str) {
    let url = escape(&clean(url));
    out.push_str(&format!("<a href=\"{url}\" title=\"{url}\">{inner}</a>"));
}

fn linkify(line: &str) -> String {
    let mut out = String::new();
    let mut rest = line;
    while let Some(start) = ["https://", "http://"]
        .iter()
        .filter_map(|scheme| rest.find(scheme))
        .min()
    {
        let tail = &rest[start..];
        let end = tail
            .find(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '"'))
            .unwrap_or(tail.len());
        let mut url = tail[..end].trim_end_matches(['.', ',', ';', ':', '!', '?', '\'', '*']);
        if url.ends_with(')') && !url.contains('(') {
            url = url.trim_end_matches(')');
        }
        out.push_str(&escape(&rest[..start]));
        push_link(&mut out, url, &escape(url));
        rest = &tail[url.len()..];
    }
    out.push_str(&escape(rest));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_images_are_recognized() {
        for html in [
            "<img width=1 SRC = 'x' src='https://t.example/p.gif'>",
            "<td background=\"http://t.example/a.png\">",
            "<p style=\"background:url(&quot;https://t.example/a.png&quot;)\">",
            "<img src=//t.example/p.gif>",
        ] {
            assert!(has_remote_images(html), "{html}");
        }
        assert!(!has_remote_images(
            "<a href=\"https://example.org\">x</a><img src=\"cid:a@b\"><img src='data:image/png;x'>"
        ));
    }

    #[test]
    fn embedded_images_name_their_message() {
        assert_eq!(
            address_embedded("Ä <img src=\"CID:a@b\"> url(cid:c) acid: x", 7),
            "Ä <img src=\"cid:7/a@b\"> url(cid:7/c) acid: x"
        );
    }

    #[test]
    fn layout_tables_become_flowing_text() {
        let html = "<table><tr><td><table><tr><td>Eins</td></tr></table></td><td>Zwei</td></tr>\
            </table><hr><p>Drei</p>";
        let text = html_to_text(html);
        assert!(text.len() < 300, "{}", text.len());
        for word in ["Eins", "Zwei", "Drei"] {
            assert!(text.lines().any(|l| l.trim() == word), "{text}");
        }
    }

    #[test]
    fn plain_text_links_and_quotes() {
        let markup = text_to_markup("Siehe https://example.org/a_(b).\n> <alt>\n\n\n\nEnde");
        assert!(
            markup.contains(">https://example.org/a_(b)</a>."),
            "{markup}"
        );
        assert!(markup.contains("<span alpha=\"65%\">&gt; &lt;alt&gt;</span>\n\nEnde"));
        assert_eq!(text_to_markup("a\0\u{202E}b"), "ab");
    }
}
