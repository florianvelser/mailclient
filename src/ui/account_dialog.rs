//! Dialog zum Einrichten und Bearbeiten eines Kontos.

use std::cell::RefCell;
use std::rc::Rc;

use adw::{gtk, prelude::*};
use gtk::glib;

use crate::models::{Account, Security, ServerConfig, SyncPeriod};
use crate::sync::Engine;

/// Eingabezeilen für einen Server.
struct ServerRows {
    group: adw::PreferencesGroup,
    host: adw::EntryRow,
    port: adw::SpinRow,
    security: adw::ComboRow,
    username: adw::EntryRow,
}

impl ServerRows {
    fn new(title: &str, port: u16) -> Self {
        let group = adw::PreferencesGroup::builder().title(title).build();
        let host = adw::EntryRow::builder().title("Server").build();
        let spin = adw::SpinRow::with_range(1.0, 65535.0, 1.0);
        spin.set_title("Port");
        spin.set_value(port.into());
        let labels: Vec<_> = Security::ALL.iter().map(|s| s.label()).collect();
        let security = adw::ComboRow::builder()
            .title("Verschlüsselung")
            .model(&gtk::StringList::new(&labels))
            .build();
        let username = adw::EntryRow::builder().title("Benutzername").build();
        group.add(&host);
        group.add(&spin);
        group.add(&security);
        group.add(&username);
        Self {
            group,
            host,
            port: spin,
            security,
            username,
        }
    }

    fn set(&self, config: &ServerConfig) {
        self.host.set_text(&config.host);
        self.port.set_value(config.port.into());
        let index = Security::ALL.iter().position(|s| *s == config.security);
        self.security.set_selected(index.unwrap_or(0) as u32);
        self.username.set_text(&config.username);
    }

    fn get(&self) -> ServerConfig {
        ServerConfig {
            host: self.host.text().trim().to_owned(),
            port: self.port.value() as u16,
            security: Security::ALL
                .get(self.security.selected() as usize)
                .copied()
                .unwrap_or(Security::Tls),
            username: self.username.text().trim().to_owned(),
        }
    }
}

/// Übliche Servereinstellungen zu einer Mailadresse.
fn guess_servers(email: &str) -> Option<(ServerConfig, ServerConfig)> {
    use Security::{StartTls, Tls};
    let (_, domain) = email.split_once('@')?;
    let domain = domain.trim().to_lowercase();
    if !domain.contains('.') || domain.ends_with('.') {
        return None;
    }
    let (default_imap, default_smtp) = (format!("imap.{domain}"), format!("smtp.{domain}"));
    let (imap, smtp, smtp_port, smtp_security) = match domain.as_str() {
        "web.de" => ("imap.web.de", "smtp.web.de", 587, StartTls),
        "gmx.de" | "gmx.net" | "gmx.at" | "gmx.ch" => {
            ("imap.gmx.net", "mail.gmx.net", 587, StartTls)
        }
        "gmail.com" | "googlemail.com" => ("imap.gmail.com", "smtp.gmail.com", 465, Tls),
        "t-online.de" => ("secureimap.t-online.de", "securesmtp.t-online.de", 465, Tls),
        "freenet.de" => ("mx.freenet.de", "mx.freenet.de", 587, StartTls),
        "posteo.de" | "posteo.net" => ("posteo.de", "posteo.de", 465, Tls),
        "icloud.com" | "me.com" | "mac.com" => {
            ("imap.mail.me.com", "smtp.mail.me.com", 587, StartTls)
        }
        "yahoo.com" | "yahoo.de" => ("imap.mail.yahoo.com", "smtp.mail.yahoo.com", 465, Tls),
        _ => (default_imap.as_str(), default_smtp.as_str(), 465, Tls),
    };
    let config = |host: &str, port, security| ServerConfig {
        host: host.to_owned(),
        port,
        security,
        username: email.trim().to_owned(),
    };
    Some((
        config(imap, 993, Tls),
        config(smtp, smtp_port, smtp_security),
    ))
}

pub fn period_row(selected: SyncPeriod) -> adw::ComboRow {
    let labels: Vec<_> = SyncPeriod::ALL.iter().map(|p| p.label()).collect();
    adw::ComboRow::builder()
        .title("Nachrichten laden")
        .subtitle("Zeitraum, der offline verfügbar ist")
        .model(&gtk::StringList::new(&labels))
        .selected(
            SyncPeriod::ALL
                .iter()
                .position(|p| *p == selected)
                .unwrap_or(0) as u32,
        )
        .build()
}

pub fn selected_period(row: &adw::ComboRow) -> SyncPeriod {
    SyncPeriod::ALL
        .get(row.selected() as usize)
        .copied()
        .unwrap_or_default()
}

/// Öffnet den Dialog; ohne `account` wird ein neues Konto angelegt.
pub fn open(
    parent: &impl IsA<gtk::Widget>,
    engine: &Engine,
    account: Option<Account>,
    on_saved: impl Fn() + 'static,
) {
    let is_new = account.is_none();

    let name = adw::EntryRow::builder().title("Name").build();
    let email = adw::EntryRow::builder()
        .title("E-Mail-Adresse")
        .input_purpose(gtk::InputPurpose::Email)
        .build();
    let password = adw::PasswordEntryRow::builder()
        .title(if is_new {
            "Passwort"
        } else {
            "Neues Passwort (leer: unverändert)"
        })
        .build();
    let identity = adw::PreferencesGroup::builder()
        .description(
            "Das Passwort wird im Schlüsselbund des Systems gespeichert. Manche Anbieter \
             verlangen, IMAP zuerst freizuschalten oder ein App-Passwort zu erstellen. \
             Google-Konten lassen sich ohne Passwort nutzen: dazu in den GNOME-Einstellungen \
             unter „Online-Konten“ anmelden.",
        )
        .build();
    identity.add(&name);
    identity.add(&email);
    identity.add(&password);

    let period = period_row(account.as_ref().map(|a| a.sync_period).unwrap_or_default());
    let sync = adw::PreferencesGroup::new();
    sync.add(&period);

    let imap = ServerRows::new("Empfang (IMAP)", 993);
    let smtp = ServerRows::new("Versand (SMTP)", 465);
    let smtp_password = adw::PasswordEntryRow::builder()
        .title("Eigenes SMTP-Passwort (optional)")
        .build();
    smtp.group.add(&smtp_password);

    if let Some(account) = &account {
        name.set_text(&account.sender_name);
        email.set_text(&account.email);
        imap.set(&account.imap);
        smtp.set(&account.smtp);
    } else {
        // Vorschläge folgen der Adresse, bis jemand die Felder selbst ändert.
        let last = RefCell::new(None::<(ServerConfig, ServerConfig)>);
        let empty = (imap.get(), smtp.get());
        let (imap, smtp) = (imap.clone_rows(), smtp.clone_rows());
        email.connect_changed(move |email| {
            let untouched = (imap.get(), smtp.get()) == *last.borrow().as_ref().unwrap_or(&empty);
            if untouched && let Some(guess) = guess_servers(&email.text()) {
                imap.set(&guess.0);
                smtp.set(&guess.1);
                last.replace(Some(guess));
            }
        });
    }

    let page = adw::PreferencesPage::new();
    let online = adw::PreferencesGroup::builder()
        .title("Bereits in GNOME angemeldet")
        .visible(false)
        .build();
    page.add(&online);
    page.add(&identity);
    page.add(&sync);
    page.add(&imap.group);
    page.add(&smtp.group);

    let banner = adw::Banner::new("");
    let save = gtk::Button::builder()
        .label(if is_new { "Hinzufügen" } else { "Speichern" })
        .css_classes(["suggested-action"])
        .build();
    let cancel = gtk::Button::with_label("Abbrechen");
    let spinner = adw::Spinner::builder().visible(false).build();
    let header = adw::HeaderBar::builder()
        .show_start_title_buttons(false)
        .show_end_title_buttons(false)
        .build();
    header.pack_start(&cancel);
    header.pack_end(&save);
    header.pack_end(&spinner);
    let view = adw::ToolbarView::builder().content(&page).build();
    view.add_top_bar(&header);
    view.add_top_bar(&banner);

    let dialog = adw::Dialog::builder()
        .title(if is_new {
            "Konto hinzufügen"
        } else {
            "Konto bearbeiten"
        })
        .content_width(520)
        .content_height(640)
        .child(&view)
        .default_widget(&save)
        .build();
    cancel.connect_clicked(glib::clone!(
        #[weak]
        dialog,
        move |_| {
            dialog.close();
        }
    ));

    let validate = {
        let (name, email, password) = (name.clone(), email.clone(), password.clone());
        let (imap, smtp) = (imap.clone_rows(), smtp.clone_rows());
        let save = save.clone();
        Rc::new(move || {
            let (i, s) = (imap.get(), smtp.get());
            let complete = [&i.host, &i.username, &s.host, &s.username]
                .iter()
                .all(|v| !v.is_empty());
            save.set_sensitive(
                complete
                    && !name.text().trim().is_empty()
                    && email.text().trim().parse::<lettre::Address>().is_ok()
                    && !(is_new && password.text().is_empty()),
            );
        })
    };
    validate();
    for row in [
        &name,
        &email,
        &imap.host,
        &imap.username,
        &smtp.host,
        &smtp.username,
    ] {
        let validate = validate.clone();
        row.connect_changed(move |_| validate());
    }
    password.connect_changed(move |_| validate());

    let (engine, on_saved): (_, Rc<dyn Fn()>) = (engine.clone(), Rc::new(on_saved));
    // Prüft und speichert ein Konto; der Dialog schließt nur bei Erfolg.
    let submit: Rc<dyn Fn(Account, String, String)> = Rc::new(glib::clone!(
        #[strong]
        engine,
        #[weak]
        dialog,
        #[weak]
        page,
        #[weak]
        spinner,
        #[weak]
        banner,
        #[weak]
        save,
        move |account, imap_password, smtp_password| {
            let (engine, on_saved) = (engine.clone(), on_saved.clone());
            let save_enabled = save.is_sensitive();
            let busy = move |on: bool| {
                page.set_sensitive(!on);
                save.set_sensitive(!on && save_enabled);
                spinner.set_visible(on);
            };
            banner.set_revealed(false);
            busy(true);
            glib::spawn_future_local(async move {
                let result = engine
                    .run(move |e| e.save_account(account, imap_password, smtp_password))
                    .await;
                busy(false);
                match result {
                    Ok(()) => {
                        dialog.close();
                        on_saved();
                    }
                    Err(error) => {
                        banner.set_use_markup(false);
                        banner.set_title(&error.to_string());
                        banner.set_revealed(true);
                    }
                }
            });
        }
    ));
    if is_new {
        offer_online_accounts(&engine, &online, submit.clone());
    }
    save.connect_clicked(move |_| {
        let account = Account {
            id: account.as_ref().map_or(0, |a| a.id),
            goa_id: None,
            secret_key: account
                .as_ref()
                .map(|a| a.secret_key.clone())
                .unwrap_or_default(),
            sender_name: name.text().trim().to_owned(),
            email: email.text().trim().to_owned(),
            imap: imap.get(),
            smtp: smtp.get(),
            sync_period: selected_period(&period),
            prune_old: account.as_ref().is_none_or(|a| a.prune_old),
        };
        submit(account, password.text().into(), smtp_password.text().into());
    });
    dialog.present(Some(parent));
}

/// Bietet Konten an, bei denen sich jemand schon in GNOME angemeldet hat.
fn offer_online_accounts(
    engine: &Engine,
    group: &adw::PreferencesGroup,
    submit: Rc<dyn Fn(Account, String, String)>,
) {
    let task = engine.run(Engine::goa_accounts);
    let group = group.clone();
    glib::spawn_future_local(async move {
        let accounts = match task.await {
            Ok(accounts) => accounts,
            Err(error) => {
                // Ohne GNOME-Online-Konten bleibt die Anmeldung mit Passwort.
                tracing::debug!(%error, "Keine GNOME-Online-Konten");
                return;
            }
        };
        group.set_visible(!accounts.is_empty());
        for account in accounts {
            let row = adw::ActionRow::builder()
                .title(glib::markup_escape_text(&account.email))
                .subtitle("Ohne Passworteingabe verwenden")
                .activatable(true)
                .build();
            row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
            let submit = submit.clone();
            row.connect_activated(move |_| {
                submit(account.clone(), String::new(), String::new());
            });
            group.add(&row);
        }
    });
}

impl ServerRows {
    /// Weitere Referenz auf dieselben Widgets, für Signalhandler.
    fn clone_rows(&self) -> Self {
        Self {
            group: self.group.clone(),
            host: self.host.clone(),
            port: self.port.clone(),
            security: self.security.clone(),
            username: self.username.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_and_generic_providers() {
        let (imap, smtp) = guess_servers("x@web.de").unwrap();
        assert_eq!((imap.host.as_str(), imap.port), ("imap.web.de", 993));
        assert_eq!((smtp.port, smtp.security), (587, Security::StartTls));
        let (_, smtp) = guess_servers("eva@firma.example").unwrap();
        assert_eq!(smtp.host, "smtp.firma.example");
        assert!(guess_servers("eva@firma").is_none());
        assert!(guess_servers("eva").is_none());
    }
}
