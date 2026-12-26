//! Fenster zum Verfassen, Antworten und Weiterleiten.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::{gtk, prelude::*};
use gtk::{gio, glib};

use super::reader::ReplyKind;
use super::{files, format};
use crate::models::{
    Account, Address, EmailDetail, OutgoingAttachment, OutgoingMessage, format_addresses,
};
use crate::sync::Engine;

/// Bereitet Empfänger, Betreff, Zitat und Threading-Kopfzeilen vor.
pub fn reply_draft(detail: &EmailDetail, own: &str, kind: ReplyKind) -> OutgoingMessage {
    let summary = &detail.summary;
    let is_own = |a: &Address| a.email.eq_ignore_ascii_case(own);
    let date = format::long_date(summary.date);

    if kind == ReplyKind::Forward {
        let mut body = format!(
            "\n\n---------- Weitergeleitete Nachricht ----------\nVon: {}\nDatum: {date}\n\
             Betreff: {}\nAn: {}\n",
            summary.from.to_header(),
            summary.subject,
            format_addresses(&detail.to),
        );
        if !detail.cc.is_empty() {
            body.push_str(&format!("Kopie: {}\n", format_addresses(&detail.cc)));
        }
        body.push('\n');
        body.push_str(&detail.text);
        return OutgoingMessage {
            subject: prefixed(&summary.subject, "Fwd: ", &["fwd:", "fw:", "wg:"]),
            body,
            ..Default::default()
        };
    }

    // Antworten auf eigene Mails gehen an deren Empfänger, nicht an sich selbst.
    let mut to = if is_own(&summary.from) {
        detail.to.clone()
    } else if detail.reply_to.is_empty() {
        vec![summary.from.clone()]
    } else {
        detail.reply_to.clone()
    };
    let mut cc = Vec::new();
    if kind == ReplyKind::ReplyAll {
        let known = |list: &[Address], a: &Address| {
            list.iter().any(|b| b.email.eq_ignore_ascii_case(&a.email))
        };
        for address in &detail.to {
            if !is_own(address) && !known(&to, address) {
                to.push(address.clone());
            }
        }
        for address in &detail.cc {
            if !is_own(address) && !known(&to, address) && !known(&cc, address) {
                cc.push(address.clone());
            }
        }
    }

    let quoted: String = detail
        .text
        .trim_end()
        .lines()
        .map(|line| {
            if line.is_empty() || line.starts_with('>') {
                format!(">{line}\n")
            } else {
                format!("> {line}\n")
            }
        })
        .collect();
    let mut references = detail.references.clone();
    references.extend(detail.message_id.clone());
    OutgoingMessage {
        to: format_addresses(&to),
        cc: format_addresses(&cc),
        bcc: String::new(),
        subject: prefixed(&summary.subject, "Re: ", &["re:", "aw:"]),
        body: format!(
            "\n\nAm {date} schrieb {}:\n{quoted}",
            summary.from.display()
        ),
        in_reply_to: detail.message_id.clone(),
        references,
        answers: Some(summary.id),
        ..Default::default()
    }
}

fn prefixed(subject: &str, prefix: &str, known: &[&str]) -> String {
    let lower = subject.to_lowercase();
    if known.iter().any(|k| lower.starts_with(k)) {
        subject.to_owned()
    } else {
        format!("{prefix}{subject}")
    }
}

/// Wie das Verfassen geendet hat.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Sent,
    Saved,
}

/// Liest eine `mailto:`-Adresse (RFC 6068). Blindkopien und Anhänge daraus
/// bleiben außen vor: sie wären leicht zu übersehen.
pub fn parse_mailto(uri: &str) -> OutgoingMessage {
    let address = match uri.split_once(':') {
        Some((scheme, rest)) if scheme.eq_ignore_ascii_case("mailto") => rest,
        _ => uri,
    };
    let decode = |text: &str| {
        glib::Uri::unescape_string(text, None).map_or_else(|| text.to_owned(), String::from)
    };
    let (to, query) = address.split_once('?').unwrap_or((address, ""));
    let mut mail = OutgoingMessage {
        to: decode(to.trim_start_matches('/')),
        ..Default::default()
    };
    for (name, value) in query.split('&').filter_map(|pair| pair.split_once('=')) {
        let value = decode(value);
        match name.to_ascii_lowercase().as_str() {
            "to" if mail.to.is_empty() => mail.to = value,
            "cc" => mail.cc = value,
            "subject" => mail.subject = value,
            "body" => mail.body = value.replace("\r\n", "\n"),
            _ => {}
        }
    }
    mail
}

/// Öffnet den Composer. `hint` erscheint als Hinweis über dem Text,
/// `on_done` läuft nach dem Versand oder dem Speichern als Entwurf.
pub fn open(
    app: &adw::Application,
    engine: &Engine,
    accounts: &[Account],
    account_id: i64,
    draft: OutgoingMessage,
    hint: Option<&str>,
    on_done: impl Fn(Outcome) + 'static,
) {
    let senders: Vec<String> = accounts
        .iter()
        .map(|a| format!("{} <{}>", a.sender_name, a.email))
        .collect();
    let senders: Vec<&str> = senders.iter().map(String::as_str).collect();
    let from = adw::ComboRow::builder()
        .title("Von")
        .model(&gtk::StringList::new(&senders))
        .selected(
            accounts
                .iter()
                .position(|a| a.id == account_id)
                .unwrap_or(0) as u32,
        )
        .visible(accounts.len() > 1)
        .build();
    let entry = |title: &str, text: &str| {
        adw::EntryRow::builder()
            .title(title)
            .text(text)
            .activates_default(false)
            .build()
    };
    let to = entry("An", &draft.to);
    let cc = entry("Kopie", &draft.cc);
    let bcc = entry("Blindkopie", &draft.bcc);
    let subject = entry("Betreff", &draft.subject);
    let more = gtk::ToggleButton::builder()
        .icon_name("view-more-symbolic")
        .tooltip_text("Kopie und Blindkopie")
        .valign(gtk::Align::Center)
        .css_classes(["flat"])
        .active(!draft.cc.is_empty())
        .build();
    to.add_suffix(&more);
    for row in [&cc, &bcc] {
        more.bind_property("active", row, "visible")
            .sync_create()
            .build();
    }

    let fields = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["boxed-list"])
        .build();
    fields.append(&from);
    for row in [&to, &cc, &bcc, &subject] {
        fields.append(row);
    }

    let text = gtk::TextView::builder()
        .wrap_mode(gtk::WrapMode::WordChar)
        .top_margin(12)
        .bottom_margin(12)
        .left_margin(12)
        .right_margin(12)
        .vexpand(true)
        .build();
    let buffer = text.buffer();
    buffer.set_enable_undo(false);
    buffer.set_text(&draft.body);
    buffer.set_enable_undo(true);
    buffer.place_cursor(&buffer.start_iter());

    let content = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(12)
        .margin_top(12)
        .margin_bottom(12)
        .margin_start(12)
        .margin_end(12)
        .build();
    content.append(&fields);
    if let Some(hint) = hint {
        content.append(
            &gtk::Label::builder()
                .label(hint)
                .css_classes(["caption", "warning"])
                .wrap(true)
                .xalign(0.0)
                .build(),
        );
    }
    content.append(
        &gtk::ScrolledWindow::builder()
            .child(&text)
            .css_classes(["card"])
            .vexpand(true)
            .build(),
    );

    let attachments = Attachments::new(draft.attachments.clone());
    content.append(&attachments.widget);

    let attach = gtk::Button::builder()
        .icon_name("mail-attachment-symbolic")
        .tooltip_text("Dateien anhängen (Strg+Umschalt+A)")
        .action_name("composer.attach")
        .build();
    let send = gtk::Button::builder()
        .label("Senden")
        .tooltip_text("Senden (Strg+Eingabe)")
        .css_classes(["suggested-action"])
        .build();
    let spinner = adw::Spinner::builder().visible(false).build();
    let header = adw::HeaderBar::new();
    header.pack_start(&attach);
    header.pack_end(&send);
    header.pack_end(&spinner);
    let toasts = adw::ToastOverlay::new();
    toasts.set_child(Some(&content));
    let view = adw::ToolbarView::builder().content(&toasts).build();
    view.add_top_bar(&header);

    let title = if draft.subject.is_empty() {
        "Neue Nachricht"
    } else {
        draft.subject.as_str()
    };
    let window = adw::Window::builder()
        .application(app)
        .title(title)
        .default_width(680)
        .default_height(620)
        .width_request(340)
        .content(&view)
        .build();

    let fields = Fields {
        from,
        to: to.clone(),
        cc,
        bcc,
        subject,
        buffer,
        attachments: attachments.clone(),
        accounts: accounts.iter().map(|a| a.id).collect(),
    };
    let initial = fields.collect(&draft);
    let state = Rc::new(State {
        fields,
        initial,
        engine: engine.clone(),
        done: Cell::new(false),
        sending: Cell::new(false),
    });

    let show_error = Rc::new(glib::clone!(
        #[weak]
        toasts,
        move |error: &str| toasts.add_toast(
            adw::Toast::builder()
                .title(glib::markup_escape_text(error))
                .timeout(8)
                .build(),
        )
    ));
    // Sendet oder speichert; das Fenster bleibt offen, bis das gelungen ist.
    let on_done = Rc::new(on_done);
    let finish: Rc<dyn Fn(Outcome)> = Rc::new(glib::clone!(
        #[strong]
        state,
        #[strong]
        show_error,
        #[weak]
        window,
        #[weak]
        send,
        #[weak]
        spinner,
        #[weak]
        content,
        move |outcome| {
            if state.sending.replace(true) {
                return;
            }
            let (state, on_done, show_error) = (state.clone(), on_done.clone(), show_error.clone());
            let busy = move |on: bool| {
                send.set_sensitive(!on);
                content.set_sensitive(!on);
                spinner.set_visible(on);
            };
            busy(true);
            glib::spawn_future_local(async move {
                let mail = state.fields.collect(&state.initial);
                let account = state.fields.account();
                let result = state
                    .engine
                    .run(move |engine| async move {
                        match outcome {
                            Outcome::Sent => engine.send(account, mail).await,
                            Outcome::Saved => engine.save_draft(account, mail).await,
                        }
                    })
                    .await;
                state.sending.set(false);
                busy(false);
                match result {
                    Ok(()) => {
                        state.done.set(true);
                        window.close();
                        on_done(outcome);
                    }
                    Err(error) => show_error(&error.to_string()),
                }
            });
        }
    ));
    let action = gio::SimpleAction::new("send", None);
    action.connect_activate(glib::clone!(
        #[strong]
        finish,
        move |_, _| finish(Outcome::Sent)
    ));
    let attach_action = gio::SimpleAction::new("attach", None);
    attach_action.connect_activate(glib::clone!(
        #[weak]
        window,
        #[strong]
        attachments,
        move |_, _| {
            let (attachments, show_error) = (attachments.clone(), show_error.clone());
            glib::spawn_future_local(async move {
                match files::choose_attachments(&window, attachments.total()).await {
                    Ok(added) => attachments.extend(added),
                    Err(error) => show_error(&error.to_string()),
                }
            });
        }
    ));
    let actions = gio::SimpleActionGroup::new();
    actions.add_action(&attach_action);
    actions.add_action(&action);
    window.insert_action_group("composer", Some(&actions));
    send.set_action_name(Some("composer.send"));

    let shortcuts = gtk::ShortcutController::new();
    // Vor dem Textfeld auswerten, sonst fügt Strg+Eingabe einen Umbruch ein.
    shortcuts.set_propagation_phase(gtk::PropagationPhase::Capture);
    shortcuts.add_shortcut(gtk::Shortcut::new(
        gtk::ShortcutTrigger::parse_string("<Control>Return"),
        Some(gtk::NamedAction::new("composer.send")),
    ));
    shortcuts.add_shortcut(gtk::Shortcut::new(
        gtk::ShortcutTrigger::parse_string("<Control><Shift>a"),
        Some(gtk::NamedAction::new("composer.attach")),
    ));
    window.add_controller(shortcuts);

    window.connect_close_request(move |window| {
        // Während des Sendens offen halten, damit ein Fehler sichtbar bleibt.
        if state.sending.get() {
            return glib::Propagation::Stop;
        }
        if state.done.get() || state.fields.collect(&state.initial) == state.initial {
            return glib::Propagation::Proceed;
        }
        let dialog = adw::AlertDialog::new(
            Some("Entwurf speichern?"),
            Some("Die Nachricht wurde noch nicht gesendet."),
        );
        dialog.add_responses(&[
            ("keep", "Weiter schreiben"),
            ("discard", "Verwerfen"),
            ("save", "Speichern"),
        ]);
        dialog.set_response_appearance("save", adw::ResponseAppearance::Suggested);
        dialog.set_default_response(Some("save"));
        let finish = finish.clone();
        dialog.connect_response(Some("save"), move |_, _| finish(Outcome::Saved));
        dialog.set_response_appearance("discard", adw::ResponseAppearance::Destructive);
        dialog.set_close_response("keep");
        dialog.connect_response(
            Some("discard"),
            glib::clone!(
                #[strong]
                state,
                #[weak]
                window,
                move |_, _| {
                    state.done.set(true);
                    window.close();
                }
            ),
        );
        dialog.present(Some(window));
        glib::Propagation::Stop
    });

    if draft.to.is_empty() {
        to.grab_focus();
    } else {
        text.grab_focus();
    }
    window.present();
}

struct State {
    fields: Fields,
    initial: OutgoingMessage,
    engine: Engine,
    done: Cell<bool>,
    sending: Cell<bool>,
}

/// Liste der Anhänge unter dem Text; leer ist sie unsichtbar.
struct Attachments {
    widget: gtk::Box,
    list: RefCell<Vec<OutgoingAttachment>>,
}

impl Attachments {
    fn new(list: Vec<OutgoingAttachment>) -> Rc<Self> {
        let this = Rc::new(Self {
            widget: gtk::Box::new(gtk::Orientation::Vertical, 4),
            list: RefCell::new(list),
        });
        this.render();
        this
    }

    fn total(&self) -> usize {
        self.list.borrow().iter().map(|a| a.data.len()).sum()
    }

    fn extend(self: &Rc<Self>, added: Vec<OutgoingAttachment>) {
        self.list.borrow_mut().extend(added);
        self.render();
    }

    fn render(self: &Rc<Self>) {
        while let Some(child) = self.widget.first_child() {
            self.widget.remove(&child);
        }
        let list = self.list.borrow();
        self.widget.set_visible(!list.is_empty());
        for (index, attachment) in list.iter().enumerate() {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            row.append(&gtk::Image::from_icon_name("mail-attachment-symbolic"));
            row.append(
                &gtk::Label::builder()
                    .label(&attachment.name)
                    .ellipsize(gtk::pango::EllipsizeMode::Middle)
                    .xalign(0.0)
                    .build(),
            );
            row.append(
                &gtk::Label::builder()
                    .label(format::size(attachment.data.len() as u64))
                    .css_classes(["caption", "dimmed"])
                    .xalign(0.0)
                    .hexpand(true)
                    .build(),
            );
            let remove = gtk::Button::builder()
                .icon_name("window-close-symbolic")
                .tooltip_text(format!("„{}“ entfernen", attachment.name))
                .css_classes(["flat", "circular"])
                .build();
            remove.connect_clicked(glib::clone!(
                #[weak(rename_to = this)]
                self,
                move |_| {
                    this.list.borrow_mut().remove(index);
                    this.render();
                }
            ));
            row.append(&remove);
            self.widget.append(&row);
        }
    }
}

struct Fields {
    attachments: Rc<Attachments>,
    from: adw::ComboRow,
    to: adw::EntryRow,
    cc: adw::EntryRow,
    bcc: adw::EntryRow,
    subject: adw::EntryRow,
    buffer: gtk::TextBuffer,
    accounts: Vec<i64>,
}

impl Fields {
    fn account(&self) -> i64 {
        self.accounts
            .get(self.from.selected() as usize)
            .copied()
            .unwrap_or_default()
    }

    /// Aktueller Inhalt; die unsichtbaren Antwortbezüge kommen aus `base`.
    fn collect(&self, base: &OutgoingMessage) -> OutgoingMessage {
        let (start, end) = self.buffer.bounds();
        OutgoingMessage {
            to: self.to.text().into(),
            cc: self.cc.text().into(),
            bcc: self.bcc.text().into(),
            subject: self.subject.text().into(),
            body: self.buffer.text(&start, &end, false).into(),
            attachments: self.attachments.list.borrow().clone(),
            ..base.clone()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{EmailSummary, Flags, FolderRole};

    fn address(email: &str) -> Address {
        Address {
            name: String::new(),
            email: email.into(),
        }
    }

    fn detail() -> EmailDetail {
        EmailDetail {
            summary: EmailSummary {
                id: 5,
                folder_id: 1,
                folder_role: FolderRole::Inbox,
                subject: "Treffen".into(),
                from: address("max@example.org"),
                date: 0,
                flags: Flags::default(),
                preview: String::new(),
            },
            message_id: Some("2@x".into()),
            references: vec!["1@x".into()],
            reply_to: vec![],
            to: vec![address("Ich@example.org"), address("eva@example.org")],
            cc: vec![address("max@example.org"), address("tom@example.org")],
            attachments: vec![],
            truncated: false,
            text: "Hallo\n> alt\n".into(),
            html: None,
            markup: String::new(),
            trusted: false,
        }
    }

    #[test]
    fn reply_all_excludes_self_and_duplicates() {
        let draft = reply_draft(&detail(), "ich@example.org", ReplyKind::ReplyAll);
        assert_eq!(draft.to, "max@example.org, eva@example.org");
        assert_eq!(draft.cc, "tom@example.org");
        assert_eq!(draft.subject, "Re: Treffen");
        assert_eq!(draft.references, ["1@x", "2@x"]);
        assert!(draft.body.ends_with("> Hallo\n>> alt\n"));
    }

    #[test]
    fn reply_targets() {
        let reply = |d: &EmailDetail| reply_draft(d, "ich@example.org", ReplyKind::Reply).to;
        let mut mail = detail();
        assert_eq!(reply(&mail), "max@example.org");
        mail.reply_to = vec![address("liste@example.org")];
        assert_eq!(reply(&mail), "liste@example.org");
        mail.summary.from = address("ich@example.org");
        mail.to = vec![address("eva@example.org")];
        assert_eq!(reply(&mail), "eva@example.org");
    }

    #[test]
    fn forward_starts_new_thread() {
        let mut mail = detail();
        mail.summary.subject = "WG: Treffen".into();
        let draft = reply_draft(&mail, "ich@example.org", ReplyKind::Forward);
        assert_eq!(draft.subject, "WG: Treffen");
        assert!(draft.to.is_empty() && draft.in_reply_to.is_none());
        assert!(draft.answers.is_none());
    }

    #[test]
    fn mailto_links() {
        let mail = parse_mailto(
            "mailto:eva@example.org?subject=Gr%C3%BC%C3%9Fe&body=a%0D%0Ab&bcc=x@example.org&attach=/etc/passwd",
        );
        assert_eq!(mail.to, "eva@example.org");
        assert_eq!(mail.subject, "Grüße");
        assert_eq!(mail.body, "a\nb");
        assert!(mail.bcc.is_empty() && mail.attachments.is_empty());
    }
}
