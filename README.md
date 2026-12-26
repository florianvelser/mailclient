<p align="center"><img src="data/org.example.Mailclient.svg" width="96" alt=""></p>

<h1 align="center">Mailclient</h1>

<p align="center">Schlanker E-Mail-Client für GNOME, geschrieben in Rust mit GTK 4 und libadwaita.</p>

![Posteingang mit einer HTML-Mail](docs/screenshots/html.png)

## Funktionen

- **IMAP und SMTP** mit mehreren Konten; neue Mails kommen per IDLE sofort an, mit Benachrichtigung
- **Konversationen** statt einzelner Mails, Volltextsuche über alle Ordner
- **Offline nutzbar:** Mails liegen lokal, Aktionen werden später übertragen
- **HTML-Mails im Originallayout**, isoliert dargestellt: keine Skripte, externe Bilder erst auf Klick
- **Mehrfachauswahl** mit Strg und Umschalt zum Löschen, Archivieren und Verschieben
- **Anhänge** öffnen, speichern, senden und weiterleiten; Entwürfe auf dem Server
- **Passwörter im Schlüsselbund**; Anbindung an die GNOME-Online-Konten (z. B. Google)
- **Einstellbarer Zeitraum**, wie viele Mails lokal vorgehalten werden

| Konversation mit Anhängen | Dunkelmodus |
| --- | --- |
| ![Konversation mit Anhängen](docs/screenshots/konversation.png) | ![Dunkelmodus](docs/screenshots/dunkel.png) |

| Mehrere Mails auswählen | Weiterleiten |
| --- | --- |
| ![Mehrfachauswahl](docs/screenshots/auswahl.png) | ![Nachricht weiterleiten](docs/screenshots/verfassen.png) |

Alle Namen, Adressen und Mails in den Bildern sind erfunden.

## Installation

```sh
./install.sh                # bauen und nach ~/.local installieren
./install.sh --autostart    # zusätzlich beim Anmelden im Hintergrund starten
./install.sh --uninstall    # entfernen, Mails und Passwörter bleiben
```

Benötigt Rust, GTK ≥ 4.18, libadwaita ≥ 1.6 und WebKitGTK 6.0 ≥ 2.50; das Skript nennt
fehlende Pakete.

## Entwicklung

```sh
cargo run --release                 # ohne Installation starten
RUST_LOG=mailclient=debug cargo run # ausführliches Protokoll
cargo test                          # Unit-Tests
tests/e2e/run.sh                    # End-to-End-Test gegen Dovecot (Docker)
```

| Modul | Aufgabe |
| --- | --- |
| `src/models/` | Datenstrukturen |
| `src/storage/` | SQLite-Schema, Migrationen, FTS5, Warteschlange für Offline-Aktionen |
| `src/net/` | IMAP, SMTP, Schlüsselbund, GNOME-Online-Konten, MIME-Parser |
| `src/sync/` | ein Tokio-Worker pro Konto (IDLE), Nachrichten-Cache, Ereignisse an die Oberfläche |
| `src/ui/` | Oberfläche; `html_view.rs` zeigt HTML-Mails in einer isolierten WebKit-Ansicht |
| `src/render.rs` | Text zu Pango-Markup, HTML zu Text, Prüfungen für die HTML-Ansicht |
| `data/` | Starter, Symbole und Metadaten für die Installation |

## Datenschutz und Speicherorte

HTML-Mails laufen ohne Skripte; externe Bilder werden erst auf Klick geladen. Google-Konten
funktionieren ohne Passwort, wenn sie in den GNOME-Einstellungen unter „Online-Konten“
eingerichtet sind.

Nachrichten liegen in `~/.local/share/mailclient/mail.db`, Passwörter ausschließlich im
Schlüsselbund des Systems. Vollständig geladene Mails (höchstens 200 MB) und geöffnete Anhänge
liegen in `~/.cache/mailclient`.

## Grenzen

- Microsoft 365 wird nicht unterstützt.
- Nachrichten werden als reiner Text verfasst.
- Die Anmeldung über Google-Online-Konten ist noch nicht mit einem echten Konto getestet.
