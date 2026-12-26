//! Rechte Spalte: eine Konversation mit einklappbaren Nachrichten.

use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

use adw::{gtk, prelude::*};
use gtk::{glib, pango};

use super::html_view::HtmlRenderer;
use super::{format, thread_row};
use crate::models::{EmailDetail, FolderRole, format_addresses};
use crate::render;
use crate::sync::Engine;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplyKind {
    Reply,
    ReplyAll,
    Forward,
}

/// Was in der Leseansicht ausgelöst wurde.
pub enum ReaderAction {
    Reply(Box<EmailDetail>, ReplyKind),
    /// Vollständige `mailto:`-Adresse
    Compose(String),
    OpenLink(String),
    EditDraft(i64),
    OpenAttachment(AttachmentRef),
    SaveAttachment(AttachmentRef),
    SaveAll(i64),
    /// Eine nur teilweise geladene Nachricht vervollständigen
    LoadFull {
        message_id: i64,
        automatic: bool,
    },
    TrustSender(String),
}

#[derive(Clone)]
pub struct AttachmentRef {
    pub message_id: i64,
    pub index: usize,
    pub name: String,
}

type Handler = Rc<dyn Fn(ReaderAction)>;

struct Card {
    message_id: i64,
    star: gtk::Image,
    revealer: gtk::Revealer,
}

pub struct Reader {
    pub widget: gtk::Stack,
    subject: gtk::Label,
    messages: gtk::Box,
    scroller: gtk::ScrolledWindow,
    marked: adw::StatusPage,
    renderer: HtmlRenderer,
    details: RefCell<Vec<EmailDetail>>,
    cards: RefCell<Vec<Card>>,
    /// Nachrichten, deren externe Bilder in dieser Sitzung freigegeben wurden
    with_images: RefCell<HashSet<i64>>,
    handler: RefCell<Option<Handler>>,
}

impl Reader {
    pub fn new(engine: &Engine) -> Rc<Self> {
        let subject = gtk::Label::builder()
            .css_classes(["title-2"])
            .wrap(true)
            .wrap_mode(pango::WrapMode::WordChar)
            .xalign(0.0)
            .selectable(true)
            .focusable(false)
            .build();
        let messages = gtk::Box::new(gtk::Orientation::Vertical, 12);
        let content = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(18)
            .margin_top(18)
            .margin_bottom(24)
            .margin_start(12)
            .margin_end(12)
            .build();
        content.append(&subject);
        content.append(&messages);
        let clamp = adw::Clamp::builder()
            .maximum_size(860)
            .child(&content)
            .build();
        // Sonst spränge die Ansicht, sobald jemand in eine lange Nachricht klickt.
        let viewport = gtk::Viewport::builder()
            .scroll_to_focus(false)
            .child(&clamp)
            .build();
        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .child(&viewport)
            .build();
        // Webansichten verbrauchen Scroll-Ereignisse; die Konversation soll sich
        // trotzdem als Ganzes bewegen und kommt deshalb zuerst an die Reihe.
        for controller in scroller.observe_controllers().into_iter().flatten() {
            if let Ok(scroll) = controller.downcast::<gtk::EventControllerScroll>() {
                scroll.set_propagation_phase(gtk::PropagationPhase::Capture);
            }
        }
        // Mit der Tastatur erreichte Knöpfe sollen trotzdem sichtbar werden.
        scroller.connect_realize(glib::clone!(
            #[weak]
            viewport,
            move |scroller| {
                let Some(window) = scroller.root().and_downcast::<gtk::Window>() else {
                    return;
                };
                window.connect_focus_widget_notify(glib::clone!(
                    #[weak]
                    viewport,
                    move |window| {
                        if let Some(button) = GtkWindowExt::focus(window)
                            && button.is::<gtk::Button>()
                            && button.is_ancestor(&viewport)
                        {
                            viewport.scroll_to(&button, None);
                        }
                    }
                ));
            }
        ));
        let marked = adw::StatusPage::builder()
            .icon_name("selection-mode-symbolic")
            .description("Aktionen gelten für alle ausgewählten Konversationen")
            .build();
        let empty = adw::StatusPage::builder()
            .icon_name("mail-read-symbolic")
            .title("Keine Konversation ausgewählt")
            .build();
        let widget = gtk::Stack::new();
        widget.add_named(&empty, Some("empty"));
        widget.add_named(&scroller, Some("thread"));
        widget.add_named(&marked, Some("marked"));
        let this = Rc::new(Self {
            widget,
            subject,
            messages,
            scroller,
            marked,
            renderer: HtmlRenderer::new(engine),
            details: RefCell::default(),
            cards: RefCell::default(),
            with_images: RefCell::default(),
            handler: RefCell::default(),
        });
        adw::StyleManager::default().connect_dark_notify(glib::clone!(
            #[weak]
            this,
            move |_| this.rebuild()
        ));
        this
    }

    pub fn connect_action(&self, handler: impl Fn(ReaderAction) + 'static) {
        self.handler.replace(Some(Rc::new(handler)));
    }

    fn emit(&self, action: ReaderAction) {
        let handler = self.handler.borrow().clone();
        if let Some(handler) = handler {
            handler(action);
        }
    }

    /// Zeigt statt einer Konversation die Größe der Mehrfachauswahl.
    pub fn show_marked(&self, count: usize) {
        self.clear();
        self.marked.set_title(&if count == 1 {
            "1 Konversation ausgewählt".to_owned()
        } else {
            format!("{count} Konversationen ausgewählt")
        });
        self.widget.set_visible_child_name("marked");
    }

    pub fn clear(&self) {
        self.widget.set_visible_child_name("empty");
        self.details.take();
        self.cards.take();
        self.messages
            .observe_children()
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .iter()
            .filter_map(|child| child.downcast_ref::<gtk::Widget>())
            .for_each(|child| self.messages.remove(child));
    }

    /// Neueste Nachricht, auf die sich Antworten aus der Kopfleiste beziehen.
    pub fn latest(&self) -> Option<EmailDetail> {
        self.details.borrow().last().cloned()
    }

    /// Zeigt eine Konversation. Bei `refresh` bleiben Scrollposition und
    /// aufgeklappte Nachrichten erhalten; ohne inhaltliche Änderung passiert
    /// nichts, was die Textauswahl stören würde.
    pub fn show(self: &Rc<Self>, details: Vec<EmailDetail>, refresh: bool) {
        let Some(last) = details.last() else {
            self.clear();
            return;
        };
        let unchanged = {
            let old = self.details.borrow();
            old.len() == details.len() && old.iter().zip(&details).all(|(a, b)| same_content(a, b))
        };
        if refresh && unchanged {
            for (card, detail) in self.cards.borrow().iter().zip(&details) {
                card.star.set_visible(detail.summary.flags.flagged);
            }
            self.details.replace(details);
            return;
        }

        let expanded: Vec<i64> = if refresh {
            self.cards
                .borrow()
                .iter()
                .filter(|card| card.revealer.reveals_child())
                .map(|card| card.message_id)
                .collect()
        } else {
            Vec::new()
        };
        let last_id = last.summary.id;
        let subject = details
            .first()
            .map(|d| d.summary.subject.clone())
            .unwrap_or_default();
        self.clear();
        self.subject.set_label(thread_row::subject(&subject));
        for detail in &details {
            let summary = &detail.summary;
            let open = expanded.contains(&summary.id)
                || summary.id == last_id
                || (!refresh && !summary.flags.seen);
            let (widget, card) = self.build_card(detail, open);
            self.messages.append(&widget);
            self.cards.borrow_mut().push(card);
        }
        self.details.replace(details);
        if !refresh {
            self.scroller.vadjustment().set_value(0.0);
        }
        self.widget.set_visible_child_name("thread");
    }

    /// Baut dieselbe Konversation neu auf, etwa nach der Freigabe von Bildern.
    fn rebuild(self: &Rc<Self>) {
        let details = self.details.take();
        if !details.is_empty() {
            self.show(details, true);
        }
    }

    fn build_card(self: &Rc<Self>, detail: &EmailDetail, open: bool) -> (gtk::Widget, Card) {
        let summary = &detail.summary;

        let sender = gtk::Label::builder()
            .label(summary.from.display())
            .css_classes(["heading"])
            .xalign(0.0)
            .hexpand(true)
            .ellipsize(pango::EllipsizeMode::End)
            .build();
        // Die echte Adresse ist immer sichtbar, nicht nur der frei wählbare Name.
        let address = gtk::Label::builder()
            .label(&summary.from.email)
            .css_classes(["caption", "dimmed"])
            .xalign(0.0)
            .ellipsize(pango::EllipsizeMode::Middle)
            .visible(!summary.from.name.is_empty())
            .build();
        let preview = gtk::Label::builder()
            .label(&summary.preview)
            .css_classes(["caption", "dimmed"])
            .xalign(0.0)
            .single_line_mode(true)
            .ellipsize(pango::EllipsizeMode::End)
            .visible(!open)
            .build();
        let names = gtk::Box::new(gtk::Orientation::Vertical, 2);
        names.append(&sender);
        names.append(&address);
        names.append(&preview);

        let star = gtk::Image::builder()
            .icon_name("starred-symbolic")
            .css_classes(["starred"])
            .visible(summary.flags.flagged)
            .build();
        let date = gtk::Label::builder()
            .label(format::short_date(summary.date))
            .tooltip_text(format::long_date(summary.date))
            .css_classes(["caption", "dimmed"])
            .build();
        let header = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        header.append(&adw::Avatar::new(36, Some(summary.from.display()), true));
        header.append(&names);
        header.append(&star);
        header.append(&date);
        let toggle = gtk::Button::builder()
            .child(&header)
            .css_classes(["flat", "message-header"])
            .build();

        // Eingeklappte Nachrichten brauchen noch keine Webansicht.
        let revealer = gtk::Revealer::builder().reveal_child(open).build();
        if open {
            revealer.set_child(Some(&self.build_body(detail)));
        }
        toggle.connect_clicked(glib::clone!(
            #[weak(rename_to = this)]
            self,
            #[weak]
            revealer,
            #[weak]
            preview,
            #[strong]
            detail,
            move |_| {
                let open = !revealer.reveals_child();
                if open && revealer.child().is_none() {
                    revealer.set_child(Some(&this.build_body(&detail)));
                }
                revealer.set_reveal_child(open);
                preview.set_visible(!open);
            }
        ));

        let card = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .css_classes(["card"])
            .build();
        card.append(&toggle);
        card.append(&revealer);
        let state = Card {
            message_id: summary.id,
            star,
            revealer,
        };
        (card.upcast(), state)
    }

    fn build_body(self: &Rc<Self>, detail: &EmailDetail) -> gtk::Box {
        let body = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(12)
            .css_classes(["message-body"])
            .build();
        for (title, list) in [("An", &detail.to), ("Kopie", &detail.cc)] {
            if !list.is_empty() {
                body.append(&note(&format!("{title}: {}", format_addresses(list))));
            }
        }
        match &detail.html {
            Some(html) => self.append_html(&body, detail, html),
            None => body.append(&self.text_label(&detail.markup)),
        }
        if detail.truncated {
            self.append_load_more(&body, detail.summary.id);
        }
        if !detail.attachments.is_empty() {
            body.append(&self.attachment_list(detail));
        }
        body.append(&self.buttons(detail));
        body
    }

    fn text_label(self: &Rc<Self>, markup: &str) -> gtk::Label {
        let text = gtk::Label::builder()
            .use_markup(true)
            .label(markup)
            .wrap(true)
            .wrap_mode(pango::WrapMode::WordChar)
            .natural_wrap_mode(gtk::NaturalWrapMode::None)
            .xalign(0.0)
            .selectable(true)
            .build();
        text.connect_activate_link(glib::clone!(
            #[weak(rename_to = this)]
            self,
            #[upgrade_or]
            glib::Propagation::Stop,
            move |_, url| {
                this.follow_link(url);
                glib::Propagation::Stop
            }
        ));
        text
    }

    fn follow_link(&self, url: &str) {
        if !render::is_safe_url(url) {
            return;
        }
        let is_mail = url
            .split_once(':')
            .is_some_and(|(scheme, _)| scheme.eq_ignore_ascii_case("mailto"));
        if is_mail {
            self.emit(ReaderAction::Compose(url.to_owned()));
            return;
        }
        self.emit(ReaderAction::OpenLink(url.to_owned()));
    }

    fn append_html(self: &Rc<Self>, body: &gtk::Box, detail: &EmailDetail, html: &str) {
        let id = detail.summary.id;
        // Spam und Unbekanntes sollen nicht erfahren, dass die Mail gelesen wurde.
        let remote = (detail.trusted && detail.summary.folder_role != FolderRole::Junk)
            || self.with_images.borrow().contains(&id);
        if !remote && render::has_remote_images(html) {
            body.append(&self.blocked_images_bar(detail));
        }
        let this = Rc::downgrade(self);
        let on_link = Rc::new(move |url: &str| {
            if let Some(this) = this.upgrade() {
                this.follow_link(url);
            }
        });
        let scroller = self.scroller.downgrade();
        let on_scroll = Rc::new(move |kind: gtk::ScrollType| {
            if let Some(scroller) = scroller.upgrade() {
                scroller.emit_scroll_child(kind, false);
            }
        });
        body.append(&self.renderer.view(detail, html, remote, on_link, on_scroll));
    }

    fn blocked_images_bar(self: &Rc<Self>, detail: &EmailDetail) -> gtk::Box {
        let (id, email) = (detail.summary.id, detail.summary.from.email.clone());
        let bar = gtk::Box::builder()
            .spacing(8)
            .css_classes(["notice-bar"])
            .build();
        bar.append(&gtk::Image::from_icon_name("image-missing-symbolic"));
        let text = note("Externe Bilder sind blockiert, damit Absender nichts über dich erfahren.");
        text.set_hexpand(true);
        bar.append(&text);
        let load = small_button("Bilder laden");
        load.connect_clicked(glib::clone!(
            #[weak(rename_to = this)]
            self,
            move |_| {
                this.with_images.borrow_mut().insert(id);
                this.rebuild();
            }
        ));
        bar.append(&load);
        if !email.is_empty() && detail.summary.folder_role != FolderRole::Junk {
            let always = small_button("Immer");
            always.set_tooltip_text(Some(&format!("Bilder von {email} immer laden")));
            always.connect_clicked(glib::clone!(
                #[weak(rename_to = this)]
                self,
                move |_| {
                    this.with_images.borrow_mut().insert(id);
                    this.emit(ReaderAction::TrustSender(email.clone()));
                    this.rebuild();
                }
            ));
            bar.append(&always);
        }
        bar
    }

    fn append_load_more(self: &Rc<Self>, body: &gtk::Box, message_id: i64) {
        let row = gtk::Box::builder()
            .spacing(8)
            .css_classes(["notice-bar"])
            .build();
        let text = note("Diese Nachricht ist groß und wurde bisher nur teilweise geladen.");
        text.set_hexpand(true);
        row.append(&text);
        let button = small_button("Vollständig laden");
        button.connect_clicked(glib::clone!(
            #[weak(rename_to = this)]
            self,
            move |button| {
                button.set_sensitive(false);
                this.emit(ReaderAction::LoadFull {
                    message_id,
                    automatic: false,
                });
            }
        ));
        row.append(&button);
        body.append(&row);
        self.emit(ReaderAction::LoadFull {
            message_id,
            automatic: true,
        });
    }

    fn attachment_list(self: &Rc<Self>, detail: &EmailDetail) -> gtk::Box {
        let list = gtk::Box::new(gtk::Orientation::Vertical, 4);
        for (index, attachment) in detail.attachments.iter().enumerate() {
            let target = AttachmentRef {
                message_id: detail.summary.id,
                index,
                name: attachment.name.clone(),
            };
            let content = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            content.append(&gtk::Image::from_icon_name("mail-attachment-symbolic"));
            content.append(
                &gtk::Label::builder()
                    .label(&attachment.name)
                    .ellipsize(pango::EllipsizeMode::Middle)
                    .xalign(0.0)
                    .build(),
            );
            // Bei Teilabrufen ist die Größe noch unbekannt.
            if attachment.size > 0 && !detail.truncated {
                content.append(&note(&format::size(attachment.size)));
            }
            let open = gtk::Button::builder()
                .child(&content)
                .tooltip_text(format!("„{}“ öffnen", attachment.name))
                .css_classes(["flat"])
                .build();
            open.connect_clicked(glib::clone!(
                #[weak(rename_to = this)]
                self,
                #[strong]
                target,
                move |_| this.emit(ReaderAction::OpenAttachment(target.clone()))
            ));
            let save = gtk::Button::builder()
                .icon_name("document-save-symbolic")
                .tooltip_text("Speichern unter …")
                .css_classes(["flat"])
                .build();
            save.connect_clicked(glib::clone!(
                #[weak(rename_to = this)]
                self,
                move |_| this.emit(ReaderAction::SaveAttachment(target.clone()))
            ));
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
            row.append(&open);
            row.append(&save);
            list.append(&row);
        }
        if detail.attachments.len() > 1 {
            let all = small_button("Alle speichern …");
            all.set_halign(gtk::Align::Start);
            let id = detail.summary.id;
            all.connect_clicked(glib::clone!(
                #[weak(rename_to = this)]
                self,
                move |_| this.emit(ReaderAction::SaveAll(id))
            ));
            list.append(&all);
        }
        list
    }

    fn buttons(self: &Rc<Self>, detail: &EmailDetail) -> gtk::Box {
        let actions = gtk::Box::builder()
            .spacing(6)
            .halign(gtk::Align::End)
            .build();
        if detail.summary.folder_role == FolderRole::Drafts {
            let edit = gtk::Button::builder()
                .label("Weiter schreiben")
                .css_classes(["suggested-action"])
                .build();
            let id = detail.summary.id;
            edit.connect_clicked(glib::clone!(
                #[weak(rename_to = this)]
                self,
                move |_| this.emit(ReaderAction::EditDraft(id))
            ));
            actions.append(&edit);
            return actions;
        }
        for (icon, tooltip, kind) in [
            ("mail-reply-sender-symbolic", "Antworten", ReplyKind::Reply),
            (
                "mail-reply-all-symbolic",
                "Allen antworten",
                ReplyKind::ReplyAll,
            ),
            ("mail-forward-symbolic", "Weiterleiten", ReplyKind::Forward),
        ] {
            let button = gtk::Button::builder()
                .icon_name(icon)
                .tooltip_text(tooltip)
                .css_classes(["flat"])
                .build();
            button.connect_clicked(glib::clone!(
                #[weak(rename_to = this)]
                self,
                #[strong]
                detail,
                move |_| this.emit(ReaderAction::Reply(Box::new(detail.clone()), kind))
            ));
            actions.append(&button);
        }
        actions
    }
}

/// Ob zwei Fassungen einer Nachricht gleich aussehen (abgesehen vom Stern).
fn same_content(a: &EmailDetail, b: &EmailDetail) -> bool {
    a.summary.id == b.summary.id
        && a.summary.folder_role == b.summary.folder_role
        && a.truncated == b.truncated
        && a.attachments == b.attachments
        && a.html == b.html
        && a.text == b.text
}

fn small_button(label: &str) -> gtk::Button {
    gtk::Button::builder()
        .label(label)
        .valign(gtk::Align::Center)
        .css_classes(["small-button"])
        .build()
}

fn note(text: &str) -> gtk::Label {
    gtk::Label::builder()
        .label(text)
        .css_classes(["caption", "dimmed"])
        .wrap(true)
        .wrap_mode(pango::WrapMode::WordChar)
        .xalign(0.0)
        .build()
}
