//! Einstellungen: Konten, Sync-Zeitraum und lokale Bereinigung.

use std::rc::Rc;

use adw::{gtk, prelude::*};
use gtk::glib;

use super::account_dialog;
use crate::models::{Account, Settings};
use crate::sync::Engine;

pub fn open(
    parent: &adw::ApplicationWindow,
    engine: &Engine,
    accounts: &[Account],
    settings: Settings,
    on_settings: impl Fn(Settings) + 'static,
    on_changed: impl Fn() + 'static,
) {
    let on_changed: Rc<dyn Fn()> = Rc::new(on_changed);
    let dialog = adw::PreferencesDialog::new();
    let page = adw::PreferencesPage::builder()
        .title("Einstellungen")
        .icon_name("mail-unread-symbolic")
        .build();
    page.add(&general_group(settings, on_settings));
    for account in accounts {
        page.add(&account_group(
            parent,
            &dialog,
            engine,
            account,
            on_changed.clone(),
        ));
    }

    let add = adw::ButtonRow::builder()
        .title("Konto hinzufügen")
        .start_icon_name("list-add-symbolic")
        .build();
    add.connect_activated(glib::clone!(
        #[weak]
        parent,
        #[weak]
        dialog,
        #[strong]
        engine,
        #[strong]
        on_changed,
        move |_| {
            dialog.close();
            let on_changed = on_changed.clone();
            account_dialog::open(&parent, &engine, None, move || on_changed());
        }
    ));
    let group = adw::PreferencesGroup::new();
    group.add(&add);
    page.add(&group);

    dialog.add(&page);
    dialog.present(Some(parent));
}

fn general_group(
    settings: Settings,
    on_settings: impl Fn(Settings) + 'static,
) -> adw::PreferencesGroup {
    let notifications = adw::SwitchRow::builder()
        .title("Benachrichtigungen")
        .subtitle("Bei neuen Mails im Posteingang")
        .active(settings.notifications)
        .build();
    let background = adw::SwitchRow::builder()
        .title("Im Hintergrund weiterlaufen")
        .subtitle("Auch bei geschlossenem Fenster Mails empfangen; Beenden mit Strg+Q")
        .active(settings.background)
        .build();
    let group = adw::PreferencesGroup::builder().title("Allgemein").build();
    group.add(&notifications);
    group.add(&background);
    let save = Rc::new(glib::clone!(
        #[weak]
        notifications,
        #[weak]
        background,
        move || on_settings(Settings {
            notifications: notifications.is_active(),
            background: background.is_active(),
        })
    ));
    let other = save.clone();
    notifications.connect_active_notify(move |_| save());
    background.connect_active_notify(move |_| other());
    group
}

fn account_group(
    parent: &adw::ApplicationWindow,
    dialog: &adw::PreferencesDialog,
    engine: &Engine,
    account: &Account,
    on_changed: Rc<dyn Fn()>,
) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder()
        .title(glib::markup_escape_text(&account.email))
        .build();
    let period = account_dialog::period_row(account.sync_period);
    let prune = adw::SwitchRow::builder()
        .title("Ältere lokale Kopien entfernen")
        .subtitle("Auf dem Server bleiben alle Nachrichten erhalten")
        .active(account.prune_old)
        .build();
    group.add(&period);
    group.add(&prune);

    let save = {
        let (engine, account, on_changed) = (engine.clone(), account.clone(), on_changed.clone());
        let (period, prune, dialog) = (period.clone(), prune.clone(), dialog.downgrade());
        Rc::new(move || {
            let account = Account {
                sync_period: account_dialog::selected_period(&period),
                prune_old: prune.is_active(),
                ..account.clone()
            };
            let task = engine.run(move |e| e.update_account(account));
            let (on_changed, dialog) = (on_changed.clone(), dialog.clone());
            glib::spawn_future_local(async move {
                match task.await {
                    Ok(()) => on_changed(),
                    Err(error) => {
                        if let Some(dialog) = dialog.upgrade() {
                            show_error(&dialog, &error.to_string());
                        }
                    }
                }
            });
        })
    };
    let on_period = save.clone();
    period.connect_selected_notify(move |_| on_period());
    prune.connect_active_notify(move |_| save());

    let edit = adw::ButtonRow::builder()
        .title("Zugangsdaten bearbeiten")
        .build();
    edit.connect_activated(glib::clone!(
        #[weak]
        parent,
        #[weak]
        dialog,
        #[weak]
        period,
        #[weak]
        prune,
        #[strong]
        engine,
        #[strong]
        account,
        #[strong]
        on_changed,
        move |_| {
            dialog.close();
            let account = Account {
                sync_period: account_dialog::selected_period(&period),
                prune_old: prune.is_active(),
                ..account.clone()
            };
            let on_changed = on_changed.clone();
            account_dialog::open(&parent, &engine, Some(account), move || on_changed());
        }
    ));
    if account.goa_id.is_none() {
        group.add(&edit);
    } else {
        group.set_description(Some("Angemeldet über die GNOME-Online-Konten"));
    }

    let remove = adw::ButtonRow::builder().title("Konto entfernen").build();
    // Nicht über den Builder: das würde die eigenen Stilklassen der Zeile ersetzen.
    remove.add_css_class("destructive-action");
    remove.connect_activated(glib::clone!(
        #[weak]
        dialog,
        #[weak]
        group,
        #[strong]
        engine,
        #[strong]
        account,
        move |_| confirm_removal(&dialog, &group, &engine, &account, on_changed.clone())
    ));
    group.add(&remove);
    group
}

fn confirm_removal(
    dialog: &adw::PreferencesDialog,
    group: &adw::PreferencesGroup,
    engine: &Engine,
    account: &Account,
    on_changed: Rc<dyn Fn()>,
) {
    let alert = adw::AlertDialog::new(
        Some("Konto entfernen?"),
        Some(&format!(
            "Die lokalen Kopien und das gespeicherte Passwort von {} werden gelöscht. \
             Noch nicht übertragene Änderungen gehen verloren. Auf dem Server bleibt alles erhalten.",
            account.email
        )),
    );
    alert.add_responses(&[("cancel", "Abbrechen"), ("remove", "Entfernen")]);
    alert.set_response_appearance("remove", adw::ResponseAppearance::Destructive);
    alert.set_close_response("cancel");
    alert.connect_response(
        Some("remove"),
        glib::clone!(
            #[weak]
            dialog,
            #[weak]
            group,
            #[strong]
            engine,
            #[strong]
            account,
            move |_, _| {
                group.set_sensitive(false);
                let account = account.clone();
                let task = engine.run(move |e| e.remove_account(account));
                let on_changed = on_changed.clone();
                glib::spawn_future_local(async move {
                    match task.await {
                        Ok(()) => group.set_visible(false),
                        Err(error) => show_error(&dialog, &error.to_string()),
                    }
                    on_changed();
                });
            }
        ),
    );
    alert.present(Some(dialog));
}

fn show_error(dialog: &adw::PreferencesDialog, message: &str) {
    dialog.add_toast(adw::Toast::new(&glib::markup_escape_text(message)));
}
