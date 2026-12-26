//! Eine Zeile der Nachrichtenliste. Als eigenes Widget wird sie von der
//! `ListView` beim Scrollen wiederverwendet statt neu aufgebaut.

use adw::gtk;
use adw::subclass::prelude::*;
use gtk::{glib, prelude::*};

use super::format;
use crate::models::Thread;

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct ThreadRow {
        pub dot: gtk::Box,
        pub participants: gtk::Label,
        pub date: gtk::Label,
        pub subject: gtk::Label,
        pub count: gtk::Label,
        pub attachment: gtk::Image,
        pub star: gtk::Image,
        pub preview: gtk::Label,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for ThreadRow {
        const NAME: &'static str = "MailclientThreadRow";
        type Type = super::ThreadRow;
        type ParentType = gtk::Box;
    }

    impl ObjectImpl for ThreadRow {
        fn constructed(&self) {
            self.parent_constructed();
            let row = self.obj();
            row.set_orientation(gtk::Orientation::Horizontal);
            row.set_spacing(8);
            row.add_css_class("thread-row");

            self.dot.add_css_class("unread-dot");
            self.dot.set_valign(gtk::Align::Center);
            self.dot.set_halign(gtk::Align::Center);

            for label in [&self.participants, &self.subject, &self.preview] {
                label.set_xalign(0.0);
                label.set_ellipsize(gtk::pango::EllipsizeMode::End);
                label.set_hexpand(true);
                label.set_single_line_mode(true);
            }
            self.date.add_css_class("caption");
            self.date.add_css_class("dimmed");
            self.preview.add_css_class("caption");
            self.preview.add_css_class("dimmed");
            self.count.add_css_class("caption");
            self.count.add_css_class("count-badge");
            self.count.set_valign(gtk::Align::Center);
            self.attachment
                .set_icon_name(Some("mail-attachment-symbolic"));
            self.attachment.set_pixel_size(12);
            self.star.set_icon_name(Some("starred-symbolic"));
            self.star.set_pixel_size(12);
            self.star.add_css_class("starred");

            let top = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            top.append(&self.participants);
            top.append(&self.date);
            let middle = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            middle.append(&self.subject);
            middle.append(&self.attachment);
            middle.append(&self.star);
            middle.append(&self.count);
            let column = gtk::Box::new(gtk::Orientation::Vertical, 2);
            column.set_hexpand(true);
            column.append(&top);
            column.append(&middle);
            column.append(&self.preview);
            let row = row.upcast_ref::<gtk::Box>();
            row.append(&self.dot);
            row.append(&column);
        }
    }

    impl WidgetImpl for ThreadRow {}
    impl BoxImpl for ThreadRow {}
}

glib::wrapper! {
    pub struct ThreadRow(ObjectSubclass<imp::ThreadRow>)
        @extends gtk::Box, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::Orientable;
}

impl Default for ThreadRow {
    fn default() -> Self {
        glib::Object::new()
    }
}

impl ThreadRow {
    pub fn bind(&self, thread: &Thread) {
        let imp = self.imp();
        let unread = thread.unread > 0;
        // Deckkraft statt Sichtbarkeit, damit die Texte nicht verrutschen.
        imp.dot.set_opacity(if unread { 1.0 } else { 0.0 });
        for label in [&imp.participants, &imp.subject] {
            if unread {
                label.add_css_class("heading");
            } else {
                label.remove_css_class("heading");
            }
        }
        imp.participants.set_label(&thread.participants);
        imp.date.set_label(&format::short_date(thread.date));
        imp.subject.set_label(subject(&thread.subject));
        imp.preview.set_label(&thread.preview);
        imp.count.set_visible(thread.count > 1);
        imp.count.set_label(&thread.count.to_string());
        imp.attachment.set_visible(thread.has_attachments);
        imp.star.set_visible(thread.flagged);
    }
}

pub fn subject(subject: &str) -> &str {
    if subject.is_empty() {
        "(Kein Betreff)"
    } else {
        subject
    }
}
